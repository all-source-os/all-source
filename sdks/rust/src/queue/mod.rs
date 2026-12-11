//! Work queues built on Core's conditional append and a declarative view
//! (feature `queue`).
//!
//! An item is one entity, `queue:<name>:item:<ulid>`, written only by a closed
//! vocabulary of lifecycle events, each a conditional append. The open set is
//! the view `queue_<name>`. Delivery is at least once. Design:
//! `docs/plans/2026-12-05-sdk-work-queues-design.md`.
//!
//! ```no_run
//! # async fn run(qs: allsource::QueryClient) -> Result<(), allsource::Error> {
//! use allsource::{CompleteOptions, NewItem, QueueOptions, WorkOptions};
//! use futures_util::StreamExt;
//!
//! let q = qs.queue("triage", QueueOptions::new().lanes(["urgent", "default"]))?;
//! q.enqueue(NewItem::new().lane("urgent").reference("doc:4711")).await?;
//!
//! let mut jobs = q.work(WorkOptions::new("worker-1"));
//! while let Some(job) = jobs.next().await {
//!     let job = job?;
//!     // handle it, then:
//!     job.complete(CompleteOptions::new()).await?;
//! }
//! # Ok(()) }
//! ```

mod codec;
mod job;
mod wire;
mod work;

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex, OnceLock, PoisonError, Weak},
    time::{Duration, SystemTime},
};

use futures_util::future::BoxFuture;
use reqwest::Method;
use serde_json::{json, Value};

use crate::{
    client::{CoreClient, HttpTransport, QueryClient},
    error::{error_code, Error},
    latest::{Conditional, ViewInfo},
    projection_api::urlencode,
};

pub use job::{CompleteOptions, ExtendOptions, FailOptions, Job};
pub use work::{JobStream, WorkOptions};

use wire::{classify_read, json_body, parse_ok, Append, AppendAnswer, Payload};

const DEFAULT_RANK: u32 = 500_000_000;
const MAX_RANK: u32 = 999_999_999;
const MAX_REF_BYTES: usize = 256;
const LIST_DEFAULT_LIMIT: u32 = 50;
const PAGE_MAX_LIMIT: u32 = 500;
const SWEEP_PAGE_LIMIT: u32 = 500;
const TERMINAL: [&str; 4] = ["completed", "dead_lettered", "expired", "dismissed"];
const VOCABULARY: [&str; 8] = [
    "enqueued",
    "claimed",
    "released",
    "completed",
    "retry_scheduled",
    "dead_lettered",
    "expired",
    "dismissed",
];

/// The clock seam.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;
/// The sleep seam.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;
/// The item-id seam: each call returns a 26-character ULID.
pub type NewId = Arc<dyn Fn() -> String + Send + Sync>;
/// The start-offset seam: given `n` claimable rows on a page, the index to
/// start claiming at, below `min(n, 4)`.
pub type StartOffset = Arc<dyn Fn(usize) -> usize + Send + Sync>;
/// The random seam: a float in `[0, 1)`.
pub type Random = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Options for [`QueryClient::queue`]. Every field has a default; the five
/// seams (`clock`, `sleep`, `new_id`, `start_offset`, `random`) exist for
/// tests and default to the real thing.
#[derive(Clone)]
pub struct QueueOptions {
    /// Lanes in priority order. Default `["default"]`.
    pub lanes: Vec<String>,
    /// How long a claim holds an item. Default 5 minutes.
    pub lease: Duration,
    /// Age at which an unfinished item expires. Default 14 days.
    pub max_age: Duration,
    /// Attempts before an item is dead-lettered. Default 5.
    pub max_attempts: u32,
    /// Retry delay base, doubled per attempt and capped at `lease`. Default 30 s.
    pub retry_backoff: Duration,
    /// Allowed disagreement between worker clocks. Default 5 s.
    pub clock_skew: Duration,
    /// Create the view when it is missing. Default `true`; a worker key
    /// without `projections:write` sets `false`.
    pub define_view: bool,
    /// Rows per `work()` page, 1..=500. Default 20.
    pub page_limit: u32,
    /// Pages read per lane per scan. Default 5.
    pub max_pages_per_scan: u32,
    pub clock: Clock,
    pub sleep: Sleep,
    /// `None`: monotonic ULIDs from the clock seam and the operating system's
    /// generator.
    pub new_id: Option<NewId>,
    /// `None`: `floor(random() * min(n, 4))`.
    pub start_offset: Option<StartOffset>,
    pub random: Random,
}

