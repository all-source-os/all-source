//! A claimed item and the writes its holder may make.

use std::{
    fmt,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use reqwest::Method;
use serde_json::Value;
use tokio::task::JoinHandle;

use super::{
    codec,
    wire::{self, classify_read, parse_ok, Append, AppendAnswer, Payload},
    work::Halt,
    QueueCore, QueueRow,
};
use crate::error::Error;

const PROGRESS_WINDOW: Duration = Duration::from_secs(60);
/// Longest real-time pause between two auto-extend checks of the clock seam.
const EXTEND_TICK: Duration = Duration::from_secs(1);

/// Options for [`Job::complete`].
#[derive(Debug, Clone, Default)]
pub struct CompleteOptions {
    /// At most 256 bytes.
    pub reference: Option<String>,
    /// A JSON object; the event payload stays within 4,096 bytes.
    pub data: Option<Value>,
}

impl CompleteOptions {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn reference(mut self, reference: &str) -> Self {
        self.reference = Some(reference.to_string());
        self
    }

    #[must_use]
    pub fn data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Options for [`Job::fail`].
#[derive(Debug, Clone)]
pub struct FailOptions {
    /// Cut to 1,024 bytes at a character boundary.
    pub reason: String,
    /// `false` dead-letters the item now. Default `true`: retried after a
    /// backoff while attempts remain.
    pub retry: bool,
}

impl FailOptions {
    pub fn new(reason: &str) -> Self {
        Self {
            reason: reason.to_string(),
            retry: true,
        }
    }

    #[must_use]
    pub fn retry(mut self, retry: bool) -> Self {
        self.retry = retry;
        self
    }
}

/// Options for [`Job::extend`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ExtendOptions {
    /// The new lease from now. Default: the queue's `lease`.
    pub lease: Option<Duration>,
}

struct JobState {
    version: u64,
    /// The time of the last claim or extend this job wrote.
    last_hold: SystemTime,
    held: bool,
    progress_sent_at: Option<SystemTime>,
    progress_pending: Option<Value>,
}

pub(crate) struct JobShared {
    core: Arc<QueueCore>,
    id: String,
    entity_id: String,
    lane: String,
    rank: u32,
    worker: String,
    attempt: u32,
    state: tokio::sync::Mutex<JobState>,
    data: tokio::sync::OnceCell<Option<Value>>,
    flusher: Mutex<Option<JoinHandle<()>>>,
    halt: Arc<Halt>,
}

/// An item this worker holds. Its writes are conditional on the version this
/// process last appended; if another writer moved the item they fail with
/// [`Error::LeaseLost`]. While the job is alive the lease is extended every
/// `lease / 2`. Dropping it stops that, and the item becomes claimable once
/// the lease lapses.
pub struct Job {
    shared: Arc<JobShared>,
    extender: Option<JoinHandle<()>>,
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.shared.id)
            .field("lane", &self.shared.lane)
            .field("rank", &self.shared.rank)
            .field("attempt", &self.shared.attempt)
            .finish_non_exhaustive()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(extender) = self.extender.take() {
            extender.abort();
        }
        if let Some(flusher) = self
            .shared
            .flusher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            flusher.abort();
        }
    }
}

impl QueueCore {
    /// Claim `row` for `worker`. `Ok(None)`: someone else wrote the item, or
    /// an ambiguous claim could not be confirmed.
    pub(crate) async fn claim(
        self: &Arc<Self>,
        row: &QueueRow,
        worker: &str,
        halt: &Arc<Halt>,
    ) -> Result<Option<Job>, Error> {
        let now = self.now();
        let seq = row.seq + 1;
        let attempt = row.attempts.saturating_add(1);
        let mut payload = Payload::item_event(&row.lane, &Self::rank_text(row.rank), seq);
        payload.worker = Some(worker.to_string());
        payload.lease_until = Some(codec::format_timestamp(now + self.opts.lease));
        payload.attempt = Some(attempt);
        let append = Append::new(
            self.item_type("claimed"),
            row.entity_id.clone(),
            Some(row.seq),
            payload,
        )?;
        let version = match self.send_append(&append).await? {
            AppendAnswer::Done { version } => {
                if version.is_some_and(|v| v != seq) {
                    tracing::warn!(entity_id = %row.entity_id, seq, ?version, "claim answered a version other than the seq sent; using the answer");
                }
                version.unwrap_or(seq)
            }
            AppendAnswer::Conflict => return Ok(None),
            AppendAnswer::Ambiguous => match self.landed(&append, &row.id).await {
                Ok(true) => seq,
                Ok(false) => return Ok(None),
                Err(e @ Error::QuotaExceeded { .. }) => return Err(e),
                Err(e) => {
                    tracing::warn!(entity_id = %row.entity_id, error = %e, "claim outcome unknown; left for its lease or a sweep");
                    return Ok(None);
                }
            },
        };
        Ok(Some(Job::start(
            Arc::clone(self),
            row,
            worker,
            attempt,
            version,
            now,
            Arc::clone(halt),
        )))
    }

