//! Event search over a live [`EventStore`]: semantic search through
//! [`SemanticSearchUseCase`] and hybrid search through [`HybridSearchEngine`],
//! both fed from the store's ingest broadcast.
//!
//! Reads never index. [`EventSearch::catch_up`] does: it indexes the live
//! ingest of enrolled tenants, retries what an embedding outage left behind,
//! and backfills one tenant at a time from its own feed. Searches answer
//! [`EventSearchError::IndexBuilding`] until the tenant's backfill is done.

use super::{
    EmbeddedEvent, HybridSearchEngine, KeywordSearchEngine, SearchQuery, VectorSearchEngine,
    VectorSearchEngineConfig,
    backfill::{BackfillSource, restart_from_start},
    enrollment::{Enrollment, TenantSearchState, idle_from_env},
    hybrid_search_engine::SearchMode,
    remote_embedder::{EmbedFailure, StrikeLedger, StrikeOutcome, valid_embedding},
};
use crate::{
    application::{
        dto::QueryEventsRequest,
        services::{IndexEventRequest, VectorSearchConfig, VectorSearchService},
        use_cases::{SemanticSearchUseCase, SemanticSearchUseCaseRequest},
    },
    domain::{entities::Event, repositories::EventRepository, value_objects::EmbeddingVector},
    error::{AllSourceError, Result},
    infrastructure::{
        memory::ledger::{Owner, Tally},
        persistence::SystemMetadataStore,
        repositories::InMemoryVectorSearchRepository,
    },
    store::{EventStore, TenantHit, feed::FeedCursor},
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, broadcast};
use uuid::Uuid;

pub const MAX_SEARCH_LIMIT: usize = 100;
const OVER_FETCH: usize = 5;
const MAX_FETCH: usize = 1000;
/// Live events kept for retry per tenant; past it the tenant is paged again.
const MAX_RETRY_PER_TENANT: usize = 10_000;
/// Feed restarts one catch-up tolerates for a tenant before leaving it.
const MAX_BACKFILL_RESTARTS: usize = 3;

/// Turns text into the vector space events are indexed in.
pub trait QueryEmbedder: Send + Sync {
    fn embed(&self, text: &str) -> Result<Vec<f32>>;

    /// One embedding per input, in order. An embedder that can batch
    /// overrides this; the error is the first failure.
    fn embed_many(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        texts.iter().map(|text| self.embed(text)).collect()
    }
}

