use crate::{
    credentials::{Credential, CredentialProvider},
    error::AllsourceAuthError,
    read_cache::{caller_label, ReadCache, DEFAULT_CALLER_PREFIX},
};
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Convert a `snake_case` field name to `camelCase`. Idempotent for inputs
/// that have no underscores (e.g. `email`, `slug`, `credentialID`).
///
/// Used to bridge the gap between adapter callers, which pass snake_case
/// field names, and serialized payloads, whose keys are camelCase because
/// `better_auth_core`'s structs carry `#[serde(rename = "userId")]` etc.
fn to_camel_case(field: &str) -> String {
    if !field.contains('_') {
        return field.to_string();
    }
    let mut out = String::with_capacity(field.len());
    let mut upper_next = false;
    for ch in field.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Look up `field` on `payload`, trying the literal key first and then
/// its camelCase form. Returns `None` if neither resolves to a string.
fn payload_field_str<'a>(payload: &'a serde_json::Value, field: &str) -> Option<&'a str> {
    payload.get(field).and_then(|v| v.as_str()).or_else(|| {
        let camel = to_camel_case(field);
        if camel == field {
            None
        } else {
            payload.get(&camel).and_then(|v| v.as_str())
        }
    })
}

/// The `payload_filter` query value Core expects: a flat `{"<field>": "<value>"}`
/// map, which Core's filter parser (`apps/core/src/store.rs::matches_filter`)
/// decodes as `Map<String, Value>` and matches as `payload[k] == v` for every
/// entry. A structured `{"field": ..., "op": ..., "value": ...}` body matches
/// no event.
fn build_payload_filter_all(pairs: &[(&str, &str)]) -> String {
    serde_json::Value::Object(
        pairs
            .iter()
            .map(|(field, value)| {
                (
                    (*field).to_string(),
                    serde_json::Value::String((*value).to_string()),
                )
            })
            .collect(),
    )
    .to_string()
}

/// Low-level HTTP client for Allsource Core and Query Service.
#[derive(Clone)]
pub struct AllsourceClient {
    http: Client,
    core_url: String,
    query_url: String,
    credential: Credential,
    tenant_id: Option<String>,
    /// Shared by every clone: the instant before which calls fail fast with
    /// [`AllsourceAuthError::RateLimited`], and the refusal's scope.
    not_before: Arc<Mutex<Option<NotBefore>>>,
    /// Shared by every clone, so a write through one clears what all read.
    reads: Arc<Mutex<ReadCache>>,
    read_ttl: Option<Duration>,
    caller_prefix: String,
}

const CALLER_HEADER: &str = "x-allsource-caller";

/// The fail-fast deadline and the scope of the refusal that set it.
type NotBefore = (Instant, Option<String>);

#[derive(Debug, Serialize)]
struct IngestEvent<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    tenant_id: Option<&'a str>,
    entity_id: &'a str,
    event_type: &'a str,
    payload: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_version: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct QueryResponse {
    events: Vec<StoredEvent>,
    #[serde(default)]
    entity_version: Option<u64>,
}

/// One answer to an events query. `entity_version` is the entity's head
/// version, which Core reports only for a read filtered by `entity_id`.
#[derive(Debug, Clone)]
pub(crate) struct Page {
    pub events: Arc<Vec<StoredEvent>>,
    pub entity_version: Option<u64>,
}

impl Page {
    /// True when the page holds the entity's head event, so it resolves the
    /// current state however many older events it left out.
    fn holds_head(&self) -> bool {
        let Some(head) = self.entity_version.and_then(|v| i64::try_from(v).ok()) else {
            return false;
        };
        self.events.iter().any(|event| event.version == Some(head))
    }
}

#[derive(Debug, Deserialize)]
struct IngestReply {
    #[serde(default)]
    version: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StoredEvent {
    pub payload: serde_json::Value,
    /// Core stamps every event with an ingestion timestamp and a per-entity
    /// version. We carry both so the client can pick the genuine newest event
    /// itself rather than trusting the order Core returned them in — see
    /// `newest_event`. Optional/defaulted so a Core build that omits either
    /// field still deserializes (the event then sorts oldest).
    #[serde(default)]
    pub timestamp: Option<DateTime<Utc>>,
    #[serde(default)]
    pub version: Option<i64>,
}

/// How many of an entity's most-recent events to pull when resolving its
/// current state. Auth entities accrue only a handful of events, so this is
/// effectively "the whole stream" while bounding pathological cases.
const ENTITY_HISTORY_LIMIT: usize = 1000;

/// The first read window for a session. A window that comes back with fewer
/// events than this holds the entity's whole history whatever order Core
/// applied; a full window may be truncated, so it is re-read at
/// [`ENTITY_HISTORY_LIMIT`].
const SESSION_WINDOW: usize = 16;

/// The window that resolves one entity's current state. A full window may be
/// truncated, so callers re-read at [`ENTITY_HISTORY_LIMIT`] when it fills and
/// the head is not in it.
pub(crate) const ENTITY_WINDOW: usize = 16;

/// How a read pages: `page` events per request, at most `pages` requests. A read
/// whose last allowed page is still full fails with `Truncated`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MatchWindow {
    pub page: usize,
    pub pages: usize,
}

