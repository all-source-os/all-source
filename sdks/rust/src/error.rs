use serde_json::Value;
use std::time::Duration;

/// Errors returned by the AllSource SDK.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The AllSource API returned a non-2xx status code.
    #[error("AllSource API error: {status} — {message}")]
    Api {
        status: u16,
        message: String,
        body: Option<Value>,
    },

    /// Configuration error (e.g., missing base URL).
    #[error("configuration error: {0}")]
    Config(String),

    /// HTTP transport error.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// JSON serialization/deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Circuit breaker is open — backend is unavailable.
    #[error("circuit breaker open: backend unavailable, retry after {retry_after_secs}s")]
    CircuitOpen { retry_after_secs: u64 },

    /// The server answered with a well-formed response that breaks the API
    /// contract — e.g. it ignored a pagination parameter, so the client cannot
    /// make progress. Distinct from [`Error::Json`] (the body did not parse)
    /// and [`Error::Api`] (the server said no): here the server said yes and
    /// meant something else.
    #[error("server contract violation: {0}")]
    Protocol(String),

    /// A compare-and-swap ingest was rejected: the entity was not at the
    /// version the write expected.
    ///
    /// Raised when [`crate::IngestEventInput::expected_version`] is set and
    /// Core's actual version differs. Deliberately **not** retryable — the
    /// write cannot succeed unchanged, so the caller must re-read state,
    /// recompute against `current`, and issue a fresh write. Retrying the same
    /// body would either fail identically or, worse, succeed against a version
    /// the caller never inspected.
    #[error("version conflict: expected entity at version {expected}, but it is at {current}")]
    VersionConflict {
        /// The version the write required the entity to be at.
        expected: u64,
        /// The version Core actually holds.
        current: u64,
    },

    /// The server refused the request for rate or capacity reasons: a 429, or
    /// a 503 whose body names a refusal `scope`.
    ///
    /// Not retryable inside the client. While `retry_after` is pending, every
    /// call on the same client fails with this error without a network call.
    /// It never counts towards the circuit breaker.
    #[error("rate limited (scope: {}), retry after {:?}", scope.as_deref().unwrap_or("unknown"), retry_after)]
    RateLimited {
        /// The server's `Retry-After`, or the time left of it on a fast fail.
        retry_after: Option<Duration>,
        /// The refusal `scope` from the body: `tenant`, `global_fair_share`
        /// or `global`.
        scope: Option<String>,
    },

    /// A query sent with `if_none_match` matched: nothing changed since that
    /// `ETag`. [`crate::QueryClient::query_events_conditional`] returns this
    /// as [`crate::EventsQuery::NotModified`] instead.
    #[error("not modified (etag: {})", etag.as_deref().unwrap_or("none"))]
    NotModified { etag: Option<String> },

    /// A view `changes` cursor is older than the view's last reset. Re-read
    /// the entity pages; [`crate::ViewSync`] does this itself.
    #[error("view was reset (generation {generation}); re-read its entity pages")]
    ViewReset { generation: u64 },

    /// Core rejected a view definition (`400 invalid_view`).
    #[error("invalid view definition: {detail}")]
    InvalidView { detail: String },

    /// The event feed was renumbered (Core restarted or evicted the tenant's
    /// feed). Rebuild from position 0 of epoch `current` and commit with
    /// `reset: true`.
    #[error("event feed epoch changed from {expected} to {current}; rebuild from position 0")]
    FeedEpochChanged { expected: u64, current: u64 },

    /// A search answered `503 index_building` past the client's
    /// `search_index_wait`: the tenant's index is still being built.
    /// `retry_after` is the last `Retry-After` (2 s when absent).
    #[error("search index is building: {message} (retry after {retry_after:?})")]
    SearchIndexBuilding {
        message: String,
        retry_after: Duration,
    },

    /// `503 search_capacity`: Core's search index is full and this tenant
    /// cannot enroll. Not retried.
    #[error("search capacity reached: {message}")]
    SearchCapacity { message: String },

    /// `503 search_unavailable`: no embedder, the index failed to start, or
    /// the query embedding failed. Not retried.
    #[error("search unavailable: {message}")]
    SearchUnavailable { message: String },

    /// A signing call was refused (ADR-026). `code` is the answer's `error`
    /// code, such as `digest_mismatch` or `signing_rate_limited`;
    /// `retry_after` is the wait the answer asked for. Approve, reject and
    /// cancel are never retried.
    #[error("signing refused ({status} {code}): {message}")]
    Signing {
        status: u16,
        code: String,
        message: String,
        retry_after: Option<Duration>,
    },

    /// WebSocket transport error.
    #[cfg(feature = "ws")]
    #[error("WebSocket error: {0}")]
    WebSocket(String),

    /// A queue input broke its rule; nothing was sent.
    #[cfg(feature = "queue")]
    #[error("invalid queue input: {field}")]
    InvalidQueueInput { field: &'static str },

    /// A queue event payload is over the 4,096-byte cap; nothing was sent.
    #[cfg(feature = "queue")]
    #[error("queue payload is {bytes} bytes, over the {limit}-byte limit; store the document elsewhere and pass its id as ref")]
    PayloadTooLarge { bytes: usize, limit: usize },

    /// `enqueue` found the item's entity already written.
    #[cfg(feature = "queue")]
    #[error("queue item {id} is already enqueued")]
    AlreadyEnqueued { id: String },

    /// The stored queue view differs from this SDK's definition, or its
    /// generation moved during `migrate_view`.
    #[cfg(feature = "queue")]
    #[error("queue view definition differs from this SDK's (stored generation {stored_generation}); run migrate_view deliberately")]
    QueueDefinitionMismatch { stored_generation: u64 },

    /// Views are off on this Core (`404 views_disabled`).
    #[cfg(feature = "queue")]
    #[error("views are disabled on this Core")]
    ViewsDisabled,

    /// The queue view does not exist and the queue was opened with
    /// `define_view(false)`.
    #[cfg(feature = "queue")]
    #[error("queue view is not defined")]
    ViewNotDefined,

    /// Another writer moved the item: the job no longer holds it.
    #[cfg(feature = "queue")]
    #[error("lease lost on queue item {id}")]
    LeaseLost { id: String },

    /// The item is no longer open.
    #[cfg(feature = "queue")]
    #[error("queue item {id} is not open")]
    ItemNotOpen { id: String },

    /// An append may or may not have landed, and the read that would tell
    /// did not answer.
    #[cfg(feature = "queue")]
    #[error("outcome of the write to queue item {id} is unknown")]
    OutcomeUnknown { id: String },

    /// The tenant's quota is spent (`402`, or `429 quota_exceeded`).
    #[cfg(feature = "queue")]
    #[error("tenant quota exceeded (status {status})")]
    QuotaExceeded { status: u16 },

    /// Core's schema enforcement refused a queue event
    /// (`422 schema_violation`).
    #[cfg(feature = "queue")]
    #[error("event rejected by schema: {detail}")]
    EventRejected { detail: String },
}