#[cfg(feature = "prime-vectors")]
impl QueryEmbedder for crate::prime::vectors::TextEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        crate::prime::vectors::TextEmbedder::embed(self, text)
            .map_err(|e| AllSourceError::InternalError(e.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventSearchError {
    /// The index is not ready for this tenant, or the expected embedder is not
    /// installed yet: retry shortly.
    IndexBuilding(String),
    /// The index has no room to enroll the tenant.
    Capacity(String),
    /// No embedder, no search engine, or the embedder failed on the query.
    Unavailable(String),
    InvalidInput(String),
    TenantMismatch(String),
    Internal(String),
}

impl EventSearchError {
    /// The wire code SDKs branch on (ADR-023 section 4).
    pub fn code(&self) -> &'static str {
        match self {
            Self::IndexBuilding(_) => "index_building",
            Self::Capacity(_) => "search_capacity",
            Self::Unavailable(_) => "search_unavailable",
            Self::InvalidInput(_) => "invalid_input",
            Self::TenantMismatch(_) => "tenant_mismatch",
            Self::Internal(_) => "internal",
        }
    }
}

impl std::fmt::Display for EventSearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexBuilding(m)
            | Self::Capacity(m)
            | Self::Unavailable(m)
            | Self::InvalidInput(m)
            | Self::TenantMismatch(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl From<AllSourceError> for EventSearchError {
    fn from(err: AllSourceError) -> Self {
        match err {
            AllSourceError::InvalidInput(m) | AllSourceError::InvalidQuery(m) => {
                Self::InvalidInput(m)
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SemanticSearchParams {
    pub query: String,
    pub limit: Option<usize>,
    pub event_type: Option<String>,
    pub min_similarity: Option<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct HybridSearchParams {
    pub query: String,
    pub limit: Option<usize>,
    pub event_type: Option<String>,
    pub entity_id: Option<String>,
    pub semantic_weight: Option<f32>,
    pub keyword_weight: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventSearchHit {
    pub event_id: Uuid,
    pub score: f32,
    pub semantic_score: Option<f32>,
    pub keyword_score: Option<f32>,
    pub event_type: String,
    pub entity_id: String,
    pub timestamp: DateTime<Utc>,
    /// The event's own payload, so a caller needs no second read.
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HybridResults {
    pub hits: Vec<EventSearchHit>,
    /// No embedder is configured, so only keyword scores ranked the hits.
    pub keyword_only: bool,
}

struct IndexerState {
    events: broadcast::Receiver<Arc<Event>>,
    indexed: HashSet<Uuid>,
    /// Third-strike event ids per tenant, never retried while the tenant stays
    /// enrolled; unenroll drops them so a re-enrolled tenant tries them again.
    skipped: HashMap<String, HashSet<Uuid>>,
    /// Live and backfilled events an outage or a refused input left
    /// unindexed, per tenant. Drained on every catch-up outside a pause.
    retry: HashMap<String, Vec<Arc<Event>>>,
    strikes: StrikeLedger,
    /// The tenant being backfilled and where its feed is up to.
    backfill: Option<(String, Option<FeedCursor>)>,
    /// Tenants whose feed is done but whose retry set is not empty yet.
    finishing: HashSet<String>,
    /// Ready tenants to page again after the broadcast lagged; they keep
    /// answering from their existing entries meanwhile.
    rebackfill: VecDeque<String>,
    /// Each enrolled tenant's indexed ids and the bytes charged for them.
    tenants: HashMap<String, TenantIndex>,
}

#[derive(Default)]
struct TenantIndex {
    /// Each indexed id and the bytes it was charged.
    ids: HashMap<Uuid, u64>,
    bytes: u64,
}

pub const MAX_TENANT_BYTES_ENV: &str = "ALLSOURCE_SEARCH_MAX_TENANT_BYTES";
pub const MAX_BYTES_ENV: &str = "ALLSOURCE_SEARCH_MAX_BYTES";
pub const DEFAULT_MAX_TENANT_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024 * 1024;

fn bytes_from_env(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|b| *b > 0)
        .unwrap_or(default)
}

/// What one indexed event costs: the event the hybrid index keeps a payload
/// copy of, both copies of its embedding (vector repository and hybrid
/// engine), the extracted source text, and its id in the indexed sets.
/// Scaled by [`CHARGE_OVERHEAD`] for what the sum misses: keyword token
/// data, map slots and allocator slack.
fn charge_for(event: &Event, embedding: Option<&Vec<f32>>) -> u64 {
    let embedded = embedding.map_or(0, |values| {
        let text = VectorSearchEngine::extract_text_from_payload(event.payload());
        2 * (values.len() * size_of::<f32>()) as u64 + text.len() as u64
    });
    let counted = event.resident_bytes() + embedded + 2 * size_of::<Uuid>() as u64;
    counted * CHARGE_OVERHEAD.0 / CHARGE_OVERHEAD.1
}

/// RSS growth over the counted bytes, measured by
/// `caps_measure_bytes_per_thousand_notes`: 6.13 MiB of RSS for 4.15 MB
/// counted per 1,000 note events (2026-12-15).
const CHARGE_OVERHEAD: (u64, u64) = (3, 2);

pub struct EventSearch {
    store: Arc<EventStore>,
    source: Arc<dyn BackfillSource>,
    embedder: OnceLock<Arc<dyn QueryEmbedder>>,
    /// An endpoint is configured, so search waits for its embedder instead of
    /// answering keyword-only.
    embedder_expected: AtomicBool,
    vector_service: Arc<VectorSearchService>,
    semantic: SemanticSearchUseCase,
    hybrid: HybridSearchEngine,
    indexer: Mutex<IndexerState>,
    ready: AtomicBool,
    enrollment: Enrollment,
    /// Indexed ids, the event payloads the keyword and hybrid indexes keep, and
    /// the embeddings: charged to `search` as they are added.
    charged: Tally,
    /// Bytes charged for all tenants; changed only under the indexer lock.
    total_bytes: AtomicU64,
    max_tenant_bytes: AtomicU64,
    max_bytes: AtomicU64,
    metrics: Arc<crate::infrastructure::observability::metrics::MetricsRegistry>,
}

impl EventSearch {
    /// Subscribes to the store's ingest broadcast immediately, so nothing
    /// ingested between now and the first catch-up is missed.
    pub fn new(store: Arc<EventStore>) -> Result<Arc<Self>> {
        Self::with_enrollment(store, Enrollment::in_memory())
    }

    /// Folds the enrolled tenants from the system store, every one `cold`.
    pub fn boot(
        store: Arc<EventStore>,
        system: Option<Arc<SystemMetadataStore>>,
    ) -> Result<Arc<Self>> {
        Self::with_enrollment(store, Enrollment::boot(system, Utc::now(), idle_from_env()))
    }

    pub fn with_enrollment(store: Arc<EventStore>, enrollment: Enrollment) -> Result<Arc<Self>> {
        let source: Arc<dyn BackfillSource> = Arc::clone(&store) as Arc<dyn BackfillSource>;
        Self::with_backfill_source(store, enrollment, source)
    }

    pub fn with_backfill_source(
        store: Arc<EventStore>,
        enrollment: Enrollment,
        source: Arc<dyn BackfillSource>,
    ) -> Result<Arc<Self>> {
        let vector_service = Arc::new(
            VectorSearchService::new(Arc::new(InMemoryVectorSearchRepository::new())).with_config(
                VectorSearchConfig {
                    max_k: MAX_FETCH,
                    ..VectorSearchConfig::default()
                },
            ),
        );
        let event_repository: Arc<dyn EventRepository> =
            Arc::new(StoreEventRepository(Arc::clone(&store)));
        let semantic = SemanticSearchUseCase::new(Arc::clone(&vector_service), event_repository);
        let hybrid = HybridSearchEngine::new(
            Arc::new(VectorSearchEngine::with_external_embeddings(
                VectorSearchEngineConfig::default(),
            )),
            Arc::new(KeywordSearchEngine::new()?),
        );
        let events = store.subscribe_events();
        // The store owns the registry Core exports only in server builds;
        // embedded builds count into a private one.
        #[cfg(feature = "server")]
        let metrics = store.metrics();
        #[cfg(not(feature = "server"))]
        let metrics = crate::infrastructure::observability::metrics::MetricsRegistry::new();
        Ok(Arc::new(Self {
            store,
            source,
            embedder: OnceLock::new(),
            embedder_expected: AtomicBool::new(false),
            vector_service,
            semantic,
            hybrid,
            indexer: Mutex::new(IndexerState {
                events,
                indexed: HashSet::new(),
                skipped: HashMap::new(),
                retry: HashMap::new(),
                strikes: StrikeLedger::default(),
                backfill: None,
                finishing: HashSet::new(),
                rebackfill: VecDeque::new(),
                tenants: HashMap::new(),
            }),
            ready: AtomicBool::new(false),
            enrollment,
            charged: Tally::new(Owner::Search),
            total_bytes: AtomicU64::new(0),
            max_tenant_bytes: AtomicU64::new(bytes_from_env(
                MAX_TENANT_BYTES_ENV,
                DEFAULT_MAX_TENANT_BYTES,
            )),
            max_bytes: AtomicU64::new(bytes_from_env(MAX_BYTES_ENV, DEFAULT_MAX_BYTES)),
            metrics,
        }))
    }

    /// A second embedder is ignored: the index must stay in one vector space.
    pub fn set_embedder(&self, embedder: Arc<dyn QueryEmbedder>) {
        if self.embedder.set(embedder).is_err() {
            tracing::warn!("event search embedder installed twice; keeping the first");
        }
    }

    /// Until the embedder is installed, searches answer `index_building`
    /// rather than `search_unavailable` or keyword-only.
    pub fn expect_embedder(&self) {
        self.embedder_expected.store(true, Ordering::Release);
    }

    /// The expected embedder will not arrive: answer keyword-only again.
    pub fn stop_expecting_embedder(&self) {
        self.embedder_expected.store(false, Ordering::Release);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn enrollment(&self) -> &Enrollment {
        &self.enrollment
    }

    /// Admits a search by `tenant_id`, enrolling it on its first search. A
    /// tenant whose index is not built answers `index_building`. Writes to the
    /// system WAL: call it off the async workers.
    /// Returns whether answers are partial: the tenant is capped.
    pub fn admit(&self, tenant_id: &str) -> std::result::Result<bool, EventSearchError> {
        // VERIFY(search_capacity): a new tenant enrolls only while its whole
        // share still fits under the total cap.
        let room = || {
            self.total_bytes.load(Ordering::Acquire) + self.max_tenant_bytes.load(Ordering::Acquire)
                <= self.max_bytes.load(Ordering::Acquire)
        };
        let state = self
            .enrollment
            .admit_within(tenant_id, Utc::now(), room)
            .map_err(|e| {
                EventSearchError::Unavailable(format!(
                    "event search could not enroll the tenant: {e}"
                ))
            })?;
        let Some(state) = state else {
            tracing::warn!(
                "event search refused to enroll {tenant_id}: {} of {} bytes in use",
                self.total_bytes.load(Ordering::Acquire),
                self.max_bytes.load(Ordering::Acquire)
            );
            return Err(EventSearchError::Capacity(
                "event search has no room to index another tenant".to_string(),
            ));
        };
        match state {
            TenantSearchState::Ready => Ok(false),
            TenantSearchState::Capped => Ok(true),
            TenantSearchState::Cold | TenantSearchState::Backfilling => {
                Err(EventSearchError::IndexBuilding(
                    "event search is indexing this tenant's events; retry shortly".to_string(),
                ))
            }
        }
    }

    /// Events of `tenant_id` skipped after their third refused embedding.
    pub async fn skipped(&self, tenant_id: &str) -> u64 {
        self.indexer.lock().await.strikes.skipped(tenant_id)
    }

    pub async fn indexed_len(&self) -> usize {
        self.indexer.lock().await.indexed.len()
    }

    pub async fn set_outage_pause(&self, pause: Duration) {
        self.indexer.lock().await.strikes.set_pause(pause);
    }

    /// Returns whether the tenant was enrolled. Writes to the system WAL: call
    /// it off the async workers.
    pub fn unenroll(&self, tenant_id: &str) -> std::result::Result<bool, EventSearchError> {
        let enrolled = self
            .enrollment
            .unenroll(tenant_id, Utc::now())
            .map_err(|e| EventSearchError::Unavailable(format!("could not unenroll: {e}")))?;
        // `futures`' executor, not Tokio's: this runs on a blocking thread.
        futures::executor::block_on(self.purge(tenant_id))?;
        Ok(enrolled)
    }

    /// Drops the tenant's entries from every index and frees its bytes, then
    /// lets capped tenants that fit again resume.
    async fn purge(&self, tenant_id: &str) -> std::result::Result<(), EventSearchError> {
        let mut state = self.indexer.lock().await;
        // The in-memory bookkeeping below runs even when a delete fails, so a
        // failed purge still frees the bytes and never leaves a re-enrolled
        // tenant ready on half-deleted entries; the error is returned last.
        let mut deleted = Ok(());
        if let Some(index) = state.tenants.remove(tenant_id) {
            for id in index.ids.keys() {
                state.indexed.remove(id);
            }
            let ids: HashSet<Uuid> = index.ids.into_keys().collect();
            deleted = self.delete_entries(tenant_id, &ids).await;
            self.total_bytes.fetch_sub(index.bytes, Ordering::AcqRel);
            self.charged.sub(index.bytes);
        }
        state.retry.remove(tenant_id);
        state.skipped.remove(tenant_id);
        state.strikes.forget_tenant(tenant_id);
        state.finishing.remove(tenant_id);
        if state.backfill.as_ref().is_some_and(|(t, _)| t == tenant_id) {
            state.backfill = None;
        }
        // Re-enrolled between unenroll and this purge: its entries are gone,
        // so it must not stay ready on them.
        self.enrollment.promote(
            &[tenant_id.to_string()],
            TenantSearchState::Ready,
            TenantSearchState::Backfilling,
        );
        if self.enrollment.indexes(tenant_id) {
            self.repage(&mut state, tenant_id.to_string());
        }
        let _ = self
            .metrics
            .search()
            .tenant_capped
            .remove_label_values(&[tenant_id]);
        self.reevaluate_capped(&mut state);
        deleted
    }

    async fn delete_entries(
        &self,
        tenant_id: &str,
        ids: &HashSet<Uuid>,
    ) -> std::result::Result<(), EventSearchError> {
        self.hybrid.delete_tenant(tenant_id, ids)?;
        self.hybrid.commit()?;
        self.vector_service
            .delete_tenant_embeddings(tenant_id)
            .await?;
        Ok(())
    }

    /// Changes the caps and lets capped tenants that fit again resume.
    pub async fn set_caps(&self, max_tenant_bytes: u64, max_bytes: u64) {
        let mut state = self.indexer.lock().await;
        self.max_tenant_bytes
            .store(max_tenant_bytes, Ordering::Release);
        self.max_bytes.store(max_bytes, Ordering::Release);
        self.reevaluate_capped(&mut state);
    }

    /// Bytes charged for `tenant_id`'s indexed events.
    pub async fn tenant_bytes(&self, tenant_id: &str) -> u64 {
        self.indexer
            .lock()
            .await
            .tenants
            .get(tenant_id)
            .map_or(0, |t| t.bytes)
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Acquire)
    }

    /// Called under the indexer lock. A tenant that fits again is paged from
    /// the start: events turned away at its cap are in no queue.
    fn reevaluate_capped(&self, state: &mut IndexerState) {
        let total = self.total_bytes.load(Ordering::Acquire);
        self.metrics.search().bytes.set(total as i64);
        for tenant in self.enrollment.in_state(TenantSearchState::Capped) {
            let bytes = state.tenants.get(&tenant).map_or(0, |t| t.bytes);
            if bytes < self.max_tenant_bytes.load(Ordering::Acquire)
                && total < self.max_bytes.load(Ordering::Acquire)
            {
                self.enrollment.promote(
                    std::slice::from_ref(&tenant),
                    TenantSearchState::Capped,
                    TenantSearchState::Backfilling,
                );
                self.metrics
                    .search()
                    .tenant_capped
                    .with_label_values(&[&tenant])
                    .set(0);
                tracing::info!("event search tenant {tenant} fits again; backfilling");
                self.repage(state, tenant);
            }
        }
    }

    /// Stops indexing `tenant_id`: its searches answer from what is indexed.
    fn cap(&self, tenant_id: &str, tenant_bytes: u64, total: u64) {
        if self.enrollment.cap(tenant_id) {
            tracing::warn!(
                "event search capped tenant {tenant_id} at {tenant_bytes} bytes \
                 ({total} of {} in the index)",
                self.max_bytes.load(Ordering::Acquire)
            );
            self.metrics
                .search()
                .tenant_capped
                .with_label_values(&[tenant_id])
                .set(1);
        }
    }

    /// Indexes the live ingest of enrolled tenants, retries what an outage or
    /// a refused input left unindexed, then backfills tenants one at a time.
    /// Returns how many events were newly indexed. Without an embedder only
    /// the keyword index is built, so hybrid search answers keyword-only and
    /// semantic search stays unavailable.
    pub async fn catch_up(&self) -> std::result::Result<usize, EventSearchError> {
        let embedder = self.embedder.get().cloned();
        // Nothing enters the index without its embedding. The receiver lags
        // meanwhile; enrolled tenants are still backfilling, and backfill pages
        // their history once the embedder arrives.
        if embedder.is_none() && self.embedder_expected.load(Ordering::Acquire) {
            return Ok(0);
        }
        let mut indexed = self.index_live(embedder.as_ref()).await?;
        indexed += self.backfill(embedder.as_ref()).await?;
        self.ready.store(true, Ordering::Release);
        Ok(indexed)
    }

    async fn index_live(
        &self,
        embedder: Option<&Arc<dyn QueryEmbedder>>,
    ) -> std::result::Result<usize, EventSearchError> {
        let mut state = self.indexer.lock().await;
        // Drained even during an outage pause, so the pause never forces a lag.
        loop {
            match state.events.try_recv() {
                Ok(event) if event.event_type_str() == crate::store::feed::MODEL_EVENT => {}
                // VERIFY(tenant_enrolled): an unenrolled tenant's text is never
                // held, let alone sent.
                Ok(event) if self.enrollment.indexes(event.tenant_id_str()) => {
                    let tenant = event.tenant_id_str().to_string();
                    state.retry.entry(tenant).or_default().push(event);
                }
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                    tracing::warn!(
                        "event search missed {missed} ingest notifications; paging indexed tenants again"
                    );
                    let mut tenants = self.enrollment.in_state(TenantSearchState::Ready);
                    tenants.extend(self.enrollment.in_state(TenantSearchState::Backfilling));
                    for tenant in tenants {
                        self.repage(&mut state, tenant);
                    }
                }
                Err(_) => break,
            }
        }
        let overflowing: Vec<String> = state
            .retry
            .iter()
            .filter(|(_, events)| events.len() > MAX_RETRY_PER_TENANT)
            .map(|(tenant, _)| tenant.clone())
            .collect();
        for tenant in overflowing {
            state.retry.remove(&tenant);
            tracing::warn!("event search retry set of {tenant} overflowed; paging it again");
            self.repage(&mut state, tenant);
        }
        if state.strikes.is_paused(Instant::now()) {
            return Ok(0);
        }
        let pending: Vec<Arc<Event>> = std::mem::take(&mut state.retry)
            .into_values()
            .flatten()
            .collect();
        let tenants: HashSet<String> = pending
            .iter()
            .map(|e| e.tenant_id_str().to_string())
            .collect();
        let indexed = self.index(&mut state, embedder, pending).await;
        if indexed.is_err() {
            // The batch left the retry set: page its tenants again.
            for tenant in tenants {
                self.repage(&mut state, tenant);
            }
        }
        indexed
    }

    /// Pages tenants' feeds, one tenant at a time. The indexer lock is held
    /// only while a page is inserted, so live ingest keeps being indexed
    /// between pages.
    async fn backfill(
        &self,
        embedder: Option<&Arc<dyn QueryEmbedder>>,
    ) -> std::result::Result<usize, EventSearchError> {
        let mut total = 0;
        let mut restarts = 0;
        loop {
            let (tenant, cursor) = {
                let mut state = self.indexer.lock().await;
                if state.strikes.is_paused(Instant::now()) {
                    return Ok(total);
                }
                self.promote_finished(&mut state);
                if state.backfill.is_none() {
                    state.backfill = self.next_backfill(&mut state).map(|t| (t, None));
                }
                match state.backfill.clone() {
                    Some(job) => job,
                    None => return Ok(total),
                }
            };

            if cursor.is_none() {
                let source = Arc::clone(&self.source);
                let loading = tenant.clone();
                let loaded = tokio::task::spawn_blocking(move || source.load(&loading))
                    .await
                    .map_err(|e| {
                        EventSearchError::Internal(format!("backfill task failed: {e}"))
                    })?;
                if let Err(e) = loaded {
                    tracing::warn!("event search could not load {tenant} for backfill: {e}");
                    return Ok(total);
                }
            }

            let source = Arc::clone(&self.source);
            let paging = tenant.clone();
            let page = tokio::task::spawn_blocking(move || source.page(&paging, cursor))
                .await
                .map_err(|e| EventSearchError::Internal(format!("backfill task failed: {e}")))?;
            let restart = match &page {
                Err(e) => restart_from_start(e),
                Ok(page) => cursor.is_some_and(|c| c.epoch != page.cursor.epoch),
            };
            if restart {
                restarts += 1;
                let mut state = self.indexer.lock().await;
                state.backfill = Some((tenant.clone(), None));
                if restarts > MAX_BACKFILL_RESTARTS {
                    tracing::warn!(
                        "event search backfill of {tenant} keeps restarting; retrying later"
                    );
                    return Ok(total);
                }
                continue;
            }
            let page = match page {
                Ok(page) => page,
                Err(e) => {
                    tracing::warn!("event search backfill of {tenant} failed: {e}; retrying later");
                    return Ok(total);
                }
            };

            let mut state = self.indexer.lock().await;
            // The page was read without the lock: a purge, cap change or
            // re-enrollment meanwhile replaced this job, and its cursor no
            // longer says where the tenant's paging stands.
            if state.backfill.as_ref() != Some(&(tenant.clone(), cursor)) {
                continue;
            }
            if !self.enrollment.indexes(&tenant) {
                state.backfill = None;
                continue;
            }
            let events = page.events.into_iter().map(Arc::new).collect();
            total += self.index(&mut state, embedder, events).await?;
            if page.caught_up {
                state.backfill = None;
                state.finishing.insert(tenant);
                self.promote_finished(&mut state);
            } else {
                state.backfill = Some((tenant, Some(page.cursor)));
            }
        }
    }

    /// Holds the invariant every drop of queued events must keep: a tenant
    /// becomes ready only after each event handed to the indexer for it is
    /// indexed, counted as skipped, or paged again. Paging restarts from the
    /// start of the tenant's feed; ids already indexed are not embedded twice.
    fn repage(&self, state: &mut IndexerState, tenant: String) {
        // A finishing tenant is Backfilling and not finishing again, so
        // next_backfill pages it from the start.
        state.finishing.remove(&tenant);
        if state.backfill.as_ref().is_some_and(|(t, _)| *t == tenant) {
            state.backfill = Some((tenant, None));
        } else if self.enrollment.state(&tenant) == Some(TenantSearchState::Ready) {
            queue_rebackfill(state, tenant);
        }
    }

    fn next_backfill(&self, state: &mut IndexerState) -> Option<String> {
        let mut backfilling = self.enrollment.in_state(TenantSearchState::Backfilling);
        backfilling.retain(|t| !state.finishing.contains(t));
        backfilling.sort();
        if let Some(tenant) = backfilling.into_iter().next() {
            return Some(tenant);
        }
        while let Some(tenant) = state.rebackfill.pop_front() {
            if self.enrollment.indexes(&tenant) {
                return Some(tenant);
            }
        }
        None
    }

    /// A tenant is ready once its feed is paged and nothing of it waits for a
    /// retry.
    fn promote_finished(&self, state: &mut IndexerState) {
        let done: Vec<String> = state
            .finishing
            .iter()
            .filter(|t| state.retry.get(*t).is_none_or(Vec::is_empty))
            .cloned()
            .collect();
        for tenant in done {
            state.finishing.remove(&tenant);
            self.enrollment.promote(
                std::slice::from_ref(&tenant),
                TenantSearchState::Backfilling,
                TenantSearchState::Ready,
            );
        }
    }

    /// Blocks on the query embedding: run it on a blocking thread. The vector
    /// lookup is driven by `futures`' executor, not Tokio's, so an embedder
    /// that bridges to Tokio with `Handle::block_on` stays legal inside it.
    pub fn semantic(
        &self,
        tenant_id: &str,
        params: &SemanticSearchParams,
    ) -> std::result::Result<Vec<EventSearchHit>, EventSearchError> {
        let limit = validate_limit(params.limit)?;
        let query = validate_query(&params.query)?;
        if let Some(min) = params.min_similarity
            && !(min.is_finite() && (-1.0..=1.0).contains(&min))
        {
            return Err(EventSearchError::InvalidInput(
                "min_similarity must be a number between -1 and 1".to_string(),
            ));
        }
        let embedding = self.embed_query(query)?;
        let fetch = if params.event_type.is_some() {
            (limit * OVER_FETCH).min(MAX_FETCH)
        } else {
            limit
        };

        let response =
            futures::executor::block_on(self.semantic.execute(SemanticSearchUseCaseRequest {
                query_embedding: Some(embedding),
                k: Some(fetch),
                tenant_id: Some(tenant_id.to_string()),
                event_type: params.event_type.clone(),
                min_similarity: params.min_similarity,
                ..SemanticSearchUseCaseRequest::default()
            }))?;

        let ids: Vec<Uuid> = response.results.iter().map(|r| r.event_id).collect();
        let events = self.resolve(tenant_id, &ids)?;
        let mut hits = Vec::with_capacity(limit);
        for (result, event) in response.results.iter().zip(events) {
            let Some(event) = event else {
                continue;
            };
            if params
                .event_type
                .as_deref()
                .is_some_and(|t| t != event.event_type_str())
            {
                continue;
            }
            hits.push(hit(&event, result.score, None, None));
            if hits.len() == limit {
                break;
            }
        }
        Ok(hits)
    }

    /// Blocks on the query embedding: run it on a blocking thread.
    pub fn hybrid(
        &self,
        tenant_id: &str,
        params: HybridSearchParams,
    ) -> std::result::Result<HybridResults, EventSearchError> {
        let limit = validate_limit(params.limit)?;
        let query = validate_query(&params.query)?;
        for (name, weight) in [
            ("semantic_weight", params.semantic_weight),
            ("keyword_weight", params.keyword_weight),
        ] {
            if let Some(w) = weight
                && !(w.is_finite() && w >= 0.0)
            {
                return Err(EventSearchError::InvalidInput(format!(
                    "{name} must be a non-negative number"
                )));
            }
        }
        let mut search = SearchQuery::new(query)
            .with_limit(limit)
            .with_tenant(tenant_id)
            .with_weights(params.semantic_weight, params.keyword_weight);
        let keyword_only =
            self.embedder.get().is_none() && !self.embedder_expected.load(Ordering::Acquire);
        if keyword_only {
            self.require_ready()?;
            search = search.with_mode(SearchMode::KeywordOnly);
        } else {
            search = search.with_query_embedding(self.embed_query(query)?);
        }
        if let Some(event_type) = params.event_type {
            search = search.with_event_type(event_type);
        }
        if let Some(entity_id) = params.entity_id {
            search = search.with_entity_id(entity_id);
        }

        let results = self.hybrid.search(&search)?;
        let ids: Vec<Uuid> = results.iter().map(|r| r.event_id).collect();
        let events = self.resolve(tenant_id, &ids)?;
        let mut hits = Vec::new();
        for (result, event) in results.iter().zip(events) {
            if let Some(event) = event {
                hits.push(hit(
                    &event,
                    result.score,
                    result.semantic_score,
                    result.keyword_score,
                ));
            }
        }
        Ok(HybridResults { hits, keyword_only })
    }

    fn embedder(&self) -> std::result::Result<Arc<dyn QueryEmbedder>, EventSearchError> {
        if let Some(embedder) = self.embedder.get() {
            return Ok(Arc::clone(embedder));
        }
        if self.embedder_expected.load(Ordering::Acquire) {
            return Err(EventSearchError::IndexBuilding(
                "event search is waiting for its embedding service; retry shortly".to_string(),
            ));
        }
        Err(EventSearchError::Unavailable(
            "event search is unavailable: no embedding model is loaded in this Core".to_string(),
        ))
    }

    fn require_ready(&self) -> std::result::Result<(), EventSearchError> {
        if self.is_ready() {
            Ok(())
        } else {
            Err(EventSearchError::IndexBuilding(
                "event search index is still being built; retry shortly".to_string(),
            ))
        }
    }

    /// Every refusal is decided before the query text is sent to the embedder.
    fn embed_query(&self, query: &str) -> std::result::Result<Vec<f32>, EventSearchError> {
        let embedder = self.embedder()?;
        self.require_ready()?;
        let values = embedder.embed(query).map_err(|e| {
            EventSearchError::Unavailable(format!("could not embed the search query: {e}"))
        })?;
        if !valid_embedding(&values) {
            return Err(EventSearchError::Unavailable(format!(
                "the search query embedding has {} values, not a valid embedding",
                values.len()
            )));
        }
        Ok(values)
    }

    /// Hydrates the tenant's history, then resolves each id against the
    /// store's own copy: a hit is returned only when the store holds the event
    /// under the caller's tenant. Sync Parquet I/O: run on a blocking thread.
    fn resolve(
        &self,
        tenant_id: &str,
        ids: &[Uuid],
    ) -> std::result::Result<Vec<Option<Event>>, EventSearchError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // A failed hydration answers 503 and purges nothing: absence proves
        // nothing about an event the store could not load.
        self.store.ensure_tenant_loaded(tenant_id).map_err(|e| {
            EventSearchError::Unavailable(format!(
                "event search could not load this tenant's events: {e}"
            ))
        })?;
        let (found, complete) = self.store.resolve_for_tenant(tenant_id, ids);
        let metrics = self.metrics.search();
        let mut stale = Vec::new();
        let events = ids
            .iter()
            .zip(found)
            .map(|(id, found)| match found {
                TenantHit::Resident(event) => Some(*event),
                TenantHit::OtherTenant => {
                    metrics.cross_tenant_drops_total.inc();
                    tracing::error!(
                        event_id = %id,
                        tenant_id,
                        "event search dropped a hit the store holds under another tenant"
                    );
                    None
                }
                TenantHit::Absent => {
                    // VERIFY(event_trimmed): the tenant's whole history was
                    // resident, eviction held off, for the lookup; anything
                    // else drops the hit and keeps the entry.
                    metrics.stale_drops_total.inc();
                    if complete {
                        stale.push(*id);
                    }
                    None
                }
            })
            .collect();
        if !stale.is_empty() {
            // `futures`' executor, not Tokio's: this runs on a blocking thread.
            futures::executor::block_on(self.purge_events(tenant_id, &stale))?;
        }
        Ok(events)
    }

    /// Drops events gone from the store from every index and frees their bytes.
    async fn purge_events(
        &self,
        tenant_id: &str,
        ids: &[Uuid],
    ) -> std::result::Result<(), EventSearchError> {
        let mut state = self.indexer.lock().await;
        let mut freed = 0;
        for id in ids {
            state.indexed.remove(id);
            if let Some(index) = state.tenants.get_mut(tenant_id)
                && let Some(cost) = index.ids.remove(id)
            {
                index.bytes -= cost;
                freed += cost;
            }
        }
        // The total moves with the tenant bytes above, before any delete can
        // fail: a failed delete leaves an orphan entry, never orphan bytes.
        self.total_bytes.fetch_sub(freed, Ordering::AcqRel);
        self.charged.sub(freed);
        self.metrics
            .search()
            .bytes
            .set(self.total_bytes.load(Ordering::Acquire) as i64);
        for id in ids {
            self.hybrid.delete_event(*id)?;
            self.vector_service.delete_embedding(*id).await?;
        }
        // The tantivy keyword index runs without auto-commit: deletes stay
        // visible to searches until committed.
        self.hybrid.commit()?;
        tracing::info!(
            "event search purged {} entries of {tenant_id} whose events left the store",
            ids.len()
        );
        Ok(())
    }

    /// Indexes `events` that are new, of an indexed tenant and not skipped.
    /// An event whose embedding failed goes to the retry set, or is skipped on
    /// its third refusal.
    async fn index(
        &self,
        state: &mut IndexerState,
        embedder: Option<&Arc<dyn QueryEmbedder>>,
        events: Vec<Arc<Event>>,
    ) -> std::result::Result<usize, EventSearchError> {
        // An event waiting in the retry set is tried only by the retry path,
        // so one catch-up never charges it two strikes.
        let mut seen: HashSet<Uuid> = state.retry.values().flatten().map(|e| e.id()).collect();
        let fresh: Vec<Arc<Event>> = events
            .into_iter()
            .filter(|e| {
                !state.indexed.contains(&e.id())
                    && !state
                        .skipped
                        .get(e.tenant_id_str())
                        .is_some_and(|ids| ids.contains(&e.id()))
            })
            // VERIFY(tenant_enrolled): before any text reaches the embedder.
            .filter(|e| self.enrollment.indexes(e.tenant_id_str()))
            .filter(|e| seen.insert(e.id()))
            .collect();
        if fresh.is_empty() {
            return Ok(0);
        }

        let outcomes: Vec<std::result::Result<Option<Vec<f32>>, EmbedFailure>> = match embedder {
            Some(embedder) => self.embed_events(embedder, &fresh).await?,
            None => vec![Ok(None); fresh.len()],
        };

        let now = Instant::now();
        let mut embedded = Vec::with_capacity(fresh.len());
        for (event, outcome) in fresh.into_iter().zip(outcomes) {
            match outcome {
                Ok(embedding) => {
                    state.strikes.record_success(event.id());
                    embedded.push((event, embedding));
                }
                Err(failure) => {
                    let tenant = event.tenant_id_str().to_string();
                    match state
                        .strikes
                        .record_failure(event.id(), &tenant, failure, now)
                    {
                        StrikeOutcome::Retry => state.retry.entry(tenant).or_default().push(event),
                        StrikeOutcome::Skipped => {
                            tracing::warn!(
                                "event search skipped event {} of {tenant} after {} refused embeddings",
                                event.id(),
                                super::remote_embedder::MAX_STRIKES
                            );
                            state.skipped.entry(tenant).or_default().insert(event.id());
                        }
                    }
                }
            }
        }
        // VERIFY(search_capacity): an insert that would take the tenant over
        // its share, or the index over the total, is refused and caps the
        // tenant, so the total never exceeds the cap.
        let max_tenant = self.max_tenant_bytes.load(Ordering::Acquire);
        let max_total = self.max_bytes.load(Ordering::Acquire);
        let mut total = self.total_bytes.load(Ordering::Acquire);
        let mut accepted = Vec::with_capacity(embedded.len());
        for (event, embedding) in embedded {
            let tenant = event.tenant_id_str();
            if !self.enrollment.indexes(tenant) {
                continue;
            }
            let cost = charge_for(&event, embedding.as_ref());
            let tenant_bytes = state.tenants.get(tenant).map_or(0, |t| t.bytes);
            if tenant_bytes + cost > max_tenant || total + cost > max_total {
                self.cap(tenant, tenant_bytes, total);
                continue;
            }
            total += cost;
            let index = state.tenants.entry(tenant.to_string()).or_default();
            index.bytes += cost;
            index.ids.insert(event.id(), cost);
            accepted.push((event, embedding, cost));
        }
        self.total_bytes.store(total, Ordering::Release);
        self.metrics.search().bytes.set(total as i64);
        if accepted.is_empty() {
            return Ok(0);
        }

        if let Err(e) = self.insert(&accepted).await {
            // None of the batch counts as indexed, so none of it stays
            // charged: whoever pages it again charges it once.
            let mut refunded = 0;
            for (event, _, cost) in &accepted {
                if let Some(index) = state.tenants.get_mut(event.tenant_id_str())
                    && index.ids.remove(&event.id()).is_some()
                {
                    index.bytes -= cost;
                    refunded += cost;
                }
            }
            self.total_bytes.fetch_sub(refunded, Ordering::AcqRel);
            // A tenant capped by this batch's charge may fit again.
            self.reevaluate_capped(state);
            return Err(e);
        }
        let charge: u64 = accepted.iter().map(|(_, _, cost)| cost).sum();
        self.charged.add(charge);
        state
            .indexed
            .extend(accepted.iter().map(|(e, _, _)| e.id()));
        Ok(accepted.len())
    }

    async fn insert(
        &self,
        accepted: &[(Arc<Event>, Option<Vec<f32>>, u64)],
    ) -> std::result::Result<(), EventSearchError> {
        let mut documents = Vec::with_capacity(accepted.len());
        for (event, embedding, _) in accepted {
            if let Some(values) = embedding {
                let source_text = VectorSearchEngine::extract_text_from_payload(event.payload());
                self.vector_service
                    .index_event(IndexEventRequest {
                        event_id: event.id(),
                        tenant_id: event.tenant_id_str().to_string(),
                        embedding: EmbeddingVector::new(values.clone())?,
                        source_text: Some(source_text),
                    })
                    .await?;
            }
            documents.push(EmbeddedEvent {
                event_id: event.id(),
                tenant_id: event.tenant_id_str().to_string(),
                event_type: event.event_type_str().to_string(),
                entity_id: Some(event.entity_id_str().to_string()),
                payload: event.payload().clone(),
                timestamp: event.timestamp(),
                embedding: embedding.clone(),
            });
        }
        self.hybrid.index_embedded(documents)?;
        Ok(())
    }

    /// One outcome per event: `None` for an event with no text, the
    /// embedding when it is valid, otherwise how it failed. A refused batch is
    /// retried one input at a time so one bad input does not hold back the
    /// rest; an outage fails every input not yet embedded.
    async fn embed_events(
        &self,
        embedder: &Arc<dyn QueryEmbedder>,
        events: &[Arc<Event>],
    ) -> std::result::Result<
        Vec<std::result::Result<Option<Vec<f32>>, EmbedFailure>>,
        EventSearchError,
    > {
        let to_embed = Arc::clone(embedder);
        let texts: Vec<String> = events
            .iter()
            .map(|e| VectorSearchEngine::extract_text_from_payload(e.payload()))
            .collect();
        tokio::task::spawn_blocking(move || embed_texts(to_embed.as_ref(), &texts))
            .await
            .map_err(|e| EventSearchError::Internal(format!("embedding task failed: {e}")))
    }
}

type EmbedOutcome = std::result::Result<Option<Vec<f32>>, EmbedFailure>;

fn checked(values: Vec<f32>) -> EmbedOutcome {
    if valid_embedding(&values) {
        Ok(Some(values))
    } else {
        tracing::warn!(
            "event search refused an embedding of {} values",
            values.len()
        );
        Err(EmbedFailure::Rejected)
    }
}

fn embed_texts(embedder: &dyn QueryEmbedder, texts: &[String]) -> Vec<EmbedOutcome> {
    let mut outcomes: Vec<EmbedOutcome> = vec![Ok(None); texts.len()];
    let wanted: Vec<usize> = (0..texts.len()).filter(|i| !texts[*i].is_empty()).collect();
    if wanted.is_empty() {
        return outcomes;
    }
    let inputs: Vec<&str> = wanted.iter().map(|i| texts[*i].as_str()).collect();
    match embedder.embed_many(&inputs) {
        Ok(values) if values.len() == wanted.len() => {
            for (i, v) in wanted.into_iter().zip(values) {
                outcomes[i] = checked(v);
            }
        }
        Ok(values) => {
            tracing::warn!(
                "event search embedder answered {} embeddings for {} inputs",
                values.len(),
                wanted.len()
            );
            embed_one_by_one(embedder, texts, &wanted, &mut outcomes);
        }
        Err(e) => match EmbedFailure::classify(&e) {
            EmbedFailure::Outage => {
                tracing::warn!("event search embedding service unavailable: {e}; pausing");
                for i in wanted {
                    outcomes[i] = Err(EmbedFailure::Outage);
                }
            }
            EmbedFailure::Rejected => embed_one_by_one(embedder, texts, &wanted, &mut outcomes),
        },
    }
    outcomes
}

fn embed_one_by_one(
    embedder: &dyn QueryEmbedder,
    texts: &[String],
    wanted: &[usize],
    outcomes: &mut [EmbedOutcome],
) {
    for (n, &i) in wanted.iter().enumerate() {
        match embedder.embed(&texts[i]) {
            Ok(values) => outcomes[i] = checked(values),
            Err(e) => match EmbedFailure::classify(&e) {
                EmbedFailure::Rejected => outcomes[i] = Err(EmbedFailure::Rejected),
                EmbedFailure::Outage => {
                    for &rest in &wanted[n..] {
                        outcomes[rest] = Err(EmbedFailure::Outage);
                    }
                    return;
                }
            },
        }
    }
}

fn queue_rebackfill(state: &mut IndexerState, tenant: String) {
    if !state.rebackfill.contains(&tenant) {
        state.rebackfill.push_back(tenant);
    }
}

fn validate_limit(limit: Option<usize>) -> std::result::Result<usize, EventSearchError> {
    match limit.unwrap_or(10) {
        0 => Err(EventSearchError::InvalidInput(
            "limit must be at least 1".to_string(),
        )),
        n if n > MAX_SEARCH_LIMIT => Err(EventSearchError::InvalidInput(format!(
            "limit cannot exceed {MAX_SEARCH_LIMIT}"
        ))),
        n => Ok(n),
    }
}

fn validate_query(query: &str) -> std::result::Result<&str, EventSearchError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(EventSearchError::InvalidInput(
            "query must not be empty".to_string(),
        ));
    }
    Ok(trimmed)
}

fn hit(
    event: &Event,
    score: f32,
    semantic_score: Option<f32>,
    keyword_score: Option<f32>,
) -> EventSearchHit {
    EventSearchHit {
        event_id: event.id(),
        score,
        semantic_score,
        keyword_score,
        event_type: event.event_type_str().to_string(),
        entity_id: event.entity_id_str().to_string(),
        timestamp: event.timestamp(),
        payload: event.payload().clone(),
    }
}

/// [`EventRepository`] over the live store, for the semantic search use case.
struct StoreEventRepository(Arc<EventStore>);

impl StoreEventRepository {
    fn query(&self, request: &QueryEventsRequest) -> Result<Vec<Event>> {
        self.0.query(request)
    }
}

#[async_trait]
impl EventRepository for StoreEventRepository {
    async fn save(&self, event: &Event) -> Result<()> {
        self.0.ingest(event)
    }

    async fn save_batch(&self, events: &[Event]) -> Result<()> {
        self.0.ingest_batch(events.to_vec())
    }

    async fn find_by_id(&self, id: Uuid) -> Result<Option<Event>> {
        self.0.get_event_by_id(&id)
    }

    async fn find_by_entity(&self, entity_id: &str, tenant_id: &str) -> Result<Vec<Event>> {
        self.query(&QueryEventsRequest {
            entity_id: Some(entity_id.to_string()),
            tenant_id: Some(tenant_id.to_string()),
            ..QueryEventsRequest::default()
        })
    }

    async fn find_by_type(&self, event_type: &str, tenant_id: &str) -> Result<Vec<Event>> {
        self.query(&QueryEventsRequest {
            event_type: Some(event_type.to_string()),
            tenant_id: Some(tenant_id.to_string()),
            ..QueryEventsRequest::default()
        })
    }

    async fn find_by_time_range(
        &self,
        tenant_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<Event>> {
        self.query(&QueryEventsRequest {
            tenant_id: Some(tenant_id.to_string()),
            since: Some(start),
            until: Some(end),
            ..QueryEventsRequest::default()
        })
    }

    async fn find_by_entity_as_of(
        &self,
        entity_id: &str,
        tenant_id: &str,
        as_of: DateTime<Utc>,
    ) -> Result<Vec<Event>> {
        self.query(&QueryEventsRequest {
            entity_id: Some(entity_id.to_string()),
            tenant_id: Some(tenant_id.to_string()),
            as_of: Some(as_of),
            ..QueryEventsRequest::default()
        })
    }

    async fn count(&self, tenant_id: &str) -> Result<usize> {
        Ok(self
            .query(&QueryEventsRequest {
                tenant_id: Some(tenant_id.to_string()),
                ..QueryEventsRequest::default()
            })?
            .len())
    }

    async fn health_check(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "event_search_backfill_tests.rs"]
mod event_search_backfill_tests;

#[cfg(test)]
#[path = "event_search_caps_tests.rs"]
mod event_search_caps_tests;

#[cfg(test)]
#[path = "event_search_resolve_tests.rs"]
mod event_search_resolve_tests;
