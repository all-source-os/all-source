//! # AllSource Rust SDK
//!
//! Official Rust client for the [AllSource](https://github.com/all-source-os/all-source)
//! event store.
//!
//! ## Which client do I want?
//!
//! - [`CoreClient`] — points at Core directly (`:3900`). Use for co-located services
//!   doing writes, projection work, or anything latency-sensitive. One hop,
//!   in-process DashMap key validation, no rate-limit layer.
//! - [`QueryClient`] — points at the Query Service (`:3902`). Use when you need
//!   per-tenant rate limits / quotas / billing, or when clients are external /
//!   untrusted. QS sits in front of Core and handles those concerns.
//!
//! Both are cheap to construct and share their `reqwest` connection pool when
//! cloned — don't wrap them in your own `Arc<Mutex<...>>`.
//!
//! For current state without folding history yourself, use
//! [`QueryClient::entity_state`], or define a view and read its rows with
//! [`QueryClient::latest`], [`QueryClient::latest_many`] and
//! [`QueryClient::sync`].
//!
//! For custom projections, see [`ProjectionWorker`] — it polls the tenant's
//! event feed, commits its position with its state, dedups and backs off on
//! errors so you only write the reducer. For folding events on demand, see the [`EventFolder`] trait.
//!
//! For performance patterns (batching, connection reuse, direct-vs-gateway
//! tradeoffs), see the [README section on performance](https://github.com/all-source-os/all-source/blob/main/sdks/rust/README.md#performance-cheatsheet).
//!
//! ## Quick Start
//!
//! ```rust,no_run
//! use allsource::{QueryClient, IngestEventInput};
//! use serde_json::json;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), allsource::Error> {
//!     let qs = QueryClient::new("http://localhost:3902", "your-api-key")?;
//!
//!     // Query events
//!     let result = qs.query_events(
//!         allsource::QueryEventsParams::new().entity_id("user-123").limit(10),
//!     ).await?;
//!
//!     for event in &result.events {
//!         println!("{}: {}", event.event_type, event.timestamp);
//!     }
//!
//!     Ok(())
//! }
//! ```
//!
//! ## Registered client keys
//!
//! Against the hosted gateway, a service can sign each request with a P-256 key
//! that an operator registered on the tenant instead of sending a long-lived API
//! key. Enable the `es256-assertion` feature and pass an `Es256AssertionProvider`
//! to `with_config_and_credential_provider`; the client asks it for a fresh
//! 60-second assertion on every request attempt and WebSocket connect. A runnable
//! version is `examples/asserted_client.rs`.
//!
//! ```rust,ignore
//! use allsource::{ClientConfig, Es256AssertionProvider, QueryClient};
//!
//! let provider = Es256AssertionProvider::from_pkcs8_pem(
//!     &std::fs::read("client-key.pem")?,
//!     "my-service",                 // client id: the assertion's iss
//!     "my-tenant",                  // tenant: the assertion's sub
//!     "registered-kid",             // RFC 7638 thumbprint returned at registration
//!     "https://api.all-source.xyz", // the gateway's ALLSOURCE_ASSERTION_AUDIENCE
//! )?;
//! let qs = QueryClient::with_config_and_credential_provider(
//!     ClientConfig::new("https://api.all-source.xyz", ""),
//!     provider,
//! )?;
//! ```
//!
//! ## Event Folding
//!
//! ```rust,no_run
//! use allsource::{Event, EventFolder, fold_events};
//!
//! #[derive(Default)]
//! struct UserState {
//!     email: Option<String>,
//!     name: Option<String>,
//!     active: bool,
//! }
//!
//! impl EventFolder for UserState {
//!     type State = Self;
//!
//!     fn apply(&mut self, event: &Event) -> bool {
//!         match event.event_type.as_str() {
//!             "user.created" => {
//!                 self.email = event.payload.get("email").and_then(|v| v.as_str()).map(String::from);
//!                 self.name = event.payload.get("name").and_then(|v| v.as_str()).map(String::from);
//!                 self.active = true;
//!                 true
//!             }
//!             "user.deactivated" => { self.active = false; true }
//!             _ => false,
//!         }
//!     }
//!
//!     fn finalize(self) -> Option<Self::State> {
//!         if self.email.is_some() { Some(self) } else { None }
//!     }
//! }
//! ```

#[cfg(feature = "es256-assertion")]
mod assertion;
mod circuit_breaker;
mod client;
mod credentials;
mod error;
mod fold;
mod latest;
mod normalize;
mod paginate;
mod projection_api;
#[cfg(feature = "projection-worker")]
pub mod projection_worker;
#[cfg(feature = "queue")]
pub mod queue;
mod read_id;
mod response_meta;
mod search;
mod signing;
mod streams;
mod types;
#[cfg(feature = "ws")]
mod ws;

#[cfg(feature = "es256-assertion")]
pub use assertion::{
    Es256AssertionProvider, RevokedClientKey, RotatedClientKey, SuccessorKey,
    ASSERTION_LIFETIME_SECS, ASSERTION_REFRESH_SECS, KEY_PROOF_HEADER,
};
pub use circuit_breaker::{CircuitBreaker, CircuitPermit, State as CircuitState};
pub use client::{ClientConfig, CoreClient, QueryClient, RetryConfig};
pub use credentials::CredentialProvider;
pub use error::Error;
pub use fold::{fold_events, EventFolder};
pub use latest::{
    Conditional, EntityState, EntityStateParams, FeedCursor, FeedPage, FeedParams,
    LatestManyPaginator, LatestRow, ReadModel, ReadModelCommit, ReadModelPage, ReadModelPageParams,
    SyncBatch, SyncChange, SyncOptions, ViewChange, ViewChanges, ViewChangesParams,
    ViewEntitiesPage, ViewEntitiesParams, ViewEntry, ViewInfo, ViewRow, ViewSummary, ViewSync,
};
pub use normalize::normalize_event_type;
pub use paginate::{EntityPaginator, EventPaginator, DEFAULT_PAGE_SIZE};
#[cfg(feature = "queue")]
pub use queue::{
    CompleteOptions, DismissOptions, Enqueued, ExtendOptions, FailOptions, Job, JobStream,
    ListOptions, NewItem, Queue, QueueOptions, QueuePage, QueueRow, SweepResult, WorkOptions,
};
pub use read_id::{InvalidReadId, ReadId};
pub use response_meta::{EventsQuery, ResponseMeta};
pub use search::{
    HybridSearchParams, SearchHit, SearchResult, SemanticSearchParams, DEFAULT_SEARCH_INDEX_WAIT,
};
pub use signing::{
    Approver, FileSignatureRequestParams, FiledSignatureRequest, ListSignatureRequestsParams,
    OnBehalfOf, SignatureRequest, SignatureRequestEvent, SignatureRequestPage, SigningApprover,
    SigningKey, SigningPrincipal,
};
pub use streams::{ListStreamsResponse, StreamInfo, StreamSort, StreamsParams, TenantStats};
pub use types::*;

#[cfg(feature = "ws")]
pub use ws::{EventStream, EventStreamClient, StreamItem, StreamMode, StreamedEvent};

#[cfg(feature = "projection-worker")]
pub use projection_worker::{
    ProjectionHandle, ProjectionWorker, ProjectionWorkerBuilder, WorkerState,
};

// Re-export for payload construction
pub use serde_json::{self, json, Value};
