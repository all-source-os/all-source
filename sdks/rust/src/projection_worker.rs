//! [`ProjectionWorker`] — the builder and event loop for custom projections.
//!
//! See the crate-level docs for an end-to-end example.
//!
//! This module is only available with the `projection-worker` feature.
//!
//! The worker reads the tenant's event feed (`GET /api/v1/event-feed`) and
//! keeps its position in the read model named after it
//! (`GET|PUT /api/v1/read-models/{name}`). The position is the model's
//! `checkpoint`, written by the same commit as the flushed state rows, so the
//! rows a reader sees always match the feed position they were folded to.

use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, RwLock},
    task::JoinHandle,
};

use crate::{
    client::CoreClient,
    error::Error,
    latest::{
        commit_chunks, read_model_row, FeedCursor, FeedParams, ReadModelCommit, ReadModelPageParams,
    },
    types::Event,
};

/// Core serves at most this many events per feed page.
const FEED_PAGE: u32 = 500;
/// Core accepts at most 8 event-type prefixes of 128 bytes each.
const MAX_PREFIXES: usize = 8;
const MAX_PREFIX_BYTES: usize = 128;

/// Bounded state that the reducer reads and writes.
///
/// Implementors need `Default` (for fresh workers) and `Send + Sync + 'static`
/// (for the worker's tokio task). `Serialize + DeserializeOwned` are required
/// for optional state push-back to Core.
pub trait WorkerState: Default + Send + Sync + 'static + Serialize + DeserializeOwned {}

impl<T> WorkerState for T where T: Default + Send + Sync + 'static + Serialize + DeserializeOwned {}

/// Reducer closure signature: mutate `state` based on `event`, return an error
/// to abort the worker. Returning `Ok(())` on unknown event types is expected
/// (the reducer is authoritative about what it cares about).
pub type Reducer<S> = dyn FnMut(&mut S, &Event) -> Result<(), Error> + Send + 'static;

/// Extract `(entity_id, state_json)` tuples from the worker's state for
/// periodic push-back to Core. Called under a read lock — keep it cheap.
pub type StateFlusher<S> = dyn Fn(&S) -> Vec<(String, serde_json::Value)> + Send + Sync + 'static;

/// Builder for a [`ProjectionWorker`].
///
/// Create via [`ProjectionWorker::builder`], chain the setters, then call
/// [`Self::build`] to validate and produce the worker.
pub struct ProjectionWorkerBuilder<S: WorkerState> {
    core: CoreClient,
    name: Option<String>,
    event_types: Vec<String>,
    reducer: Option<Box<Reducer<S>>>,
    checkpoint_interval: u64,
    state_flusher: Option<Arc<StateFlusher<S>>>,
    state_flush_every: Option<u64>,
    state_flush_interval: Duration,
    poll_interval: Duration,
}

impl<S: WorkerState> ProjectionWorkerBuilder<S> {
    fn new(core: CoreClient) -> Self {
        Self {
            core,
            name: None,
            event_types: Vec::new(),
            reducer: None,
            checkpoint_interval: 100,
            state_flusher: None,
            state_flush_every: None,
            state_flush_interval: Duration::from_secs(5),
            poll_interval: Duration::from_secs(1),
        }
    }

    /// Worker name. Required. It names the read model that holds the worker's
    /// feed position and flushed state, so it must be 1..64 of
    /// `[A-Za-z0-9_-]`, must not start with `view_` and must not be
    /// `views_registry` or `views_index`. Run one worker per name per tenant.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Event-type prefix filters (e.g. `["asset.", "trade."]`), at most 8 of
    /// 128 bytes each. Core applies them to the feed.
    pub fn event_types(mut self, types: &[&str]) -> Self {
        self.event_types = types.iter().map(|s| (*s).to_string()).collect();
        self
    }