    /// A row whose attempts are spent goes to `dead_lettered` instead of
    /// being claimed. Any answer but a quota refusal leaves it to the next scan.
    pub(crate) async fn dead_letter_row(&self, row: &QueueRow) -> Result<(), Error> {
        let mut payload = Payload::item_event(&row.lane, &Self::rank_text(row.rank), row.seq + 1);
        payload.reason = Some("max_attempts".to_string());
        let append = Append::new(
            self.item_type("dead_lettered"),
            row.entity_id.clone(),
            Some(row.seq),
            payload,
        )?;
        match self.send_append(&append).await {
            Ok(AppendAnswer::Ambiguous) => match self.landed(&append, &row.id).await {
                Err(e @ Error::QuotaExceeded { .. }) => Err(e),
                _ => Ok(()),
            },
            Ok(_) => Ok(()),
            Err(e @ Error::QuotaExceeded { .. }) => Err(e),
            Err(e) => {
                tracing::warn!(entity_id = %row.entity_id, error = %e, "dead letter refused; left for the next scan");
                Ok(())
            }
        }
    }
}

impl JobShared {
    fn lost(&self) -> Error {
        Error::LeaseLost {
            id: self.id.clone(),
        }
    }

    fn payload(&self, seq: u64) -> Payload {
        Payload::item_event(&self.lane, &QueueCore::rank_text(self.rank), seq)
    }

    /// A conditional write at the job's version. Returns the new version.
    async fn write(&self, state: &str, version: u64, payload: Payload) -> Result<u64, Error> {
        let seq = version + 1;
        let append = Append::new(
            self.core.item_type(state),
            self.entity_id.clone(),
            Some(version),
            payload,
        )?;
        match self.core.send_append(&append).await? {
            AppendAnswer::Done { version } => Ok(version.unwrap_or(seq)),
            AppendAnswer::Conflict => Err(self.lost()),
            AppendAnswer::Ambiguous => {
                if self.core.landed(&append, &self.id).await? {
                    Ok(seq)
                } else {
                    Err(self.lost())
                }
            }
        }
    }

    async fn extend(&self, lease: Option<Duration>) -> Result<(), Error> {
        let mut st = self.state.lock().await;
        if !st.held {
            return Err(self.lost());
        }
        let now = self.core.now();
        if now < st.last_hold + self.core.opts.lease / 2 {
            return Ok(());
        }
        let mut payload = self.payload(st.version + 1);
        payload.worker = Some(self.worker.clone());
        payload.lease_until = Some(codec::format_timestamp(
            now + lease.unwrap_or(self.core.opts.lease),
        ));
        payload.attempt = Some(self.attempt);
        match self.write("claimed", st.version, payload).await {
            Ok(version) => {
                st.version = version;
                st.last_hold = now;
                Ok(())
            }
            Err(e) => {
                if matches!(e, Error::LeaseLost { .. }) {
                    st.held = false;
                }
                Err(e)
            }
        }
    }

    /// Unconditional and never resent: any answer but `200` drops the report.
    async fn send_progress(&self, data: Value, seq_at_report: u64) {
        let payload = Payload {
            item: Some(self.id.clone()),
            seq_at_report: Some(seq_at_report),
            data: Some(data),
            ..Payload::default()
        };
        let append = match Append::new(
            format!("queue.{}.progress.reported", self.core.name),
            format!("queue:{}:progress", self.core.name),
            None,
            payload,
        ) {
            Ok(append) => append,
            Err(e) => {
                tracing::warn!(error = %e, "progress report dropped");
                return;
            }
        };
        match self
            .core
            .send(
                Method::POST,
                "/api/v1/events",
                &[],
                &[],
                Some(append.body),
                None,
            )
            .await
        {
            Ok(resp) if (200..300).contains(&resp.status) => {}
            Ok(resp) => tracing::debug!(status = resp.status, "progress report dropped"),
            Err(e) => tracing::debug!(error = %e, "progress report dropped"),
        }
    }