impl Error {
    /// Returns true if this is a 401 Unauthorized error.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Error::Api { status: 401, .. })
    }

    /// Returns true if the server refused the request for rate or capacity.
    pub fn is_rate_limited(&self) -> bool {
        matches!(
            self,
            Error::RateLimited { .. } | Error::Api { status: 429, .. }
        )
    }

    /// The `Retry-After` a rate-limit refusal or a search `index_building`
    /// answer carried, if any.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Error::RateLimited { retry_after, .. } => *retry_after,
            Error::SearchIndexBuilding { retry_after, .. } => Some(*retry_after),
            Error::Signing { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Returns true if this is a 400 Bad Request error (e.g., invalid event type format).
    pub fn is_bad_request(&self) -> bool {
        matches!(
            self,
            Error::Api { status: 400, .. } | Error::InvalidView { .. }
        )
    }

    /// Returns true if this is a 404 Not Found error.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Error::Api { status: 404, .. })
    }

    /// Returns true if this is a server error (5xx).
    pub fn is_server_error(&self) -> bool {
        matches!(self, Error::Api { status, .. } if *status >= 500)
    }

    /// Returns true if the circuit breaker is open.
    pub fn is_circuit_open(&self) -> bool {
        matches!(self, Error::CircuitOpen { .. })
    }

    /// Returns true when Core is restarting and no handler can have run: the
    /// connection was refused, or Core or a gateway answered `503` with
    /// `not_ready` or `core_unavailable`. Resending is safe for any method.
    pub fn is_core_restarting(&self) -> bool {
        match self {
            Error::Http(e) => e.is_connect(),
            Error::Api {
                status: 503,
                body: Some(body),
                ..
            } => matches!(error_code(body), Some("not_ready" | "core_unavailable")),
            _ => false,
        }
    }

    /// Returns true when a gateway's egress ledger was unreachable. A gateway
    /// can report this after Core ran the request, so only reads resend it.
    pub fn is_egress_ledger_unavailable(&self) -> bool {
        matches!(
            self,
            Error::Api { status: 503, body: Some(body), .. }
                if error_code(body) == Some("egress_budget_unavailable")
                    && body.get("reason").and_then(Value::as_str) == Some("ledger_unavailable")
        )
    }

    /// Returns true if this is a transient error that might succeed on retry.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Api { status, .. } => matches!(status, 408 | 500 | 502 | 503 | 504),
            Error::Http(_) => true,
            _ => false,
        }
    }
}

/// The refusal code: `{"error": "<code>"}` from Core and the control plane,
/// `{"error": {"code": "<code>"}}` from the Query Service.
pub(crate) fn error_code(body: &Value) -> Option<&str> {
    let error = body.get("error")?;
    error
        .as_str()
        .or_else(|| error.get("code").and_then(Value::as_str))
}