    /// Domain-specific reduction function. Required. Runs once per event, in
    /// feed order. Errors abort the worker.
    pub fn reducer<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut S, &Event) -> Result<(), Error> + Send + 'static,
    {
        self.reducer = Some(Box::new(f));
        self
    }

    /// Commit the feed position after every `n` applied events. Lower = less
    /// replay after a restart, higher = fewer commits. Default 100.
    pub fn checkpoint_interval(mut self, n: u64) -> Self {
        self.checkpoint_interval = n.max(1);
        self
    }

    /// Configure state push-back to Core.
    ///
    /// The closure maps the worker's state to a list of `(entity_id, state)`
    /// tuples that are upserted into the Core read model named after the
    /// worker, in the same commit as the feed position. Called under a read
    /// lock on state — keep it cheap and avoid nested awaits.
    ///
    /// State push-back is off by default; without it each commit carries the
    /// position only. Enabling it gives other consumers a way to read projected
    /// state with [`CoreClient::read_model`] without running the reducer
    /// themselves, at the cost of one commit per 500 entries per flush. Entries
    /// the closure stops returning are not deleted.
    pub fn state_flush_entities<F>(mut self, f: F) -> Self
    where
        F: Fn(&S) -> Vec<(String, serde_json::Value)> + Send + Sync + 'static,
    {
        self.state_flusher = Some(Arc::new(f));
        self
    }

    /// Commit state every `n` applied events (in addition to the time
    /// interval). Only meaningful if [`Self::state_flush_entities`] is
    /// configured.
    pub fn state_flush_every(mut self, n: u64) -> Self {
        self.state_flush_every = Some(n.max(1));
        self
    }

    /// Commit state and position at least this often while there is
    /// uncommitted progress. Default 5 seconds.
    pub fn state_flush_interval(mut self, interval: Duration) -> Self {
        self.state_flush_interval = interval;
        self
    }

    /// How long to wait before reading the feed again once it is caught up.
    /// Default 1 second. Each read is one query against the tenant's usage.
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Validate configuration and produce the worker.
    pub fn build(self) -> Result<ProjectionWorker<S>, Error> {
        let name = self
            .name
            .ok_or_else(|| Error::Config("ProjectionWorker requires a name".into()))?;
        validate_name(&name)?;
        if self.event_types.len() > MAX_PREFIXES
            || self
                .event_types
                .iter()
                .any(|prefix| prefix.len() > MAX_PREFIX_BYTES)
        {
            return Err(Error::Config(format!(
                "ProjectionWorker accepts at most {MAX_PREFIXES} event types of \
                 {MAX_PREFIX_BYTES} bytes"
            )));
        }
        let reducer = self
            .reducer
            .ok_or_else(|| Error::Config("ProjectionWorker requires a reducer".into()))?;
        Ok(ProjectionWorker {
            core: self.core,
            name,
            event_types: self.event_types,
            reducer,
            checkpoint_interval: self.checkpoint_interval,
            state: Arc::new(RwLock::new(S::default())),
            last_applied_version_by_entity: HashMap::new(),
            state_flusher: self.state_flusher,
            state_flush_every: self.state_flush_every,
            state_flush_interval: self.state_flush_interval,
            poll_interval: self.poll_interval,
        })
    }
}

fn validate_name(name: &str) -> Result<(), Error> {
    let well_formed = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let reserved = name.starts_with("view_") || name == "views_registry" || name == "views_index";
    if !well_formed || reserved {
        return Err(Error::Config(format!(
            "ProjectionWorker name {name:?} must be 1..64 of [A-Za-z0-9_-] and not a reserved \
             read model (view_*, views_registry, views_index)"
        )));
    }
    Ok(())
}