/// Newest matches per request for lookups that stop at the first live entity.
pub(crate) const MATCH_CANDIDATES: usize = 16;

/// Sign-in lookups and per-user listings: whole match set, 2,000 events at most.
pub(crate) const SWEEP: MatchWindow = MatchWindow {
    page: 200,
    pages: 10,
};

/// Lookups that keep paging newest-first until a live match: 256 events at most.
pub(crate) const NEWEST: MatchWindow = MatchWindow {
    page: MATCH_CANDIDATES,
    pages: 16,
};

/// Whole-type reads (`list_users`, sweeps): 100,000 events at most.
const READ_WINDOW: MatchWindow = MatchWindow {
    page: 200,
    pages: 500,
};

/// Newest-first pages of the events under one prefix, optionally narrowed by a
/// `payload_filter`. Each [`AllsourceClient::next_page`] is one Core round trip.
pub(crate) struct Matches {
    prefix: String,
    filter: Option<String>,
    window: MatchWindow,
    fetched: usize,
    exhausted: bool,
}

impl Matches {
    pub(crate) fn new(prefix: &str, filter: &[(&str, &str)], window: MatchWindow) -> Self {
        Self {
            prefix: prefix.to_string(),
            filter: (!filter.is_empty()).then(|| build_payload_filter_all(filter)),
            window,
            fetched: 0,
            exhausted: false,
        }
    }
}

/// The stream kind of an entity id: `auth-user` for `auth-user:u1`.
fn stream_kind(entity_id: &str) -> &str {
    entity_id
        .split_once(':')
        .map_or(entity_id, |(kind, _)| kind)
}

/// One `allsource_auth` line per Core round trip. `selector` names the entity
/// kind or event type, never the searched value, so no email or token is logged.
fn log_round_trip(op: &str, selector: &str, started: Instant, resp: &reqwest::Response) {
    tracing::info!(
        target: "allsource_auth",
        op,
        selector,
        status = resp.status().as_u16(),
        bytes = resp.content_length().unwrap_or(0),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "allsource auth round trip"
    );
}

/// True when an event payload carries the soft-delete tombstone written by
/// `AllsourceClient::append_delete` (`{"_deleted": true, ...}`).
fn is_deleted(payload: &serde_json::Value) -> bool {
    payload
        .get("_deleted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// The entity id a payload's `id` names once the `auth-<kind>:` stream prefix
/// is removed. Only the prefix of `kind` is removed, so an id that merely
/// contains a colon is returned unchanged. Creates carry the bare id;
/// tombstones written before `append_delete` stripped the prefix carry the
/// stream id, and both must group under one key.
fn bare_id<'a>(kind: &str, id: &'a str) -> &'a str {
    id.strip_prefix("auth-")
        .and_then(|rest| rest.strip_prefix(kind))
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or(id)
}

/// The key of a stream id: everything after the kind. Tombstones name the
/// key, so a read grouped by `bare_id` sees the same identity as the create.
fn stream_key(entity_id: &str) -> &str {
    entity_id
        .split_once(':')
        .map_or(entity_id, |(_kind, key)| key)
}

/// The genuinely-newest event by `(timestamp, version)`, independent of the
/// order Core returned events in. Events missing both sort oldest, and on an
/// exact tie the earlier event wins, so `order=desc` breaks the tie.
fn newest_event<'a>(events: impl IntoIterator<Item = &'a StoredEvent>) -> Option<&'a StoredEvent> {
    events.into_iter().reduce(|best, event| {
        let event_key = (event.timestamp, event.version);
        if event_key > (best.timestamp, best.version) {
            event
        } else {
            best
        }
    })
}

/// Whether every `(field, value)` pair equals the payload's field. Core's
/// `payload_filter` compares literal keys; this also resolves the camelCase
/// form, so a snake_case field name matches a camelCase payload key.
fn fields_match(payload: &serde_json::Value, filter: &[(&str, &str)]) -> bool {
    filter
        .iter()
        .all(|(field, value)| payload_field_str(payload, field) == Some(*value))
}

/// Newest first, the order every filtered read returns.
fn sort_newest_first(events: &mut [StoredEvent]) {
    events.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.version.cmp(&a.version))
    });
}

