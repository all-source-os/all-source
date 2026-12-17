//! `work()`: scan the lanes, claim, and wait on the view's `changes`.

use std::{
    collections::HashSet,
    fmt,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::{Duration, SystemTime},
};

use futures_util::{
    future::{self, BoxFuture, Either, FutureExt, Shared},
    Stream,
};
use reqwest::{header::HeaderMap, Method};
use serde_json::Value;
use tokio::sync::watch;

use super::{
    valid_worker,
    wire::{classify_read, error_from, json_body, parse_ok, ReadClass},
    Job, QueueCore, QueueRow, RawPage,
};
use crate::{
    client::{HttpTransport, RawRequest, RawResponse},
    error::{error_code, Error},
    projection_api::urlencode,
    types::CALLER_HEADER,
};

const LONGEST_WAIT_SECS: u64 = 20;
const CHANGES_LIMIT: u32 = 100;
/// Added to `wait` for the held request's own timeout.
const HOLD_GRACE: Duration = Duration::from_secs(10);
const START_CANDIDATES: usize = 4;

/// Claimed jobs, from [`Queue::work`](super::Queue::work). Dropping the
/// stream ends the loop after the in-flight request; a job already yielded
/// stays claimed until its lease lapses.
pub type JobStream = Pin<Box<dyn Stream<Item = Result<Job, Error>> + Send>>;

/// Options for [`Queue::work`](super::Queue::work).
#[derive(Debug, Clone)]
pub struct WorkOptions {
    /// `^[A-Za-z0-9_.-]{1,64}$`, written on every claim.
    pub worker: String,
}

impl WorkOptions {
    pub fn new(worker: &str) -> Self {
        Self {
            worker: worker.to_string(),
        }
    }
}

/// The answer to one held `changes` request, shareable between loops.
#[derive(Debug, Clone)]
pub(crate) enum PollAnswer {
    Changes {
        revision: u64,
        changed: bool,
    },
    Reset,
    Quota(u16),
    Retry(Option<Duration>),
    /// A `4xx` answer; each loop rebuilds its own typed error from it.
    Fatal {
        status: u16,
        headers: HeaderMap,
        body: Vec<u8>,
    },
    /// The request was never answered and will not be on a resend.
    Failed(Arc<FailedPoll>),
}

/// The first loop to take it gets the error itself; [`Error`] is not
/// `Clone`, so later loops get [`duplicate`], the same variant and message.
#[derive(Debug)]
pub(crate) struct FailedPoll {
    error: Mutex<Option<Error>>,
    copy: Error,
}

impl FailedPoll {
    pub(crate) fn new(error: Error) -> Self {
        Self {
            copy: duplicate(&error),
            error: Mutex::new(Some(error)),
        }
    }

    pub(crate) fn take(&self) -> Error {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(|| duplicate(&self.copy))
    }
}