/// A projection worker — the first-class way to build long-lived read models
/// on AllSource.
///
/// `ProjectionWorker` reads the tenant's event feed, runs your reducer on each
/// event, and commits its feed position to Core together with the flushed
/// state, so a restart resumes after the last commit rather than replaying the
/// full history. A worker with no committed position starts at the beginning
/// of the feed. It's the right choice over polling
/// [`QueryClient::query_events`](crate::QueryClient::query_events) whenever you
/// want a read model that stays warm and caught-up with live writes.
///
/// Core renumbers a tenant's feed when it restarts, unless the tenant's feed
/// positions are durable. The worker then finds its position in an older epoch,
/// resets its state to `Default`, replays the feed from the start and replaces
/// the read model's rows (`reset: true`).
///
/// Construct via [`Self::builder`], then call
/// [`start()`](Self::start) to spawn a background task and get a
/// [`ProjectionHandle`] for state access and graceful shutdown.
///
/// For the full story on when to use this vs. other patterns, see the
/// [custom-projections guide](https://github.com/all-source-os/all-source/blob/main/docs/use-cases/custom-projections.md).
pub struct ProjectionWorker<S: WorkerState> {
    pub(crate) core: CoreClient,
    pub(crate) name: String,
    pub(crate) event_types: Vec<String>,
    pub(crate) reducer: Box<Reducer<S>>,
    pub(crate) checkpoint_interval: u64,
    pub(crate) state: Arc<RwLock<S>>,
    pub(crate) last_applied_version_by_entity: HashMap<String, i64>,
    pub(crate) state_flusher: Option<Arc<StateFlusher<S>>>,
    pub(crate) state_flush_every: Option<u64>,
    pub(crate) state_flush_interval: Duration,
    pub(crate) poll_interval: Duration,
}

/// Where the worker is in the feed and what Core holds for it.
#[derive(Debug, Clone)]
pub(crate) struct Progress {
    /// Next feed read. `None` reads from position 0 of the current epoch.
    pub(crate) cursor: Option<FeedCursor>,
    /// The read model's checkpoint after the last successful commit.
    pub(crate) committed: Option<FeedCursor>,
    pub(crate) revision: u64,
    /// The next commit must drop the model's rows: the feed was renumbered.
    pub(crate) reset_pending: bool,
    pub(crate) applied_since_commit: u64,
    pub(crate) applied_since_flush: u64,
    pub(crate) last_commit: Instant,
}

impl Progress {
    /// The cursor moved past what Core holds. Position 0 of the epoch with
    /// nothing committed is not progress.
    fn dirty(&self) -> bool {
        self.cursor.is_some_and(|cursor| {
            let committed = self.committed.unwrap_or(FeedCursor {
                epoch: cursor.epoch,
                position: 0,
            });
            self.reset_pending || cursor != committed
        })
    }
}

pub(crate) enum Step {
    Reducer(Error),
    Transport(Error),
}

impl<S: WorkerState> ProjectionWorker<S> {
    /// Start building a new worker bound to `core`.
    pub fn builder(core: CoreClient) -> ProjectionWorkerBuilder<S> {
        ProjectionWorkerBuilder::new(core)
    }

    /// Name of this worker (its read model's name).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Access the in-progress state.
    pub fn state(&self) -> Arc<RwLock<S>> {
        Arc::clone(&self.state)
    }