/// A live entity whose current payload does not decode. Reads fail with it
/// rather than drop the entity, which would read as absent.
pub(crate) fn undecodable(entity: &str, err: serde_json::Error) -> AllsourceAuthError {
    AllsourceAuthError::Api {
        status: 0,
        message: format!("{entity} is live but its payload does not decode: {err}"),
    }
}

/// The newest event's payload, or `None` when there is none or it is a
/// tombstone.
fn latest_payload<T: DeserializeOwned>(
    events: &[StoredEvent],
) -> Result<Option<T>, AllsourceAuthError> {
    match newest_event(events) {
        Some(event) if !is_deleted(&event.payload) => {
            Ok(Some(serde_json::from_value(event.payload.clone())?))
        }
        _ => Ok(None),
    }
}

impl AllsourceClient {
    pub fn new(core_url: &str, query_url: &str, api_key: &str) -> Self {
        Self::with_credential(core_url, query_url, Credential::Static(api_key.to_string()))
    }

    /// Ask `provider` for the bearer before every request instead of sending
    /// a fixed key.
    pub fn with_credential_provider(
        core_url: &str,
        query_url: &str,
        provider: impl CredentialProvider + 'static,
    ) -> Self {
        Self::with_credential(
            core_url,
            query_url,
            Credential::Provider(Arc::new(provider)),
        )
    }

    fn with_credential(core_url: &str, query_url: &str, credential: Credential) -> Self {
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("failed to build HTTP client");

        Self {
            http,
            core_url: core_url.trim_end_matches('/').to_string(),
            query_url: query_url.trim_end_matches('/').to_string(),
            credential,
            tenant_id: None,
            not_before: Arc::new(Mutex::new(None)),
            reads: Arc::new(Mutex::new(ReadCache::default())),
            read_ttl: None,
            caller_prefix: DEFAULT_CALLER_PREFIX.to_string(),
        }
    }

    /// Serve a read answered within `ttl` without asking Core again. Writes
    /// through this client (or any clone) clear the cache; writes from other
    /// processes become visible after at most `ttl`.
    pub fn with_read_ttl(mut self, ttl: Duration) -> Self {
        self.read_ttl = Some(ttl);
        self
    }