    /// Ends the job's hold before its last write: pending progress is
    /// discarded and no flush may follow.
    fn stop_flusher(&self) {
        if let Some(flusher) = self
            .flusher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            flusher.abort();
        }
    }

    async fn finish(
        &self,
        state: &str,
        build: impl FnOnce(Payload) -> Payload,
    ) -> Result<(), Error> {
        self.stop_flusher();
        let mut st = self.state.lock().await;
        st.progress_pending = None;
        if !st.held {
            return Err(self.lost());
        }
        let payload = build(self.payload(st.version + 1));
        let result = self.write(state, st.version, payload).await;
        match &result {
            Ok(version) => {
                st.version = *version;
                st.held = false;
            }
            Err(Error::LeaseLost { .. }) => st.held = false,
            Err(_) => {}
        }
        result.map(|_| ())
    }
}

/// A quota refusal stops it and ends the `work()` loop that claimed the job;
/// any other failure is tried again `lease / 2` later.
async fn auto_extend(shared: Arc<JobShared>) {
    let half = shared.core.opts.lease / 2;
    let mut retry_at: Option<SystemTime> = None;
    loop {
        let due = {
            let st = shared.state.lock().await;
            if !st.held {
                return;
            }
            let due = st.last_hold + half;
            retry_at.map_or(due, |at| at.max(due))
        };
        let now = shared.core.now();
        match due.duration_since(now) {
            Ok(wait) if !wait.is_zero() => tokio::time::sleep(wait.min(EXTEND_TICK)).await,
            _ => match shared.extend(None).await {
                Ok(()) => retry_at = None,
                Err(Error::LeaseLost { .. }) => return,
                Err(Error::QuotaExceeded { status }) => {
                    tracing::warn!(id = %shared.id, status, "auto-extend refused: tenant quota exceeded");
                    shared.halt.quota(status);
                    return;
                }
                Err(e) => {
                    tracing::warn!(id = %shared.id, error = %e, "auto-extend failed; trying again in lease / 2");
                    retry_at = Some(now + half);
                }
            },
        }
    }
}

impl Job {
    fn start(
        core: Arc<QueueCore>,
        row: &QueueRow,
        worker: &str,
        attempt: u32,
        version: u64,
        claimed_at: SystemTime,
        halt: Arc<Halt>,
    ) -> Self {
        let shared = Arc::new(JobShared {
            core,
            id: row.id.clone(),
            entity_id: row.entity_id.clone(),
            lane: row.lane.clone(),
            rank: row.rank,
            worker: worker.to_string(),
            attempt,
            state: tokio::sync::Mutex::new(JobState {
                version,
                last_hold: claimed_at,
                held: true,
                progress_sent_at: None,
                progress_pending: None,
            }),
            data: tokio::sync::OnceCell::new(),
            flusher: Mutex::new(None),
            halt,
        });
        let extender = if let Ok(handle) = tokio::runtime::Handle::try_current() {
            Some(handle.spawn(auto_extend(Arc::clone(&shared))))
        } else {
            tracing::warn!(id = %shared.id, "no Tokio runtime; the lease will not be auto-extended");
            None
        };
        Self { shared, extender }
    }

    /// The 26-character item id.
    pub fn id(&self) -> &str {
        &self.shared.id
    }

    pub fn entity_id(&self) -> &str {
        &self.shared.entity_id
    }

    pub fn lane(&self) -> &str {
        &self.shared.lane
    }

    pub fn rank(&self) -> u32 {
        self.shared.rank
    }

    pub fn worker(&self) -> &str {
        &self.shared.worker
    }

    /// 1 for the first claim of the item.
    pub fn attempt(&self) -> u32 {
        self.shared.attempt
    }

    /// The item entity's version this job last wrote.
    pub async fn version(&self) -> u64 {
        self.shared.state.lock().await.version
    }

    /// The item's `data` from its `enqueued` event, read once and cached.
    pub async fn data(&self) -> Result<Option<Value>, Error> {
        let shared = &self.shared;
        shared
            .data
            .get_or_try_init(|| async {
                let query = [
                    ("entity_id", shared.entity_id.clone()),
                    ("event_type", shared.core.item_type("enqueued")),
                    ("limit", "1".to_string()),
                ];
                let result = shared
                    .core
                    .send(Method::GET, "/api/v1/events/query", &query, &[], None, None)
                    .await;
                let resp = classify_read(result, shared.core.now()).into_result()?;
                let body: Value = parse_ok(&resp)?;
                Ok::<_, Error>(
                    body.get("events")
                        .and_then(Value::as_array)
                        .and_then(|events| events.first())
                        .and_then(|event| event.get("payload"))
                        .and_then(|payload| payload.get("data"))
                        .cloned(),
                )
            })
            .await
            .cloned()
    }