    /// Apply every event of `stream` to the in-memory state, with the same
    /// per-entity version dedup as [`Self::start`]. Commits nothing to Core.
    ///
    /// Returns `Ok(())` when the stream ends, or the first stream or reducer
    /// error.
    #[deprecated(
        since = "0.31.2",
        note = "the worker reads the event feed; this applies a WebSocket stream to memory only \
                and no longer checkpoints"
    )]
    pub async fn run_with_stream<St>(&mut self, mut stream: St) -> Result<(), Error>
    where
        St: futures_util::Stream<Item = Result<crate::ws::StreamItem, Error>> + Unpin,
    {
        use futures_util::StreamExt;
        while let Some(item) = stream.next().await {
            if let crate::ws::StreamItem::Event(streamed) = item? {
                self.apply_event(&streamed.event).await?;
            }
        }
        Ok(())
    }

    /// Read the committed position from the worker's read model.
    pub(crate) async fn load_progress(&mut self) -> Result<Progress, Error> {
        let page = self
            .core
            .read_model(&self.name)
            .page(&ReadModelPageParams::new().limit(1))
            .await?;
        Ok(Progress {
            cursor: page.checkpoint,
            committed: page.checkpoint,
            revision: page.revision,
            reset_pending: false,
            applied_since_commit: 0,
            applied_since_flush: 0,
            last_commit: Instant::now(),
        })
    }

    /// Read one feed page from `progress.cursor` and apply its events.
    /// Returns the number applied and whether the page reached the feed head.
    pub(crate) async fn poll_once(&mut self, progress: &mut Progress) -> Result<(u64, bool), Step> {
        let params = FeedParams {
            cursor: progress.cursor,
            prefixes: self.event_types.clone(),
            entity_id: None,
            limit: Some(FEED_PAGE),
        };
        let page = match self.core.feed(&params).await {
            Ok(page) => page,
            Err(Error::FeedEpochChanged { expected, current }) => {
                tracing::warn!(
                    worker = %self.name,
                    expected,
                    current,
                    "feed renumbered — rebuilding state from the start of the feed"
                );
                self.rebuild(progress).await;
                return Ok((0, false));
            }
            Err(e) => return Err(Step::Transport(e)),
        };
        let mut applied = 0;
        for event in &page.events {
            if self.apply_event(event).await.map_err(Step::Reducer)? {
                applied += 1;
            }
        }
        progress.cursor = Some(page.cursor);
        progress.applied_since_commit += applied;
        progress.applied_since_flush += applied;
        Ok((applied, page.caught_up))
    }

    async fn rebuild(&mut self, progress: &mut Progress) {
        *self.state.write().await = S::default();
        self.last_applied_version_by_entity.clear();
        progress.cursor = None;
        progress.reset_pending = progress.committed.is_some();
        progress.applied_since_commit = 0;
        progress.applied_since_flush = 0;
    }

    /// Commit the flushed state and the feed position in one read-model
    /// commit (several when the state spans more than one commit). A no-op
    /// when nothing moved since the last commit.
    pub(crate) async fn commit(
        &mut self,
        progress: &mut Progress,
        ready: bool,
    ) -> Result<(), Error> {
        let Some(cursor) = progress.cursor else {
            return Ok(());
        };
        if !progress.dirty() {
            return Ok(());
        }
        let entries = match &self.state_flusher {
            Some(flusher) => {
                let guard = self.state.read().await;
                flusher(&*guard)
            }
            None => Vec::new(),
        };
        commit_worker_state(&self.core, &self.name, &entries, cursor, ready, progress).await?;
        tracing::debug!(
            worker = %self.name,
            entries = entries.len(),
            position = cursor.position,
            "state and position committed"
        );
        progress.applied_since_commit = 0;
        progress.applied_since_flush = 0;
        progress.last_commit = Instant::now();
        Ok(())
    }

    /// Apply a single event to state with per-entity version dedup.
    /// Returns true if the event was applied, false if skipped (duplicate).
    async fn apply_event(&mut self, event: &Event) -> Result<bool, Error> {
        let version = event.version.unwrap_or(0);

        if let Some(&last) = self.last_applied_version_by_entity.get(&event.entity_id) {
            if version > 0 && version <= last {
                tracing::trace!(
                    worker = %self.name,
                    entity_id = %event.entity_id,
                    version,
                    last_applied = last,
                    "skipping duplicate event"
                );
                return Ok(false);
            }
        }

        {
            let mut state = self.state.write().await;
            (self.reducer)(&mut *state, event)?;
        }

        if version > 0 {
            self.last_applied_version_by_entity
                .insert(event.entity_id.clone(), version);
        }
        Ok(true)
    }

    fn commit_due(&self, progress: &Progress) -> bool {
        progress.applied_since_commit >= self.checkpoint_interval
            || (self.state_flusher.is_some()
                && self
                    .state_flush_every
                    .is_some_and(|n| progress.applied_since_flush >= n))
            || (progress.dirty() && progress.last_commit.elapsed() >= self.state_flush_interval)
    }

    /// Commit, logging a failure. The position stays uncommitted and the next
    /// commit retries it; nothing applied in memory is replayed in-process.
    async fn commit_logged(&mut self, progress: &mut Progress, ready: bool) {
        if let Err(e) = self.commit(progress, ready).await {
            tracing::error!(
                worker = %self.name,
                error = %e,
                "commit to Core failed — will retry"
            );
        }
    }

    /// Start the worker on a background tokio task.
    ///
    /// Reads the committed position from the worker's read model, then polls
    /// the event feed and runs the reducer loop, backing off exponentially on
    /// transport failures. Returns a [`ProjectionHandle`] for state access and
    /// graceful shutdown. Fails when the read model cannot be read.
    pub async fn start(mut self) -> Result<ProjectionHandle<S>, Error> {
        let progress = self.load_progress().await?;

        let handle_core = self.core.clone();
        let handle_name = self.name.clone();
        let state_arc = Arc::clone(&self.state);
        let position = Arc::new(AtomicU64::new(
            progress.cursor.map_or(0, |cursor| cursor.position),
        ));
        let caught_up = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let shutdown_notify = Arc::new(Notify::new());
        let stopped_cleanly = Arc::new(AtomicBool::new(false));

        let task = tokio::spawn(run_forever(
            self,
            progress,
            Arc::clone(&position),
            Arc::clone(&caught_up),
            Arc::clone(&shutdown_flag),
            Arc::clone(&shutdown_notify),
            Arc::clone(&stopped_cleanly),
        ));

        Ok(ProjectionHandle {
            core: handle_core,
            name: handle_name,
            state: state_arc,
            position,
            caught_up,
            shutdown_flag,
            shutdown_notify,
            stopped_cleanly,
            task: Some(task),
        })
    }
}