    /// Replace `better_auth` in the `x-allsource-caller` header. Must match
    /// `^[a-z][a-z0-9_.]*$`, or the gateway counts the reads as `invalid`.
    pub fn with_caller_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.caller_prefix = prefix.into();
        self
    }

    fn reads(&self) -> std::sync::MutexGuard<'_, ReadCache> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `GET /api/v1/events/query` with `params`, attributed to `stream`'s
    /// caller and revalidated against the last answer to the same query. A
    /// non-2xx response comes back unread for the caller to classify.
    async fn query_events(
        &self,
        stream: &str,
        params: &[(&str, &str)],
    ) -> Result<Result<Page, reqwest::Response>, AllsourceAuthError> {
        self.fail_fast()?;
        let key = serde_json::to_string(&(&self.tenant_id, params))?;
        let cached = self.reads().get(&key);
        if let Some(read) = cached.as_ref().filter(|read| read.fresh(self.read_ttl)) {
            return Ok(Ok(read.page.clone()));
        }
        let mut request = self
            .http
            .get(format!("{}/api/v1/events/query", self.query_url))
            .query(&self.tenant_query())
            .query(params)
            .header("Authorization", self.credential.header()?)
            .header(CALLER_HEADER, caller_label(&self.caller_prefix, stream));
        if let Some(read) = &cached {
            request = request.header(reqwest::header::IF_NONE_MATCH, &read.etag);
        }
        let started = Instant::now();
        let resp = request.send().await?;
        log_round_trip(
            "read",
            &caller_label(&self.caller_prefix, stream),
            started,
            &resp,
        );
        if let (reqwest::StatusCode::NOT_MODIFIED, Some(read)) = (resp.status(), &cached) {
            self.reads().put(key, read.etag.clone(), read.page.clone());
            return Ok(Ok(read.page.clone()));
        }
        if !resp.status().is_success() {
            return Ok(Err(resp));
        }
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.json::<QueryResponse>().await?;
        let page = Page {
            events: Arc::new(body.events),
            entity_version: body.entity_version,
        };
        if let Some(etag) = etag {
            self.reads().put(key, etag, page.clone());
        }
        Ok(Ok(page))
    }

    /// [`Self::query_events`] with every non-2xx turned into an error.
    async fn read_page(
        &self,
        stream: &str,
        params: &[(&str, &str)],
    ) -> Result<Page, AllsourceAuthError> {
        match self.query_events(stream, params).await? {
            Ok(page) => Ok(page),
            Err(resp) => Err(self.error_from(resp).await),
        }
    }

    fn fail_fast(&self) -> Result<(), AllsourceAuthError> {
        let mut guard = self
            .not_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((until, scope)) = guard.as_ref() {
            let now = Instant::now();
            if now < *until {
                return Err(AllsourceAuthError::RateLimited {
                    retry_after: Some(*until - now),
                    scope: scope.clone(),
                });
            }
            *guard = None;
        }
        Ok(())
    }

    /// Turn a non-2xx response into an error. A rate-limit refusal with a
    /// `Retry-After` arms the fail-fast window for every clone.
    async fn error_from(&self, resp: reqwest::Response) -> AllsourceAuthError {
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let body = resp.text().await.unwrap_or_default();
        let json = serde_json::from_str::<serde_json::Value>(&body).ok();
        let scope = json
            .as_ref()
            .and_then(|j| j.get("scope"))
            .and_then(|s| s.as_str())
            .map(str::to_string);
        if status == 429 || (status == 503 && scope.is_some()) {
            // Only an admission refusal names a scope. An unscoped 429 is a
            // momentarily full concurrency pool that frees in milliseconds,
            // whatever its Retry-After says, and must not block every read.
            if let (Some(wait), Some(_)) = (retry_after, scope.as_ref()) {
                *self
                    .not_before
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) =
                    Some((Instant::now() + wait, scope.clone()));
            }
            return AllsourceAuthError::RateLimited { retry_after, scope };
        }
        let message = json
            .as_ref()
            .and_then(|j| j.get("error"))
            .and_then(|e| e.as_str())
            .map_or(body, str::to_string);
        AllsourceAuthError::Api { status, message }
    }

    /// Scope writes and reads identically when connecting directly to Core.
    /// Core ingestion does not infer the tenant from the service credential.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    fn tenant_query(&self) -> Vec<(&str, &str)> {
        self.tenant_id
            .as_deref()
            .map(|id| vec![("tenant_id", id)])
            .unwrap_or_default()
    }

    /// Append an event to Allsource Core.
    pub async fn append_event(
        &self,
        entity_id: &str,
        event_type: &str,
        payload: serde_json::Value,
    ) -> Result<(), AllsourceAuthError> {
        self.append(entity_id, event_type, payload, None).await?;
        Ok(())
    }

    pub(crate) async fn compare_append(
        &self,
        entity_id: &str,
        event_type: &str,
        payload: serde_json::Value,
        expected_version: u64,
    ) -> Result<bool, AllsourceAuthError> {
        self.append(entity_id, event_type, payload, Some(expected_version))
            .await
    }

    async fn append(
        &self,
        entity_id: &str,
        event_type: &str,
        payload: serde_json::Value,
        expected_version: Option<u64>,
    ) -> Result<bool, AllsourceAuthError> {
        let url = format!("{}/api/v1/events", self.core_url);
        let event = IngestEvent {
            tenant_id: self.tenant_id.as_deref(),
            entity_id,
            event_type,
            payload,
            expected_version,
        };

        self.fail_fast()?;
        let started = Instant::now();
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.credential.header()?)
            .json(&event)
            .send()
            .await?;
        log_round_trip("append", event_type, started, &resp);

        let status = resp.status();
        if expected_version.is_some() && status == reqwest::StatusCode::CONFLICT {
            self.reads().clear();
            return Ok(false);
        }
        if !status.is_success() {
            return Err(self.error_from(resp).await);
        }

        self.reads().clear();
        if let Some(expected) = expected_version {
            // A Core that ignores `expected_version` accepts every racer, so an
            // accepted append must confirm the version it landed at.
            let reply: IngestReply = serde_json::from_slice(&resp.bytes().await?)?;
            if reply.version != Some(expected + 1) {
                return Err(AllsourceAuthError::Api {
                    status: status.as_u16(),
                    message: "conditional append was not confirmed at the expected version".into(),
                });
            }
        }
        Ok(true)
    }

    /// Query the latest event for an entity and deserialize the payload.
    pub async fn get_latest<T: DeserializeOwned>(
        &self,
        entity_id: &str,
    ) -> Result<Option<T>, AllsourceAuthError> {
        let events = self.entity_events(entity_id, ENTITY_HISTORY_LIMIT).await?;
        latest_payload(&events)
    }

    /// [`Self::get_latest`] that first reads at most `window` events and
    /// re-reads at [`ENTITY_HISTORY_LIMIT`] only when the window comes back
    /// full, so it resolves the same state with a smaller read.
    pub async fn get_latest_windowed<T: DeserializeOwned>(
        &self,
        entity_id: &str,
        window: usize,
    ) -> Result<Option<T>, AllsourceAuthError> {
        let events = self.windowed_events(entity_id, window).await?;
        latest_payload(&events)
    }

    pub(crate) async fn get_latest_versioned<T: DeserializeOwned>(
        &self,
        entity_id: &str,
        window: usize,
    ) -> Result<Option<(T, u64)>, AllsourceAuthError> {
        let events = self.windowed_events(entity_id, window).await?;
        let Some(event) = newest_event(events.iter()).filter(|event| !is_deleted(&event.payload))
        else {
            return Ok(None);
        };
        // Use the inspected event's version because the entity head can advance after the query snapshot.
        let version = event
            .version
            .and_then(|version| u64::try_from(version).ok())
            .filter(|version| *version > 0)
            .ok_or_else(|| AllsourceAuthError::Api {
                status: 0,
                message: "AllSource did not return a version for the current verification".into(),
            })?;
        Ok(Some((
            serde_json::from_value(event.payload.clone())?,
            version,
        )))
    }

    async fn windowed_events(
        &self,
        entity_id: &str,
        window: usize,
    ) -> Result<Arc<Vec<StoredEvent>>, AllsourceAuthError> {
        let page = self.entity_page(entity_id, window).await?;
        if page.events.len() < window || page.holds_head() {
            return Ok(page.events);
        }
        self.entity_events(entity_id, ENTITY_HISTORY_LIMIT).await
    }

    /// The bounded session read; see [`SESSION_WINDOW`].
    pub async fn get_latest_session<T: DeserializeOwned>(
        &self,
        entity_id: &str,
    ) -> Result<Option<T>, AllsourceAuthError> {
        self.get_latest_windowed(entity_id, SESSION_WINDOW).await
    }

    /// Up to `limit` of an entity's events. `order=desc` is only a hint for
    /// Core to keep the window cheap; callers select the newest with
    /// `newest_event` because Core has not always honoured it (#177, #188).
    async fn entity_events(
        &self,
        entity_id: &str,
        limit: usize,
    ) -> Result<Arc<Vec<StoredEvent>>, AllsourceAuthError> {
        let page = self.entity_page(entity_id, limit).await?;
        if page.events.len() >= limit && !page.holds_head() {
            return Err(AllsourceAuthError::Truncated {
                read: stream_kind(entity_id).to_string(),
                cap: limit,
            });
        }
        Ok(page.events)
    }

    async fn entity_page(&self, entity_id: &str, limit: usize) -> Result<Page, AllsourceAuthError> {
        self.read_page(
            entity_id,
            &[
                ("entity_id", entity_id),
                ("limit", &limit.to_string()),
                ("order", "desc"),
            ],
        )
        .await
    }

    /// Every non-deleted entity whose events sit under `event_type_prefix`, at
    /// its current state. Events are grouped by bare id and the newest event of
    /// each group decides: a tombstone (bare or legacy `auth-<kind>:` id) hides
    /// the group. `kind` is the entity's stream kind (`user` for `auth-user:`),
    /// so only that prefix is stripped from ids.
    pub async fn query_all<T: DeserializeOwned>(
        &self,
        event_type_prefix: &str,
        kind: &str,
    ) -> Result<Vec<T>, AllsourceAuthError> {
        let mut matches = Matches::new(event_type_prefix, &[], READ_WINDOW);
        let mut events = Vec::new();
        while let Some(batch) = self.next_page(&mut matches).await? {
            events.extend(batch);
        }

        let mut order: Vec<&str> = Vec::new();
        let mut groups: std::collections::HashMap<&str, Vec<&StoredEvent>> =
            std::collections::HashMap::new();
        for event in &events {
            let Some(id) = event.payload.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let key = bare_id(kind, id);
            let group = groups.entry(key).or_default();
            if group.is_empty() {
                order.push(key);
            }
            group.push(event);
        }

        let mut results = Vec::new();
        for key in order {
            let Some(current) = newest_event(groups[key].iter().copied()) else {
                continue;
            };
            if is_deleted(&current.payload) {
                continue;
            }
            let entity = serde_json::from_value::<T>(current.payload.clone())
                .map_err(|err| undecodable(&format!("auth-{kind}:{key}"), err))?;
            results.push(entity);
        }

        Ok(results)
    }

    /// Current state of the entities whose events under `prefix` match every
    /// `(field, value)` pair in `filter` and that `keep` accepts, newest match
    /// first, at most `want`. Every filter key must be the field name as Core
    /// stores it: better-auth-core serializes these structs with camelCase keys,
    /// so one `payload_filter` read per lookup is enough.
    pub(crate) async fn find_live<T, K>(
        &self,
        prefix: &str,
        filter: &[(&str, &str)],
        entity_of: impl Fn(&serde_json::Value) -> Option<String>,
        keep: K,
        want: usize,
        window: MatchWindow,
    ) -> Result<Vec<T>, AllsourceAuthError>
    where
        T: DeserializeOwned,
        K: Fn(&T) -> bool,
    {
        let mut matches = Matches::new(prefix, filter, window);
        let mut seen = std::collections::HashSet::new();
        self.live_matches(&mut matches, entity_of, filter, keep, want, &mut seen)
            .await
    }

    /// The single tombstone-aware path every filtered read goes through.
    ///
    /// A filtered read sees creation and update events, but a tombstone carries
    /// none of the fields the filter names, so Core never returns it. Each
    /// candidate's entity stream is read for its newest event. An entity is
    /// dropped when that event is a tombstone, when its current payload no
    /// longer matches `filter`, or when `keep` rejects it. Paging stops once
    /// `want` live entities are found or the matches are exhausted.
    ///
    /// `seen` holds the entities already read. Reads that share it read each
    /// candidate once, so a candidate matched by two filters costs one entity
    /// read. A decode failure on a live entity is an error that names it.
    pub(crate) async fn live_matches<T, K>(
        &self,
        matches: &mut Matches,
        entity_of: impl Fn(&serde_json::Value) -> Option<String>,
        filter: &[(&str, &str)],
        keep: K,
        want: usize,
        seen: &mut std::collections::HashSet<String>,
    ) -> Result<Vec<T>, AllsourceAuthError>
    where
        T: DeserializeOwned,
        K: Fn(&T) -> bool,
    {
        let mut live = Vec::new();
        while live.len() < want {
            let Some(batch) = self.next_page(matches).await? else {
                break;
            };
            for candidate in &batch {
                let Some(entity) = entity_of(&candidate.payload) else {
                    continue;
                };
                if !seen.insert(entity.clone()) {
                    continue;
                }
                let Some(current) = self
                    .get_latest_windowed::<serde_json::Value>(&entity, ENTITY_WINDOW)
                    .await?
                else {
                    continue;
                };
                if !fields_match(&current, filter) {
                    continue;
                }
                let typed = serde_json::from_value::<T>(current)
                    .map_err(|err| undecodable(&entity, err))?;
                if keep(&typed) {
                    live.push(typed);
                    if live.len() >= want {
                        break;
                    }
                }
            }
        }
        Ok(live)
    }

    /// The next newest-first page of `matches`, or `None` once a short page has
    /// shown the matches are exhausted. A read whose last allowed page is full
    /// fails with [`AllsourceAuthError::Truncated`].
    pub(crate) async fn next_page(
        &self,
        matches: &mut Matches,
    ) -> Result<Option<Vec<StoredEvent>>, AllsourceAuthError> {
        if matches.exhausted {
            return Ok(None);
        }
        let window = matches.window;
        if matches.fetched == window.pages {
            return Err(AllsourceAuthError::Truncated {
                read: matches.prefix.clone(),
                cap: window.page * window.pages,
            });
        }
        let limit = window.page.to_string();
        let offset = (matches.fetched * window.page).to_string();
        let mut params = vec![
            ("event_type_prefix", matches.prefix.as_str()),
            ("limit", limit.as_str()),
            ("offset", offset.as_str()),
            ("order", "desc"),
        ];
        if let Some(filter) = &matches.filter {
            params.push(("payload_filter", filter.as_str()));
        }
        let batch = match self.query_events(&matches.prefix, &params).await? {
            Ok(read) => read.events,
            Err(resp) => return Err(self.error_from(resp).await),
        };
        matches.fetched += 1;
        if batch.len() < window.page {
            matches.exhausted = true;
        }
        let mut events = batch.as_ref().clone();
        sort_newest_first(&mut events);
        Ok(Some(events))
    }

    /// Append a deletion marker event. The payload names the stream's key
    /// (the id without the `auth-<kind>:` prefix), the same id the entity's
    /// creation event carries.
    pub async fn append_delete(
        &self,
        entity_id: &str,
        event_type: &str,
    ) -> Result<(), AllsourceAuthError> {
        self.append_event(
            entity_id,
            event_type,
            serde_json::json!({ "_deleted": true, "id": stream_key(entity_id) }),
        )
        .await
    }
}