/// Only errors raised before a request is sent reach a [`FailedPoll`];
/// [`Error::Http`] is classified as a retry first (`wire.rs`), so its arm
/// is never taken.
fn duplicate(error: &Error) -> Error {
    match error {
        Error::Api {
            status,
            message,
            body,
        } => Error::Api {
            status: *status,
            message: message.clone(),
            body: body.clone(),
        },
        Error::Config(message) => Error::Config(message.clone()),
        Error::Http(_) => Error::Config(error.to_string()),
        Error::Json(inner) => Error::Json(serde::de::Error::custom(inner.to_string())),
        Error::CircuitOpen { retry_after_secs } => Error::CircuitOpen {
            retry_after_secs: *retry_after_secs,
        },
        Error::Protocol(message) => Error::Protocol(message.clone()),
        Error::VersionConflict { expected, current } => Error::VersionConflict {
            expected: *expected,
            current: *current,
        },
        Error::RateLimited { retry_after, scope } => Error::RateLimited {
            retry_after: *retry_after,
            scope: scope.clone(),
        },
        Error::NotModified { etag } => Error::NotModified { etag: etag.clone() },
        Error::ViewReset { generation } => Error::ViewReset {
            generation: *generation,
        },
        Error::InvalidView { detail } => Error::InvalidView {
            detail: detail.clone(),
        },
        Error::SearchIndexBuilding {
            message,
            retry_after,
        } => Error::SearchIndexBuilding {
            message: message.clone(),
            retry_after: *retry_after,
        },
        Error::SearchCapacity { message } => Error::SearchCapacity {
            message: message.clone(),
        },
        Error::SearchUnavailable { message } => Error::SearchUnavailable {
            message: message.clone(),
        },
        Error::Signing {
            status,
            code,
            message,
            retry_after,
        } => Error::Signing {
            status: *status,
            code: code.clone(),
            message: message.clone(),
            retry_after: *retry_after,
        },
        Error::FeedEpochChanged { expected, current } => Error::FeedEpochChanged {
            expected: *expected,
            current: *current,
        },
        #[cfg(feature = "ws")]
        Error::WebSocket(message) => Error::WebSocket(message.clone()),
        Error::InvalidQueueInput { field } => Error::InvalidQueueInput { field },
        Error::PayloadTooLarge { bytes, limit } => Error::PayloadTooLarge {
            bytes: *bytes,
            limit: *limit,
        },
        Error::AlreadyEnqueued { id } => Error::AlreadyEnqueued { id: id.clone() },
        Error::QueueDefinitionMismatch { stored_generation } => Error::QueueDefinitionMismatch {
            stored_generation: *stored_generation,
        },
        Error::ViewsDisabled => Error::ViewsDisabled,
        Error::ViewNotDefined => Error::ViewNotDefined,
        Error::LeaseLost { id } => Error::LeaseLost { id: id.clone() },
        Error::ItemNotOpen { id } => Error::ItemNotOpen { id: id.clone() },
        Error::OutcomeUnknown { id } => Error::OutcomeUnknown { id: id.clone() },
        Error::QuotaExceeded { status } => Error::QuotaExceeded { status: *status },
        Error::EventRejected { detail } => Error::EventRejected {
            detail: detail.clone(),
        },
    }
}

/// Set once when a job's auto-extend is refused for quota, so the `work()`
/// loop that claimed it ends with [`Error::QuotaExceeded`].
#[derive(Debug)]
pub(crate) struct Halt {
    status: watch::Sender<Option<u16>>,
}

impl Halt {
    fn new() -> Self {
        Self {
            status: watch::Sender::new(None),
        }
    }

    pub(crate) fn quota(&self, status: u16) {
        self.status.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(status);
            }
            first
        });
    }

    fn check(&self) -> Result<(), Error> {
        match *self.status.borrow() {
            Some(status) => Err(Error::QuotaExceeded { status }),
            None => Ok(()),
        }
    }

    async fn wait(&self) -> u16 {
        let mut rx = self.status.subscribe();
        let status = rx.wait_for(Option::is_some).await.ok().and_then(|s| *s);
        status.unwrap_or_default()
    }
}

type HeldPoll = Shared<BoxFuture<'static, PollAnswer>>;

/// The one held `changes` request per queue per process. A loop that finds
/// one in flight joins it instead of sending its own.
pub(crate) struct Watcher {
    transport: Arc<HttpTransport>,
    held: Mutex<Option<(u64, HeldPoll)>>,
    next_id: AtomicU64,
}

impl fmt::Debug for Watcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watcher").finish_non_exhaustive()
    }
}

impl Watcher {
    pub(crate) fn new(transport: Arc<HttpTransport>) -> Self {
        Self {
            transport,
            held: Mutex::new(None),
            next_id: AtomicU64::new(0),
        }
    }