async fn run_forever<S: WorkerState>(
    mut worker: ProjectionWorker<S>,
    mut progress: Progress,
    position: Arc<AtomicU64>,
    caught_up: Arc<AtomicBool>,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    stopped_cleanly: Arc<AtomicBool>,
) {
    let mut backoff = ExpBackoff::new();

    loop {
        if shutdown_flag.load(Ordering::SeqCst) {
            let ready = caught_up.load(Ordering::SeqCst);
            worker.commit_logged(&mut progress, ready).await;
            stopped_cleanly.store(true, Ordering::SeqCst);
            break;
        }

        let wait = match worker.poll_once(&mut progress).await {
            Ok((_, page_caught_up)) => {
                backoff.reset();
                if progress.cursor.is_none() {
                    // Rebuilding after the feed was renumbered.
                    caught_up.store(false, Ordering::SeqCst);
                }
                position.store(
                    progress.cursor.map_or(0, |cursor| cursor.position),
                    Ordering::SeqCst,
                );
                let reached_head = page_caught_up && !caught_up.load(Ordering::SeqCst);
                if reached_head {
                    caught_up.store(true, Ordering::SeqCst);
                    tracing::info!(worker = %worker.name, "caught up with the feed head");
                }
                if reached_head || worker.commit_due(&progress) {
                    let ready = caught_up.load(Ordering::SeqCst);
                    worker.commit_logged(&mut progress, ready).await;
                }
                page_caught_up.then_some(worker.poll_interval)
            }
            Err(Step::Reducer(e)) => {
                tracing::error!(
                    worker = %worker.name,
                    error = %e,
                    "reducer error — worker aborting"
                );
                break;
            }
            Err(Step::Transport(e)) => {
                let delay = backoff.next();
                tracing::warn!(
                    worker = %worker.name,
                    error = %e,
                    attempt = backoff.attempt,
                    delay_ms = delay.as_millis(),
                    "feed read failed — backing off"
                );
                Some(delay)
            }
        };

        if let Some(wait) = wait {
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = shutdown_notify.notified() => {}
            }
        }
    }
}