#[cfg(test)]
mod bare_id_tests {
    use super::{bare_id, stream_key};

    #[test]
    fn bare_id_strips_only_the_named_kind() {
        assert_eq!(bare_id("user", "auth-user:u1"), "u1");
        assert_eq!(bare_id("user", "u1"), "u1");
        assert_eq!(bare_id("user", "auth-session:u1"), "auth-session:u1");
        assert_eq!(
            bare_id("user", "auth-user:auth-session:u1"),
            "auth-session:u1"
        );
        assert_eq!(bare_id("apikey", "auth-user:k1"), "auth-user:k1");
    }

    #[test]
    fn stream_key_drops_the_kind_and_keeps_colons_in_the_key() {
        assert_eq!(stream_key("auth-session:tok"), "tok");
        assert_eq!(stream_key("auth-verification:id@x#a:b"), "id@x#a:b");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn scoped_client_uses_same_tenant_for_ingest_and_query() {
        let client = super::AllsourceClient::new("http://core", "http://core", "test")
            .with_tenant_id("allsource-auth");
        assert_eq!(client.tenant_query(), vec![("tenant_id", "allsource-auth")]);
        let event = super::IngestEvent {
            tenant_id: client.tenant_id.as_deref(),
            entity_id: "auth-user:test",
            event_type: "auth.user.created",
            payload: serde_json::json!({"id":"test"}),
            expected_version: None,
        };
        assert_eq!(
            serde_json::to_value(event).unwrap()["tenant_id"],
            "allsource-auth"
        );
        let legacy = super::AllsourceClient::new("http://core", "http://gateway", "test");
        assert!(legacy.tenant_query().is_empty());
    }
    use super::*;
    use better_auth_core::types::User;
    use std::sync::Arc;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        sync::Mutex,
    };