    /// Append `completed`.
    pub async fn complete(self, options: CompleteOptions) -> Result<(), Error> {
        if options.reference.as_ref().is_some_and(|r| r.len() > 256) {
            return Err(Error::InvalidQueueInput { field: "ref" });
        }
        if options.data.as_ref().is_some_and(|d| !d.is_object()) {
            return Err(Error::InvalidQueueInput { field: "data" });
        }
        self.shared
            .finish("completed", |mut payload| {
                payload.reference = options.reference;
                payload.data = options.data;
                payload
            })
            .await
    }

    /// Append `retry_scheduled` while attempts remain and `retry` is set,
    /// otherwise `dead_lettered`.
    pub async fn fail(self, options: FailOptions) -> Result<(), Error> {
        let shared = &self.shared;
        let opts = &shared.core.opts;
        let reason = wire::cut_reason(&options.reason);
        if options.retry && shared.attempt < opts.max_attempts {
            let factor = 2u32.saturating_pow(shared.attempt.saturating_sub(1));
            let delay = opts.retry_backoff.saturating_mul(factor).min(opts.lease);
            let not_before = codec::format_timestamp(shared.core.now() + delay);
            shared
                .finish("retry_scheduled", |mut payload| {
                    payload.not_before = Some(not_before);
                    payload.reason = Some(reason);
                    payload
                })
                .await
        } else {
            shared
                .finish("dead_lettered", |mut payload| {
                    payload.reason = Some(reason);
                    payload
                })
                .await
        }
    }

    /// Append `released`: the item is claimable again at once.
    pub async fn release(self) -> Result<(), Error> {
        self.shared.finish("released", |payload| payload).await
    }

    /// Append another `claimed` at the job's version with a new
    /// `lease_until` and the same attempt. A call within `lease / 2` of the
    /// last claim or extend sends nothing.
    pub async fn extend(&self, options: ExtendOptions) -> Result<(), Error> {
        self.shared.extend(options.lease).await
    }

    /// Report progress, at most one event per item per 60 seconds: the first
    /// call sends at once, later calls in the window replace the pending
    /// value, which is sent when the window ends if the job is still held.
    /// Reports are never resent and their failures never raised.
    pub async fn progress(&self, data: Value) -> Result<(), Error> {
        if !data.is_object() {
            return Err(Error::InvalidQueueInput { field: "data" });
        }
        let shared = &self.shared;
        let mut st = shared.state.lock().await;
        let measured = Payload {
            item: Some(shared.id.clone()),
            seq_at_report: Some(st.version),
            data: Some(data.clone()),
            ..Payload::default()
        };
        Append::new(String::new(), String::new(), None, measured)?;
        if !st.held {
            return Ok(());
        }
        let now = shared.core.now();
        let sent_at = st.progress_sent_at;
        match sent_at {
            Some(sent) if now < sent + PROGRESS_WINDOW => {
                st.progress_pending = Some(data);
                let wait = (sent + PROGRESS_WINDOW)
                    .duration_since(now)
                    .unwrap_or(Duration::ZERO);
                drop(st);
                let mut flusher = shared
                    .flusher
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if flusher.as_ref().is_none_or(JoinHandle::is_finished) {
                    let shared = Arc::clone(shared);
                    *flusher = tokio::runtime::Handle::try_current()
                        .ok()
                        .map(|handle| handle.spawn(flush_progress(shared, wait)));
                }
                Ok(())
            }
            _ => {
                st.progress_sent_at = Some(now);
                let version = st.version;
                drop(st);
                shared.send_progress(data, version).await;
                Ok(())
            }
        }
    }
}

async fn flush_progress(shared: Arc<JobShared>, wait: Duration) {
    shared.core.sleep(wait).await;
    let mut st = shared.state.lock().await;
    if !st.held {
        return;
    }
    let Some(data) = st.progress_pending.take() else {
        return;
    };
    st.progress_sent_at = Some(shared.core.now());
    let version = st.version;
    drop(st);
    shared.send_progress(data, version).await;
}
