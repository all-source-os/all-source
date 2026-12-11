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

/// Build the `payload_filter` query value Core expects: a flat
/// `{"<field>": "<value>"}` map. Core's filter parser
/// (`apps/core/src/store.rs::matches_filter`) decodes the string as a
/// `Map<String, Value>` and requires `payload[k] == v` for every entry.
///
/// An earlier version of this client sent a structured
/// `{"field": "payload.<field>", "op": "eq", "value": <value>}` body. Core
/// interpreted that as "payload must contain literal keys `field`, `op`,
/// `value`", which never matches a real event, so every server-side filter
/// query returned an empty result. The adapter's scan fallback only fires on
/// HTTP 400/422, not on 200-with-empty, so `find_by_field` always returned
/// `None` — duplicating users on every signin (issue #187).
fn build_payload_filter(field: &str, value: &str) -> String {
    build_payload_filter_all(&[(field, value)])
}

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

/// Page size for a filtered read of every match, and the page cap. One
/// user's or one organisation's rows of one kind fit well inside the cap.
const MATCH_PAGE: usize = 200;
const MATCH_PAGES: usize = 10;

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

/// Pick the genuinely-newest event by `(timestamp, version)`, independent of
/// the order Core returned them in.
///
/// The deletion-honoring read path used to trust `order=desc` and inspect only
/// `events.first()`. If Core (any version/deployment) failed to honor `order`,
/// `first()` was the entity's *oldest* event — so a deleted user, whose
/// `auth.user.deleted` tombstone is the newest event, read back as live because
/// the `created` event was the one inspected (issues #177, #188). Selecting the
/// max here removes that dependency entirely. Events missing a timestamp sort
/// oldest (`None < Some`), so any well-formed event wins.
fn newest_event(events: &[StoredEvent]) -> Option<&StoredEvent> {
    events.iter().max_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.version.cmp(&b.version))
    })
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

    async fn read(
        &self,
        stream: &str,
        params: &[(&str, &str)],
    ) -> Result<Arc<Vec<StoredEvent>>, AllsourceAuthError> {
        Ok(self.read_page(stream, params).await?.events)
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
        let Some(event) = newest_event(&events).filter(|event| !is_deleted(&event.payload)) else {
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
        Ok(self.entity_page(entity_id, limit).await?.events)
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

    /// Query all non-deleted entities of a given type by event_type prefix.
    /// Scans events, groups by entity_id, takes the latest per entity.
    pub async fn query_all<T: DeserializeOwned>(
        &self,
        event_type_prefix: &str,
        limit: usize,
    ) -> Result<Vec<T>, AllsourceAuthError> {
        let events = self
            .read(
                event_type_prefix,
                &[
                    ("event_type_prefix", event_type_prefix),
                    ("limit", &limit.to_string()),
                    ("order", "desc"),
                ],
            )
            .await?;
        let mut results = Vec::new();

        // Group by entity_id, take latest per entity. The `order=desc` param
        // above makes Core return newest-first, so the first event seen for
        // each entity_id is its current state.
        let mut seen = std::collections::HashSet::new();
        for event in events.iter() {
            let entity_id = event
                .payload
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            if seen.contains(entity_id) {
                continue;
            }
            seen.insert(entity_id.to_string());

            // Skip deleted entities
            if is_deleted(&event.payload) {
                continue;
            }

            if let Ok(entity) = serde_json::from_value::<T>(event.payload.clone()) {
                results.push(entity);
            }
        }

        Ok(results)
    }

    /// The newest `limit` events under `event_type_prefix` whose payload
    /// equals every `(field, value)` pair, filtered by Core before its window,
    /// so the response is bounded by `limit` rather than by the history.
    pub async fn find_recent_matching(
        &self,
        event_type_prefix: &str,
        filter: &[(&str, &str)],
        limit: usize,
    ) -> Result<Vec<StoredEvent>, AllsourceAuthError> {
        let filter = build_payload_filter_all(filter);
        let mut events = self
            .read(
                event_type_prefix,
                &[
                    ("event_type_prefix", event_type_prefix),
                    ("payload_filter", &filter),
                    ("limit", &limit.to_string()),
                    ("order", "desc"),
                ],
            )
            .await?
            .as_ref()
            .clone();
        events.sort_by(|a, b| {
            b.timestamp
                .cmp(&a.timestamp)
                .then_with(|| b.version.cmp(&a.version))
        });
        Ok(events)
    }

    /// Search for entities matching a field value using payload filtering.
    pub async fn find_by_field<T: DeserializeOwned>(
        &self,
        event_type_prefix: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<T>, AllsourceAuthError> {
        // Try the literal field name first, then the camelCase form if it
        // differs. Payloads are stored with `#[serde(rename = "userId")]`
        // style keys, so callers passing `user_id` need the camel retry.
        match self
            .find_by_field_filtered::<T>(event_type_prefix, field, value)
            .await?
        {
            Some(entity) => Ok(Some(entity)),
            None => {
                let camel = to_camel_case(field);
                if camel != field {
                    self.find_by_field_filtered::<T>(event_type_prefix, &camel, value)
                        .await
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// Inner helper: issues exactly one server-side `payload_filter` query for
    /// `field`. On `400`/`422` (filter unsupported) it falls back to the
    /// case-tolerant in-memory scan.
    async fn find_by_field_filtered<T: DeserializeOwned>(
        &self,
        event_type_prefix: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<T>, AllsourceAuthError> {
        let filter = build_payload_filter(field, value);
        let events = match self
            .query_events(
                event_type_prefix,
                &[
                    ("event_type_prefix", event_type_prefix),
                    ("payload_filter", &filter),
                    ("limit", "1"),
                    ("order", "desc"),
                ],
            )
            .await?
        {
            Ok(page) => page.events,
            Err(resp) if matches!(resp.status().as_u16(), 400 | 422) => {
                return self
                    .find_by_field_scan(event_type_prefix, field, value)
                    .await;
            }
            Err(resp) => return Err(self.error_from(resp).await),
        };

        match events.first() {
            Some(event) => {
                if is_deleted(&event.payload) {
                    return Ok(None);
                }
                match serde_json::from_value::<T>(event.payload.clone()) {
                    Ok(entity) => Ok(Some(entity)),
                    Err(_) => {
                        // event_type_prefix filter may be broken, returning wrong event types.
                        // Fall back to in-memory scan which skips non-matching types gracefully.
                        self.find_by_field_scan(event_type_prefix, field, value)
                            .await
                    }
                }
            }
            None => Ok(None),
        }
    }

    /// Fallback: scan all entities and filter in-memory.
    async fn find_by_field_scan<T: DeserializeOwned>(
        &self,
        event_type_prefix: &str,
        field: &str,
        value: &str,
    ) -> Result<Option<T>, AllsourceAuthError> {
        let events = self
            .read(
                event_type_prefix,
                &[
                    ("event_type_prefix", event_type_prefix),
                    ("limit", "10000"),
                    ("order", "desc"),
                ],
            )
            .await?;
        let mut seen = std::collections::HashSet::new();

        for event in events.iter() {
            let entity_id = event
                .payload
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            if seen.contains(entity_id) {
                continue;
            }
            seen.insert(entity_id.to_string());

            if is_deleted(&event.payload) {
                continue;
            }

            let field_val = payload_field_str(&event.payload, field);
            if field_val == Some(value) {
                if let Ok(entity) = serde_json::from_value::<T>(event.payload.clone()) {
                    return Ok(Some(entity));
                }
            }
        }

        Ok(None)
    }

    /// Find all entities matching a field value. Core applies the match before
    /// its window, so the read carries only the matching entities' events.
    pub async fn find_all_by_field<T: DeserializeOwned>(
        &self,
        event_type_prefix: &str,
        field: &str,
        value: &str,
    ) -> Result<Vec<T>, AllsourceAuthError> {
        // Payloads carry camelCase keys; a record written with the literal
        // snake_case key matches only the second read.
        let camel = to_camel_case(field);
        let mut events = self
            .find_all_matching(event_type_prefix, &[(&camel, value)])
            .await?;
        if camel != field {
            events.extend(
                self.find_all_matching(event_type_prefix, &[(field, value)])
                    .await?,
            );
            events.sort_by(|a, b| {
                b.timestamp
                    .cmp(&a.timestamp)
                    .then_with(|| b.version.cmp(&a.version))
            });
        }
        let mut results = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for event in &events {
            let entity_id = event
                .payload
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            if seen.contains(entity_id) {
                continue;
            }
            seen.insert(entity_id.to_string());

            if is_deleted(&event.payload) {
                continue;
            }

            let field_val = payload_field_str(&event.payload, field);
            if field_val == Some(value) {
                if let Ok(entity) = serde_json::from_value::<T>(event.payload.clone()) {
                    results.push(entity);
                }
            }
        }

        Ok(results)
    }

    /// Every event under `event_type_prefix` whose payload equals every
    /// `(field, value)` pair, newest first, read in pages of
    /// [`MATCH_PAGE`] up to [`MATCH_PAGES`] pages.
    async fn find_all_matching(
        &self,
        event_type_prefix: &str,
        filter: &[(&str, &str)],
    ) -> Result<Vec<StoredEvent>, AllsourceAuthError> {
        let filter = build_payload_filter_all(filter);
        let mut events = Vec::new();
        for page in 0..MATCH_PAGES {
            let batch = self
                .read(
                    event_type_prefix,
                    &[
                        ("event_type_prefix", event_type_prefix),
                        ("payload_filter", &filter),
                        ("limit", &MATCH_PAGE.to_string()),
                        ("offset", &(page * MATCH_PAGE).to_string()),
                        ("order", "desc"),
                    ],
                )
                .await?;
            let last = batch.len() < MATCH_PAGE;
            events.extend(batch.iter().cloned());
            if last {
                break;
            }
            if page + 1 == MATCH_PAGES {
                tracing::warn!(
                    event_type_prefix,
                    filter = %filter,
                    matched = events.len(),
                    "find_all_by_field stopped at its page cap; older matches are not returned"
                );
            }
        }
        events.sort_by(|a, b| {
            b.timestamp
                .cmp(&a.timestamp)
                .then_with(|| b.version.cmp(&a.version))
        });
        Ok(events)
    }

    /// Append a deletion marker event.
    pub async fn append_delete(
        &self,
        entity_id: &str,
        event_type: &str,
    ) -> Result<(), AllsourceAuthError> {
        self.append_event(
            entity_id,
            event_type,
            serde_json::json!({ "_deleted": true, "id": entity_id }),
        )
        .await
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
    /// made `find_by_field` return `None` for every signin lookup.
    #[test]
    fn build_payload_filter_emits_flat_map() {
        let raw = build_payload_filter("email", "alias+test1@example.com");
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
        let raw = build_payload_filter("email", "a+b@c.io");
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
        assert!(newest_event(&[]).is_none());
    }

    /// End-to-end check that `find_by_field("email", ...)` sends Core a
    /// `payload_filter` whose JSON decodes to `{"email": "<value>"}`. This
    /// asserts the wire contract directly; if a future change re-wraps the
    /// filter we'll catch it here.
    #[tokio::test]
    async fn find_by_field_sends_flat_payload_filter() {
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
        let _: Option<User> = client
            .find_by_field("auth.user.created", "email", "alias+test1@example.com")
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