impl Default for QueueOptions {
    fn default() -> Self {
        Self {
            lanes: vec!["default".to_string()],
            lease: Duration::from_mins(5),
            max_age: Duration::from_hours(14 * 24),
            max_attempts: 5,
            retry_backoff: Duration::from_secs(30),
            clock_skew: Duration::from_secs(5),
            define_view: true,
            page_limit: 20,
            max_pages_per_scan: 5,
            clock: Arc::new(SystemTime::now),
            sleep: Arc::new(|wait| -> BoxFuture<'static, ()> {
                Box::pin(tokio::time::sleep(wait))
            }),
            new_id: None,
            start_offset: None,
            random: Arc::new(codec::os_random_unit),
        }
    }
}

impl fmt::Debug for QueueOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueOptions")
            .field("lanes", &self.lanes)
            .field("lease", &self.lease)
            .field("max_age", &self.max_age)
            .field("max_attempts", &self.max_attempts)
            .field("retry_backoff", &self.retry_backoff)
            .field("clock_skew", &self.clock_skew)
            .field("define_view", &self.define_view)
            .field("page_limit", &self.page_limit)
            .field("max_pages_per_scan", &self.max_pages_per_scan)
            .finish_non_exhaustive()
    }
}

impl QueueOptions {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn lanes<I, S>(mut self, lanes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.lanes = lanes.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn lease(mut self, lease: Duration) -> Self {
        self.lease = lease;
        self
    }

    #[must_use]
    pub fn max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    #[must_use]
    pub fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    #[must_use]
    pub fn retry_backoff(mut self, base: Duration) -> Self {
        self.retry_backoff = base;
        self
    }

    #[must_use]
    pub fn clock_skew(mut self, skew: Duration) -> Self {
        self.clock_skew = skew;
        self
    }

    #[must_use]
    pub fn define_view(mut self, define: bool) -> Self {
        self.define_view = define;
        self
    }

    #[must_use]
    pub fn page_limit(mut self, limit: u32) -> Self {
        self.page_limit = limit;
        self
    }

    #[must_use]
    pub fn max_pages_per_scan(mut self, pages: u32) -> Self {
        self.max_pages_per_scan = pages;
        self
    }

    #[must_use]
    pub fn clock(mut self, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    #[must_use]
    pub fn sleep(
        mut self,
        sleep: impl Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Self {
        self.sleep = Arc::new(sleep);
        self
    }

    #[must_use]
    pub fn new_id(mut self, new_id: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.new_id = Some(Arc::new(new_id));
        self
    }

    #[must_use]
    pub fn start_offset(mut self, offset: impl Fn(usize) -> usize + Send + Sync + 'static) -> Self {
        self.start_offset = Some(Arc::new(offset));
        self
    }

    #[must_use]
    pub fn random(mut self, random: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        self.random = Arc::new(random);
        self
    }
}

/// An item to enqueue.
#[derive(Debug, Clone, Default)]
pub struct NewItem {
    /// Default: `"default"` when it is one of the queue's lanes, else the
    /// first lane.
    pub lane: Option<String>,
    /// `0..=999_999_999`, lower first. Default `500_000_000`.
    pub rank: Option<u32>,
    /// Opaque to the SDK, at most 256 bytes: an entity id or content hash.
    pub reference: Option<String>,
    /// A JSON object. The whole event payload must stay within 4,096 bytes.
    pub data: Option<Value>,
}

impl NewItem {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn lane(mut self, lane: &str) -> Self {
        self.lane = Some(lane.to_string());
        self
    }

    #[must_use]
    pub fn rank(mut self, rank: u32) -> Self {
        self.rank = Some(rank);
        self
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

/// Result of [`Queue::enqueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enqueued {
    /// The 26-character ULID, not the entity id.
    pub id: String,
    pub version: u64,
}

/// Parameters for [`Queue::list`].
#[derive(Debug, Clone)]
pub struct ListOptions {
    pub lane: String,
    /// A previous page's `next`.
    pub after: Option<String>,
    /// 1..=500. Default 50.
    pub limit: Option<u32>,
    /// A previous page's `etag`.
    pub if_none_match: Option<String>,
}

impl ListOptions {
    pub fn lane(lane: &str) -> Self {
        Self {
            lane: lane.to_string(),
            after: None,
            limit: None,
            if_none_match: None,
        }
    }

    #[must_use]
    pub fn after(mut self, key: &str) -> Self {
        self.after = Some(key.to_string());
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn if_none_match(mut self, etag: &str) -> Self {
        self.if_none_match = Some(etag.to_string());
        self
    }
}

/// An open item, as the view shows it. Only [`Queue::list`] makes one, so
/// [`Queue::dismiss`] always has the `lane`, `rank` and `seq` it needs.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueRow {
    pub key: String,
    /// The 26-character ULID.
    pub id: String,
    pub entity_id: String,
    pub lane: String,
    pub rank: u32,
    pub status: String,
    /// The item entity's version as of this row.
    pub seq: u64,
    pub attempts: u32,
    pub reference: Option<String>,
    pub worker: Option<String>,
    pub lease_until: Option<String>,
    pub not_before: Option<String>,
    pub expires_at: Option<String>,
    pub enqueued_at: Option<String>,
    pub updated_at: Option<String>,
    pub last_error: Option<String>,
    times: RowTimes,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RowTimes {
    lease_until: Option<SystemTime>,
    not_before: Option<SystemTime>,
    expires_at: Option<SystemTime>,
}

/// One page of [`Queue::list`].
#[derive(Debug, Clone)]
pub struct QueuePage {
    pub rows: Vec<QueueRow>,
    /// `after` for the next page.
    pub next: Option<String>,
    pub revision: u64,
    pub generation: u64,
    pub ready: bool,
    pub etag: Option<String>,
    /// Rows dropped because they broke the row binding (missing or mistyped
    /// `seq`, `lane` or `rank`, an unparseable time).
    pub dropped: usize,
}

/// Result of [`Queue::sweep`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SweepResult {
    pub expired: u64,
}

/// Options for [`Queue::dismiss`].
#[derive(Debug, Clone, Default)]
pub struct DismissOptions {
    /// Cut to 1,024 bytes at a character boundary.
    pub reason: Option<String>,
}

impl DismissOptions {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn reason(mut self, reason: &str) -> Self {
        self.reason = Some(reason.to_string());
        self
    }
}

/// A work queue. Cloning is cheap and clones share the view check and the
/// long-poll.
#[derive(Clone)]
pub struct Queue {
    core: Arc<QueueCore>,
}

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Queue")
            .field("name", &self.core.name)
            .field("options", &self.core.opts)
            .finish_non_exhaustive()
    }
}

pub(crate) struct QueueCore {
    pub(crate) transport: Arc<HttpTransport>,
    pub(crate) name: String,
    pub(crate) view: String,
    pub(crate) caller: String,
    pub(crate) opts: QueueOptions,
    ids: Mutex<codec::UlidGenerator>,
    view_checked: tokio::sync::OnceCell<()>,
    pub(crate) watcher: Arc<work::Watcher>,
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 42
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn valid_lane(lane: &str) -> bool {
    (1..=32).contains(&lane.len())
        && lane
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub(crate) fn valid_worker(worker: &str) -> bool {
    (1..=64).contains(&worker.len())
        && worker
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn invalid(field: &'static str) -> Error {
    Error::InvalidQueueInput { field }
}

/// One watcher per client transport and view, so every `work()` loop on one
/// queue through one client shares one held `changes` request.
type WatcherMap = HashMap<(usize, String), Weak<work::Watcher>>;

fn shared_watcher(transport: &Arc<HttpTransport>, view: &str) -> Arc<work::Watcher> {
    static WATCHERS: OnceLock<Mutex<WatcherMap>> = OnceLock::new();
    let mut map = WATCHERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    map.retain(|_, watcher| watcher.strong_count() > 0);
    let key = (Arc::as_ptr(transport) as usize, view.to_string());
    if let Some(watcher) = map.get(&key).and_then(Weak::upgrade) {
        return watcher;
    }
    let watcher = Arc::new(work::Watcher::new(Arc::clone(transport)));
    map.insert(key, Arc::downgrade(&watcher));
    watcher
}

fn open_queue(
    transport: &Arc<HttpTransport>,
    name: &str,
    opts: QueueOptions,
) -> Result<Queue, Error> {
    if !valid_name(name) {
        return Err(invalid("name"));
    }
    if opts.lanes.is_empty()
        || !opts.lanes.iter().all(|l| valid_lane(l))
        || (1..opts.lanes.len()).any(|i| opts.lanes[..i].contains(&opts.lanes[i]))
    {
        return Err(invalid("lanes"));
    }
    if opts.lease.is_zero() {
        return Err(invalid("lease"));
    }
    if opts.max_attempts == 0 {
        return Err(invalid("max_attempts"));
    }
    if !(1..=PAGE_MAX_LIMIT).contains(&opts.page_limit) {
        return Err(invalid("page_limit"));
    }
    if opts.max_pages_per_scan == 0 {
        return Err(invalid("max_pages_per_scan"));
    }
    let view = format!("queue_{name}");
    Ok(Queue {
        core: Arc::new(QueueCore {
            transport: Arc::clone(transport),
            name: name.to_string(),
            caller: format!("queue.{name}"),
            watcher: shared_watcher(transport, &view),
            view,
            opts,
            ids: Mutex::new(codec::UlidGenerator::default()),
            view_checked: tokio::sync::OnceCell::new(),
        }),
    })
}

macro_rules! queue_method {
    ($client:ty) => {
        impl $client {
            /// A work queue named `name` (`^[a-z][a-z0-9_]{0,41}$`). Sends
            /// nothing; the first `enqueue` or `work` checks the view.
            pub fn queue(&self, name: &str, options: QueueOptions) -> Result<Queue, Error> {
                open_queue(self.http(), name, options)
            }
        }
    };
}

queue_method!(QueryClient);
queue_method!(CoreClient);

impl QueueCore {
    pub(crate) fn item_type(&self, state: &str) -> String {
        format!("queue.{}.item.{state}", self.name)
    }

    pub(crate) fn entity_id(&self, id: &str) -> String {
        format!("queue:{}:item:{id}", self.name)
    }

    fn view_path(&self) -> String {
        format!("/api/v1/views/{}", urlencode(&self.view))
    }

    pub(crate) fn default_lane(&self) -> &str {
        self.opts
            .lanes
            .iter()
            .find(|l| *l == "default")
            .unwrap_or(&self.opts.lanes[0])
    }

    /// The view definition this SDK writes, from the design's "The view
    /// definition".
    pub(crate) fn definition(&self) -> Value {
        let item = format!("queue.{}.item.", self.name);
        let on = |state: &str| format!("{item}{state}");
        json!({
            "source": { "prefixes": [item] },
            "key": "{payload.lane}:{payload.rank}:{entity_id}",
            "ops": [
                { "on": item, "status": {
                    "field": "status", "from": "suffix",
                    "initial": ["enqueued"], "on_reject": "skip_event",
                    "transitions": {
                        "enqueued": ["claimed", "expired", "dismissed"],
                        "claimed": ["released", "completed", "retry_scheduled", "dead_lettered", "expired", "dismissed"],
                        "released": ["claimed", "expired", "dismissed"],
                        "retry_scheduled": ["claimed", "expired", "dismissed"]
                    } } },
                { "on": item, "set": { "seq": "payload.seq", "updated_at": "timestamp" } },
                { "on": on("enqueued"), "set": {
                    "lane": "payload.lane", "rank": "payload.rank", "ref": "payload.ref",
                    "enqueued_at": "timestamp", "expires_at": "payload.expires_at",
                    "attempts": { "literal": 0 } } },
                { "on": on("claimed"), "set": {
                    "worker": "payload.worker", "lease_until": "payload.lease_until",
                    "attempts": "payload.attempt" } },
                { "on": on("released"), "unset": ["worker", "lease_until"] },
                { "on": on("retry_scheduled"), "set": {
                    "not_before": "payload.not_before", "last_error": "payload.reason" } },
                { "on": on("retry_scheduled"), "unset": ["worker", "lease_until"] },
                { "on": on("completed"), "delete": true },
                { "on": on("dead_lettered"), "delete": true },
                { "on": on("expired"), "delete": true },
                { "on": on("dismissed"), "delete": true }
            ]
        })
    }

    pub(crate) fn next_id(&self) -> Result<String, Error> {
        let id = match &self.opts.new_id {
            Some(new_id) => new_id(),
            None => self
                .ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .next(self.now(), codec::os_random_80)
                .ok_or_else(|| {
                    Error::Config("the operating system's random generator failed".into())
                })?,
        };
        if codec::is_ulid(&id) {
            Ok(id)
        } else {
            Err(invalid("id"))
        }
    }

    async fn get_view_info(&self) -> Result<crate::client::RawResponse, Error> {
        self.send(Method::GET, &self.view_path(), &[], &[], None, None)
            .await
    }

    async fn put_definition(&self) -> Result<ViewInfo, Error> {
        let body = serde_json::to_vec(&self.definition())?;
        let result = self
            .send(Method::PUT, &self.view_path(), &[], &[], Some(body), None)
            .await;
        let resp = classify_read(result, self.now()).into_result()?;
        parse_ok(&resp)
    }

    /// View info, with `404` answers turned into their typed errors.
    async fn view_info(&self) -> Result<Option<ViewInfo>, Error> {
        let resp = self.get_view_info().await;
        if let Ok(resp) = &resp {
            if resp.status == 404 {
                return match json_body(resp).as_ref().and_then(error_code) {
                    Some("views_disabled") => Err(Error::ViewsDisabled),
                    Some("view_not_found") => Ok(None),
                    _ => Err(wire::error_from(resp)),
                };
            }
        }
        let resp = classify_read(resp, self.now()).into_result()?;
        parse_ok(&resp).map(Some)
    }

    /// Once per queue object: the view exists and is this SDK's.
    pub(crate) async fn ensure_view(&self) -> Result<(), Error> {
        self.view_checked
            .get_or_try_init(|| async {
                match self.view_info().await? {
                    Some(info) if info.definition == self.definition() => Ok(()),
                    Some(info) => Err(Error::QueueDefinitionMismatch {
                        stored_generation: info.generation,
                    }),
                    None if self.opts.define_view => self.put_definition().await.map(|_| ()),
                    None => Err(Error::ViewNotDefined),
                }
            })
            .await
            .copied()
    }

    pub(crate) async fn read_page(
        &self,
        lane: &str,
        after: Option<&str>,
        limit: u32,
        if_none_match: Option<&str>,
    ) -> Result<crate::client::RawResponse, Error> {
        let mut query = vec![("prefix", format!("{lane}:")), ("limit", limit.to_string())];
        if let Some(after) = after {
            query.push(("after", after.to_string()));
        }
        let extra: Vec<(&'static str, String)> = if_none_match
            .map(|tag| vec![("if-none-match", tag.to_string())])
            .unwrap_or_default();
        let path = format!("{}/entities", self.view_path());
        self.send(Method::GET, &path, &query, &extra, None, None)
            .await
    }

    /// Rows that pass the binding; the count of those that did not.
    pub(crate) fn parse_rows(&self, rows: &[Value]) -> (Vec<QueueRow>, usize) {
        let mut parsed = Vec::with_capacity(rows.len());
        let mut dropped = 0;
        for row in rows {
            if let Some(row) = self.parse_row(row) {
                parsed.push(row);
            } else {
                dropped += 1;
                tracing::warn!(view = %self.view, key = ?row.get("key"), "queue row failed its binding; dropped");
            }
        }
        (parsed, dropped)
    }

    fn parse_row(&self, row: &Value) -> Option<QueueRow> {
        let key = row.get("key")?.as_str()?.to_string();
        let state = row.get("state")?;
        let text = |name: &str| -> Option<Option<String>> {
            match state.get(name) {
                None | Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                Some(_) => None,
            }
        };
        let time = |value: &Option<String>| -> Option<Option<SystemTime>> {
            match value {
                None => Some(None),
                Some(s) => codec::parse_timestamp(s).map(Some),
            }
        };
        let seq = state.get("seq")?.as_u64()?;
        let lane = state.get("lane")?.as_str()?.to_string();
        let rank_text = state.get("rank")?.as_str()?;
        if !valid_lane(&lane)
            || rank_text.len() != 9
            || !rank_text.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let rank: u32 = rank_text.parse().ok()?;
        let entity_id = key
            .strip_prefix(&format!("{lane}:{rank_text}:"))?
            .to_string();
        let id = entity_id
            .strip_prefix(&format!("queue:{}:item:", self.name))?
            .to_string();
        if !codec::is_ulid(&id) {
            return None;
        }
        let attempts = match state.get("attempts") {
            None | Some(Value::Null) => 0,
            Some(v) => u32::try_from(v.as_u64()?).ok()?,
        };
        let lease_until = text("lease_until")?;
        let not_before = text("not_before")?;
        let expires_at = text("expires_at")?;
        let times = RowTimes {
            lease_until: time(&lease_until)?,
            not_before: time(&not_before)?,
            expires_at: time(&expires_at)?,
        };
        Some(QueueRow {
            key,
            id,
            entity_id,
            lane,
            rank,
            status: state.get("status")?.as_str()?.to_string(),
            seq,
            attempts,
            reference: text("ref")?,
            worker: text("worker")?,
            lease_until,
            not_before,
            expires_at,
            enqueued_at: text("enqueued_at")?,
            updated_at: text("updated_at")?,
            last_error: text("last_error")?,
            times,
        })
    }

    pub(crate) fn rank_text(rank: u32) -> String {
        format!("{rank:09}")
    }

    /// The one recovery read after a `409` on `expired` or `dismissed`: the
    /// highest-version event among the three newest.
    async fn newest_event(&self, row: &QueueRow) -> Result<Option<crate::types::Event>, Error> {
        let events = self
            .read_events(&row.entity_id, None, 3, true, true)
            .await
            .map_err(|e| match e {
                Error::QuotaExceeded { .. } => e,
                _ => Error::OutcomeUnknown { id: row.id.clone() },
            })?;
        Ok(events.into_iter().max_by_key(|e| e.version.unwrap_or(-1)))
    }

    /// The state an event of this queue's item vocabulary names, if it is one.
    fn vocabulary_state<'e>(&self, event_type: &'e str) -> Option<&'e str> {
        let state = event_type.strip_prefix(&format!("queue.{}.item.", self.name))?;
        VOCABULARY.contains(&state).then_some(state)
    }

    /// Appends a terminal event from a row, with the one recovery retry the
    /// design allows. `Ok(true)` when it landed.
    async fn close_row(
        &self,
        row: &QueueRow,
        state: &str,
        reason: Option<String>,
        retry_allowed: impl Fn(&crate::types::Event, &str) -> bool,
    ) -> Result<bool, Error> {
        let mut expected = row.seq;
        for attempt in 0..2 {
            let mut payload =
                Payload::item_event(&row.lane, &Self::rank_text(row.rank), expected + 1);
            payload.reason = reason.clone();
            let append = Append::new(
                self.item_type(state),
                row.entity_id.clone(),
                Some(expected),
                payload,
            )?;
            let landed = match self.send_append(&append).await? {
                AppendAnswer::Done { .. } => true,
                AppendAnswer::Conflict => false,
                AppendAnswer::Ambiguous => self.landed(&append, &row.id).await?,
            };
            if landed {
                return Ok(true);
            }
            if attempt == 1 {
                break;
            }
            let Some(newest) = self.newest_event(row).await? else {
                break;
            };
            let Some(newest_state) = self.vocabulary_state(&newest.event_type) else {
                break;
            };
            if TERMINAL.contains(&newest_state) || !retry_allowed(&newest, newest_state) {
                break;
            }
            let Some(version) = newest.version.and_then(|v| u64::try_from(v).ok()) else {
                break;
            };
            expected = version;
        }
        Ok(false)
    }

    pub(crate) fn expirable(&self, row: &QueueRow, now: SystemTime) -> bool {
        let aged = row.times.expires_at.is_some_and(|at| at <= now);
        let held = row.status == "claimed"
            && row
                .times
                .lease_until
                .is_none_or(|until| until + self.opts.clock_skew >= now);
        aged && !held
    }

    /// Expires one aged row; a `409` is retried once only when the newest
    /// event is a non-terminal one no SDK wrote and no live lease.
    pub(crate) async fn expire_row(&self, row: &QueueRow, now: SystemTime) -> Result<bool, Error> {
        let skew = self.opts.clock_skew;
        let result = self
            .close_row(
                row,
                "expired",
                Some("max_age".to_string()),
                |event, state| {
                    let sdk_written = event.payload.get("seq").is_some();
                    let live_claim = state == "claimed"
                        && event
                            .payload
                            .get("lease_until")
                            .and_then(Value::as_str)
                            .and_then(codec::parse_timestamp)
                            .is_some_and(|until| until + skew > now);
                    !sdk_written && !live_claim
                },
            )
            .await;
        match result {
            Err(Error::OutcomeUnknown { id }) => {
                tracing::warn!(%id, "sweep could not learn whether its expiry landed; skipped");
                Ok(false)
            }
            other => other,
        }
    }

    pub(crate) async fn sweep(&self) -> Result<SweepResult, Error> {
        let now = self.now();
        let mut result = SweepResult::default();
        for lane in &self.opts.lanes {
            let mut after: Option<String> = None;
            loop {
                let resp = self
                    .read_page(lane, after.as_deref(), SWEEP_PAGE_LIMIT, None)
                    .await;
                let resp = classify_read(resp, self.now()).into_result()?;
                let page: RawPage = parse_ok(&resp)?;
                let (rows, _) = self.parse_rows(&page.rows);
                for row in rows.iter().filter(|row| self.expirable(row, now)) {
                    if self.expire_row(row, now).await? {
                        result.expired += 1;
                    }
                }
                match page.next {
                    Some(next) if after.as_deref() != Some(next.as_str()) => after = Some(next),
                    _ => break,
                }
            }
        }
        Ok(result)
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct RawPage {
    #[serde(default)]
    pub(crate) rows: Vec<Value>,
    #[serde(default)]
    pub(crate) next: Option<String>,
    #[serde(default)]
    pub(crate) revision: u64,
    #[serde(default)]
    pub(crate) generation: u64,
    #[serde(default)]
    pub(crate) ready: bool,
}

impl Queue {
    /// The queue's name.
    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// The view's name, `queue_<name>`.
    pub fn view(&self) -> &str {
        &self.core.view
    }

    /// The view definition this SDK writes for this queue.
    pub fn definition(&self) -> Value {
        self.core.definition()
    }

    /// Check that the view exists with this SDK's definition, defining it on
    /// `404` when `define_view` is on. Never replaces a stored definition: a
    /// different one fails with [`Error::QueueDefinitionMismatch`], and a
    /// missing one with `define_view` off fails with [`Error::ViewNotDefined`].
    /// The first success is cached for this queue object, which `enqueue` and
    /// `work` also check.
    pub async fn ensure_view(&self) -> Result<(), Error> {
        self.core.ensure_view().await
    }

    /// Append an `enqueued` item. Inputs are checked before anything is sent;
    /// the first call per queue object also checks the view.
    pub async fn enqueue(&self, item: NewItem) -> Result<Enqueued, Error> {
        let core = &self.core;
        let lane = item.lane.unwrap_or_else(|| core.default_lane().to_string());
        if !valid_lane(&lane) || !core.opts.lanes.contains(&lane) {
            return Err(invalid("lane"));
        }
        let rank = item.rank.unwrap_or(DEFAULT_RANK);
        if rank > MAX_RANK {
            return Err(invalid("rank"));
        }
        if item
            .reference
            .as_ref()
            .is_some_and(|r| r.len() > MAX_REF_BYTES)
        {
            return Err(invalid("ref"));
        }
        if item.data.as_ref().is_some_and(|d| !d.is_object()) {
            return Err(invalid("data"));
        }
        let now = core.now();
        let mut payload = Payload::item_event(&lane, &QueueCore::rank_text(rank), 1);
        payload.expires_at = Some(codec::format_timestamp(now + core.opts.max_age));
        payload.reference = item.reference;
        payload.data = item.data;
        // Measured before the id exists: the payload does not contain it.
        Append::new(
            core.item_type("enqueued"),
            String::new(),
            Some(0),
            payload.clone(),
        )?;
        let id = core.next_id()?;
        core.ensure_view().await?;

        let append = Append::new(
            core.item_type("enqueued"),
            core.entity_id(&id),
            Some(0),
            payload,
        )?;
        let version = match core.send_append(&append).await? {
            AppendAnswer::Done { version } => version,
            AppendAnswer::Conflict => return Err(Error::AlreadyEnqueued { id }),
            AppendAnswer::Ambiguous => {
                let found = core
                    .read_events(&append.entity_id, Some(&append.event_type), 5, true, true)
                    .await
                    .map_err(|e| match e {
                        Error::QuotaExceeded { .. } => e,
                        _ => Error::OutcomeUnknown { id: id.clone() },
                    })?;
                if found.is_empty() {
                    match core.send_append(&append).await? {
                        AppendAnswer::Done { version } => version,
                        AppendAnswer::Conflict | AppendAnswer::Ambiguous => {
                            return Err(Error::OutcomeUnknown { id })
                        }
                    }
                } else {
                    Some(1)
                }
            }
        };
        Ok(Enqueued {
            id,
            version: version.unwrap_or(1),
        })
    }

    /// Process items: a stream of claimed jobs. See [`WorkOptions`].
    pub fn work(&self, options: WorkOptions) -> JobStream {
        work::stream(Arc::clone(&self.core), options)
    }

    /// One page of a lane's open items. No view check is made.
    pub async fn list(&self, options: ListOptions) -> Result<Conditional<QueuePage>, Error> {
        let core = &self.core;
        if !valid_lane(&options.lane) || !core.opts.lanes.contains(&options.lane) {
            return Err(invalid("lane"));
        }
        let limit = options.limit.unwrap_or(LIST_DEFAULT_LIMIT);
        if !(1..=PAGE_MAX_LIMIT).contains(&limit) {
            return Err(invalid("limit"));
        }
        let resp = core
            .read_page(
                &options.lane,
                options.after.as_deref(),
                limit,
                options.if_none_match.as_deref(),
            )
            .await;
        let resp = classify_read(resp, core.now()).into_result()?;
        let etag = resp
            .headers
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if resp.status == 304 {
            return Ok(Conditional::NotModified { etag });
        }
        let page: RawPage = parse_ok(&resp)?;
        let (rows, dropped) = core.parse_rows(&page.rows);
        Ok(Conditional::Modified(QueuePage {
            rows,
            next: page.next,
            revision: page.revision,
            generation: page.generation,
            ready: page.ready,
            etag,
            dropped,
        }))
    }

    /// Expire every aged item that no live lease holds.
    pub async fn sweep(&self) -> Result<SweepResult, Error> {
        self.core.sweep().await
    }

    /// Close an open item from a [`QueueRow`]. On a `409` it reads the item
    /// once and retries at the newest non-terminal version, whoever wrote it;
    /// otherwise [`Error::ItemNotOpen`].
    pub async fn dismiss(&self, row: &QueueRow, options: DismissOptions) -> Result<(), Error> {
        let core = &self.core;
        if row.entity_id != core.entity_id(&row.id) {
            return Err(invalid("item"));
        }
        let reason = options.reason.as_deref().map(wire::cut_reason);
        if core
            .close_row(row, "dismissed", reason, |_, _| true)
            .await?
        {
            Ok(())
        } else {
            Err(Error::ItemNotOpen { id: row.id.clone() })
        }
    }

    /// Replace the stored view definition with this SDK's, only if its
    /// `generation` is still `expected_generation`. The only path that
    /// replaces a definition; `work()` never calls it.
    pub async fn migrate_view(&self, expected_generation: u64) -> Result<ViewInfo, Error> {
        let core = &self.core;
        let info = core.view_info().await?.ok_or(Error::ViewNotDefined)?;
        if info.generation != expected_generation {
            return Err(Error::QueueDefinitionMismatch {
                stored_generation: info.generation,
            });
        }
        core.put_definition().await
    }
}