    /// `(answer, joined)`: `joined` when another loop's request answered.
    async fn hold(&self, core: &QueueCore, after: u64, wait_secs: u64) -> (PollAnswer, bool) {
        let (id, poll, joined) = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((id, poll)) = held.as_ref() {
                (*id, poll.clone(), true)
            } else {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                let poll = changes_request(
                    Arc::clone(&self.transport),
                    core.view.clone(),
                    core.caller.clone(),
                    Arc::clone(&core.opts.clock),
                    after,
                    wait_secs,
                )
                .boxed()
                .shared();
                *held = Some((id, poll.clone()));
                (id, poll, false)
            }
        };
        let answer = poll.await;
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if held.as_ref().is_some_and(|(current, _)| *current == id) {
            *held = None;
        }
        (answer, joined)
    }
}

async fn changes_request(
    transport: Arc<HttpTransport>,
    view: String,
    caller: String,
    clock: super::Clock,
    after: u64,
    wait_secs: u64,
) -> PollAnswer {
    let path = format!("/api/v1/views/{}/changes", urlencode(&view));
    let query = [
        ("after", after.to_string()),
        ("wait", wait_secs.to_string()),
        ("limit", CHANGES_LIMIT.to_string()),
    ];
    let headers = [(CALLER_HEADER, caller)];
    let result = transport
        .send_raw(&RawRequest {
            method: Method::GET,
            path: &path,
            query: &query,
            headers: &headers,
            body: None,
            timeout: Some(Duration::from_secs(wait_secs) + HOLD_GRACE),
        })
        .await;
    let mut client_error = None;
    if let Ok(resp) = &result {
        if resp.status == 409 && json_body(resp).as_ref().and_then(error_code) == Some("view_reset")
        {
            return PollAnswer::Reset;
        }
        if (400..500).contains(&resp.status) {
            client_error = Some((resp.status, resp.headers.clone(), resp.body.clone()));
        }
    }
    match classify_read(result, clock()) {
        ReadClass::Ok(resp) => match parse_ok::<Value>(&resp) {
            Ok(body) => PollAnswer::Changes {
                revision: body
                    .get("revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(after),
                changed: body
                    .get("changes")
                    .and_then(Value::as_array)
                    .is_some_and(|changes| !changes.is_empty()),
            },
            Err(_) => PollAnswer::Retry(None),
        },
        ReadClass::Quota(status) => PollAnswer::Quota(status),
        ReadClass::Retry { after, .. } => PollAnswer::Retry(after),
        ReadClass::Fatal(error) => match client_error {
            Some((status, headers, body)) => PollAnswer::Fatal {
                status,
                headers,
                body,
            },
            None => PollAnswer::Failed(Arc::new(FailedPoll::new(error))),
        },
    }
}

enum Scan {
    Claimed(Job),
    Idle {
        revision: u64,
        due: Option<SystemTime>,
    },
}

struct WorkLoop {
    core: Arc<QueueCore>,
    worker: String,
    started: bool,
    finished: bool,
    need_scan: bool,
    revision: Option<u64>,
    due: Option<SystemTime>,
    last_sweep: SystemTime,
    failures: u32,
    halt: Arc<Halt>,
}

pub(crate) fn stream(core: Arc<QueueCore>, options: WorkOptions) -> JobStream {
    let last_sweep = core.now();
    let state = WorkLoop {
        core,
        worker: options.worker,
        halt: Arc::new(Halt::new()),
        started: false,
        finished: false,
        need_scan: true,
        revision: None,
        due: None,
        last_sweep,
        failures: 0,
    };
    Box::pin(futures_util::stream::unfold(
        state,
        |mut state| async move {
            let item = state.next_job().await?;
            Some((item, state))
        },
    ))
}

/// A read worth repeating inside `work()`: no answer, `429`, or a `5xx`.
fn repeatable(error: &Error) -> bool {
    match error {
        Error::Http(_) | Error::RateLimited { .. } => true,
        Error::Api { status, .. } => *status == 429 || *status >= 500,
        _ => false,
    }
}

impl WorkLoop {
    async fn next_job(&mut self) -> Option<Result<Job, Error>> {
        if self.finished {
            return None;
        }
        let result = self.run().await;
        if result.is_err() {
            self.finished = true;
        }
        Some(result)
    }

    async fn backoff_sleep(&mut self, retry_after: Option<Duration>) {
        let wait = retry_after.unwrap_or_else(|| self.core.backoff(self.failures));
        self.failures = self.failures.saturating_add(1);
        self.core.sleep(wait).await;
    }

    async fn run(&mut self) -> Result<Job, Error> {
        if !valid_worker(&self.worker) {
            return Err(Error::InvalidQueueInput { field: "worker" });
        }
        if !self.started {
            loop {
                match self.core.ensure_view().await {
                    Ok(()) => break,
                    Err(e) if repeatable(&e) => {
                        tracing::warn!(error = %e, "queue view check failed; backing off");
                        self.backoff_sleep(e.retry_after()).await;
                    }
                    Err(e) => return Err(e),
                }
            }
            self.failures = 0;
            self.started = true;
        }
        loop {
            self.halt.check()?;
            if self.need_scan {
                match self.scan().await? {
                    Scan::Claimed(job) => return Ok(job),
                    Scan::Idle { revision, due } => {
                        self.revision = Some(revision);
                        self.due = due;
                        self.need_scan = false;
                    }
                }
            }
            self.maybe_sweep().await?;
            self.wait_for_change().await?;
        }
    }

    async fn maybe_sweep(&mut self) -> Result<(), Error> {
        let now = self.core.now();
        if now < self.last_sweep + self.core.opts.lease {
            return Ok(());
        }
        self.last_sweep = now;
        match self.core.sweep().await {
            Ok(result) => {
                tracing::debug!(expired = result.expired, "queue sweep");
                Ok(())
            }
            Err(e @ Error::QuotaExceeded { .. }) => Err(e),
            Err(e) => {
                tracing::warn!(error = %e, "queue sweep failed");
                Ok(())
            }
        }
    }

    fn wait_secs(&self, now: SystemTime) -> u64 {
        match self.due.and_then(|due| due.duration_since(now).ok()) {
            Some(until) if !until.is_zero() => {
                let secs = until.as_millis().div_ceil(1000) as u64;
                secs.clamp(1, LONGEST_WAIT_SECS)
            }
            _ => LONGEST_WAIT_SECS,
        }
    }

    /// One `changes` wait. Sets `need_scan` when the loop should rescan.
    async fn wait_for_change(&mut self) -> Result<(), Error> {
        let Some(after) = self.revision else {
            self.need_scan = true;
            return Ok(());
        };
        let wait = self.wait_secs(self.core.now());
        let core = Arc::clone(&self.core);
        let halt = Arc::clone(&self.halt);
        let (answer, joined) = {
            let held = std::pin::pin!(core.watcher.hold(&core, after, wait));
            let halted = std::pin::pin!(halt.wait());
            match future::select(held, halted).await {
                Either::Left((held, _)) => held,
                Either::Right((status, _)) => return Err(Error::QuotaExceeded { status }),
            }
        };
        match answer {
            PollAnswer::Changes { revision, changed } => {
                self.failures = 0;
                self.revision = Some(revision);
                let due_passed = self.due.is_some_and(|due| self.core.now() >= due);
                if changed || joined || due_passed {
                    self.need_scan = true;
                }
                Ok(())
            }
            PollAnswer::Reset => {
                self.failures = 0;
                self.revision = None;
                self.need_scan = true;
                Ok(())
            }
            PollAnswer::Quota(status) => Err(Error::QuotaExceeded { status }),
            PollAnswer::Retry(retry_after) => {
                self.backoff_sleep(retry_after).await;
                Ok(())
            }
            PollAnswer::Fatal {
                status,
                headers,
                body,
            } => Err(error_from(&RawResponse {
                status,
                headers,
                body,
            })),
            PollAnswer::Failed(failed) => Err(failed.take()),
        }
    }

    /// One page of a lane, repeating refusals and failures with backoff.
    async fn page(&mut self, lane: &str, after: Option<&str>) -> Result<RawPage, Error> {
        loop {
            let result = self
                .core
                .read_page(lane, after, self.core.opts.page_limit, None)
                .await;
            match classify_read(result, self.core.now()) {
                ReadClass::Ok(resp) => {
                    self.failures = 0;
                    return parse_ok(&resp);
                }
                ReadClass::Quota(status) => return Err(Error::QuotaExceeded { status }),
                ReadClass::Retry { after: wait, error } => {
                    tracing::warn!(error = %error, lane, "queue page read failed; backing off");
                    self.backoff_sleep(wait).await;
                }
                ReadClass::Fatal(error) => return Err(error),
            }
        }
    }

    fn claimable(&self, row: &QueueRow, now: SystemTime) -> bool {
        if row.times.expires_at.is_some_and(|at| at <= now) {
            return false;
        }
        match row.status.as_str() {
            "enqueued" | "released" | "retry_scheduled" => {
                row.times.not_before.is_none_or(|at| at <= now)
            }
            "claimed" => row
                .times
                .lease_until
                .is_some_and(|until| until + self.core.opts.clock_skew < now),
            _ => false,
        }
    }

    /// Earliest future time at which a row not attempted in this scan
    /// could change what a scan finds.
    fn row_due(&self, row: &QueueRow, now: SystemTime) -> Option<SystemTime> {
        if row.times.expires_at.is_some_and(|at| at <= now) {
            return None;
        }
        let lease_due = (row.status == "claimed")
            .then_some(row.times.lease_until)
            .flatten()
            .map(|until| until + self.core.opts.clock_skew);
        [lease_due, row.times.not_before, row.times.expires_at]
            .into_iter()
            .flatten()
            .filter(|at| *at > now)
            .min()
    }

    async fn scan(&mut self) -> Result<Scan, Error> {
        let core = Arc::clone(&self.core);
        let now = core.now();
        let mut revision: Option<u64> = None;
        let mut due: Option<SystemTime> = None;
        let mut attempted: HashSet<String> = HashSet::new();
        for lane in &core.opts.lanes {
            let mut after: Option<String> = None;
            let mut pages = 0;
            loop {
                let page = self.page(lane, after.as_deref()).await?;
                pages += 1;
                revision = Some(revision.map_or(page.revision, |r| r.min(page.revision)));
                let (rows, _) = core.parse_rows(&page.rows);
                let candidates: Vec<&QueueRow> =
                    rows.iter().filter(|row| self.claimable(row, now)).collect();
                let n = candidates.len();
                if n > 0 {
                    let window = n.min(START_CANDIDATES);
                    let start = match &core.opts.start_offset {
                        Some(offset) => offset(n),
                        None => ((core.opts.random)() * window as f64).floor() as usize,
                    }
                    .min(window - 1);
                    for i in 0..n {
                        let row = candidates[(start + i) % n];
                        attempted.insert(row.key.clone());
                        if row.attempts >= core.opts.max_attempts {
                            core.dead_letter_row(row).await?;
                            continue;
                        }
                        if let Some(job) = core.claim(row, &self.worker, &self.halt).await? {
                            self.need_scan = true;
                            return Ok(Scan::Claimed(job));
                        }
                    }
                }
                for row in rows.iter().filter(|row| !attempted.contains(&row.key)) {
                    if let Some(at) = self.row_due(row, now) {
                        due = Some(due.map_or(at, |d| d.min(at)));
                    }
                }
                match page.next {
                    Some(next)
                        if pages < core.opts.max_pages_per_scan
                            && after.as_deref() != Some(next.as_str()) =>
                    {
                        after = Some(next);
                    }
                    _ => break,
                }
            }
        }
        Ok(Scan::Idle {
            revision: revision.unwrap_or(0),
            due,
        })
    }
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