    #[test]
    fn to_camel_case_basic() {
        assert_eq!(to_camel_case("user_id"), "userId");
        assert_eq!(to_camel_case("organization_id"), "organizationId");
        assert_eq!(to_camel_case("created_at"), "createdAt");
        assert_eq!(to_camel_case("two_factor_id"), "twoFactorId");
    }

    #[test]
    fn to_camel_case_idempotent_for_camel_or_flat() {
        assert_eq!(to_camel_case("email"), "email");
        assert_eq!(to_camel_case("slug"), "slug");
        assert_eq!(to_camel_case("credentialID"), "credentialID");
        assert_eq!(to_camel_case("userId"), "userId");
    }

    #[test]
    fn payload_field_str_prefers_literal_then_camel() {
        // Camel-keyed payload (what better_auth_core actually serializes).
        let camel = serde_json::json!({
            "userId": "uid-1",
            "organizationId": "org-1",
            "email": "a@b",
        });
        // Snake caller keys resolve via the camel fallback.
        assert_eq!(payload_field_str(&camel, "user_id"), Some("uid-1"));
        assert_eq!(payload_field_str(&camel, "organization_id"), Some("org-1"));
        // Non-renamed keys still work.
        assert_eq!(payload_field_str(&camel, "email"), Some("a@b"));
        // Missing key returns None.
        assert_eq!(payload_field_str(&camel, "missing_field"), None);

        // Snake-keyed payload (hypothetical legacy data) still resolves.
        let snake = serde_json::json!({ "user_id": "uid-2" });
        assert_eq!(payload_field_str(&snake, "user_id"), Some("uid-2"));
    }