/// Write `entries` and the position `cursor` to the read model `name`.
///
/// Only the last commit carries `cursor`; any before it (state over 500 rows
/// or 192 KiB) carry the previous checkpoint, or position 0 of the current
/// epoch after a renumbering, so the model never claims a position its rows
/// have not reached. A [`Error::VersionConflict`] re-reads the revision and
/// retries that commit once.
async fn commit_worker_state(
    core: &CoreClient,
    name: &str,
    entries: &[(String, serde_json::Value)],
    cursor: FeedCursor,
    ready: bool,
    progress: &mut Progress,
) -> Result<(), Error> {
    let model = core.read_model(name);
    let base = match progress.committed {
        Some(committed) if committed.epoch == cursor.epoch && !progress.reset_pending => committed,
        _ => FeedCursor {
            epoch: cursor.epoch,
            position: 0,
        },
    };
    let mut chunks = commit_chunks(entries);
    if chunks.is_empty() {
        chunks.push(&[]);
    }
    let last = chunks.len() - 1;
    for (i, chunk) in chunks.into_iter().enumerate() {
        let checkpoint = if i == last { cursor } else { base };
        let mut retried = false;
        loop {
            let commit = chunk.iter().fold(
                ReadModelCommit::new(progress.revision, checkpoint)
                    .ready(ready)
                    .reset(progress.reset_pending),
                |commit, (key, state)| commit.upsert(key.clone(), state.clone()),
            );
            match model.commit(&commit).await {
                Ok(revision) => {
                    progress.revision = revision;
                    progress.reset_pending = false;
                    progress.committed = Some(checkpoint);
                    break;
                }
                Err(Error::VersionConflict { .. }) if !retried => {
                    retried = true;
                    progress.revision = model
                        .page(&ReadModelPageParams::new().limit(1))
                        .await?
                        .revision;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct ExpBackoff {
    pub(crate) attempt: u32,
    base: Duration,
    max: Duration,
}

impl ExpBackoff {
    pub(crate) fn new() -> Self {
        Self {
            attempt: 0,
            base: Duration::from_millis(100),
            max: Duration::from_secs(30),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.attempt = 0;
    }

    pub(crate) fn next(&mut self) -> Duration {
        self.attempt += 1;
        let exp = 2u32.saturating_pow(self.attempt.saturating_sub(1));
        self.base.saturating_mul(exp).min(self.max)
    }
}

/// Handle to a running projection worker.
///
/// Dropping without calling [`Self::stop`] logs a warning and aborts the
/// background task to prevent leaks.
pub struct ProjectionHandle<S: WorkerState> {
    core: CoreClient,
    name: String,
    state: Arc<RwLock<S>>,
    position: Arc<AtomicU64>,
    caught_up: Arc<AtomicBool>,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    stopped_cleanly: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl<S: WorkerState> ProjectionHandle<S> {
    /// Read one entity's flushed state from the Core read model named after
    /// this worker. `Ok(None)` until a flush has written it; see
    /// [`ProjectionWorkerBuilder::state_flush_entities`].
    ///
    /// [`Self::state`] reads the in-memory reduced state with no round-trip and
    /// is the cheaper choice in-process; other processes read the same rows
    /// with [`CoreClient::read_model`].
    pub async fn get_state<T: DeserializeOwned>(
        &self,
        entity_id: &str,
    ) -> Result<Option<T>, Error> {
        match read_model_row(&self.core, &self.name, entity_id).await? {
            Some(state) => Ok(Some(serde_json::from_value(state)?)),
            None => Ok(None),
        }
    }

    /// Direct handle to the in-memory reduced state — the state the reducer
    /// has been mutating. Hold the read guard briefly.
    pub fn state(&self) -> Arc<RwLock<S>> {
        Arc::clone(&self.state)
    }

    /// Feed position the in-memory state has been folded to, in the feed's
    /// current epoch. Commits trail it by up to the checkpoint interval.
    pub fn current_position(&self) -> u64 {
        self.position.load(Ordering::SeqCst)
    }

    /// `true` once a feed read has reached the head. Turns `false` again while
    /// the worker rebuilds after the feed was renumbered.
    pub fn is_caught_up(&self) -> bool {
        self.caught_up.load(Ordering::SeqCst)
    }

    /// Gracefully stop the worker: signals shutdown, awaits the task, which
    /// commits any uncommitted state and position.
    pub async fn stop(mut self) -> Result<(), Error> {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        // A stored permit wakes the task even when it is not waiting yet.
        self.shutdown_notify.notify_one();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        Ok(())
    }
}

impl<S: WorkerState> Drop for ProjectionHandle<S> {
    fn drop(&mut self) {
        if self.task.is_some() && !self.stopped_cleanly.load(Ordering::SeqCst) {
            tracing::warn!(
                worker = %self.name,
                "ProjectionHandle dropped without stop() — aborting background task"
            );
            self.shutdown_flag.store(true, Ordering::SeqCst);
            if let Some(task) = self.task.take() {
                task.abort();
            }
        }
    }
}

#[cfg(test)]
#[path = "projection_worker_tests.rs"]
mod tests;