    /// Regression for issue #187. Core's `payload_filter` parser expects a
    /// flat `{field: value}` JSON map. The previous structured shape
    /// `{"field": "payload.email", "op": "eq", ...}` matched no events and
    /// made every filtered lookup return nothing.
    #[test]
    fn build_payload_filter_emits_flat_map() {
        let raw = build_payload_filter_all(&[("email", "alias+test1@example.com")]);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({ "email": "alias+test1@example.com" })
        );
    }

    #[test]
    fn build_payload_filter_preserves_special_chars() {
        // Make sure `+` and `@` survive serialization; URL encoding is the
        // HTTP client's job, not ours.
        let raw = build_payload_filter_all(&[("email", "a+b@c.io")]);
        assert!(raw.contains("a+b@c.io"), "got {raw}");
    }

    fn event_at(ts: &str, version: i64, payload: serde_json::Value) -> StoredEvent {
        // Build through serde to also exercise StoredEvent deserialization of
        // the Core-shaped event envelope (extra fields are ignored).
        serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000000",
            "event_type": "auth.user.created",
            "entity_id": "auth-user:u1",
            "tenant_id": "t1",
            "payload": payload,
            "timestamp": ts,
            "version": version,
        }))
        .unwrap()
    }

    #[test]
    fn is_deleted_detects_tombstone() {
        assert!(is_deleted(
            &serde_json::json!({ "_deleted": true, "id": "u1" })
        ));
        assert!(!is_deleted(
            &serde_json::json!({ "_deleted": false, "id": "u1" })
        ));
        assert!(!is_deleted(
            &serde_json::json!({ "id": "u1", "email": "a@b" })
        ));
    }

    /// Regression for issue #188. `get_user_by_id` reads via `get_latest`,
    /// which must return the entity's NEWEST event so an `auth.user.deleted`
    /// tombstone hides the user. Crucially this must hold even when Core hands
    /// the events back oldest-first (i.e. ignores `order=desc`): the previous
    /// `events.first()` logic then inspected the `created` event and reported a
    /// deleted user as live. `newest_event` selects by (timestamp, version)
    /// instead, so input order is irrelevant.
    #[test]
    fn newest_event_picks_latest_regardless_of_input_order() {
        let created = event_at(
            "2026-01-01T00:00:00Z",
            0,
            serde_json::json!({ "id": "u1", "email": "a@b" }),
        );
        let deleted = event_at(
            "2026-06-01T00:00:00Z",
            1,
            serde_json::json!({ "_deleted": true, "id": "u1" }),
        );

        // Oldest-first (as a Core that ignores order=desc returns).
        let ascending = vec![
            event_at("2026-01-01T00:00:00Z", 0, created.payload.clone()),
            event_at("2026-06-01T00:00:00Z", 1, deleted.payload.clone()),
        ];
        let newest = newest_event(&ascending).expect("non-empty");
        assert!(
            is_deleted(&newest.payload),
            "tombstone must win → user hidden"
        );

        // Newest-first (order=desc honored) yields the same winner.
        let descending = vec![
            event_at("2026-06-01T00:00:00Z", 1, deleted.payload.clone()),
            event_at("2026-01-01T00:00:00Z", 0, created.payload.clone()),
        ];
        assert!(is_deleted(&newest_event(&descending).unwrap().payload));
    }

    #[test]
    fn newest_event_breaks_timestamp_ties_by_version() {
        // Same timestamp: the higher per-entity version is the later write.
        let events = vec![
            event_at("2026-01-01T00:00:00Z", 5, serde_json::json!({ "id": "u1" })),
            event_at(
                "2026-01-01T00:00:00Z",
                6,
                serde_json::json!({ "_deleted": true, "id": "u1" }),
            ),
        ];
        assert!(is_deleted(&newest_event(&events).unwrap().payload));
    }

    #[test]
    fn newest_event_empty_is_none() {
        assert!(newest_event(std::iter::empty()).is_none());
    }

    /// A filtered read sends Core a `payload_filter` whose JSON decodes to
    /// `{"email": "<value>"}`. This asserts the wire contract directly; if a
    /// future change re-wraps the filter we'll catch it here.
    #[tokio::test]
    async fn find_live_sends_flat_payload_filter() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Capture the inbound request line so we can assert on the query
        // string after the handler returns.
        let captured: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let captured_clone = captured.clone();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).await.unwrap();
            *captured_clone.lock().await = Some(request_line.clone());

            // Drain headers
            loop {
                let mut buf = String::new();
                reader.read_line(&mut buf).await.unwrap();
                if buf == "\r\n" || buf.is_empty() {
                    break;
                }
            }

            let body = r#"{"events":[]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            write_half.write_all(response.as_bytes()).await.unwrap();
            write_half.shutdown().await.ok();
        });

        let core_url = format!("http://{addr}");
        let client = AllsourceClient::new(&core_url, &core_url, "test-key");
        let _: Vec<User> = client
            .find_live(
                "auth.user.created",
                &[("email", "alias+test1@example.com")],
                |_| None,
                |_: &User| true,
                1,
                SWEEP,
            )
            .await
            .unwrap();

        server.await.unwrap();
        let line = captured.lock().await.clone().expect("request not captured");

        // Extract the URL portion of the request line: `GET <url> HTTP/1.1`.
        let path_and_query = line
            .split_whitespace()
            .nth(1)
            .expect("request line malformed");
        let qs = path_and_query
            .split_once('?')
            .map(|(_, q)| q)
            .expect("query string missing");

        // Find `payload_filter=<value>` and decode it.
        let filter_raw = qs
            .split('&')
            .find_map(|pair| pair.strip_prefix("payload_filter="))
            .expect("payload_filter param missing");
        // `reqwest` percent-encodes the JSON; decode minimally for assertion.
        let decoded = percent_decode(filter_raw);
        let parsed: serde_json::Value = serde_json::from_str(&decoded)
            .unwrap_or_else(|e| panic!("payload_filter not valid JSON: {decoded:?} ({e})"));

        assert_eq!(
            parsed,
            serde_json::json!({ "email": "alias+test1@example.com" }),
            "regression for #187: filter must be a flat key/value map Core can match"
        );
    }

    /// Minimal percent-decoder for the assertion above; we only need to
    /// reverse what `reqwest`'s query encoder produced.
    fn percent_decode(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < bytes.len() => {
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                    out.push(u8::from_str_radix(hex, 16).unwrap());
                    i += 3;
                }
                b => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        String::from_utf8(out).unwrap()
    }
}
