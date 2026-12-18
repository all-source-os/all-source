#[cfg(feature = "server")]
use crate::application::services::webhook::WebhookRegistry;
#[cfg(feature = "server")]
use crate::infrastructure::memory::ledger::Lease;
#[cfg(feature = "server")]
use crate::infrastructure::observability::metrics::MetricsRegistry;
#[cfg(feature = "server")]
use crate::infrastructure::web::websocket::WebSocketManager;
use crate::{
    application::{
        dto::QueryEventsRequest,
        services::{
            consumer::ConsumerRegistry,
            exactly_once::{ExactlyOnceConfig, ExactlyOnceRegistry},
            pipeline::PipelineManager,
            projection::{EntitySnapshotProjection, EventCounterProjection, ProjectionManager},
            replay::ReplayManager,
            schema::{SchemaRegistry, SchemaRegistryConfig},
            schema_evolution::SchemaEvolutionManager,
        },
    },
    domain::entities::{Event, event::value_heap_bytes},
    error::{AllSourceError, Result},
    infrastructure::{
        hash_state::{FastDashMap, FastSet, fast_dashmap},
        memory::{
            ledger::{BroadcastRing, MapCharge, Owner, Tally, string_heap},
            tenant_resident::TenantResident,
        },
        persistence::{
            archive_budget::{ArchiveReadBudget, ArchiveReadLimits, check_cancelled},
            compaction::{CompactionConfig, CompactionManager},
            index::{EventIndex, IndexEntry, ValidWindow},
            storage::{FileNamer, ParquetStorage, ParquetStorageConfig},
            tenant_loader::TenantLoader,
            version_manifest::ResolvedVersion,
            wal::{WALConfig, WriteAheadLog},
        },
        query::geospatial::GeoIndex,
    },
};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use std::{mem::size_of, path::PathBuf, sync::Arc};

/// Slots the in-process event ring keeps for its receivers.
const STORE_RING_CAPACITY: usize = 1024;

/// Heap a fresh store allocates outside every owner, measured with a counting
/// allocator at 16, 32 and 64 shards: a fixed part plus the shard arrays of its
/// `DashMap::new` and `fast_dashmap` maps. `ledger_owns_heap` checks it within
/// 10% on an empty store. `server` adds the webhook and websocket registries.
#[cfg(feature = "server")]
const STORE_FIXED_BYTES: u64 = 80_600;
#[cfg(not(feature = "server"))]
const STORE_FIXED_BYTES: u64 = 47_750;
#[cfg(feature = "server")]
const STORE_DEFAULT_DASHMAPS: u64 = 15;
#[cfg(not(feature = "server"))]
const STORE_DEFAULT_DASHMAPS: u64 = 11;
const STORE_FAST_DASHMAPS: u64 = 17;

fn store_structure_bytes() -> u64 {
    let default_map = dashmap::DashMap::<(), ()>::new();
    let fast_map = fast_dashmap::<(), ()>();
    let shard_bytes = std::mem::size_of_val(&default_map.shards()[0]) as u64;
    STORE_FIXED_BYTES
        + (STORE_DEFAULT_DASHMAPS * default_map.shards().len() as u64
            + STORE_FAST_DASHMAPS * fast_map.shards().len() as u64)
            * shard_bytes
}
#[path = "store_feed.rs"]
pub mod feed;
#[path = "store_read_model.rs"]
pub mod read_model;
#[path = "store_view.rs"]
pub mod view;
#[cfg(feature = "server")]
use tokio::sync::mpsc;

/// High-performance event store with columnar storage
/// What a read credential is allowed to see, enforced inside the store.
///
/// A read key is otherwise all-or-nothing: "let this tool read the store" and
/// "let this tool read every credential ever issued" are the same grant. That is
/// not theoretical — auth events carry session tokens whose value IS the
/// `entity_id`, so a routine query rendered live bearer tokens into an agent's
/// context (#265). Redacting on write cannot fix it: the token is the lookup
/// key.
///
/// Deliberately **not** `Deserialize`. This must never be settable from a
/// request body, or a caller widens its own scope by omitting the field.
///
/// Allow-list, not deny-list, on purpose: a stream family added later is
/// excluded until someone names it, so the failure mode of forgetting is a
/// missing read rather than a leak.
#[derive(Debug, Clone, Default)]
pub struct ReadScope {
    allow_entity_prefixes: Option<Vec<String>>,
}

impl ReadScope {
    /// Everything in the tenant — the behaviour of every read before scopes.
    pub fn unrestricted() -> Self {
        Self {
            allow_entity_prefixes: None,
        }
    }

    /// Only entities whose id starts with one of `prefixes`.
    ///
    /// An empty list denies everything, which is the safe reading of "scoped to
    /// nothing" and stops an accidentally-empty config granting full access.
    pub fn allow_entity_prefixes<I, S>(prefixes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allow_entity_prefixes: Some(prefixes.into_iter().map(Into::into).collect()),
        }
    }

    /// Whether this scope can see `entity_id`.
    pub fn permits(&self, entity_id: &str) -> bool {
        match &self.allow_entity_prefixes {
            None => true,
            Some(allowed) => allowed.iter().any(|p| entity_id.starts_with(p.as_str())),
        }
    }

    /// True when this scope restricts nothing.
    pub fn is_unrestricted(&self) -> bool {
        self.allow_entity_prefixes.is_none()
    }
}

/// `(tenant_id, entity_id)`: the scope an entity version belongs to.
pub(crate) type EntityVersionKey = (String, String);

fn entity_version_key(tenant_id: &str, entity_id: &str) -> EntityVersionKey {
    (tenant_id.to_string(), entity_id.to_string())
}

pub struct EventStore {
    /// In-memory event storage
    events: Arc<RwLock<Vec<Event>>>,

    /// High-performance concurrent index
    index: Arc<EventIndex>,

    /// Projection manager for real-time aggregations
    pub(crate) projections: Arc<RwLock<ProjectionManager>>,

    /// Optional persistent storage (v0.2 feature)
    storage: Option<Arc<RwLock<ParquetStorage>>>,

    /// WebSocket manager for real-time event streaming (v0.2 feature)
    #[cfg(feature = "server")]
    websocket_manager: Arc<WebSocketManager>,

    /// Write-Ahead Log for durability (v0.2 feature)
    wal: Option<Arc<WriteAheadLog>>,

    /// Compaction manager for Parquet optimization (v0.2 feature)
    compaction_manager: Option<Arc<CompactionManager>>,

    /// Schema registry for event validation (v0.5 feature)
    schema_registry: Arc<SchemaRegistry>,

    /// Replay manager for event replay and projection rebuilding (v0.5 feature)
    replay_manager: Arc<ReplayManager>,

    /// Pipeline manager for stream processing (v0.5 feature)
    pipeline_manager: Arc<PipelineManager>,

    /// Prometheus metrics registry (v0.6 feature)
    #[cfg(feature = "server")]
    metrics: Arc<MetricsRegistry>,

    /// Total events ingested (for metrics)
    total_ingested: Arc<RwLock<u64>>,

    feed_indexes: FastDashMap<String, feed::FeedIndex>,
    feed_indexes_charge: MapCharge,
    /// Per tenant, odd while one of its archive files is being renamed in
    /// place; see [`feed::ArchiveRename`]. Outlives the tenant's feed index,
    /// which a rename must not reset.
    archive_generations: FastDashMap<String, u64>,
    archive_generations_charge: MapCharge,
    /// `ALLSOURCE_FEED_DURABLE_LOG`; `None` when off.
    feed_log: Option<Arc<crate::infrastructure::persistence::feed_log::FeedLog>>,
    read_models: parking_lot::Mutex<std::collections::HashMap<String, read_model::ReadModel>>,
    read_models_charge: Tally,

    /// Projection status overrides (v0.13 feature)
    /// Tracks pause/start state per projection name: "running" or "paused"
    projection_status: Arc<FastDashMap<String, String>>,
    projection_status_charge: MapCharge,

    /// Webhook registry for outbound event delivery (v0.11 feature)
    #[cfg(feature = "server")]
    webhook_registry: Arc<WebhookRegistry>,

    /// Channel sender for async webhook delivery tasks
    #[cfg(feature = "server")]
    webhook_tx: Arc<RwLock<Option<mpsc::UnboundedSender<WebhookDeliveryTask>>>>,

    /// Geospatial index for coordinate-based queries (v2.0 feature)
    geo_index: Arc<GeoIndex>,

    /// Exactly-once processing registry (v2.0 feature)
    exactly_once: Arc<ExactlyOnceRegistry>,

    /// Autonomous schema evolution manager (v2.0 feature)
    schema_evolution: Arc<SchemaEvolutionManager>,

    /// Per-entity version marks for optimistic concurrency control (v0.14 feature)
    /// Key: (tenant_id, entity_id), Value: highest version persisted for that
    /// entity. Entity ids are not unique across tenants, so a key without the
    /// tenant lets one tenant's writes move another's version.
    /// Monotonic, and never lowered by a cache eviction.
    entity_versions: Arc<FastDashMap<EntityVersionKey, u64>>,
    entity_versions_charge: MapCharge,

    /// Tenants whose archived versions have been folded into `entity_versions`.
    /// A conditional write needs the archive's high-water marks exactly once;
    /// in-memory appends keep them current from then on.
    ///
    /// Tenants are certified only by a complete strict hydration. A
    /// conditional write certifies the one entity it targets, so a tenant too
    /// large to hydrate strictly can still take conditional writes.
    version_index_tenants: Arc<FastDashMap<String, ()>>,
    version_tenants_charge: MapCharge,

    /// Entities whose archived version has been resolved, keyed like
    /// `entity_versions`. See
    /// [`version_index_tenants`](Self::version_index_tenants).
    version_index_entities: Arc<FastDashMap<EntityVersionKey, ()>>,
    version_entities_charge: MapCharge,

    /// Durable consumer registry for subscription cursor tracking (v0.14 feature)
    consumer_registry: Arc<ConsumerRegistry>,

    /// In-process broadcast of every successfully-ingested event. Always enabled
    /// so embedded consumers (TUI, web) can tail changes without the `server`
    /// feature / HTTP stack. Lagging receivers see `RecvError::Lagged`.
    event_broadcast_tx: tokio::sync::broadcast::Sender<Arc<Event>>,
    event_ring: BroadcastRing,

    /// Heap of the resident events (`events.resident`).
    events_resident: Tally,
    /// The same bytes per tenant.
    tenant_resident: TenantResident,
    /// Resident bytes per archive byte measured by completed hydrations.
    hydration_ratio: crate::infrastructure::persistence::hydration_admission::MeasuredRatio,
    structure: Tally,

    /// Per-tenant lazy-load bookkeeping. Tracks which tenants have
    /// been hydrated from Parquet into the in-memory pile and
    /// serializes concurrent first-loads of the same tenant. See
    /// `ensure_tenant_loaded` and Step 2 of the sustainable data
    /// strategy.
    tenant_loader: Arc<TenantLoader>,
    strict_archive_limits: ArchiveReadLimits,
    history_recovery_healthy: bool,
    /// Eviction must not reset indexes/versions underneath a writer or a
    /// certified cache load. Acquire before durability, events and storage locks.
    cache_residency_gate: RwLock<()>,
    cache_generations: FastDashMap<String, u64>,
    cache_generations_charge: MapCharge,
    /// Bumped under the events write lock whenever events leave the Vec.
    events_removed: std::sync::atomic::AtomicU64,

    /// Cadence of the runtime checkpoint loop (Step 6). `None` means
    /// the loop is disabled — WAL grows until boot. Production reads
    /// this from `ALLSOURCE_CHECKPOINT_INTERVAL_SECONDS`. Stored on
    /// the store so background tasks can read it without re-parsing
    /// the env.
    checkpoint_interval_secs: Option<u64>,

    resident_commits: parking_lot::Mutex<resident_commits::ResidentCommits>,
    #[cfg(test)]
    test_hooks: parking_lot::Mutex<resident_commits::StoreHooks>,

    /// Read-only (replica) mode. Set when a second process attaches to a
    /// data-dir already owned by a live writer (see Prime's data-dir lock).
    /// A read-only store replays the WAL + Parquet into memory at boot so it
    /// can serve reads, but it MUST NOT truncate the WAL (that would unlink
    /// the inode the owner is still appending to — issue #201) and rejects
    /// all writes with `AllSourceError::ReadOnly`.
    read_only: bool,

    /// Held shared from an event's WAL append until it is in the Parquet
    /// batch, and exclusively while `checkpoint` seals the WAL. Without it an
    /// event can sit in a sealed segment yet miss the flush that retires it.
    durability_gate: RwLock<()>,

    /// Held for a whole `checkpoint`, so an off-site backup's freeze never sees
    /// a sealed segment deleted after its events reached Parquet files the
    /// freeze's walk did not list.
    checkpoint_lock: parking_lot::Mutex<()>,

    refresh_state: parking_lot::Mutex<refresh::RefreshState>,
}

/// A task queued for async webhook delivery
#[cfg(feature = "server")]
#[derive(Debug)]
pub struct WebhookDeliveryTask {
    pub webhook: crate::application::services::webhook::WebhookSubscription,
    pub event: Event,
    /// Released when the task is dropped, which is when its delivery ends.
    _queued: Lease,
}

/// How [`EventStore::resolve_for_tenant`] found one id.
#[derive(Debug, Clone)]
pub enum TenantHit {
    /// Resident and the tenant's own.
    Resident(Box<Event>),
    /// Resident under another tenant: never returned to this one.
    OtherTenant,
    /// Not resident.
    Absent,
}

/// Time axis a query window is ordered by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowOrder {
    /// `(timestamp, version)`: the order every existing caller gets.
    #[default]
    RecordTime,
    /// `(valid_from, timestamp, version)`.
    ValidTime,
}

/// Window ordering shared by the resident and archive paths.
fn compare_query_order(a: &Event, b: &Event, order: WindowOrder) -> std::cmp::Ordering {
    let valid = match order {
        WindowOrder::RecordTime => std::cmp::Ordering::Equal,
        WindowOrder::ValidTime => a.effective_valid_from().cmp(&b.effective_valid_from()),
    };
    valid
        .then_with(|| a.timestamp.cmp(&b.timestamp))
        .then_with(|| a.version.cmp(&b.version))
}

/// Reduce `items` to the `offset .. offset + limit` window under `order`,
/// leaving that window sorted and everything past it dropped.
///
/// `limit == None` means "no window": the whole slice is sorted. Otherwise the
/// window is partitioned off with `select_nth_unstable_by` — O(N) — and only
/// the `offset + limit` retained items are sorted, O(k log k), instead of
/// sorting all N (issue #251). `order` MUST be a total order (no two distinct
/// items compare `Equal`); with one, this is observationally identical to
/// sorting everything and then windowing, ties included.
///
/// The first `offset` items are kept, not skipped — the caller drops them,
/// which is what makes `has_more`/`total` independent of the window.
fn select_window<T>(
    items: &mut Vec<T>,
    offset: usize,
    limit: Option<usize>,
    order: impl Fn(&T, &T) -> std::cmp::Ordering + Copy,
) {
    match limit.map(|limit| offset.saturating_add(limit)) {
        Some(0) => {
            items.clear();
            return;
        }
        Some(window_end) if window_end < items.len() => {
            items.select_nth_unstable_by(window_end - 1, order);
            items.truncate(window_end);
        }
        // No limit, or a window that already covers everything: nothing to
        // partition off, the sort below orders the whole set.
        _ => {}
    }
    items.sort_unstable_by(order);
}

impl EventStore {
    /// Create a new in-memory event store
    pub fn new() -> Self {
        Self::with_config(EventStoreConfig::default())
    }

    /// Create event store with custom configuration
    pub fn with_config(config: EventStoreConfig) -> Self {
        Self::try_with_config(config)
            .expect("Core cannot open while erasure maintenance is unfinished")
    }

    pub fn try_with_config(config: EventStoreConfig) -> Result<Self> {
        crate::infrastructure::persistence::erasure_maintenance::require_no_pending(
            config.storage_dir.as_deref(),
            config.wal_dir.as_deref(),
        )?;
        for dir in [config.storage_dir.as_deref(), config.wal_dir.as_deref()]
            .into_iter()
            .flatten()
        {
            crate::infrastructure::persistence::restore_marker::require_no_restore(dir)?;
        }
        let read_only_wal = if config.read_only {
            config
                .wal_dir
                .as_ref()
                .map(|dir| WriteAheadLog::open_read_only(dir, config.wal_config.clone()))
                .transpose()?
        } else {
            None
        };
        let read_only_storage = if config.read_only {
            if let Some(dir) = &config.storage_dir {
                match std::fs::symlink_metadata(dir) {
                    Ok(_) => Some(ParquetStorage::open_existing(dir)?),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => {
                        return Err(AllSourceError::StorageError(format!(
                            "Failed to inspect storage directory: {error}"
                        )));
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        Self::open_config(config, read_only_wal, read_only_storage)
    }

    fn open_config(
        config: EventStoreConfig,
        read_only_wal: Option<WriteAheadLog>,
        read_only_storage: Option<ParquetStorage>,
    ) -> Result<Self> {
        let mut projections = ProjectionManager::new();

        // Register built-in projections
        if config.register_entity_snapshots {
            projections.register(Arc::new(EntitySnapshotProjection::new("entity_snapshots")));
        }
        projections.register(Arc::new(EventCounterProjection::new("event_counters")));

        // Initialize persistent storage if configured
        let storage = if config.read_only {
            read_only_storage.map(|storage| Arc::new(RwLock::new(storage)))
        } else {
            config.storage_dir.as_ref().and_then(|dir| {
                match if let Some(namer) = &config.parquet_file_namer {
                    ParquetStorage::with_config(
                        dir,
                        ParquetStorageConfig {
                            file_namer: Some(namer.clone()),
                            ..ParquetStorageConfig::default()
                        },
                    )
                } else {
                    ParquetStorage::new(dir)
                } {
                    Ok(storage) => {
                        tracing::info!("✅ Parquet persistence enabled at: {}", dir.display());
                        Some(Arc::new(RwLock::new(storage)))
                    }
                    Err(e) => {
                        tracing::error!("❌ Failed to initialize Parquet storage: {}", e);
                        None
                    }
                }
            })
        };

        // Initialize WAL if configured (v0.2 feature)
        let wal = if config.read_only {
            read_only_wal.map(Arc::new)
        } else {
            config.wal_dir.as_ref().and_then(|dir| {
                match WriteAheadLog::new(dir, config.wal_config.clone()) {
                    Ok(wal) => {
                        tracing::info!("✅ WAL enabled at: {}", dir.display());
                        Some(Arc::new(wal))
                    }
                    Err(e) => {
                        tracing::error!("❌ Failed to initialize WAL: {}", e);
                        None
                    }
                }
            })
        };

        // Initialize compaction manager if Parquet storage is enabled (v0.2 feature)
        let compaction_manager = config.storage_dir.as_ref().map(|dir| {
            let manager = CompactionManager::new(dir, config.compaction_config.clone());
            Arc::new(manager)
        });

        // Initialize schema registry (v0.5 feature)
        let schema_registry = Arc::new(SchemaRegistry::new(config.schema_registry_config.clone()));
        tracing::info!("✅ Schema registry enabled");

        // Initialize replay manager (v0.5 feature)
        let replay_manager = Arc::new(ReplayManager::new());
        tracing::info!("✅ Replay manager enabled");

        // Initialize pipeline manager (v0.5 feature)
        let pipeline_manager = Arc::new(PipelineManager::new());
        tracing::info!("✅ Pipeline manager enabled");

        // Initialize metrics registry (v0.6 feature)
        #[cfg(feature = "server")]
        let metrics = {
            let m = MetricsRegistry::new();
            tracing::info!("✅ Prometheus metrics registry initialized");
            m
        };

        // Initialize webhook registry (v0.11 feature)
        #[cfg(feature = "server")]
        let webhook_registry = {
            let w = Arc::new(WebhookRegistry::new());
            tracing::info!("✅ Webhook registry initialized");
            w
        };

        // Unconditional in-process event broadcaster so embedded consumers
        // (TUI, web) can live-reload without the `server` feature.
        let (event_broadcast_tx, _) = tokio::sync::broadcast::channel(STORE_RING_CAPACITY);

        let mut store = Self {
            strict_archive_limits: config.strict_archive_limits,
            history_recovery_healthy: (config.storage_dir.is_none() || storage.is_some())
                && (config.wal_dir.is_none() || wal.is_some()),
            cache_residency_gate: RwLock::new(()),
            cache_generations: fast_dashmap(),
            events_removed: std::sync::atomic::AtomicU64::new(0),
            cache_generations_charge: MapCharge::new(
                Owner::CacheGenerations,
                size_of::<(String, u64)>(),
            ),
            events_resident: Tally::new(Owner::EventsResident),
            tenant_resident: TenantResident::new(),
            hydration_ratio: Default::default(),
            structure: {
                let structure = Tally::new(Owner::Misc);
                structure.add(store_structure_bytes());
                structure
            },
            event_ring: BroadcastRing::new(STORE_RING_CAPACITY),
            events: Arc::new(RwLock::new(Vec::new())),
            index: Arc::new(EventIndex::new()),
            projections: Arc::new(RwLock::new(projections)),
            storage,
            #[cfg(feature = "server")]
            websocket_manager: Arc::new(WebSocketManager::new()),
            wal,
            compaction_manager,
            schema_registry,
            replay_manager,
            pipeline_manager,
            #[cfg(feature = "server")]
            metrics,
            total_ingested: Arc::new(RwLock::new(0)),
            feed_indexes: fast_dashmap(),
            feed_indexes_charge: MapCharge::new(
                Owner::FeedIndex,
                size_of::<(String, feed::FeedIndex)>(),
            ),
            archive_generations: fast_dashmap(),
            archive_generations_charge: MapCharge::new(
                Owner::FeedIndex,
                size_of::<(String, u64)>(),
            ),
            feed_log: feed::open_feed_log(config.wal_dir.as_deref(), config.read_only),
            read_models: parking_lot::Mutex::new(std::collections::HashMap::new()),
            read_models_charge: Tally::new(Owner::ReadModels),
            projection_status: Arc::new(fast_dashmap()),
            projection_status_charge: MapCharge::new(Owner::Misc, size_of::<(String, String)>()),
            #[cfg(feature = "server")]
            webhook_registry,
            #[cfg(feature = "server")]
            webhook_tx: Arc::new(RwLock::new(None)),
            geo_index: Arc::new(GeoIndex::new()),
            exactly_once: Arc::new(ExactlyOnceRegistry::new(ExactlyOnceConfig::default())),
            schema_evolution: Arc::new(SchemaEvolutionManager::new()),
            entity_versions: Arc::new(fast_dashmap()),
            entity_versions_charge: MapCharge::new(
                Owner::EntityVersions,
                size_of::<(EntityVersionKey, u64)>(),
            ),
            version_index_tenants: Arc::new(fast_dashmap()),
            version_tenants_charge: MapCharge::new(
                Owner::VersionIndexTenants,
                size_of::<(String, ())>(),
            ),
            version_index_entities: Arc::new(fast_dashmap()),
            version_entities_charge: MapCharge::new(
                Owner::VersionIndexEntities,
                size_of::<(EntityVersionKey, ())>(),
            ),
            consumer_registry: Arc::new(ConsumerRegistry::new()),
            event_broadcast_tx,
            tenant_loader: {
                let loader = TenantLoader::new();
                if let Some(budget) = config.cache_byte_budget {
                    loader.set_byte_budget(budget);
                    tracing::info!(
                        "✅ Cache byte budget set to {} bytes ({:.2} GiB) — LRU eviction enabled",
                        budget,
                        budget as f64 / (1024.0 * 1024.0 * 1024.0)
                    );
                } else {
                    tracing::info!(
                        "✅ Cache budget unset — every loaded tenant stays resident \
                         (set ALLSOURCE_CACHE_BYTES to enable eviction)"
                    );
                }
                Arc::new(loader)
            },
            checkpoint_interval_secs: config.checkpoint_interval_secs,
            resident_commits: parking_lot::Mutex::default(),
            #[cfg(test)]
            test_hooks: parking_lot::Mutex::default(),
            read_only: config.read_only,
            durability_gate: RwLock::new(()),
            checkpoint_lock: parking_lot::Mutex::new(()),
            refresh_state: parking_lot::Mutex::new(refresh::RefreshState::default()),
        };

        if config.read_only {
            tracing::info!(
                "📖 EventStore opened READ-ONLY (replica): WAL will be replayed for reads but \
                 not truncated; writes are rejected"
            );
        }

        // Boot is now O(1) regardless of dataset size (Step 2 of the
        // sustainable data strategy). Pre-Step-2 we scanned every
        // Parquet file at startup; on the production volume that
        // grew past available memory and Core OOM'd during recovery
        // (issue #160). Now:
        //
        //   - Parquet data stays on disk. Tenants are hydrated on
        //     demand by `ensure_tenant_loaded`, called from the
        //     query path on first access.
        //   - WAL is still recovered eagerly. WAL is bounded
        //     (rotates / truncates after each Parquet flush), so
        //     replaying it is O(recent un-flushed writes) — small
        //     by construction and required for correctness, since
        //     those events aren't durably in Parquet yet.
        //
        // After WAL recovery we still checkpoint recovered events
        // to Parquet and truncate the WAL. The lazy-load path's
        // dedupe in `append_loaded_event` (index.get_by_id check)
        // makes it safe for the same event to be reachable through
        // both WAL recovery and a subsequent ensure_tenant_loaded
        // pass on the same tenant.
        if let Some(ref wal) = store.wal {
            if config.read_only
                && let Ok(stamps) = wal.segment_stamps()
            {
                store.refresh_state.lock().set_wal_stamps(stamps);
            }
            // The owner must move its writer past every recovered entry, or an
            // append after a restart without a Parquet truncate lands in the
            // oldest segment and replays before older entries.
            let recovered = if config.read_only {
                wal.recover()
            } else {
                wal.recover_for_append()
            };
            store.history_recovery_healthy &= recovered.is_ok() && wal.recovered_all_segments();
            match recovered {
                Ok(recovered_events) if !recovered_events.is_empty() => {
                    let mut wal_new = 0usize;
                    let mut resident_new = 0usize;
                    let mut recovered_commits = Vec::new();
                    for event in recovered_events {
                        let is_commit = event.event_type_str() == feed::MODEL_EVENT;
                        let offset = store.events.read().len();
                        if !is_commit
                            && let Err(e) = store.index.index_event(
                                event.id,
                                event.entity_id_str(),
                                event.event_type_str(),
                                event.timestamp,
                                ValidWindow::of(&event),
                                offset,
                            )
                        {
                            tracing::error!("Failed to re-index WAL event {}: {}", event.id, e);
                        }

                        if !is_commit && let Err(e) = store.projections.read().process_event(&event)
                        {
                            tracing::error!("Failed to re-process WAL event {}: {}", event.id, e);
                        }

                        // A WAL tail starts above versions already checkpointed, so
                        // counting it alone understates the mark; events from before
                        // versions were stamped all carry 1, so reading it alone does too.
                        let stamped = u64::try_from(event.version).unwrap_or(0);
                        let key = entity_version_key(event.tenant_id_str(), event.entity_id_str());
                        store.charge_entity_version(&key);
                        store
                            .entity_versions
                            .entry(key)
                            .and_modify(|mark| *mark = (*mark + 1).max(stamped))
                            .or_insert(stamped.max(1));

                        wal_new += 1;
                        if is_commit {
                            if let Err(e) = store.place_commit(&event, PlaceMode::Recovery) {
                                tracing::error!("Failed to place WAL commit {}: {}", event.id, e);
                            }
                            recovered_commits.push(event);
                            continue;
                        }
                        let mut events = store.events.write();
                        store.observe_feed_head(&event, events.len() + 1);
                        store.charge_resident(&event, event.resident_bytes());
                        events.push(event);
                        resident_new += 1;
                    }

                    // Step 6: expose replay size as a gauge so ops
                    // can graph "how big was the last replay?" and
                    // catch regressions where the checkpoint loop
                    // stops draining the WAL.
                    #[cfg(feature = "server")]
                    store.metrics.wal_replay_events_total.set(wal_new as i64);

                    if config.read_only && store.storage.is_some() {
                        store
                            .resident_commits
                            .lock()
                            .replace_wal_tail(recovered_commits.iter().cloned());
                    }

                    if wal_new > 0 {
                        let total = store.events.read().len();
                        // total_ingested now reflects "events the
                        // process knows about" rather than "events
                        // ever written" — Parquet data isn't loaded
                        // on boot, so the count grows as tenants
                        // get hydrated. Consumers that need the
                        // historical total should look at Parquet
                        // file stats, not this counter.
                        *store.total_ingested.write() = total as u64;
                        tracing::info!(
                            "✅ Recovered {} events from WAL (Parquet data stays cold until \
                             first per-tenant query)",
                            wal_new
                        );

                        // Checkpoint WAL events to Parquet — buffer
                        // them into the per-tenant Parquet batches
                        // first, then flush. Without this,
                        // flush_storage() finds an empty current
                        // batch and silently no-ops, the WAL gets
                        // truncated, and the events exist only in
                        // memory (lost on next restart).
                        //
                        // Skip entirely in read-only (replica) mode: a replica
                        // does not own the WAL. `wal.truncate()` unlinks the WAL
                        // file, which would delete the inode the owning writer is
                        // still appending to and silently lose its in-flight
                        // writes (issue #201). The replica keeps the recovered
                        // events in memory for reads and leaves the file alone.
                        if let Some(ref storage) = store.storage
                            && !config.read_only
                        {
                            tracing::info!(
                                "📸 Checkpointing {} WAL events to Parquet storage...",
                                wal_new
                            );
                            let parquet = storage.read();
                            let events = store.events.read();
                            let mut buffered = 0usize;
                            // The only storage append for recovered events, commits included.
                            let tail = events.iter().skip(events.len() - resident_new);
                            for event in tail.chain(recovered_commits.iter()) {
                                if let Err(e) = parquet.append_event(event.clone()) {
                                    tracing::error!(
                                        "Failed to buffer WAL event for Parquet: {}",
                                        e
                                    );
                                } else {
                                    buffered += 1;
                                }
                            }
                            drop(events);
                            drop(parquet);

                            if buffered < wal_new {
                                tracing::error!(
                                    "Buffered {} of {} recovered WAL events; leaving the WAL \
                                     in place so none are lost",
                                    buffered,
                                    wal_new
                                );
                            } else if buffered > 0 {
                                if let Err(e) = store.flush_storage() {
                                    tracing::error!("Failed to checkpoint to Parquet: {}", e);
                                } else if let Err(e) = store.sync_feed_log() {
                                    tracing::error!(
                                        "Failed to sync the feed log; leaving the WAL in place: {}",
                                        e
                                    );
                                } else if let Err(e) = wal.truncate() {
                                    tracing::error!(
                                        "Failed to truncate WAL after checkpoint: {}",
                                        e
                                    );
                                } else {
                                    tracing::info!(
                                        "✅ WAL checkpointed and truncated ({} events)",
                                        buffered
                                    );
                                }
                            }
                        }
                    }
                }
                Ok(_) => {
                    tracing::debug!("No events to recover from WAL");
                    #[cfg(feature = "server")]
                    store.metrics.wal_replay_events_total.set(0);
                }
                Err(e) => {
                    if config.read_only {
                        return Err(e);
                    }
                    tracing::error!("❌ WAL recovery failed: {}", e);
                }
            }
        } else if store.storage.is_some() {
            tracing::info!(
                "📂 Boot complete (lazy-load mode): Parquet data stays on disk until first \
                 per-tenant query"
            );
        }

        Ok(store)
    }

    /// Whether this store was opened read-only (replica mode).
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Return `Err(AllSourceError::ReadOnly)` if the store is a read-only
    /// replica. Called at the top of every write path so a replica never
    /// appends to a WAL it does not own.
    fn ensure_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(crate::error::AllSourceError::ReadOnly(
                "this AllSource instance is a read-only replica — the data directory is owned by \
                 another running process. Stop the other process, or run a single shared writer \
                 (e.g. Prime in --mode http) and point clients at it."
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Ingest a new event with optional optimistic concurrency check.
    ///
    /// If `expected_version` is `Some(v)`, the write is rejected with
    /// `VersionConflict` unless the entity's current version equals `v`.
    /// The version check and WAL append are atomic (locked together).
    ///
    /// Returns the new entity version after the append.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn ingest_with_expected_version(
        &self,
        event: &Event,
        expected_version: Option<u64>,
    ) -> Result<u64> {
        self.ingest_with_expected_version_cancellable(event, expected_version, None)
    }

    pub(crate) fn ingest_with_expected_version_cancellable(
        &self,
        event: &Event,
        expected_version: Option<u64>,
        cancellation: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<u64> {
        check_cancelled(cancellation.map(Arc::as_ref))?;
        // Reject writes in read-only (replica) mode before touching the WAL.
        self.ensure_writable()?;
        commit::refuse_reserved(event)?;

        // Validate event first (before any locking)
        self.validate_event(event)?;
        // OCC needs the archive's versions, not its events. Reading only the
        // versions keeps an ordinary append's lazy loading intact and keeps a
        // large tenant from having to fit in memory to be written to.
        if expected_version.is_some() {
            self.ensure_version_for_entity(
                event.tenant_id_str(),
                event.entity_id_str(),
                cancellation,
            )?;
        }

        let _resident = self.cache_residency_gate.read();
        let key = entity_version_key(event.tenant_id_str(), event.entity_id_str());
        let _durable = self.durability_gate.read();
        check_cancelled(cancellation.map(Arc::as_ref))?;
        let mut stored_event = event.clone();

        // Atomic version check + append: hold the DashMap entry lock
        // to prevent TOCTOU races between check and write.
        let new_version = {
            self.charge_entity_version(&key);
            let mut version_entry = self.entity_versions.entry(key).or_insert(0);
            check_cancelled(cancellation.map(Arc::as_ref))?;
            let current = *version_entry;

            if let Some(expected) = expected_version
                && current != expected
            {
                #[cfg(feature = "server")]
                self.metrics
                    .version_conflicts_total
                    .with_label_values(&[event.event_type_str()])
                    .inc();
                return Err(crate::error::AllSourceError::VersionConflict { expected, current });
            }

            let next = current.checked_add(1).ok_or_else(|| {
                crate::error::AllSourceError::InvalidInput("Entity version exhausted".into())
            })?;
            stored_event.version = i64::try_from(next).map_err(|_| {
                crate::error::AllSourceError::InvalidInput("Entity version exhausted".into())
            })?;

            // Persist the same version that the acknowledgement returns.
            if let Some(ref wal) = self.wal {
                wal.append(stored_event.clone())?;
            }

            *version_entry = next;
            next
        };

        // From here on, the event is durable (WAL) and version is bumped.
        // Continue with indexing, projections, storage, and broadcast.
        self.ingest_post_wal(&stored_event)?;

        Ok(new_version)
    }

    /// Post-WAL ingestion: index, projections, storage, broadcast.
    /// Called after WAL append and version bump are complete.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn ingest_post_wal(&self, event: &Event) -> Result<()> {
        #[cfg(feature = "server")]
        let timer = self.metrics.ingestion_duration_seconds.start_timer();

        let resident_bytes = event.resident_bytes();
        let mut events = self.events.write();
        let offset = events.len();

        // Index the event
        self.index.index_event(
            event.id,
            event.entity_id_str(),
            event.event_type_str(),
            event.timestamp,
            ValidWindow::of(event),
            offset,
        )?;

        // Process through projections
        let projections = self.projections.read();
        projections.process_event(event)?;
        drop(projections);

        // Process through pipelines
        let pipeline_results = self.pipeline_manager.process_event(event);
        if !pipeline_results.is_empty() {
            tracing::debug!(
                "Event {} processed by {} pipeline(s)",
                event.id,
                pipeline_results.len()
            );
            for (pipeline_id, result) in pipeline_results {
                tracing::trace!("Pipeline {} result: {:?}", pipeline_id, result);
            }
        }

        // Persist to Parquet storage if enabled
        if let Some(ref storage) = self.storage {
            let storage = storage.read();
            storage.append_event(event.clone())?;
        }

        // Store the event in memory
        self.observe_feed_head(event, events.len() + 1);
        events.push(event.clone());
        self.charge_resident(event, resident_bytes);
        let total_events = events.len();
        drop(events);

        // Broadcast to in-process subscribers (always on) + optional WS.
        self.broadcast_ingested(Arc::new(event.clone()), resident_bytes);

        // Dispatch to matching webhook subscriptions
        #[cfg(feature = "server")]
        self.dispatch_webhooks(event);

        // Update geospatial index
        self.geo_index.index_event(event);

        // Autonomous schema evolution
        self.schema_evolution
            .analyze_event(event.event_type_str(), &event.payload);

        // Update metrics
        #[cfg(feature = "server")]
        {
            self.metrics.events_ingested_total.inc();
            self.metrics
                .events_ingested_by_type
                .with_label_values(&[event.event_type_str()])
                .inc();
            self.metrics.storage_events_total.set(total_events as i64);
        }

        // Update legacy total counter
        let mut total = self.total_ingested.write();
        *total += 1;

        #[cfg(feature = "server")]
        timer.observe_duration();

        tracing::debug!("Event ingested: {} (offset: {})", event.id, offset);

        Ok(())
    }

    /// Ingest a new event into the store
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn ingest(&self, event: &Event) -> Result<()> {
        // Start metrics timer (v0.6 feature)
        #[cfg(feature = "server")]
        let timer = self.metrics.ingestion_duration_seconds.start_timer();

        // Reject writes in read-only (replica) mode before touching the WAL.
        #[cfg(feature = "server")]
        if let Err(e) = self.ensure_writable() {
            self.metrics.ingestion_errors_total.inc();
            timer.observe_duration();
            return Err(e);
        }
        #[cfg(not(feature = "server"))]
        self.ensure_writable()?;
        commit::refuse_reserved(event)?;

        // Validate event
        #[cfg(feature = "server")]
        if let Err(e) = self.validate_event(event) {
            self.metrics.ingestion_errors_total.inc();
            timer.observe_duration();
            return Err(e);
        }
        #[cfg(not(feature = "server"))]
        self.validate_event(event)?;

        let _resident = self.cache_residency_gate.read();
        let _durable = self.durability_gate.read();

        // The version is stamped onto the event before anything durable sees
        // it, so the number get_entity_version reports is the number on disk.
        // The WAL append stays inside the entry lock: a version handed out but
        // not persisted is one the next reader hands out again.
        let stored_event = {
            let key = entity_version_key(event.tenant_id_str(), event.entity_id_str());
            self.charge_entity_version(&key);
            let mut version_entry = self.entity_versions.entry(key).or_insert(0);
            let next = version_entry.checked_add(1).ok_or_else(|| {
                crate::error::AllSourceError::InvalidInput("Entity version exhausted".into())
            })?;
            let mut stored = event.clone();
            stored.version = i64::try_from(next).map_err(|_| {
                crate::error::AllSourceError::InvalidInput("Entity version exhausted".into())
            })?;

            if let Some(ref wal) = self.wal
                && let Err(e) = wal.append(stored.clone())
            {
                #[cfg(feature = "server")]
                {
                    self.metrics.ingestion_errors_total.inc();
                    timer.observe_duration();
                }
                return Err(e);
            }

            *version_entry = next;
            stored
        };
        let event = &stored_event;

        let resident_bytes = event.resident_bytes();
        let mut events = self.events.write();
        let offset = events.len();

        // Index the event
        self.index.index_event(
            event.id,
            event.entity_id_str(),
            event.event_type_str(),
            event.timestamp,
            ValidWindow::of(event),
            offset,
        )?;

        // Process through projections
        let projections = self.projections.read();
        projections.process_event(event)?;
        drop(projections); // Release lock

        // Process through pipelines (v0.5 feature)
        // Pipelines can transform, filter, and aggregate events in real-time
        let pipeline_results = self.pipeline_manager.process_event(event);
        if !pipeline_results.is_empty() {
            tracing::debug!(
                "Event {} processed by {} pipeline(s)",
                event.id,
                pipeline_results.len()
            );
            // Pipeline results could be stored, emitted, or forwarded elsewhere
            // For now, we just log them for observability
            for (pipeline_id, result) in pipeline_results {
                tracing::trace!("Pipeline {} result: {:?}", pipeline_id, result);
            }
        }

        // Persist to Parquet storage if enabled (v0.2)
        if let Some(ref storage) = self.storage {
            let storage = storage.read();
            storage.append_event(event.clone())?;
        }

        // Store the event in memory
        self.observe_feed_head(event, events.len() + 1);
        events.push(event.clone());
        self.charge_resident(event, resident_bytes);
        let total_events = events.len();
        drop(events); // Release lock early

        // Broadcast to in-process subscribers + optional WS.
        self.broadcast_ingested(Arc::new(event.clone()), resident_bytes);

        // Dispatch to matching webhook subscriptions (v0.11 feature)
        #[cfg(feature = "server")]
        self.dispatch_webhooks(event);

        // Update geospatial index (v2.0 feature)
        self.geo_index.index_event(event);

        // Autonomous schema evolution (v2.0 feature)
        self.schema_evolution
            .analyze_event(event.event_type_str(), &event.payload);

        // Update metrics (v0.6 feature)
        #[cfg(feature = "server")]
        {
            self.metrics.events_ingested_total.inc();
            self.metrics
                .events_ingested_by_type
                .with_label_values(&[event.event_type_str()])
                .inc();
            self.metrics.storage_events_total.set(total_events as i64);
        }

        // Update legacy total counter
        let mut total = self.total_ingested.write();
        *total += 1;

        #[cfg(feature = "server")]
        timer.observe_duration();

        tracing::debug!("Event ingested: {} (offset: {})", event.id, offset);

        Ok(())
    }

    /// Ingest a batch of events with a single write lock acquisition.
    ///
    /// All events are validated first. If any event fails validation, no
    /// events are stored (all-or-nothing validation). Events are then written
    /// to WAL, indexed, processed through projections, and pushed to the
    /// events vector under a single write lock.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn ingest_batch(&self, mut batch: Vec<Event>) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }

        // Reject writes in read-only (replica) mode before touching the WAL.
        self.ensure_writable()?;

        // Phase 1: Validate all events before acquiring any locks
        for event in &batch {
            commit::refuse_reserved(event)?;
            self.validate_event(event)?;
        }

        let _resident = self.cache_residency_gate.read();
        let _durable = self.durability_gate.read();
        let batch_count = batch.len();

        // Phase 2: stamp each event with its version, then write to WAL.
        // Several events for one entity take consecutive versions. A WAL
        // failure after a bump leaves the mark above what is persisted, which
        // only ever skips a version — the reverse would reissue one.
        for event in &mut batch {
            let key = entity_version_key(event.tenant_id_str(), event.entity_id_str());
            self.charge_entity_version(&key);
            let mut version_entry = self.entity_versions.entry(key).or_insert(0);
            let next = version_entry.checked_add(1).ok_or_else(|| {
                crate::error::AllSourceError::InvalidInput("Entity version exhausted".into())
            })?;
            event.version = i64::try_from(next).map_err(|_| {
                crate::error::AllSourceError::InvalidInput("Entity version exhausted".into())
            })?;
            *version_entry = next;
        }

        if let Some(ref wal) = self.wal {
            for event in &batch {
                wal.append(event.clone())?;
            }
        }

        let resident_sizes: Vec<u64> = batch.iter().map(Event::resident_bytes).collect();

        // Phase 3: Single write lock for index + projections + push
        let mut events = self.events.write();
        let projections = self.projections.read();

        for (event, resident_bytes) in batch.into_iter().zip(resident_sizes) {
            let offset = events.len();

            self.index.index_event(
                event.id,
                event.entity_id_str(),
                event.event_type_str(),
                event.timestamp,
                ValidWindow::of(&event),
                offset,
            )?;

            projections.process_event(&event)?;
            self.pipeline_manager.process_event(&event);

            if let Some(ref storage) = self.storage {
                let storage = storage.read();
                storage.append_event(event.clone())?;
            }

            self.geo_index.index_event(&event);
            self.schema_evolution
                .analyze_event(event.event_type_str(), &event.payload);

            // Broadcast to in-process subscribers
            self.broadcast_store_ring(Arc::new(event.clone()), resident_bytes);

            self.observe_feed_head(&event, events.len() + 1);
            self.charge_resident(&event, resident_bytes);
            events.push(event);
        }

        drop(projections);
        drop(events);

        let mut total = self.total_ingested.write();
        *total += batch_count as u64;

        Ok(())
    }

    /// Ingest a replicated event from the leader (follower mode).
    ///
    /// Unlike `ingest()`, this method:
    /// - Skips WAL writing (the follower's WalReceiver manages its own local WAL)
    /// - Skips schema validation (the leader already validated)
    /// - Still indexes, processes projections/pipelines, and broadcasts to WebSocket clients
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn ingest_replicated(&self, event: &Event) -> Result<()> {
        if event.event_type_str() == feed::MODEL_EVENT {
            return self.replicate_commit(event);
        }
        #[cfg(feature = "server")]
        let timer = self.metrics.ingestion_duration_seconds.start_timer();

        let _resident = self.cache_residency_gate.read();
        let resident_bytes = event.resident_bytes();
        let mut events = self.events.write();
        let offset = events.len();

        // Index the event
        self.index.index_event(
            event.id,
            event.entity_id_str(),
            event.event_type_str(),
            event.timestamp,
            ValidWindow::of(event),
            offset,
        )?;

        // Process through projections
        let projections = self.projections.read();
        projections.process_event(event)?;
        drop(projections);

        // Process through pipelines
        let pipeline_results = self.pipeline_manager.process_event(event);
        if !pipeline_results.is_empty() {
            tracing::debug!(
                "Replicated event {} processed by {} pipeline(s)",
                event.id,
                pipeline_results.len()
            );
        }

        // A follower adopts the leader's version rather than assigning its
        // own. Counting here would renumber the leader's history and the two
        // would disagree about what version an entity is at.
        self.observe_entity_version(event);

        if !self.read_only
            && let Some(storage) = &self.storage
        {
            storage.read().append_event(event.clone())?;
        }

        // Store the event in memory
        self.observe_feed_head(event, events.len() + 1);
        events.push(event.clone());
        self.charge_resident(event, resident_bytes);
        let total_events = events.len();
        drop(events);

        // Broadcast to in-process subscribers + optional WS.
        self.broadcast_ingested(Arc::new(event.clone()), resident_bytes);

        // Update metrics
        #[cfg(feature = "server")]
        {
            self.metrics.events_ingested_total.inc();
            self.metrics
                .events_ingested_by_type
                .with_label_values(&[event.event_type_str()])
                .inc();
            self.metrics.storage_events_total.set(total_events as i64);
        }

        let mut total = self.total_ingested.write();
        *total += 1;

        #[cfg(feature = "server")]
        timer.observe_duration();

        tracing::debug!(
            "Replicated event ingested: {} (offset: {})",
            event.id,
            offset
        );

        Ok(())
    }

    /// Get the current version for an entity in `tenant_id`, as persisted on
    /// its latest event. Returns 0 if the entity has no events in that tenant.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn get_entity_version(&self, tenant_id: &str, entity_id: &str) -> u64 {
        self.entity_versions
            .get(&entity_version_key(tenant_id, entity_id))
            .map_or(0, |v| *v)
    }

    fn broadcast_store_ring(&self, event: Arc<Event>, resident_bytes: u64) {
        let delivered = self.event_broadcast_tx.send(event).is_ok();
        self.event_ring.observe(delivered, resident_bytes);
    }

    fn broadcast_ingested(&self, event: Arc<Event>, resident_bytes: u64) {
        #[cfg(feature = "server")]
        let for_websocket = Arc::clone(&event);
        self.broadcast_store_ring(event, resident_bytes);
        #[cfg(feature = "server")]
        self.websocket_manager.broadcast_event(for_websocket);
    }

    fn charge_entity_version(&self, key: &EntityVersionKey) {
        self.entity_versions_charge.ensure(
            &self.entity_versions,
            key,
            || key.clone(),
            || 0,
            (key.0.len() + key.1.len()) as u64,
        );
    }

    /// Raise an entity's version high-water mark to the version `event` carries.
    ///
    /// The version is READ from the event, never derived from how many events
    /// are resident. Lazy loading and cache eviction both leave partial history
    /// in memory, so a count over what is resident yields a number lower than
    /// the one already on disk, and the next conditional write reuses it.
    ///
    /// Monotonic by construction: replaying a WAL tail over an already-loaded
    /// archive, or loading the same event twice, cannot lower the mark.
    fn observe_entity_version(&self, event: &Event) {
        let version = u64::try_from(event.version).unwrap_or(0);
        self.raise_entity_version(event.tenant_id_str(), event.entity_id_str(), version);
    }

    fn raise_entity_version(&self, tenant_id: &str, entity_id: &str, version: u64) {
        let key = entity_version_key(tenant_id, entity_id);
        self.charge_entity_version(&key);
        self.entity_versions
            .entry(key)
            .and_modify(|current| *current = (*current).max(version))
            .or_insert(version);
    }

    fn mark_entity_version_resolved(&self, tenant_id: &str, entity_id: &str) {
        let key = entity_version_key(tenant_id, entity_id);
        self.version_entities_charge.ensure(
            &self.version_index_entities,
            &key,
            || key.clone(),
            || (),
            (key.0.len() + key.1.len()) as u64,
        );
    }

    /// Get the consumer registry for durable subscriptions.
    pub fn consumer_registry(&self) -> &ConsumerRegistry {
        &self.consumer_registry
    }

    /// Subscribe to every successfully-ingested event in this store.
    ///
    /// Returns a `tokio::sync::broadcast::Receiver` that yields an `Arc<Event>`
    /// for each ingest. Always available — does not require the `server`
    /// feature. Lagging receivers surface `RecvError::Lagged`.
    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<Arc<Event>> {
        self.event_broadcast_tx.subscribe()
    }

    /// Replace the default in-memory consumer registry with a durable one.
    ///
    /// Called during startup when system repositories are available, so that
    /// consumer cursors survive Core restarts via WAL persistence.
    pub fn set_consumer_registry(&mut self, registry: Arc<ConsumerRegistry>) {
        self.consumer_registry = registry;
    }

    /// Get the total number of events in the store (used as max offset for consumer ack).
    pub fn total_events(&self) -> usize {
        self.events.read().len()
    }

    /// Get events after a given offset, optionally filtered by event type prefixes.
    /// Used by consumer polling to fetch unprocessed events.
    pub fn events_after_offset(
        &self,
        offset: u64,
        filters: &[String],
        limit: usize,
    ) -> Vec<(u64, Event)> {
        let events = self.events.read();
        let start = offset as usize;
        if start >= events.len() {
            return vec![];
        }

        events[start..]
            .iter()
            .enumerate()
            .filter(|(_, event)| ConsumerRegistry::matches_filters(event.event_type_str(), filters))
            .take(limit)
            .map(|(i, event)| ((start + i + 1) as u64, event.clone()))
            .collect()
    }

    /// Get the WebSocket manager for this store
    #[cfg(feature = "server")]
    pub fn websocket_manager(&self) -> Arc<WebSocketManager> {
        Arc::clone(&self.websocket_manager)
    }

    /// Get the compaction manager for this store
    pub fn compaction_manager(&self) -> Option<Arc<CompactionManager>> {
        self.compaction_manager.as_ref().map(Arc::clone)
    }

    /// Get the schema registry for this store (v0.5 feature)
    pub fn schema_registry(&self) -> Arc<SchemaRegistry> {
        Arc::clone(&self.schema_registry)
    }

    /// Get the replay manager for this store (v0.5 feature)
    pub fn replay_manager(&self) -> Arc<ReplayManager> {
        Arc::clone(&self.replay_manager)
    }

    /// Get the pipeline manager for this store (v0.5 feature)
    pub fn pipeline_manager(&self) -> Arc<PipelineManager> {
        Arc::clone(&self.pipeline_manager)
    }

    /// Get the metrics registry for this store (v0.6 feature)
    #[cfg(feature = "server")]
    pub fn metrics(&self) -> Arc<MetricsRegistry> {
        Arc::clone(&self.metrics)
    }

    /// Get the projection manager for this store (v0.7 feature)
    pub fn projection_manager(&self) -> parking_lot::RwLockReadGuard<'_, ProjectionManager> {
        self.projections.read()
    }

    /// Register a custom projection at runtime.
    ///
    /// The projection will receive all future events via `process()`.
    /// Historical events are **not** replayed — only events ingested after
    /// registration will be processed by this projection.
    ///
    /// See [`register_projection_with_backfill`](Self::register_projection_with_backfill)
    /// to also process historical events.
    pub fn register_projection(
        &self,
        projection: Arc<dyn crate::application::services::projection::Projection>,
    ) {
        let mut pm = self.projections.write();
        pm.register(projection);
    }

    /// Eagerly reconstruct the in-memory event pile from the full Parquet
    /// archive.
    ///
    /// The default boot path (Step 2, issue #160) keeps Parquet cold and
    /// hydrates tenants lazily on first query — the multi-tenant server
    /// cannot fit every tenant in memory. Embedded single-store consumers
    /// like Prime are the opposite case: their projections *are* the
    /// queryable surface and never trigger the lazy query path, so the
    /// projections must be backfilled from the complete history.
    ///
    /// Call this *before* registering projections. The dedupe in
    /// `append_loaded_event` makes it safe to run after WAL recovery —
    /// events already replayed from the WAL are not double-counted.
    /// No-op (and `Ok(0)`) when no Parquet storage is configured, e.g.
    /// in-memory test mode.
    ///
    /// Marks every tenant present in the archive as loaded, so a later
    /// `ensure_tenant_loaded` for it takes the warm path.
    ///
    /// Returns the number of events newly loaded from Parquet.
    pub fn hydrate_all_from_storage(&self) -> Result<usize> {
        let Some(storage) = self.storage.as_ref().map(Arc::clone) else {
            return Ok(0);
        };

        let _resident = self.cache_residency_gate.read();
        // Listed before the load, so a file that lands in between is read again
        // by the first refresh and deduped, never skipped.
        let files_before_load = storage.read().list_parquet_files()?;
        let events = storage.read().load_all_events()?;
        self.refresh_state
            .lock()
            .mark_parquet_seen(files_before_load);
        let read_count = events.len();
        let tenants: Vec<String> = events
            .iter()
            .map(Event::tenant_id_str)
            .collect::<FastSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut applied = 0;
        for event in events {
            applied += usize::from(self.append_loaded_event(event));
        }
        // Every tenant in the archive is now fully in memory. Unmarked, the
        // first `ensure_tenant_loaded` for each re-reads its whole subtree and
        // applies nothing.
        for tenant in &tenants {
            self.tenant_loader.mark_loaded(tenant);
        }

        tracing::info!(
            read = read_count,
            applied = applied,
            "🔄 hydrate_all_from_storage: in-memory pile reconstructed from Parquet"
        );
        Ok(applied)
    }

    /// Get the projection status map (v0.13 feature)
    pub fn set_projection_status(&self, name: String, status: String) {
        self.projection_status_charge
            .insert(&self.projection_status, name, status, |k, v| {
                string_heap(k) + string_heap(v)
            });
    }

    pub fn projection_status(&self) -> Arc<FastDashMap<String, String>> {
        Arc::clone(&self.projection_status)
    }

    /// Get the webhook registry for this store (v0.11 feature)
    /// Geospatial index for coordinate-based queries (v2.0 feature)
    pub fn geo_index(&self) -> Arc<GeoIndex> {
        self.geo_index.clone()
    }

    /// Exactly-once processing registry (v2.0 feature)
    pub fn exactly_once(&self) -> Arc<ExactlyOnceRegistry> {
        self.exactly_once.clone()
    }

    /// Schema evolution manager (v2.0 feature)
    pub fn schema_evolution(&self) -> Arc<SchemaEvolutionManager> {
        self.schema_evolution.clone()
    }

    /// Get a read-locked snapshot of all events (for EventQL/GraphQL queries).
    ///
    /// Returns an `Arc` reference to the internal events vec, avoiding a full
    /// clone. The caller holds a read lock for the duration of the `Arc`
    /// lifetime — prefer short-lived usage.
    pub fn snapshot_events(&self) -> Vec<Event> {
        self.events.read().clone()
    }

    /// Compact token events for an entity by replacing matching events with a
    /// single merged event. Used by the embedded streaming feature.
    ///
    /// Returns `Ok(true)` if compaction was performed, `Ok(false)` if no
    /// matching events were found.
    ///
    /// **Note:** The merged event is processed through projections *without*
    /// clearing the removed events' projection state first. Projections that
    /// accumulate state (e.g., counters) should be designed to handle this
    /// (the merged event replaces individual tokens, not adds to them).
    ///
    /// **The merged event is a derived view and is never made durable.**
    /// Compaction reclaims memory; it does not rewrite history. The token
    /// events stay in the WAL and Parquet exactly as they were ingested, so a
    /// restart — or any reader that goes to the durable log — sees the original
    /// stream, not the merge. A caller that needs the merged result to survive
    /// must ingest it as an event of its own.
    ///
    /// The write lock is held for the swap + WAL write + index rebuild.
    /// The index rebuild is O(N) over all events, which is acceptable for
    /// embedded workloads but should not be called in hot paths for large stores.
    pub fn compact_entity_tokens(
        &self,
        entity_id: &str,
        token_event_type: &str,
        merged_event: Event,
    ) -> Result<bool> {
        // Reject writes in read-only (replica) mode before touching the WAL.
        self.ensure_writable()?;

        // Phase 1: Read-only check — do we have anything to compact?
        {
            let events = self.events.read();
            let has_tokens = events
                .iter()
                .any(|e| e.entity_id_str() == entity_id && e.event_type_str() == token_event_type);
            if !has_tokens {
                return Ok(false);
            }
        }

        // Phase 2: Process merged event through projections (no write lock held)
        let projections = self.projections.read();
        projections.process_event(&merged_event)?;
        drop(projections);

        // Phase 3: Acquire write lock for the swap + WAL + index rebuild
        let mut events = self.events.write();

        let affected_tenants: std::collections::BTreeSet<_> = events
            .iter()
            .filter(|event| {
                event.entity_id_str() == entity_id && event.event_type_str() == token_event_type
            })
            .map(|event| event.tenant_id_str().to_owned())
            .collect();
        self.release_resident_matching(&events, |e| {
            e.entity_id_str() == entity_id && e.event_type_str() == token_event_type
        });
        self.retain_events(&mut events, |e| {
            !(e.entity_id_str() == entity_id && e.event_type_str() == token_event_type)
        });

        self.charge_resident(&merged_event, merged_event.resident_bytes());
        events.push(merged_event);
        for tenant in affected_tenants {
            self.rebuild_tenant_feed(&tenant, &events);
        }

        // Rebuild entire index since retain() shifted event positions.
        // Errors here indicate a corrupt event (missing entity_id/event_type)
        // which should not happen for well-formed events. Log and continue
        // rather than failing the entire compaction.
        self.index.clear();
        for (offset, event) in events.iter().enumerate() {
            if let Err(e) = self.index.index_event(
                event.id,
                event.entity_id_str(),
                event.event_type_str(),
                event.timestamp,
                ValidWindow::of(event),
                offset,
            ) {
                tracing::warn!(
                    event_id = %event.id,
                    offset,
                    "Failed to re-index event during compaction: {e}"
                );
            }
        }

        Ok(true)
    }

    #[cfg(feature = "server")]
    pub fn webhook_registry(&self) -> Arc<WebhookRegistry> {
        Arc::clone(&self.webhook_registry)
    }

    /// Set the channel for async webhook delivery.
    /// Called during server startup to wire the delivery worker.
    #[cfg(feature = "server")]
    pub fn set_webhook_tx(&self, tx: mpsc::UnboundedSender<WebhookDeliveryTask>) {
        *self.webhook_tx.write() = Some(tx);
        tracing::info!("Webhook delivery channel connected");
    }

    /// Dispatch matching webhooks for a given event (non-blocking).
    #[cfg(feature = "server")]
    fn dispatch_webhooks(&self, event: &Event) {
        let matching = self.webhook_registry.find_matching(event);
        if matching.is_empty() {
            return;
        }

        let tx_guard = self.webhook_tx.read();
        if let Some(ref tx) = *tx_guard {
            for webhook in matching {
                let task = WebhookDeliveryTask {
                    webhook,
                    event: event.clone(),
                    _queued: Lease::new(Owner::WebhookQueue, event.resident_bytes()),
                };
                if let Err(e) = tx.send(task) {
                    tracing::warn!("Failed to queue webhook delivery: {}", e);
                }
            }
        }
    }

    /// Wait until every event queued at or before `seal_seq` is in a renamed
    /// archive file. A flush that took such an event, whether it started before
    /// or after the seal, may still be writing or may have failed and re-queued
    /// it; either way the sealed WAL segments are its only durable copy.
    fn await_durable_through(&self, seal_seq: u64) -> Result<()> {
        use crate::infrastructure::persistence::storage::Durability;
        let Some(storage) = self.storage.as_ref() else {
            return Ok(());
        };
        let deadline = std::time::Instant::now()
            + self
                .checkpoint_interval()
                .unwrap_or(std::time::Duration::from_secs(60));
        loop {
            // Short slices, so `storage.read()` is never held for the whole wait.
            let slice =
                deadline.min(std::time::Instant::now() + std::time::Duration::from_millis(50));
            let state = storage.read().wait_durability_through(seal_seq, slice);
            match state {
                Durability::Durable => return Ok(()),
                Durability::InFlight if std::time::Instant::now() < deadline => {}
                Durability::Queued if std::time::Instant::now() < deadline => {
                    storage.read().flush()?;
                }
                _ => {
                    return Err(crate::error::AllSourceError::StorageError(format!(
                        "checkpoint kept the WAL: events queued before the seal are not durable \
                         ({state:?})"
                    )));
                }
            }
        }
    }

    /// Manually flush any pending events to persistent storage
    pub fn flush_storage(&self) -> Result<()> {
        if let Some(ref storage) = self.storage {
            let storage = storage.read();
            storage.flush()?;
            tracing::info!("✅ Flushed events to persistent storage");
        }
        Ok(())
    }

    /// Run a checkpoint: flush pending Parquet batches, then truncate the
    /// WAL through the checkpoint point (Step 6 of the sustainable data
    /// strategy).
    ///
    /// Order matters. We flush Parquet first; only on success do we
    /// truncate the WAL. If the process crashes between the flush and the
    /// truncate, the WAL still contains the events that were just durably
    /// written, and recovery will replay them. The dedupe in
    /// `append_loaded_event` (index probe) makes that idempotent — the
    /// event is already in Parquet, so the lazy-load splice no-ops once
    /// the tenant is hydrated.
    ///
    /// The reverse order would be unsafe: a crash between truncate and
    /// flush would lose committed events.
    ///
    /// This bounds dirty-restart replay time to one checkpoint interval
    /// regardless of total dataset size — that's the load-bearing
    /// property for cold-start time as ingest rate grows.
    ///
    /// No-op when no WAL is configured (in-memory-only mode).
    pub fn checkpoint(&self) -> Result<()> {
        let Some(ref wal) = self.wal else {
            // No WAL (in-memory-only mode). Still refresh storage-size metrics in
            // case Parquet-only persistence is configured.
            #[cfg(feature = "server")]
            self.refresh_storage_metrics();
            return Ok(());
        };

        if self.read_only {
            return Ok(());
        }
        let _checkpoint = self.checkpoint_lock.lock();

        // Seal under the gate so every event in a sealed segment has already
        // reached the Parquet batch this flush drains. Events that arrive
        // after the seal land in the active segment, which is kept.
        let (active, seal_seq) = {
            let _sealing = self.durability_gate.write();
            let seal_seq = self
                .storage
                .as_ref()
                .map(|storage| storage.read().last_seq());
            (wal.seal()?, seal_seq)
        };
        #[cfg(test)]
        self.test_hook(|hooks| &mut hooks.checkpoint_after_seal);
        self.flush_storage()?;
        if let Some(seal_seq) = seal_seq {
            self.await_durable_through(seal_seq)?;
        }
        self.sync_feed_log()?;
        wal.remove_sealed(&active)?;
        tracing::debug!("✅ Checkpoint complete: Parquet flushed, sealed WAL segments retired");

        // Recompute on-disk storage size now that Parquet is flushed and the WAL
        // is truncated — the gauge reflects the post-checkpoint footprint.
        #[cfg(feature = "server")]
        self.refresh_storage_metrics();

        Ok(())
    }

    /// Public entrypoint to populate the on-disk storage gauges once, e.g. at boot
    /// so the dashboard's "storage" card is correct before the first checkpoint
    /// tick (and even when the checkpoint loop is disabled). Delegates to the
    /// internal refresh. No-op without persistent storage.
    #[cfg(feature = "server")]
    pub fn refresh_storage_metrics_now(&self) {
        self.refresh_storage_metrics();
    }

    /// Recompute the on-disk storage gauges from the real Parquet + WAL files and
    /// publish them to Prometheus: `allsource_storage_size_bytes` (Parquet bytes +
    /// WAL segment bytes), `allsource_parquet_files_total`, and
    /// `allsource_wal_segments_total`.
    ///
    /// These gauges were registered but never set, so they read a constant 0 — the
    /// dashboard's "storage" card therefore showed `—`. This is the population.
    ///
    /// HONESTY: this is a **platform/process-wide** figure — the size of the whole
    /// data directory across all tenants, not any single tenant's storage. It is
    /// surfaced as a platform metric and must not be presented as a tenant number.
    ///
    /// Called from the checkpoint loop (default every 60s), not the ingest hot
    /// path: it does one `statx` per Parquet file + per WAL segment. Best-effort —
    /// a stat error logs and leaves the previous gauge value in place rather than
    /// resetting it to a misleading 0.
    #[cfg(feature = "server")]
    fn refresh_storage_metrics(&self) {
        let Some(ref storage) = self.storage else {
            return;
        };

        let parquet_stats = match storage.read().stats() {
            Ok(stats) => stats,
            Err(e) => {
                tracing::warn!("storage-size metric refresh: failed to stat Parquet: {e}");
                return;
            }
        };

        let (wal_bytes, wal_segments) = match self.wal.as_ref() {
            Some(wal) => match wal.on_disk_stats() {
                Ok(stats) => stats,
                Err(e) => {
                    tracing::warn!("storage-size metric refresh: failed to stat WAL: {e}");
                    (0, 0)
                }
            },
            None => (0, 0),
        };

        let total_bytes = parquet_stats.total_size_bytes + wal_bytes;

        self.metrics
            .storage_size_bytes
            .set(total_bytes.min(i64::MAX as u64) as i64);
        self.metrics
            .parquet_files_total
            .set(parquet_stats.total_files as i64);
        self.metrics.wal_segments_total.set(wal_segments as i64);

        tracing::debug!(
            "storage-size metrics refreshed: {} bytes total ({} Parquet files, {} WAL segments)",
            total_bytes,
            parquet_stats.total_files,
            wal_segments
        );
    }

    /// Get the configured checkpoint cadence (used by background tasks).
    /// Run `stage` while nothing can create, rename, delete or append a file
    /// of this store: no checkpoint, no compaction or repack, no WAL append or
    /// Parquet flush. The WAL's buffered bytes are synced first, so the
    /// on-disk length covers every acknowledged event.
    ///
    /// `None` when a checkpoint did not finish within `checkpoint_wait` or the
    /// archive mutation guard stayed busy for `archive_wait`; the caller retries
    /// later. Lock order: checkpoint lock, archive guard, durability gate. The
    /// checkpoint loop takes only the first and last, so it waits on a freeze
    /// and never on compaction.
    #[cfg(feature = "offsite-backup")]
    pub fn with_backup_freeze<R>(
        &self,
        checkpoint_wait: std::time::Duration,
        archive_wait: std::time::Duration,
        stage: impl FnOnce() -> Result<R>,
    ) -> Result<Option<R>> {
        let Some(_checkpoint) = self.checkpoint_lock.try_lock_for(checkpoint_wait) else {
            return Ok(None);
        };
        let Some(_archive) =
            crate::infrastructure::persistence::archive_repack::archive_mutation_guard(Some(
                std::time::Instant::now() + archive_wait,
            ))
        else {
            return Ok(None);
        };
        let _gate = self.durability_gate.write();
        if let Some(wal) = &self.wal {
            wal.sync()?;
        }
        stage().map(Some)
    }

    pub fn checkpoint_interval(&self) -> Option<std::time::Duration> {
        self.checkpoint_interval_secs
            .map(std::time::Duration::from_secs)
    }

    /// Hydrate `tenant_id`'s persisted Parquet data into the in-memory
    /// pile if it isn't already loaded. Cheap on the warm path
    /// (DashMap probe); on the cold path it walks just that tenant's
    /// subtree (`load_events_for_tenant_without_commits`) and splices the events into
    /// `events`/`index`/`projections`/`entity_versions`.
    ///
    /// Concurrent first-callers for the same tenant serialize on a
    /// per-tenant Mutex (singleflight) so the disk read happens once.
    /// Other tenants are unaffected — distinct lock per tenant.
    ///
    /// Returns `Err` if the tenant_id fails the path-safety
    /// whitelist, directory listing fails, or another in-flight load
    /// holds the lock past the configured timeout. The caller (a
    /// query handler) is expected to surface that as a 5xx — see
    /// Step 2's "no infinite hangs" acceptance criterion. Individual
    /// unreadable files retain the tolerant query policy. Conditional
    /// writes use the integrity-aware path and require every file to load.
    ///
    /// On failure, `loaded` is NOT marked, so a transient error is
    /// retried on the next request rather than poisoning the tenant
    /// permanently. A future commit may add a circuit breaker if
    /// thrash becomes an issue.
    ///
    /// No-op (and Ok) when no Parquet storage is configured — the
    /// in-memory-only mode used by tests has nothing to hydrate.
    pub fn ensure_tenant_loaded(&self, tenant_id: &str) -> Result<()> {
        self.ensure_tenant_loaded_with_integrity(tenant_id, false)
    }

    fn ensure_tenant_loaded_with_integrity(
        &self,
        tenant_id: &str,
        require_complete: bool,
    ) -> Result<()> {
        self.ensure_tenant_loaded_budgeted(tenant_id, require_complete, None)
    }

    /// Limits for folding the version manifest.
    ///
    /// A fold streams one batch at a time and keeps two columns, so its peak
    /// memory is a batch however many files it reads. The cumulative row and
    /// decoded-byte ceilings therefore measure nothing it can exhaust, and
    /// leaving them in place would bar a file holding more than `max_rows`
    /// from ever being folded — a permanent refusal, not a budget.
    ///
    /// Compressed bytes stay: that one bounds the I/O a single resolve does,
    /// and a resolve stopping there resumes from the manifest.
    fn version_index_limits(&self) -> ArchiveReadLimits {
        ArchiveReadLimits {
            max_rows: u64::MAX,
            max_uncompressed_bytes: u64::MAX,
            ..self.strict_archive_limits.clone()
        }
    }

    /// Fold one entity's archived version into `entity_versions`, once.
    ///
    /// A conditional write must not assign a version that already exists on
    /// disk, so the archive has to be consulted before the first OCC write
    /// for an entity. The tenant's version manifest answers that in one file
    /// read; only files the manifest does not yet cover are read.
    ///
    /// The unit is the entity, not the tenant. Resolving the whole tenant
    /// made one append's cost scale with the tenant's history, so past the
    /// strict budget every conditional write to a large tenant failed and
    /// certified nothing, leaving each retry to pay the same cost and fail
    /// the same way (gh#321).
    ///
    /// An incomplete resolve refuses the write and says so as a retry, not a
    /// failure: the manifest kept the files it did fold, so the next attempt
    /// carries on from there.
    ///
    /// Concurrent callers for a cold entity may both scan. Folding is a max,
    /// so a duplicate scan costs time and changes nothing.
    /// Whether a conditional append to this entity would read the archive.
    ///
    /// A resolved entity's high-water mark is already in `entity_versions`, so
    /// the append is a pure in-memory write. One archive work slot is shared
    /// by every tenant in the process, so queueing such an append behind it
    /// serialises unrelated publishes and fails them on admission rather than
    /// on anything they needed (gh#321).
    #[cfg(feature = "server")]
    pub(crate) fn conditional_append_reads_archive(
        &self,
        tenant_id: &str,
        entity_id: &str,
    ) -> bool {
        self.storage.is_some()
            && !self.version_index_tenants.contains_key(tenant_id)
            && !self
                .version_index_entities
                .contains_key(&entity_version_key(tenant_id, entity_id))
    }

    fn ensure_version_for_entity(
        &self,
        tenant_id: &str,
        entity_id: &str,
        cancellation: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<()> {
        if self.version_index_tenants.contains_key(tenant_id)
            || self
                .version_index_entities
                .contains_key(&entity_version_key(tenant_id, entity_id))
        {
            return Ok(());
        }

        let Some(storage) = self.storage.as_ref().map(Arc::clone) else {
            self.mark_entity_version_resolved(tenant_id, entity_id);
            return Ok(());
        };

        let mut budget = ArchiveReadBudget::new(self.version_index_limits())
            .with_cancellation(cancellation.cloned());

        match storage
            .read()
            .resolve_entity_version(tenant_id, entity_id, &mut budget)?
        {
            ResolvedVersion::Complete(archived) => {
                if let Some(version) = archived {
                    self.raise_entity_version(tenant_id, entity_id, version);
                }
                self.mark_entity_version_resolved(tenant_id, entity_id);
                Ok(())
            }
            ResolvedVersion::Incomplete { remaining, reason } => {
                Err(crate::error::AllSourceError::ArchiveIndexIncomplete { remaining, reason })
            }
        }
    }

    fn ensure_tenant_loaded_budgeted(
        &self,
        tenant_id: &str,
        require_complete: bool,
        cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<()> {
        self.ensure_tenant_loaded_with_limits(
            tenant_id,
            require_complete,
            cancellation,
            &self.strict_archive_limits,
        )
    }

    /// Reject a conditional append before it takes a work slot.
    ///
    /// This deliberately does NOT warm the tenant's archive. A conditional
    /// write reads the versions it needs and nothing else; hydrating the whole
    /// tenant to authorise one append is what exhausted memory on a large
    /// archive, and the residency it bought was never required.
    #[cfg(feature = "server")]
    pub(crate) fn prepare_http_append(
        &self,
        event: &Event,
        cancellation: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        self.ensure_writable()?;
        self.validate_event(event)?;
        check_cancelled(Some(cancellation.as_ref()))
    }

    /// Refuse a cold load the process has no room for, before it allocates.
    ///
    /// The archive's size on disk and its footer row count are read rather
    /// than its decoded size, because the decoded size is only knowable by
    /// decoding it — which is the thing being decided. Both ratios are
    /// measured, not derived, so they are env knobs
    /// (`hydration_admission::DEFAULT_RESIDENT_BYTES_PER_ARCHIVE_BYTE`,
    /// `DEFAULT_RESIDENT_BYTES_PER_EVENT`).
    ///
    /// No eviction happens here. Trading warm tenants for a load that may
    /// still not fit is a worse outcome than refusing one request, and
    /// freeing Rust allocations does not reliably return pages to the
    /// kernel, so the eviction might not even move the number this checks.
    /// Headroom-driven eviction belongs after a load that succeeded —
    /// `enforce_cache_budget`.
    fn admit_hydration(
        &self,
        tenant_id: &str,
        storage: &Arc<RwLock<ParquetStorage>>,
    ) -> Result<()> {
        use crate::infrastructure::{
            observability::memory, persistence::hydration_admission as admission,
        };

        let available = memory::available_bytes();
        if available.is_none() {
            return Ok(());
        }
        let size = storage.read().tenant_archive_size(tenant_id)?;
        let archive = admission::Archive {
            bytes: size.bytes,
            rows: size.rows,
        };
        let costs = self.hydration_ratio.apply(admission::Costs::from_env());
        match admission::admit(archive, available, costs) {
            Ok(()) => Ok(()),
            Err(refusal) => {
                #[cfg(feature = "server")]
                self.metrics.hydration_refusals_total.inc();
                tracing::warn!(
                    tenant_id = tenant_id,
                    archive_bytes = size.bytes,
                    archive_rows = size.rows,
                    file_count = size.files,
                    needed_bytes = refusal.needed_bytes,
                    available_bytes = refusal.available_bytes,
                    resident_estimate_bytes = self.tenant_loader.total_bytes(),
                    "refusing to hydrate tenant: no room for its archive"
                );
                Err(AllSourceError::ArchiveHydrationRefused {
                    needed_bytes: refusal.needed_bytes,
                    available_bytes: refusal.available_bytes,
                })
            }
        }
    }

    fn ensure_tenant_loaded_with_limits(
        &self,
        tenant_id: &str,
        require_complete: bool,
        cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
        limits: &ArchiveReadLimits,
    ) -> Result<()> {
        let is_loaded = || {
            self.tenant_loader.is_loaded(tenant_id)
                && (!require_complete || self.tenant_loader.is_complete(tenant_id))
        };
        // Fast path: warm tenant. Avoids the Mutex altogether.
        if is_loaded() {
            return Ok(());
        }

        let mut budget = require_complete
            .then(|| ArchiveReadBudget::new(limits.clone()).with_cancellation(cancellation));

        let Some(storage) = self.storage.as_ref().map(Arc::clone) else {
            // No persistent storage to load from. Mark loaded so we
            // don't keep re-entering the slow path.
            self.tenant_loader
                .mark_loaded_with_integrity(tenant_id, true);
            return Ok(());
        };

        // Singleflight: get-or-insert the per-tenant lock and try to
        // acquire it within the timeout budget.
        let lock = self.tenant_loader.lock_for(tenant_id);
        let timeout = if let Some(budget) = &budget {
            self.tenant_loader.load_timeout().min(budget.remaining()?)
        } else {
            self.tenant_loader.load_timeout()
        };
        let _guard = lock.try_lock_for(timeout).ok_or_else(|| {
            AllSourceError::StorageError(format!(
                "ensure_tenant_loaded timed out after {timeout:?} waiting for in-flight load of \
                 tenant {tenant_id:?}"
            ))
        })?;

        // Re-check inside the lock — another thread may have completed
        // the load while we were waiting.
        if is_loaded() {
            return Ok(());
        }

        self.admit_hydration(tenant_id, &storage)?;

        let generation = {
            let _resident = if let Some(budget) = &budget {
                self.cache_residency_gate
                    .try_read_for(budget.remaining()?)
                    .ok_or_else(|| {
                        AllSourceError::StorageError(
                            "Strict archive residency lock timed out".into(),
                        )
                    })?
            } else {
                self.cache_residency_gate.read()
            };
            self.cache_generations
                .get(tenant_id)
                .map_or(0, |value| *value)
        };
        let started = std::time::Instant::now();
        let (events, commits, complete) = {
            let storage = if let Some(budget) = &budget {
                storage.try_read_for(budget.remaining()?).ok_or_else(|| {
                    AllSourceError::StorageError("Strict archive storage lock timed out".into())
                })?
            } else {
                storage.read()
            };
            storage.load_events_for_tenant_without_commits(tenant_id, budget.as_mut())?
        };
        if complete {
            for commit in &commits {
                self.raise_entity_version(tenant_id, &commit.entity, commit.version);
            }
        }
        let read_count = events.len();

        let resident = if let Some(budget) = &budget {
            self.cache_residency_gate
                .try_read_for(budget.remaining()?)
                .ok_or_else(|| {
                    AllSourceError::StorageError("Strict archive residency lock timed out".into())
                })?
        } else {
            self.cache_residency_gate.read()
        };
        if self
            .cache_generations
            .get(tenant_id)
            .map_or(0, |value| *value)
            != generation
        {
            return Err(AllSourceError::StorageError(
                "Archive cache changed while loading retained history".into(),
            ));
        }
        let resident_before = self.tenant_resident.bytes_for(tenant_id);
        let mut applied = 0;
        let load_result = (|| -> Result<()> {
            for event in events {
                if let Some(budget) = &budget {
                    budget.check()?;
                }
                if complete {
                    if event.version < 0 {
                        return Err(AllSourceError::StorageError(
                            "Archived entity version cannot be represented".into(),
                        ));
                    }
                    self.observe_entity_version(&event);
                }
                applied += usize::from(self.append_loaded_event(event));
            }
            if let Some(budget) = &budget {
                budget.check()?;
            }
            Ok(())
        })();
        load_result?;
        if complete && applied > 0 {
            // A partial or deduplicated load would understate the ratio.
            let resident = self
                .tenant_resident
                .bytes_for(tenant_id)
                .saturating_sub(resident_before);
            if let Ok(size) = storage.read().tenant_archive_size(tenant_id) {
                self.hydration_ratio.record(resident, size.bytes);
            }
        }
        self.tenant_loader
            .mark_loaded_with_integrity(tenant_id, complete);
        if complete {
            self.version_tenants_charge.ensure(
                &self.version_index_tenants,
                tenant_id,
                || tenant_id.to_string(),
                || (),
                tenant_id.len() as u64,
            );
        }
        drop(resident);

        tracing::info!(
            tenant_id = tenant_id,
            read = read_count,
            applied = applied,
            elapsed_ms = started.elapsed().as_millis() as u64,
            rss_bytes = crate::infrastructure::observability::memory::resident_set_bytes(),
            "ensure_tenant_loaded: tenant hydrated"
        );

        // Budget check (Step 3 #3). After splicing the new
        // tenant in, evict LRU tenants until we're back under
        // budget. Excludes the just-loaded tenant from the
        // candidate set — otherwise a single oversized tenant
        // would evict itself in a tight loop. If no other tenant
        // is loaded, accept the over-budget state and log a
        // warning so ops can see it.
        self.enforce_cache_budget(tenant_id);

        // Refresh the resident-bytes gauge — covers both the
        // load-with-no-eviction case and the post-eviction state.
        #[cfg(feature = "server")]
        self.metrics
            .cache_bytes
            .set(self.tenant_loader.total_bytes() as i64);

        Ok(())
    }

    /// Walks the LRU until total resident bytes are within the
    /// configured budget, calling `evict_tenant` on each victim.
    /// Excludes `recently_touched` from the candidate set so we
    /// don't evict the tenant that just triggered the call. Step 3
    /// #3 entry point.
    ///
    /// No-op when no budget is set or when already under budget —
    /// most queries take the early-return fast path. Eviction is
    /// the cold path; with a well-sized budget this only fires
    /// during warm-up of new tenants past the working-set size.
    ///
    /// Measured headroom triggers it as well as the estimate. The estimate
    /// read 554 MB against a 2 GiB budget while the process held 3.3 GB, so
    /// on the estimate alone eviction never fired and the cache grew until
    /// the kernel intervened (gh#321). The estimate stays because it is
    /// per-tenant and so can order the victims; the kernel's figure says
    /// whether to start.
    fn enforce_cache_budget(&self, recently_touched: &str) {
        if !self.tenant_loader.over_budget() && self.has_memory_headroom() {
            return;
        }
        self.evict_lru_until(recently_touched, || {
            !self.tenant_loader.over_budget() && self.has_memory_headroom()
        });
    }

    /// Applies the byte budget with no tenant exempt. Called on a timer, so it
    /// ignores kernel headroom: when available memory stays under the reserve,
    /// evicting frees nothing the kernel can see, and a headroom-driven loop
    /// would empty the cache on every tick.
    pub fn enforce_cache_budget_now(&self) {
        if !self.tenant_loader.over_budget() {
            return;
        }
        self.evict_lru_until("", || !self.tenant_loader.over_budget());
    }

    fn evict_lru_until(&self, recently_touched: &str, satisfied: impl Fn() -> bool) {
        loop {
            let Some(victim) = self.tenant_loader.pick_lru_excluding(recently_touched) else {
                tracing::warn!(
                    cache_bytes = self.tenant_loader.total_bytes(),
                    budget = self.tenant_loader.byte_budget(),
                    available_bytes =
                        crate::infrastructure::observability::memory::available_bytes(),
                    recently_touched = recently_touched,
                    "cache over budget but no other tenant available to evict — \
                     a single tenant exceeds the budget; consider raising it"
                );
                return;
            };
            if !self.try_evict_tenant(&victim) {
                tracing::warn!(
                    tenant_id = victim,
                    "cache eviction refused; retaining resident history"
                );
                return;
            }
            if satisfied() {
                return;
            }
        }
    }

    /// True when the kernel still reports the configured reserve free, and
    /// when the platform reports nothing.
    fn has_memory_headroom(&self) -> bool {
        crate::infrastructure::observability::memory::has_headroom(
            crate::infrastructure::persistence::hydration_admission::reserve_from_env(),
        )
    }

    /// True iff this tenant is resident: `ensure_tenant_loaded` succeeded
    /// for it, or `hydrate_all_from_storage` found it in the archive, and
    /// it has not been evicted since. Diagnostic / testing API.
    pub fn is_tenant_loaded(&self, tenant_id: &str) -> bool {
        self.tenant_loader.is_loaded(tenant_id)
    }

    /// Drop `tenant_id` from the in-memory cache. Step 3 #2 of the
    /// sustainable data strategy.
    ///
    /// Removes every event for this tenant from the events Vec,
    /// rebuilds the index for the retained events
    /// (Vec offsets shift on remove, so the index has to be
    /// rebuilt), and resets the tenant_loader bookkeeping so a
    /// subsequent query triggers a fresh `ensure_tenant_loaded`.
    ///
    /// **Parquet is canonical, in-memory is just cache.** This
    /// only affects the in-memory side. Pending or in-flight archive writes,
    /// read-only stores and stores without an archive retain their cache.
    /// Eviction is best-effort; a later query reloads completed archive writes.
    ///
    /// Projection state is NOT rolled back. Projections accumulate
    /// across boots and tenants (their durability story is
    /// separate); subtracting them would need replay support that
    /// doesn't exist in this commit. After eviction + re-load,
    /// projections may double-count the re-loaded events. Step 3
    /// #4's stress test only asserts the cache budget is held; a
    /// future commit will tackle projection-aware eviction.
    ///
    /// Locking: takes the events write lock for the full duration
    /// of the filter + re-index. Concurrent ingest blocks until
    /// done. Eviction is the cold path; the working set should
    /// stay in budget so this rarely fires.
    pub fn evict_tenant(&self, tenant_id: &str) {
        self.try_evict_tenant(tenant_id);
    }

    fn try_evict_tenant(&self, tenant_id: &str) -> bool {
        let _resident = self.cache_residency_gate.write();
        let Some(storage) = &self.storage else {
            // There is no archive from which to reconstruct an in-memory store.
            return false;
        };
        if self.read_only {
            return false;
        }
        // Never perform or wait for disk I/O under the exclusive cache gate.
        // A pending or in-flight flush means memory still owns queryable data.
        let Some(storage) = storage.try_write() else {
            return false;
        };
        if storage.has_pending_tenant_events(tenant_id) {
            return false;
        }
        {
            self.cache_generations_charge.ensure(
                &self.cache_generations,
                tenant_id,
                || tenant_id.to_string(),
                || 0,
                tenant_id.len() as u64,
            );
            let mut generation = self
                .cache_generations
                .entry(tenant_id.to_string())
                .or_insert(0);
            let Some(next) = generation.checked_add(1) else {
                return false;
            };
            *generation = next;
        }
        let mut events = self.events.write();
        let before = events.len();
        let evicted_bytes = self.tenant_loader.bytes_for(tenant_id);

        self.release_resident_matching(&events, |e| e.tenant_id_str() == tenant_id);
        self.retain_events(&mut events, |e| e.tenant_id_str() != tenant_id);
        self.feed_indexes_charge
            .forget(&self.feed_indexes, tenant_id, tenant_id.len() as u64);
        self.feed_indexes.remove(tenant_id);
        let after = events.len();
        let dropped = before - after;

        if dropped == 0 {
            // Tenant had no events in memory. Still clear loader
            // state (e.g. a "loaded with zero events" marker) so
            // is_tenant_loaded reports the right thing.
            self.tenant_loader.mark_unloaded(tenant_id);
            return true;
        }

        // Rebuild the index — Vec offsets shifted under retain().
        //
        // entity_versions must NOT be rebuilt here: it is a
        // high-water mark of persisted versions, not a census of resident
        // events, and dropping one tenant's cache lowers no entity's version
        // on disk.
        self.index.clear();
        for (offset, event) in events.iter().enumerate() {
            if let Err(e) = self.index.index_event(
                event.id,
                event.entity_id_str(),
                event.event_type_str(),
                event.timestamp,
                ValidWindow::of(event),
                offset,
            ) {
                tracing::error!(
                    "Failed to re-index event during eviction of {}: {}",
                    tenant_id,
                    e
                );
            }
        }
        // retain() keeps the old capacity, which is the memory an eviction
        // exists to return.
        events.shrink_to_fit();
        self.tenant_loader.mark_unloaded(tenant_id);

        // total_ingested under Steps 2-3 means "events currently
        // resident in memory". Subtract what we just dropped.
        let mut t = self.total_ingested.write();
        *t = t.saturating_sub(dropped as u64);
        drop(t);
        drop(events);

        // Step 3 #4: cache observability. Increment the eviction
        // counter, refresh the resident-bytes gauge.
        #[cfg(feature = "server")]
        {
            self.metrics.cache_evictions_total.inc();
            self.metrics
                .cache_bytes
                .set(self.tenant_loader.total_bytes() as i64);
        }

        tracing::info!(
            tenant_id = tenant_id,
            events_dropped = dropped,
            bytes_freed = evicted_bytes,
            "evicted tenant from memory cache"
        );
        true
    }

    /// Approximate resident bytes a single tenant occupies in the
    /// in-memory cache. Step 3 budget-tracking input. 0 for cold
    /// or evicted tenants.
    pub fn tenant_resident_bytes(&self, tenant_id: &str) -> u64 {
        self.tenant_loader.bytes_for(tenant_id)
    }

    /// Sum of resident-byte estimates across every loaded tenant.
    /// What the budget check compares against.
    pub fn cache_resident_bytes(&self) -> u64 {
        self.tenant_loader.total_bytes()
    }

    /// Measured resident bytes per tenant: `Event::resident_bytes()` over
    /// every in-memory event, hydrated, ingested or recovered.
    pub fn tenant_measured_resident(&self) -> &TenantResident {
        &self.tenant_resident
    }

    fn charge_resident(&self, event: &Event, bytes: u64) {
        self.events_resident.add(bytes);
        self.tenant_resident.add(event.tenant_id_str(), bytes);
    }

    fn release_resident_matching(&self, events: &[Event], matches: impl Fn(&Event) -> bool) {
        for event in events.iter().filter(|event| matches(event)) {
            let bytes = event.resident_bytes();
            self.events_resident.sub(bytes);
            self.tenant_resident.sub(event.tenant_id_str(), bytes);
        }
    }

    /// Splice a single loaded event into the in-memory structures
    /// (events vec, index, projections, entity_versions) atomically
    /// w.r.t. concurrent ingest. Used by `ensure_tenant_loaded`.
    ///
    /// The WAL recovery path on boot has its own (single-threaded)
    /// variant inline because boot can't race with ingest. This
    /// helper is the variant safe to call while traffic is flowing
    /// — it holds the events write lock across the index/offset
    /// assignment so (offset, push) stays atomic.
    ///
    /// Dedupes against events already in memory by event ID. Two
    /// paths can surface the same event:
    /// 1. WAL recovery on boot pushed it into memory.
    /// 2. The event was then checkpointed to Parquet and the
    ///    WAL truncated. A later ensure_tenant_loaded re-reads
    ///    the Parquet file, including this event.
    ///
    /// Without the dedupe, step 2 would double-count the event.
    /// The check is O(1) — DashMap probe by UUID — and the
    /// alternative (loading every tenant before truncating WAL)
    /// would defeat the lazy-load.
    fn append_loaded_event(&self, event: Event) -> bool {
        if event.event_type_str() == feed::MODEL_EVENT {
            self.observe_entity_version(&event);
            return false;
        }
        let mut events = self.events.write();
        if self.index.get_by_id(&event.id).is_some() {
            return false;
        }

        let event_bytes = event.estimated_size_bytes();
        let tenant = event.tenant_id_str().to_string();

        let offset = events.len();

        if let Err(e) = self.index.index_event(
            event.id,
            event.entity_id_str(),
            event.event_type_str(),
            event.timestamp,
            ValidWindow::of(&event),
            offset,
        ) {
            tracing::error!("Failed to index loaded event {}: {}", event.id, e);
        }

        if let Err(e) = self.projections.read().process_event(&event) {
            tracing::error!("Failed to project loaded event {}: {}", event.id, e);
        }

        self.observe_entity_version(&event);

        self.observe_feed_head(&event, events.len() + 1);
        self.charge_resident(&event, event.resident_bytes());
        events.push(event);
        // Account for the bytes AFTER the push so a panic in the
        // index/projection path doesn't leave the counter inflated.
        // The DashMap update is itself the last fallible step.
        self.tenant_loader.add_bytes(&tenant, event_bytes);
        *self.total_ingested.write() += 1;
        true
    }

    /// Validate an event before ingestion
    fn validate_event(&self, event: &Event) -> Result<()> {
        // EntityId and EventType value objects already validate non-empty in their constructors
        // So these checks are now redundant, but we keep them for explicit validation
        if event.entity_id_str().is_empty() {
            return Err(AllSourceError::ValidationError(
                "entity_id cannot be empty".to_string(),
            ));
        }

        if event.event_type_str().is_empty() {
            return Err(AllSourceError::ValidationError(
                "event_type cannot be empty".to_string(),
            ));
        }

        // Reject system namespace events from user-facing ingestion.
        // System events are written exclusively via SystemMetadataStore.
        if event.event_type().is_system() {
            return Err(AllSourceError::ValidationError(
                "Event types starting with '_system.' are reserved for internal use".to_string(),
            ));
        }

        Ok(())
    }

    /// Reset a projection by clearing its state and reprocessing all events
    pub fn reset_projection(&self, name: &str) -> Result<usize> {
        let projection_manager = self.projections.read();
        let projection = projection_manager.get_projection(name).ok_or_else(|| {
            AllSourceError::EntityNotFound(format!("Projection '{name}' not found"))
        })?;

        // Clear existing state
        projection.clear();

        // Reprocess all events through this projection
        let events = self.events.read();
        let mut reprocessed = 0usize;
        for event in events.iter() {
            if projection.process(event).is_ok() {
                reprocessed += 1;
            }
        }

        Ok(reprocessed)
    }

    /// Get a single event by its UUID
    pub fn get_event_by_id(&self, event_id: &uuid::Uuid) -> Result<Option<Event>> {
        if let Some(offset) = self.index.get_by_id(event_id) {
            let events = self.events.read();
            Ok(events.get(offset).cloned())
        } else {
            Ok(None)
        }
    }

    /// Resolves `ids` for `tenant` with eviction held off. The flag is true
    /// when the tenant's whole history was resident for every lookup, so an
    /// [`TenantHit::Absent`] id is gone from the store (trimmed or compacted
    /// away), not merely evicted.
    pub fn resolve_for_tenant(&self, tenant: &str, ids: &[uuid::Uuid]) -> (Vec<TenantHit>, bool) {
        let _resident = self.cache_residency_gate.read();
        let complete = self.storage.is_none()
            || (self.tenant_loader.is_loaded(tenant) && self.tenant_loader.is_complete(tenant));
        let events = self.events.read();
        let hits = ids
            .iter()
            .map(|id| {
                match self
                    .index
                    .get_by_id(id)
                    .and_then(|offset| events.get(offset))
                    .filter(|event| event.id == *id)
                {
                    Some(event) if event.tenant_id_str() == tenant => {
                        TenantHit::Resident(Box::new(event.clone()))
                    }
                    Some(_) => TenantHit::OtherTenant,
                    None => TenantHit::Absent,
                }
            })
            .collect();
        (hits, complete)
    }

    #[cfg(test)]
    pub(crate) fn remove_entity_for_test(&self, entity: &str) {
        let mut events = self.events.write();
        self.retain_events(&mut events, |e| e.entity_id_str() != entity);
    }

    /// Every later load of `tenant` times out after `timeout`.
    #[cfg(test)]
    pub(crate) fn block_tenant_loads_for_test(
        &mut self,
        tenant: &str,
        timeout: std::time::Duration,
    ) {
        self.tenant_loader = Arc::new(TenantLoader::with_timeout(timeout));
        let lock = self.tenant_loader.lock_for(tenant);
        std::mem::forget(lock.lock());
        std::mem::forget(lock);
    }

    /// A resident event by UUID, cloned only when it belongs to `tenant`.
    pub fn resident_event_for_tenant(&self, event_id: &uuid::Uuid, tenant: &str) -> Option<Event> {
        let offset = self.index.get_by_id(event_id)?;
        let events = self.events.read();
        let event = events.get(offset)?;
        (event.id == *event_id && event.tenant_id_str() == tenant).then(|| event.clone())
    }

    /// Geo query within `tenant`, with the resident bytes of every event it cloned.
    pub fn geo_query_for_tenant(
        &self,
        request: &crate::infrastructure::query::geospatial::GeoQueryRequest,
        tenant: &str,
    ) -> (
        Vec<crate::infrastructure::query::geospatial::GeoEventResult>,
        u64,
    ) {
        let geo_index = self.geo_index();
        let cloned = std::cell::Cell::new(0u64);
        let results = crate::infrastructure::query::geospatial::execute_geo_query(
            &|id| {
                let event = self.resident_event_for_tenant(&id, tenant)?;
                cloned.set(cloned.get() + event.resident_bytes());
                Some(event)
            },
            &geo_index,
            request,
        );
        (results, cloned.get())
    }

    /// Query events based on filters (optimized with indices).
    ///
    /// Ascending by `(timestamp, version)`, windowed by `request.limit`.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn query(&self, request: &QueryEventsRequest) -> Result<Vec<Event>> {
        self.query_window(request, 0, false)
            .map(|(events, _)| events)
    }

    /// [`Self::query`] under a read scope the request body cannot widen.
    pub fn query_scoped(
        &self,
        request: &QueryEventsRequest,
        scope: &ReadScope,
    ) -> Result<Vec<Event>> {
        self.query_window_scoped(request, 0, false, scope)
            .map(|(events, _)| events)
    }

    /// Query events and return only the requested window, plus the total number
    /// of matches the window was taken from.
    ///
    /// `request.limit` bounds the window; `offset` skips that many matches
    /// first; `descending` returns newest first. The returned total is the
    /// pre-window match count, which is what `total_count`/`has_more` need.
    ///
    /// Cost (issue #251). Matching still costs an O(N) index scan over the
    /// entity's/type's entries — that is inherent to reporting `total`, and this
    /// method does not pretend otherwise. What `limit` *does* bound is the
    /// ordering and the materialization: matches are held as borrowed
    /// references, the `offset + limit` window is partitioned off with
    /// `select_nth_unstable_by` (O(N)) and only that window is sorted
    /// (O(k log k)) and cloned. So a `limit=1` read over a 100k-event entity
    /// scans 100k index entries but sorts and clones one event, where it
    /// previously sorted and cloned 100k.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn query_window(
        &self,
        request: &QueryEventsRequest,
        offset: usize,
        descending: bool,
    ) -> Result<(Vec<Event>, usize)> {
        self.query_window_scoped(request, offset, descending, &ReadScope::unrestricted())
    }

    /// [`Self::query_window`] under a [`ReadScope`].
    ///
    /// Every read path in this store funnels through here, which is the point:
    /// a scope enforced in one API surface leaves the others open, and the
    /// surfaces that matter (HTTP, the embedded API, MCP) all end up on this
    /// method. The scope is a separate argument rather than a field on
    /// `QueryEventsRequest` **because that type is deserialized from the
    /// request body** — a caller could then widen its own scope by omitting the
    /// field.
    pub fn query_window_scoped(
        &self,
        request: &QueryEventsRequest,
        offset: usize,
        descending: bool,
        scope: &ReadScope,
    ) -> Result<(Vec<Event>, usize)> {
        self.query_window_scoped_ordered(
            request,
            offset,
            descending,
            scope,
            WindowOrder::RecordTime,
        )
    }

    /// [`Self::query_window_scoped`] ordered by `order` instead of record time.
    pub fn query_window_scoped_ordered(
        &self,
        request: &QueryEventsRequest,
        offset: usize,
        descending: bool,
        scope: &ReadScope,
        order: WindowOrder,
    ) -> Result<(Vec<Event>, usize)> {
        // Reject a payload filter that cannot be applied, BEFORE doing any
        // work. `apply_filters` parses it per event with `if let Ok(..)`, so an
        // unparseable filter degraded into NO filter: the query answered with
        // every event the caller had asked to exclude, `total_count` agreed,
        // and nothing in the response said the filter had been dropped. A
        // filter must fail closed — loudly — not open.
        if let Some(filter) = &request.payload_filter
            && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(filter).is_err()
        {
            return Err(AllSourceError::InvalidInput(format!(
                "invalid 'payload_filter': expected a JSON object of field/value \
                 pairs, got '{filter}'"
            )));
        }

        // Lazy-load gate (Step 2): if the request scopes to a tenant,
        // make sure that tenant's persisted data is in memory before
        // running the in-memory index lookup. First call for a cold
        // tenant blocks here for the disk read (single-digit seconds
        // on ~100k events); warm tenants take the DashMap fast path
        // and add no measurable latency.
        //
        // Errors propagate as `Err`; the HTTP layer turns that into
        // a 5xx, which is the explicit "no infinite hangs" contract
        // from the Step 2 acceptance criteria.
        //
        // Unfiltered (cross-tenant) queries — `tenant_id = None` —
        // run against whatever is currently in memory. They cannot
        // pre-load every tenant without defeating the whole point
        // of the lazy-load model. In practice the gateway always
        // injects an auth-derived `tenant_id`; an unfiltered query
        // is admin-only and gets degraded results until a future
        // commit adds an explicit "load all tenants" admin path.
        if let Some(ref tenant_id) = request.tenant_id {
            match self.ensure_tenant_loaded(tenant_id) {
                Ok(()) => {
                    // LRU touch — the most-recently-queried tenant moves
                    // to the back of the eviction queue. Cheap (single
                    // DashMap insert), called on every per-tenant query.
                    self.tenant_loader.touch(tenant_id);
                }
                // A tenant too large to be resident can still answer a
                // question about one entity, and that is the question the
                // publish path asks. Reading the entity out of the archive
                // costs the entity's events, not the tenant's history.
                Err(AllSourceError::ArchiveHydrationRefused { .. })
                    if request.entity_id.is_some() =>
                {
                    return self
                        .query_window_from_archive(request, offset, descending, scope, order);
                }
                Err(error) => return Err(error),
            }
        }

        // Determine query type for metrics (v0.6 feature)
        let query_type = if request.entity_id.is_some() {
            "entity"
        } else if request.event_type.is_some() {
            "type"
        } else if request.event_type_prefix.is_some() {
            "type_prefix"
        } else {
            "full_scan"
        };

        // Start metrics timer (v0.6 feature)
        #[cfg(feature = "server")]
        let timer = self
            .metrics
            .query_duration_seconds
            .with_label_values(&[query_type])
            .start_timer();

        // Increment query counter (v0.6 feature)
        #[cfg(feature = "server")]
        self.metrics
            .queries_total
            .with_label_values(&[query_type])
            .inc();

        let events = self.events.read();

        // Use index for fast lookups
        let offsets: Vec<usize> = if let Some(entity_id) = &request.entity_id {
            // Use entity index
            self.index
                .get_by_entity(entity_id)
                .map(|entries| self.filter_entries(entries, request))
                .unwrap_or_default()
        } else if let Some(event_type) = &request.event_type {
            // Use type index (exact match)
            self.index
                .get_by_type(event_type)
                .map(|entries| self.filter_entries(entries, request))
                .unwrap_or_default()
        } else if let Some(prefix) = &request.event_type_prefix {
            // Use type index (prefix match)
            let entries = self.index.get_by_type_prefix(prefix);
            self.filter_entries(entries, request)
        } else {
            // Full scan (less efficient but necessary for complex queries)
            (0..events.len()).collect()
        };

        // Apply remaining filters against BORROWED events — cloning happens
        // only for the window that survives the selection below. Each match
        // carries its scan position, which is the final tie-breaker and makes
        // the ordering a *total* order; that is what lets the partial selection
        // below produce exactly what a stable full sort would have.
        let mut matches: Vec<(usize, &Event)> = offsets
            .iter()
            .filter_map(|&event_offset| events.get(event_offset))
            .filter(|event| scope.permits(event.entity_id().as_str()))
            .filter(|event| self.apply_filters(event, request))
            .enumerate()
            .collect();

        // Total is the match count before windowing — callers surface it as
        // `total_count`/`has_more`.
        let total = matches.len();

        let comparator = |a: &(usize, &Event), b: &(usize, &Event)| {
            let ascending = compare_query_order(a.1, b.1, order).then_with(|| a.0.cmp(&b.0));
            if descending {
                ascending.reverse()
            } else {
                ascending
            }
        };

        // Bounded selection (issue #251): sort only the requested window.
        select_window(&mut matches, offset, request.limit, comparator);

        // Apply the offset. `limit` is already accounted for: either the window
        // was truncated by `select_window`, or it covered the whole match set.
        let results: Vec<Event> = matches
            .into_iter()
            .skip(offset)
            .map(|(_, event)| event.clone())
            .collect();

        // Record query results count (v0.6 feature)
        #[cfg(feature = "server")]
        {
            self.metrics
                .query_results_total
                .with_label_values(&[query_type])
                .inc_by(results.len() as u64);
            timer.observe_duration();
        }

        Ok((results, total))
    }

    /// Answer an entity-scoped query out of the archive, for a tenant that
    /// cannot be made resident.
    ///
    /// Filters, ordering and windowing are the resident path's: the predicate
    /// is `apply_filters` itself and the comparator is `compare_query_order`
    /// with the same scan-position tie-breaker, so the two paths cannot disagree
    /// about what matches or in what order. For a single entity `version` is
    /// already unique, so the scan position never decides anything here.
    ///
    /// Unreadable files are skipped and logged, which is the tolerant query
    /// policy the resident path also applies — a corrupt file must not brick
    /// every read for the tenant. A skipped file means the answer may be
    /// short, and nothing in the response can distinguish that from the
    /// entity having no more events, so it is logged at `warn`.
    fn query_window_from_archive(
        &self,
        request: &QueryEventsRequest,
        offset: usize,
        descending: bool,
        scope: &ReadScope,
        order: WindowOrder,
    ) -> Result<(Vec<Event>, usize)> {
        let (Some(tenant_id), Some(entity_id)) =
            (request.tenant_id.as_deref(), request.entity_id.as_deref())
        else {
            return Ok((Vec::new(), 0));
        };
        if !scope.permits(entity_id) {
            return Ok((Vec::new(), 0));
        }
        let Some(storage) = self.storage.as_ref() else {
            return Ok((Vec::new(), 0));
        };

        let (events, skipped) = storage
            .read()
            .load_entity_events_for_tenant(tenant_id, entity_id)?;
        if skipped > 0 {
            tracing::warn!(
                tenant_id = tenant_id,
                entity_id = entity_id,
                skipped_files = skipped,
                "entity-scoped archive read skipped unreadable files; result may be short"
            );
        }

        for event in &events {
            self.observe_entity_version(event);
        }

        let mut matches: Vec<(usize, Event)> = events
            .into_iter()
            .filter(|event| event.event_type_str() != feed::MODEL_EVENT)
            .filter(|event| self.apply_filters(event, request))
            .enumerate()
            .collect();
        let total = matches.len();

        let comparator = |a: &(usize, Event), b: &(usize, Event)| {
            let ascending = compare_query_order(&a.1, &b.1, order).then_with(|| a.0.cmp(&b.0));
            if descending {
                ascending.reverse()
            } else {
                ascending
            }
        };
        select_window(&mut matches, offset, request.limit, comparator);

        let results: Vec<Event> = matches
            .into_iter()
            .skip(offset)
            .map(|(_, event)| event)
            .collect();
        Ok((results, total))
    }

    /// Both time axes, shared by the indexed and full-scan paths so they cannot
    /// disagree. Record bounds (`as_of`, `since`, `until`) read `recorded`;
    /// valid bounds read `valid`.
    fn within_time_axes(
        recorded: DateTime<Utc>,
        valid: ValidWindow,
        request: &QueryEventsRequest,
    ) -> bool {
        if let Some(as_of) = request.as_of
            && recorded > as_of
        {
            return false;
        }
        if let Some(since) = request.since
            && recorded < since
        {
            return false;
        }
        if let Some(until) = request.until
            && recorded > until
        {
            return false;
        }
        if let Some(as_of_valid) = request.as_of_valid
            && (valid.from > as_of_valid || valid.to.is_some_and(|to| to <= as_of_valid))
        {
            return false;
        }
        if let Some(since_valid) = request.since_valid
            && valid.from < since_valid
        {
            return false;
        }
        if let Some(until_valid) = request.until_valid
            && valid.from > until_valid
        {
            return false;
        }
        true
    }

    /// Filter index entries based on query parameters
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn filter_entries(&self, entries: Vec<IndexEntry>, request: &QueryEventsRequest) -> Vec<usize> {
        entries
            .into_iter()
            .filter(|entry| Self::within_time_axes(entry.timestamp, entry.valid, request))
            .map(|entry| entry.offset)
            .collect()
    }

    /// Apply filters to an event
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn apply_filters(&self, event: &Event, request: &QueryEventsRequest) -> bool {
        // Tenant isolation: if a tenant_id is specified, only return events from that tenant
        if let Some(ref tid) = request.tenant_id
            && event.tenant_id_str() != tid
        {
            return false;
        }

        // Time ranges. `filter_entries` applies the same bounds to index entries
        // on the indexed branches only; the full-scan branch has no index entry
        // and must check the event itself. An index entry's window is its
        // event's, so the re-check on indexed paths is idempotent.
        if !Self::within_time_axes(event.timestamp, ValidWindow::of(event), request) {
            return false;
        }

        // Exclusion: drop events whose type starts with any excluded prefix
        // (comma-separated). Applied here, before sort+limit, so excluded events
        // never consume the result window.
        if let Some(ref excludes) = request.exclude_event_type_prefix {
            let et = event.event_type_str();
            if excludes
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .any(|p| et.starts_with(p))
            {
                return false;
            }
        }

        // Additional type filter if entity was primary
        if request.entity_id.is_some()
            && let Some(ref event_type) = request.event_type
            && event.event_type_str() != event_type
        {
            return false;
        }

        // Additional prefix filter if entity was primary
        if request.entity_id.is_some()
            && let Some(ref prefix) = request.event_type_prefix
            && !event.event_type_str().starts_with(prefix)
        {
            return false;
        }

        // Payload field filtering
        if let Some(ref filter_str) = request.payload_filter
            && let Ok(filter_obj) =
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(filter_str)
        {
            let payload = event.payload();
            for (key, expected_value) in &filter_obj {
                match payload.get(key) {
                    Some(actual_value) if actual_value == expected_value => {}
                    _ => return false,
                }
            }
        }

        true
    }

    /// Reconstruct entity state as of a specific timestamp, across every
    /// tenant, with the folded events in `history`.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn reconstruct_state(
        &self,
        entity_id: &str,
        as_of: Option<DateTime<Utc>>,
    ) -> Result<serde_json::Value> {
        self.entity_state(entity_id, as_of, None, true)
    }

    /// Fold an entity's events into its state. `tenant_id: None` folds every
    /// tenant's events for that entity id. `version` equals `event_count`, the
    /// number of events folded, so it is tenant-scoped whenever the fold is.
    pub fn entity_state(
        &self,
        entity_id: &str,
        as_of: Option<DateTime<Utc>>,
        tenant_id: Option<&str>,
        include_history: bool,
    ) -> Result<serde_json::Value> {
        self.entity_state_at(entity_id, as_of, None, tenant_id, include_history)
    }

    /// [`Self::entity_state`] on both time axes.
    ///
    /// With `as_of_valid` set, the events true at that instant are folded in
    /// valid-time order, so a correction with an earlier `valid_from` lands at
    /// its own position rather than at its record position. Without it the fold
    /// is in record order, as before. `as_of_valid` with no `as_of_recorded`
    /// bounds recording at now.
    pub fn entity_state_at(
        &self,
        entity_id: &str,
        as_of_recorded: Option<DateTime<Utc>>,
        as_of_valid: Option<DateTime<Utc>>,
        tenant_id: Option<&str>,
        include_history: bool,
    ) -> Result<serde_json::Value> {
        let order = if as_of_valid.is_some() {
            WindowOrder::ValidTime
        } else {
            WindowOrder::RecordTime
        };
        let (events, _) = self.query_window_scoped_ordered(
            &QueryEventsRequest {
                as_of_valid,
                since_valid: None,
                until_valid: None,
                entity_id: Some(entity_id.to_string()),
                event_type: None,
                tenant_id: tenant_id.map(str::to_string),
                as_of: as_of_recorded.or_else(|| as_of_valid.map(|_| Utc::now())),
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            },
            0,
            false,
            &ReadScope::unrestricted(),
            order,
        )?;

        if events.is_empty() {
            return Err(AllSourceError::EntityNotFound(entity_id.to_string()));
        }

        let mut merged_state = serde_json::json!({});
        for event in &events {
            if let serde_json::Value::Object(ref mut state_map) = merged_state
                && let serde_json::Value::Object(ref payload_map) = event.payload
            {
                for (key, value) in payload_map {
                    state_map.insert(key.clone(), value.clone());
                }
            }
        }

        let mut state = serde_json::json!({
            "entity_id": entity_id,
            "last_updated": events.last().map(|e| e.timestamp),
            "event_count": events.len(),
            "as_of": as_of_recorded,
            "current_state": merged_state,
            "version": events.len(),
        });
        if let Some(valid) = as_of_valid {
            state["as_of_valid"] = serde_json::json!(valid);
        }
        if include_history {
            state["history"] = serde_json::Value::Array(
                events
                    .iter()
                    .map(|e| {
                        serde_json::json!({
                            "event_id": e.id,
                            "type": e.event_type,
                            "timestamp": e.timestamp,
                            "payload": e.payload
                        })
                    })
                    .collect(),
            );
        }

        Ok(state)
    }

    /// Get snapshot from projection (faster than reconstructing)
    pub fn get_snapshot(&self, entity_id: &str) -> Result<serde_json::Value> {
        let projections = self.projections.read();

        if let Some(snapshot_projection) = projections.get_projection("entity_snapshots")
            && let Some(state) = snapshot_projection.get_state(entity_id)
        {
            return Ok(serde_json::json!({
                "entity_id": entity_id,
                "snapshot": state,
                "from_projection": "entity_snapshots"
            }));
        }

        Err(AllSourceError::EntityNotFound(entity_id.to_string()))
    }

    /// Get statistics about the event store
    pub fn stats(&self) -> StoreStats {
        let events = self.events.read();
        let index_stats = self.index.stats();

        StoreStats {
            total_events: events.len(),
            total_entities: index_stats.total_entities,
            total_event_types: index_stats.total_event_types,
            total_ingested: *self.total_ingested.read(),
        }
    }

    /// Get all unique streams (entity_ids) in the store
    pub fn list_streams(&self) -> Vec<StreamInfo> {
        self.index
            .get_all_entities()
            .into_iter()
            .map(|entity_id| {
                let event_count = self
                    .index
                    .get_by_entity(&entity_id)
                    .map_or(0, |entries| entries.len());
                let last_event_at = self
                    .index
                    .get_by_entity(&entity_id)
                    .and_then(|entries| entries.last().map(|e| e.timestamp));
                StreamInfo {
                    stream_id: entity_id,
                    event_count,
                    last_event_at,
                    estimated_bytes: None,
                    events_last_7d: None,
                }
            })
            .collect()
    }

    /// Get all unique event types in the store
    pub fn list_event_types(&self) -> Vec<EventTypeInfo> {
        self.index
            .get_all_types()
            .into_iter()
            .map(|event_type| {
                let event_count = self
                    .index
                    .get_by_type(&event_type)
                    .map_or(0, |entries| entries.len());
                let last_event_at = self
                    .index
                    .get_by_type(&event_type)
                    .and_then(|entries| entries.last().map(|e| e.timestamp));
                EventTypeInfo {
                    event_type,
                    event_count,
                    last_event_at,
                }
            })
            .collect()
    }

    // Tenant-scoped variants. The entity_index / type_index are GLOBAL (no tenant
    // dimension), so `list_streams` / `list_event_types` above span every tenant —
    // wrong + a cross-tenant spill on the per-tenant dashboard. These filter by the
    // event's tenant_id so the dashboard's "your" streams / event types / totals
    // reflect only the caller's tenant.

    /// Distinct entities (+ per-entity event count) for ONE tenant.
    ///
    /// A tenant that cannot be hydrated is `Err`, never zero streams; one
    /// evicted between hydration and the end of the read is `complete: false`.
    pub fn list_streams_for_tenant(&self, tenant_id: &str) -> Result<StreamSizes> {
        self.list_streams_for_tenant_seamed(tenant_id, &mut || {}, &mut || {})
    }

    fn list_streams_for_tenant_seamed(
        &self,
        tenant_id: &str,
        after_hydrate: &mut dyn FnMut(),
        after_read: &mut dyn FnMut(),
    ) -> Result<StreamSizes> {
        let (streams, complete) = self.read_tenant(tenant_id, after_hydrate, after_read, || {
            self.collect_streams_for_tenant(tenant_id)
        })?;
        Ok(StreamSizes { streams, complete })
    }

    fn collect_streams_for_tenant(&self, tenant_id: &str) -> Vec<StreamInfo> {
        let events = self.events.read();
        let mut by_entity: std::collections::HashMap<&str, (usize, chrono::DateTime<chrono::Utc>)> =
            std::collections::HashMap::new();
        for ev in events.iter() {
            if ev.tenant_id_str() != tenant_id {
                continue;
            }
            let e = by_entity
                .entry(ev.entity_id_str())
                .or_insert((0, ev.timestamp));
            e.0 += 1;
            if ev.timestamp > e.1 {
                e.1 = ev.timestamp;
            }
        }
        by_entity
            .into_iter()
            .map(|(entity_id, (count, last))| StreamInfo {
                stream_id: entity_id.to_string(),
                event_count: count,
                last_event_at: Some(last),
                estimated_bytes: None,
                events_last_7d: None,
            })
            .collect()
    }

    /// Hydrates `tenant_id`, then runs `read`. The flag is whether the tenant
    /// stayed resident and unevicted from before hydration until `read` ended.
    fn read_tenant<T>(
        &self,
        tenant_id: &str,
        after_hydrate: &mut dyn FnMut(),
        after_read: &mut dyn FnMut(),
        read: impl FnOnce() -> T,
    ) -> Result<(T, bool)> {
        let generation = self.cache_generation(tenant_id);
        self.ensure_tenant_loaded(tenant_id)?;
        after_hydrate();
        let value = read();
        after_read();
        let resident =
            self.is_tenant_loaded(tenant_id) && self.cache_generation(tenant_id) == generation;
        Ok((value, resident))
    }

    /// `read` over a tenant that stayed resident throughout; one retry, then
    /// `Err` rather than counts that may miss the tenant's events.
    fn read_resident_tenant<T>(&self, tenant_id: &str, mut read: impl FnMut() -> T) -> Result<T> {
        for _ in 0..2 {
            let (value, resident) =
                self.read_tenant(tenant_id, &mut || {}, &mut || {}, &mut read)?;
            if resident {
                return Ok(value);
            }
        }
        // No tenant id: this text reaches the `tenant read failed` log line.
        Err(AllSourceError::StorageError(
            "tenant left the cache during every read".to_owned(),
        ))
    }

    /// Every removal from `events` goes through here, so a chunked reader can
    /// tell that positions shifted under its cursor.
    fn retain_events(&self, events: &mut Vec<Event>, keep: impl FnMut(&Event) -> bool) {
        let before = events.len();
        events.retain(keep);
        if events.len() != before {
            self.events_removed
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Every stream of ONE tenant, or of every tenant when `None`, with its heap
    /// bytes and last-seven-days count. Unordered.
    ///
    /// The events lock is held per chunk of `STREAM_SIZE_CHUNK` events, which
    /// are sized in place, and released between chunks. Removing events shifts
    /// positions under the cursor, so a removal mid-scan restarts the scan once;
    /// a second one returns what was counted with `complete: false`.
    ///
    /// A tenant that cannot be hydrated is `Err`, never zero streams. Each
    /// pass hydrates the tenant first and is complete only if the tenant was
    /// still resident, and not evicted, when the pass ended.
    pub fn stream_sizes(&self, tenant: Option<&str>) -> Result<StreamSizes> {
        self.stream_sizes_seamed(
            tenant,
            &mut ScanSeams {
                after_hydrate: &mut || {},
                between_chunks: &mut || {},
                after_scan: &mut || {},
            },
        )
    }

    #[cfg(test)]
    fn stream_sizes_between(
        &self,
        tenant: Option<&str>,
        mut between_chunks: impl FnMut(),
    ) -> Result<StreamSizes> {
        self.stream_sizes_seamed(
            tenant,
            &mut ScanSeams {
                after_hydrate: &mut || {},
                between_chunks: &mut between_chunks,
                after_scan: &mut || {},
            },
        )
    }

    /// `stream_sizes` with `after_hydrate` run once a tenant is hydrated and
    /// `after_scan` once its events are counted, on every pass.
    #[cfg(test)]
    fn stream_sizes_racing(
        &self,
        tenant: Option<&str>,
        mut after_hydrate: impl FnMut(),
        mut after_scan: impl FnMut(),
    ) -> Result<StreamSizes> {
        self.stream_sizes_seamed(
            tenant,
            &mut ScanSeams {
                after_hydrate: &mut after_hydrate,
                between_chunks: &mut || {},
                after_scan: &mut after_scan,
            },
        )
    }

    fn stream_sizes_seamed(
        &self,
        tenant: Option<&str>,
        seams: &mut ScanSeams<'_>,
    ) -> Result<StreamSizes> {
        let last_week = chrono::Utc::now() - chrono::Duration::days(7);
        let (streams, stable) = self.stream_sizes_pass(tenant, last_week, seams, false)?;
        if stable {
            return Ok(StreamSizes {
                streams,
                complete: true,
            });
        }
        let (streams, stable) = self.stream_sizes_pass(tenant, last_week, seams, true)?;
        Ok(StreamSizes {
            streams,
            complete: stable,
        })
    }

    fn stream_sizes_pass(
        &self,
        tenant: Option<&str>,
        last_week: chrono::DateTime<chrono::Utc>,
        seams: &mut ScanSeams<'_>,
        finish_when_moved: bool,
    ) -> Result<(Vec<StreamInfo>, bool)> {
        let Some(tenant_id) = tenant else {
            return Ok(self.scan_stream_sizes(
                None,
                last_week,
                seams.between_chunks,
                finish_when_moved,
            ));
        };
        let between_chunks = &mut *seams.between_chunks;
        let ((streams, stable), resident) =
            self.read_tenant(tenant_id, seams.after_hydrate, seams.after_scan, || {
                self.scan_stream_sizes(tenant, last_week, between_chunks, finish_when_moved)
            })?;
        Ok((streams, stable && resident))
    }

    /// Bumped by every eviction of `tenant_id`.
    fn cache_generation(&self, tenant_id: &str) -> u64 {
        self.cache_generations
            .get(tenant_id)
            .map_or(0, |value| *value)
    }

    /// One pass of `stream_sizes`. Returns early with `false` when events were
    /// removed mid-scan, unless `finish_when_moved`.
    ///
    /// Nothing allocates while the events lock is held: ids of streams first
    /// seen in a chunk are copied into `fresh_ids`, reserved beforehand, and
    /// become owned keys after the lock is released. A chunk ends early when
    /// an id does not fit or two fresh ids share a hash.
    fn scan_stream_sizes(
        &self,
        tenant: Option<&str>,
        last_week: chrono::DateTime<chrono::Utc>,
        between_chunks: &mut dyn FnMut(),
        finish_when_moved: bool,
    ) -> (Vec<StreamInfo>, bool) {
        use std::hash::BuildHasher;

        #[derive(Default, Clone, Copy)]
        struct Totals {
            events: usize,
            bytes: u64,
            last_7d: usize,
            last_event_at: Option<chrono::DateTime<chrono::Utc>>,
        }
        let mut slots: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut totals: Vec<Totals> = Vec::new();
        let mut fresh_ids = String::new();
        let mut fresh: Vec<std::ops::Range<usize>> = Vec::new();
        let mut fresh_by_hash: std::collections::HashMap<u64, usize> =
            std::collections::HashMap::new();
        let mut id_room = STREAM_ID_BYTES;
        let mut removals = None;
        let mut stable = true;
        let mut cursor = 0;
        loop {
            // A chunk adds at most STREAM_SIZE_CHUNK streams, so these never
            // reallocate under the lock.
            totals.reserve(STREAM_SIZE_CHUNK);
            fresh.reserve(STREAM_SIZE_CHUNK);
            fresh_by_hash.reserve(STREAM_SIZE_CHUNK);
            fresh_ids.reserve(id_room);
            let base = totals.len();
            let events = self.events.read();
            let removed = self
                .events_removed
                .load(std::sync::atomic::Ordering::Relaxed);
            if *removals.get_or_insert(removed) != removed || events.len() < cursor {
                stable = false;
                if !finish_when_moved {
                    return (Vec::new(), false);
                }
                removals = Some(removed);
            }
            let end = (cursor + STREAM_SIZE_CHUNK).min(events.len());
            let start = cursor.min(end);
            let mut stop = end;
            for (offset, ev) in events[start..end].iter().enumerate() {
                if tenant.is_some_and(|t| ev.tenant_id_str() != t) {
                    continue;
                }
                let id = ev.entity_id_str();
                let slot = if let Some(&slot) = slots.get(id) {
                    slot
                } else {
                    let hash = slots.hasher().hash_one(id);
                    match fresh_by_hash.get(&hash) {
                        Some(&index) if &fresh_ids[fresh[index].clone()] == id => base + index,
                        Some(_) => {
                            stop = start + offset;
                            break;
                        }
                        None if fresh_ids.capacity() - fresh_ids.len() < id.len() => {
                            id_room = id_room.max(id.len());
                            stop = start + offset;
                            break;
                        }
                        None => {
                            let at = fresh_ids.len();
                            fresh_ids.push_str(id);
                            fresh_by_hash.insert(hash, fresh.len());
                            fresh.push(at..fresh_ids.len());
                            totals.push(Totals::default());
                            totals.len() - 1
                        }
                    }
                };
                let stream = &mut totals[slot];
                stream.events += 1;
                stream.bytes += ev.resident_header_bytes()
                    + (value_heap_bytes(&ev.payload)
                        + ev.metadata.as_ref().map_or(0, value_heap_bytes))
                        as u64;
                if ev.timestamp >= last_week {
                    stream.last_7d += 1;
                }
                if stream.last_event_at.is_none_or(|last| ev.timestamp > last) {
                    stream.last_event_at = Some(ev.timestamp);
                }
            }
            let done = stop >= events.len();
            drop(events);
            for (index, range) in fresh.drain(..).enumerate() {
                slots.insert(fresh_ids[range].to_owned(), base + index);
            }
            fresh_ids.clear();
            fresh_by_hash.clear();
            cursor = stop;
            if done {
                break;
            }
            between_chunks();
        }
        let streams = slots
            .into_iter()
            .map(|(stream_id, slot)| (stream_id, totals[slot]))
            .map(|(stream_id, totals)| StreamInfo {
                stream_id,
                event_count: totals.events,
                last_event_at: totals.last_event_at,
                estimated_bytes: Some(totals.bytes),
                events_last_7d: Some(totals.last_7d),
            })
            .collect();
        (streams, stable)
    }

    /// `stream_sizes` ordered by `sort` and cut to `limit`.
    pub fn list_streams_with_bytes(
        &self,
        tenant: Option<&str>,
        sort: StreamSort,
        limit: usize,
    ) -> Result<StreamSizes> {
        let mut sizes = self.stream_sizes(tenant)?;
        sort_streams(&mut sizes.streams, sort);
        sizes.streams.truncate(limit);
        Ok(sizes)
    }

    /// Distinct event types (+ per-type event count) for ONE tenant. `Err`
    /// when the tenant cannot be hydrated or keeps leaving the cache.
    pub fn list_event_types_for_tenant(&self, tenant_id: &str) -> Result<Vec<EventTypeInfo>> {
        self.read_resident_tenant(tenant_id, || self.collect_event_types_for_tenant(tenant_id))
    }

    fn collect_event_types_for_tenant(&self, tenant_id: &str) -> Vec<EventTypeInfo> {
        let events = self.events.read();
        let mut by_type: std::collections::HashMap<&str, (usize, chrono::DateTime<chrono::Utc>)> =
            std::collections::HashMap::new();
        for ev in events.iter() {
            if ev.tenant_id_str() != tenant_id {
                continue;
            }
            let e = by_type
                .entry(ev.event_type_str())
                .or_insert((0, ev.timestamp));
            e.0 += 1;
            if ev.timestamp > e.1 {
                e.1 = ev.timestamp;
            }
        }
        by_type
            .into_iter()
            .map(|(event_type, (count, last))| EventTypeInfo {
                event_type: event_type.to_string(),
                event_count: count,
                last_event_at: Some(last),
            })
            .collect()
    }

    /// Event-store statistics for ONE tenant.
    ///
    /// `stats()` above is global (`events.len()` + the global index), so it must
    /// never be served to a tenant — it would leak whole-fleet totals. This is
    /// the scoped equivalent the gateway exposes as `GET /api/v1/stats` with an
    /// auth-derived `tenant_id` (#230).
    ///
    /// Returns the same four counters as `StoreStats`, plus the per-type census
    /// and time range that callers otherwise reconstruct by paging events.
    /// `Err` when the tenant cannot be hydrated or keeps leaving the cache,
    /// never zero counts.
    pub fn stats_for_tenant(&self, tenant_id: &str) -> Result<TenantStoreStats> {
        self.read_resident_tenant(tenant_id, || self.collect_stats_for_tenant(tenant_id))
    }

    fn collect_stats_for_tenant(&self, tenant_id: &str) -> TenantStoreStats {
        let events = self.events.read();

        let mut entities: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut census: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        let mut total_events = 0usize;
        let mut oldest: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut newest: Option<chrono::DateTime<chrono::Utc>> = None;

        for ev in events.iter() {
            if ev.tenant_id_str() != tenant_id {
                continue;
            }

            total_events += 1;
            entities.insert(ev.entity_id_str());
            *census.entry(ev.event_type_str()).or_insert(0) += 1;

            let ts = ev.timestamp;
            if oldest.is_none_or(|o| ts < o) {
                oldest = Some(ts);
            }
            if newest.is_none_or(|n| ts > n) {
                newest = Some(ts);
            }
        }

        TenantStoreStats {
            total_events,
            total_entities: entities.len(),
            total_event_types: census.len(),
            // Scoped equivalent of `total_ingested`: that counter is a global
            // process-lifetime tally with no tenant dimension, so reporting it
            // here would leak. The tenant's own total is the honest answer.
            total_ingested: total_events as u64,
            event_types: census
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            oldest_event: oldest,
            newest_event: newest,
        }
    }

    /// Reconstruct entity state for ONE tenant, folding only that tenant's
    /// events (#230).
    pub fn reconstruct_state_for_tenant(
        &self,
        entity_id: &str,
        as_of: Option<DateTime<Utc>>,
        tenant_id: &str,
    ) -> Result<serde_json::Value> {
        self.entity_state(entity_id, as_of, Some(tenant_id), true)
    }

    /// Attach a broadcast sender to the WAL for replication.
    ///
    /// Thread-safe: can be called through `Arc<EventStore>` at runtime.
    /// Used during initial setup and during follower → leader promotion.
    /// When set, every WAL append publishes the entry to the broadcast
    /// channel so the WAL shipper can stream it to followers.
    pub fn enable_wal_replication(
        &self,
        tx: tokio::sync::broadcast::Sender<crate::infrastructure::persistence::wal::WALEntry>,
    ) {
        if let Some(ref wal_arc) = self.wal {
            wal_arc.set_replication_tx(tx);
            tracing::info!("WAL replication broadcast enabled");
        } else {
            tracing::warn!("Cannot enable WAL replication: WAL is not configured");
        }
    }

    /// Get a reference to the WAL (if configured).
    /// Used by the replication catch-up protocol to determine oldest available offset.
    pub fn wal(&self) -> Option<&Arc<WriteAheadLog>> {
        self.wal.as_ref()
    }

    /// Get a reference to the Parquet storage (if configured).
    /// Used by the replication catch-up protocol to stream snapshot files to followers.
    pub fn parquet_storage(&self) -> Option<&Arc<RwLock<ParquetStorage>>> {
        self.storage.as_ref()
    }
}

/// Configuration for EventStore
#[derive(Debug, Clone, Default)]
pub struct EventStoreConfig {
    /// Limits for cold integrity-sensitive loads. Generic queries retain their
    /// existing policy. Configured by the embedding service, never by callers.
    pub strict_archive_limits: ArchiveReadLimits,
    /// Optional service-owned HTTP cache warmup deadline. It reuses strict
    /// input caps and may outlive its caller, but cannot complete a cancelled
    /// operation. Embedded stores default off; server config enables 30 seconds.
    pub http_archive_warmup_timeout: Option<std::time::Duration>,
    /// Optional directory for persistent Parquet storage (v0.2 feature)
    pub storage_dir: Option<PathBuf>,

    /// Optional directory for WAL (Write-Ahead Log) (v0.2 feature)
    pub wal_dir: Option<PathBuf>,

    /// WAL configuration (v0.2 feature)
    pub wal_config: WALConfig,

    /// Compaction configuration (v0.2 feature)
    pub compaction_config: CompactionConfig,

    /// Schema registry configuration (v0.5 feature)
    pub schema_registry_config: SchemaRegistryConfig,

    /// Optional directory for system metadata storage (dogfood feature).
    /// When set, operational metadata (tenants, config, audit) is stored
    /// using AllSource's own event store rather than an external database.
    /// Defaults to `{storage_dir}/__system/` when storage_dir is set.
    pub system_data_dir: Option<PathBuf>,

    /// Name of the default tenant to auto-create on first boot.
    pub bootstrap_tenant: Option<String>,

    /// In-memory cache budget in bytes (Step 3). When the resident
    /// total exceeds this after a load, the LRU tenant is evicted
    /// until the cache fits. `None` (the default in tests) disables
    /// the budget — every loaded tenant stays resident. Production
    /// reads this from the `ALLSOURCE_CACHE_BYTES` env var; see
    /// `from_env`.
    pub cache_byte_budget: Option<u64>,

    /// Cadence of the runtime checkpoint loop, in seconds (Step 6).
    /// Each tick flushes pending Parquet batches and, on success,
    /// truncates the WAL up through the checkpoint. This bounds
    /// dirty-restart replay time to one interval of writes
    /// regardless of total dataset size.
    ///
    /// `None` disables the loop — the WAL still grows but is only
    /// truncated at boot, which is the pre-Step-6 behavior. Tests
    /// default to `None`; production reads
    /// `ALLSOURCE_CHECKPOINT_INTERVAL_SECONDS` (default 60s) via
    /// `from_env_vars`.
    pub checkpoint_interval_secs: Option<u64>,

    /// Open the store read-only (replica mode). See `EventStore::read_only`.
    /// Defaults to `false` (read-write owner). Set by Prime when it fails to
    /// acquire the exclusive data-dir lock because another process owns it.
    pub read_only: bool,

    /// Flush file stem for Parquet storage. `None` keeps the default name.
    pub parquet_file_namer: Option<FileNamer>,

    /// Register the `entity_snapshots` projection. Defaults to `false`, so
    /// server stores do not hold its state; embedded configs set it.
    pub register_entity_snapshots: bool,
}

impl EventStoreConfig {
    /// Create config with persistent storage enabled
    pub fn with_persistence(storage_dir: impl Into<PathBuf>) -> Self {
        Self {
            storage_dir: Some(storage_dir.into()),
            ..Self::default()
        }
    }

    /// Create config with WAL enabled
    pub fn with_wal(wal_dir: impl Into<PathBuf>, wal_config: WALConfig) -> Self {
        Self {
            wal_dir: Some(wal_dir.into()),
            wal_config,
            ..Self::default()
        }
    }

    /// Create production config with all features enabled
    pub fn production(
        storage_dir: impl Into<PathBuf>,
        wal_dir: impl Into<PathBuf>,
        wal_config: WALConfig,
        compaction_config: CompactionConfig,
    ) -> Self {
        let storage_dir = storage_dir.into();
        let system_data_dir = storage_dir.join("__system");
        Self {
            storage_dir: Some(storage_dir),
            wal_dir: Some(wal_dir.into()),
            wal_config,
            compaction_config,
            system_data_dir: Some(system_data_dir),
            ..Self::default()
        }
    }

    /// Resolve the effective system data directory.
    ///
    /// If explicitly set, returns that. Otherwise, derives from storage_dir.
    /// Returns None if neither is configured (in-memory mode).
    pub fn effective_system_data_dir(&self) -> Option<PathBuf> {
        self.system_data_dir
            .clone()
            .or_else(|| self.storage_dir.as_ref().map(|d| d.join("__system")))
    }

    /// Build config from environment variables.
    ///
    /// Reads `ALLSOURCE_DATA_DIR`, `ALLSOURCE_STORAGE_DIR`, `ALLSOURCE_WAL_DIR`,
    /// and `ALLSOURCE_WAL_ENABLED` to determine persistence mode.
    ///
    /// Returns `(config, description)` where description is a human-readable
    /// summary of the persistence mode for logging.
    pub fn from_env() -> (Self, &'static str) {
        let (config, mode) = Self::from_env_vars(
            std::env::var("ALLSOURCE_DATA_DIR")
                .ok()
                .filter(|s| !s.is_empty()),
            std::env::var("ALLSOURCE_STORAGE_DIR")
                .ok()
                .filter(|s| !s.is_empty()),
            std::env::var("ALLSOURCE_WAL_DIR")
                .ok()
                .filter(|s| !s.is_empty()),
            std::env::var("ALLSOURCE_WAL_ENABLED").ok(),
            std::env::var("ALLSOURCE_CACHE_BYTES").ok(),
            std::env::var("ALLSOURCE_SNAPSHOT_INTERVAL_SECONDS").ok(),
            std::env::var("ALLSOURCE_RETENTION_SYSTEM_DAYS").ok(),
            std::env::var("ALLSOURCE_CHECKPOINT_INTERVAL_SECONDS").ok(),
        );
        let config = config.with_strict_archive_overrides(
            std::env::var("ALLSOURCE_STRICT_ARCHIVE_MAX_DECODED_BYTES").ok(),
            std::env::var("ALLSOURCE_STRICT_ARCHIVE_TIMEOUT_SECONDS").ok(),
        );
        (config, mode)
    }

    /// Strict whole-tenant reads (the event feed and read models) refuse a
    /// tenant whose decoded archive exceeds `max_uncompressed_bytes`, so its
    /// feed and read models fail on every request. The default was measured
    /// on a 4 GiB machine; a larger machine raises it here. Unparseable or
    /// zero values keep the default.
    pub fn with_strict_archive_overrides(
        mut self,
        max_decoded_bytes: Option<String>,
        timeout_seconds: Option<String>,
    ) -> Self {
        if let Some(bytes) = positive_override(
            "ALLSOURCE_STRICT_ARCHIVE_MAX_DECODED_BYTES",
            max_decoded_bytes,
        ) {
            self.strict_archive_limits.max_uncompressed_bytes = bytes;
        }
        if let Some(seconds) =
            positive_override("ALLSOURCE_STRICT_ARCHIVE_TIMEOUT_SECONDS", timeout_seconds)
        {
            self.strict_archive_limits.timeout = std::time::Duration::from_secs(seconds);
        }
        tracing::info!(
            max_decoded_bytes = self.strict_archive_limits.max_uncompressed_bytes,
            timeout_seconds = self.strict_archive_limits.timeout.as_secs(),
            "strict archive read limits"
        );
        self
    }

    /// Build config from explicit env-var values (testable without mutating process env).
    pub fn from_env_vars(
        data_dir: Option<String>,
        explicit_storage_dir: Option<String>,
        explicit_wal_dir: Option<String>,
        wal_enabled_var: Option<String>,
        cache_bytes_var: Option<String>,
        snapshot_interval_var: Option<String>,
        retention_system_days_var: Option<String>,
        checkpoint_interval_var: Option<String>,
    ) -> (Self, &'static str) {
        let data_dir = data_dir.filter(|s| !s.is_empty());
        let storage_dir = explicit_storage_dir
            .filter(|s| !s.is_empty())
            .or_else(|| data_dir.as_ref().map(|d| format!("{d}/storage")));
        let wal_dir = explicit_wal_dir
            .filter(|s| !s.is_empty())
            .or_else(|| data_dir.as_ref().map(|d| format!("{d}/wal")));
        let wal_enabled = wal_enabled_var.is_none_or(|v| v == "true");
        let cache_byte_budget = parse_cache_byte_budget(cache_bytes_var);
        let compaction_config =
            CompactionConfig::from_env_vars(snapshot_interval_var, retention_system_days_var);

        // ALLSOURCE_CHECKPOINT_INTERVAL_SECONDS: parse decimal seconds. The
        // default (60s) only applies when WAL is enabled — there's no
        // checkpoint loop to run otherwise. Unparseable input is logged
        // and falls back to the default rather than failing boot.
        let checkpoint_interval_secs = if wal_enabled {
            checkpoint_interval_var
                .filter(|s| !s.is_empty())
                .map(|s| match s.parse::<u64>() {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!(
                            "ALLSOURCE_CHECKPOINT_INTERVAL_SECONDS={s:?} could not be parsed as \
                             u64: {e}; falling back to default 60s"
                        );
                        60
                    }
                })
                .or(Some(60))
        } else {
            None
        };

        let mut config = match (&storage_dir, &wal_dir) {
            (Some(sd), Some(wd)) if wal_enabled => {
                Self::production(sd, wd, WALConfig::default(), compaction_config)
            }
            (Some(sd), _) => Self::with_persistence(sd),
            (_, Some(wd)) if wal_enabled => Self::with_wal(wd, WALConfig::default()),
            _ => Self::default(),
        };
        config.cache_byte_budget = cache_byte_budget;
        config.checkpoint_interval_secs = checkpoint_interval_secs;
        config.http_archive_warmup_timeout = storage_dir
            .as_ref()
            .map(|_| std::time::Duration::from_secs(30));

        let mode = match (&storage_dir, &wal_dir) {
            (Some(_), Some(_)) if wal_enabled => "wal+parquet",
            (Some(_), _) => "parquet-only",
            (_, Some(_)) if wal_enabled => "wal-only",
            _ => "in-memory",
        };
        (config, mode)
    }
}

/// ALLSOURCE_CACHE_BYTES: decimal bytes. Unparseable input is logged and
/// ignored rather than failing boot; the unbounded fallback is safe (worst case
/// is the original pre-Step-3 behavior). Part of the eviction policy: its
/// digest is frozen by `eviction_policy_unchanged`.
fn parse_cache_byte_budget(cache_bytes_var: Option<String>) -> Option<u64> {
    cache_bytes_var
        .filter(|s| !s.is_empty())
        .and_then(|s| match s.parse::<u64>() {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(
                    "ALLSOURCE_CACHE_BYTES={s:?} could not be parsed as u64: {e}; \
                     cache budget disabled"
                );
                None
            }
        })
}

fn positive_override(name: &str, value: Option<String>) -> Option<u64> {
    let value = value.filter(|s| !s.is_empty())?;
    match value.parse::<u64>() {
        Ok(parsed) if parsed > 0 => Some(parsed),
        _ => {
            tracing::warn!("{name}={value:?} is not a positive integer; keeping the default");
            None
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct StoreStats {
    pub total_events: usize,
    pub total_entities: usize,
    pub total_event_types: usize,
    pub total_ingested: u64,
}

/// Tenant-scoped event-store statistics (#230).
///
/// Mirrors `StoreStats`' counters so existing consumers keep working, and adds
/// the per-type census and time range that clients previously derived by paging
/// the whole event stream.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TenantStoreStats {
    pub total_events: usize,
    pub total_entities: usize,
    pub total_event_types: usize,
    pub total_ingested: u64,
    /// event_type -> count, for this tenant only.
    pub event_types: std::collections::HashMap<String, usize>,
    pub oldest_event: Option<chrono::DateTime<chrono::Utc>>,
    pub newest_event: Option<chrono::DateTime<chrono::Utc>>,
}

/// Information about a stream (entity_id)
#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamInfo {
    /// The stream identifier (entity_id)
    pub stream_id: String,
    /// Total number of events in this stream
    pub event_count: usize,
    /// Timestamp of the last event in this stream
    pub last_event_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Heap bytes held for this stream. Set only by `list_streams_with_bytes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_bytes: Option<u64>,
    /// Events in this stream from the last seven days. Set only by `list_streams_with_bytes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events_last_7d: Option<usize>,
}

/// Ordering for `list_streams_with_bytes`; ties break on `stream_id`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamSort {
    #[default]
    Events,
    Bytes,
}

/// Events sized per events-lock hold in `EventStore::stream_sizes`.
const STREAM_SIZE_CHUNK: usize = 4096;
/// Bytes of new stream ids one chunk may copy before it ends early.
const STREAM_ID_BYTES: usize = 64 * 1024;

/// Points where a test interleaves work with a `stream_sizes` pass.
struct ScanSeams<'a> {
    after_hydrate: &'a mut dyn FnMut(),
    between_chunks: &'a mut dyn FnMut(),
    after_scan: &'a mut dyn FnMut(),
}

/// What `EventStore::stream_sizes` or `list_streams_for_tenant` counted.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StreamSizes {
    pub streams: Vec<StreamInfo>,
    /// `false` when events were removed during the scan and its retry, or
    /// the tenant was evicted between its hydration and the end of the read,
    /// so an event can be skipped or counted twice.
    pub complete: bool,
}

fn stream_order(sort: StreamSort, a: &StreamInfo, b: &StreamInfo) -> std::cmp::Ordering {
    let by_key = match sort {
        StreamSort::Events => b.event_count.cmp(&a.event_count),
        StreamSort::Bytes => b.estimated_bytes.cmp(&a.estimated_bytes),
    };
    by_key.then_with(|| a.stream_id.cmp(&b.stream_id))
}

/// Orders streams by `sort`, largest first; ties break on `stream_id`.
pub fn sort_streams(streams: &mut [StreamInfo], sort: StreamSort) {
    streams.sort_by(|a, b| stream_order(sort, a, b));
}

/// The `limit` streams after `offset` in [`sort_streams`] order. Selects the
/// page without sorting or cloning the rest, so its cost tracks the page.
pub fn page_streams(
    streams: &[StreamInfo],
    sort: StreamSort,
    offset: usize,
    limit: usize,
) -> Vec<StreamInfo> {
    let end = offset.saturating_add(limit).min(streams.len());
    if offset >= end {
        return Vec::new();
    }
    let mut ranked: Vec<&StreamInfo> = streams.iter().collect();
    if end < ranked.len() {
        ranked.select_nth_unstable_by(end - 1, |a, b| stream_order(sort, a, b));
        ranked.truncate(end);
    }
    ranked.sort_unstable_by(|a, b| stream_order(sort, a, b));
    ranked[offset..].iter().map(|&info| info.clone()).collect()
}

/// Information about an event type
#[derive(Debug, Clone, serde::Serialize)]
pub struct EventTypeInfo {
    /// The event type name
    pub event_type: String,
    /// Total number of events of this type
    pub event_count: usize,
    /// Timestamp of the last event of this type
    pub last_event_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for EventStore {
    fn default() -> Self {
        Self::new()
    }
}

#[path = "store_history.rs"]
pub(crate) mod history;
#[path = "store_strict_read.rs"]
mod strict_read;

#[path = "store_prefix_read.rs"]
mod prefix_read;

#[path = "store_backfill.rs"]
mod backfill;
pub use backfill::BackfillPosition;

#[path = "store_refresh.rs"]
mod refresh;

#[path = "store_resident.rs"]
mod resident;
pub use refresh::RefreshReport;

#[path = "store_resident_commits.rs"]
mod resident_commits;

#[path = "store_commit.rs"]
mod commit;
#[cfg(feature = "embedded")]
pub(crate) use commit::is_reserved;
pub(crate) use commit::{CommitError, PlaceMode};

#[cfg(test)]
#[path = "store_resident_commits_tests.rs"]
mod resident_commits_tests;

#[cfg(feature = "server")]
#[path = "store_read_model_trim.rs"]
mod read_model_trim;

#[cfg(all(test, feature = "server"))]
#[path = "store_archive_work_tests.rs"]
mod archive_work_tests;

#[cfg(test)]
#[path = "store_archive_consistency_tests.rs"]
mod archive_consistency_tests;

#[cfg(test)]
#[path = "store_version_index_reuse_tests.rs"]
mod version_index_reuse_tests;

#[cfg(test)]
#[path = "store_tie_break_tests.rs"]
mod tie_break_tests;

#[cfg(test)]
#[path = "store_stream_sizes_tests.rs"]
mod stream_sizes_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::Event;
    use tempfile::TempDir;

    /// Recursively walk `dir` looking for `*.parquet` files.
    /// Tests that pre-date Step 1's tenant-partitioned layout used a
    /// flat `read_dir` here; after the move to <root>/<tenant>/<yyyy-mm>/
    /// they need to walk subdirectories.
    fn find_parquet_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().and_then(|s| s.to_str()) == Some("parquet") {
                    out.push(p);
                }
            }
        }
        out
    }

    fn create_test_event(entity_id: &str, event_type: &str) -> Event {
        Event::from_strings(
            event_type.to_string(),
            entity_id.to_string(),
            "default".to_string(),
            serde_json::json!({"name": "Test", "value": 42}),
            None,
        )
        .unwrap()
    }

    fn create_test_event_with_payload(
        entity_id: &str,
        event_type: &str,
        payload: serde_json::Value,
    ) -> Event {
        Event::from_strings(
            event_type.to_string(),
            entity_id.to_string(),
            "default".to_string(),
            payload,
            None,
        )
        .unwrap()
    }

    #[test]
    fn test_event_store_new() {
        let store = EventStore::new();
        assert_eq!(store.stats().total_events, 0);
        assert_eq!(store.stats().total_entities, 0);
    }

    // -----------------------------------------------------------------
    // Step 2: ensure_tenant_loaded smoke tests. The full
    // cold-boot/lazy-hydrate paths land in commit #2 (skip boot
    // load) and commit #4 (integration test).
    // -----------------------------------------------------------------

    #[test]
    fn test_ensure_tenant_loaded_no_storage_is_a_noop() {
        // An in-memory-only store (no ParquetStorage configured) has
        // nothing to hydrate. The method must succeed and mark the
        // tenant loaded so subsequent calls hit the fast path.
        let store = EventStore::new();
        assert!(!store.is_tenant_loaded("alice"));
        store.ensure_tenant_loaded("alice").unwrap();
        assert!(store.is_tenant_loaded("alice"));
        // Other tenants stay cold — the call is per-tenant.
        assert!(!store.is_tenant_loaded("bob"));
    }

    #[test]
    fn test_ensure_tenant_loaded_warm_path_is_idempotent() {
        let store = EventStore::new();
        store.ensure_tenant_loaded("alice").unwrap();
        // Second call hits the DashMap fast path and returns Ok.
        store.ensure_tenant_loaded("alice").unwrap();
    }

    #[test]
    fn test_ensure_tenant_loaded_rejects_unsafe_tenant_id() {
        // With persistence configured, the call has to walk a
        // tenant subtree, so the path-safety whitelist applies.
        // The error must propagate; the tenant must NOT be marked
        // loaded (otherwise an attacker probing path-traversal
        // strings could spam the loaded-set with junk).
        let temp_dir = TempDir::new().unwrap();
        let store = EventStore::with_config(EventStoreConfig::with_persistence(temp_dir.path()));
        for unsafe_tid in ["..", "a/b", "a\\b", ""] {
            let result = store.ensure_tenant_loaded(unsafe_tid);
            assert!(
                result.is_err(),
                "tenant_id {unsafe_tid:?} should have been rejected"
            );
            assert!(
                !store.is_tenant_loaded(unsafe_tid),
                "rejected tenant {unsafe_tid:?} must not be marked loaded"
            );
        }
    }

    #[test]
    fn test_ensure_tenant_loaded_no_subtree_marks_loaded_with_zero_events() {
        // A tenant that has no on-disk data (fresh tenant, never
        // persisted) must still succeed — load_events_for_tenant
        // returns empty, ensure_tenant_loaded marks it loaded so we
        // don't re-walk the empty subtree on every query.
        let temp_dir = TempDir::new().unwrap();
        let store = EventStore::with_config(EventStoreConfig::with_persistence(temp_dir.path()));
        assert!(!store.is_tenant_loaded("never-existed"));
        store.ensure_tenant_loaded("never-existed").unwrap();
        assert!(store.is_tenant_loaded("never-existed"));
    }

    #[test]
    fn test_evict_tenant_drops_events_and_resets_bytes() {
        // After eviction, the tenant's events are gone from memory,
        // its byte counter is reset, and is_tenant_loaded returns
        // false. Other tenants are untouched.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for i in 0..3 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("a-{i}"),
                            "alice".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            for i in 0..2 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("b-{i}"),
                            "bob".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            store.flush_storage().unwrap();
        }

        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        store.ensure_tenant_loaded("alice").unwrap();
        store.ensure_tenant_loaded("bob").unwrap();
        assert_eq!(store.stats().total_events, 5);
        let alice_bytes = store.tenant_resident_bytes("alice");
        let bob_bytes = store.tenant_resident_bytes("bob");
        assert!(alice_bytes > 0 && bob_bytes > 0);

        store.evict_tenant("alice");

        assert!(!store.is_tenant_loaded("alice"));
        assert!(store.is_tenant_loaded("bob"));
        assert_eq!(store.tenant_resident_bytes("alice"), 0);
        assert_eq!(store.tenant_resident_bytes("bob"), bob_bytes);
        assert_eq!(store.stats().total_events, 2, "only bob's 2 events remain");
    }

    #[test]
    fn test_evict_tenant_then_query_re_loads_from_disk() {
        // The transparent re-load behavior the bead's AC #5 calls
        // out: evict, then query the same tenant — its data comes
        // back via ensure_tenant_loaded, sourced from Parquet.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for i in 0..4 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("a-{i}"),
                            "alice".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            store.flush_storage().unwrap();
        }

        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        store.ensure_tenant_loaded("alice").unwrap();
        store.evict_tenant("alice");
        assert_eq!(store.stats().total_events, 0);

        // Query — re-load happens transparently.
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(results.len(), 4);
        assert!(store.is_tenant_loaded("alice"));
    }

    #[test]
    fn test_evict_tenant_rebuilds_index_with_new_offsets() {
        // After eviction, the events Vec is compacted. The index
        // must be rebuilt against the new offsets — otherwise
        // queries return stale or wrong events. This test checks
        // index correctness end-to-end via a query for the
        // surviving tenant after the evicted tenant's events are
        // gone.
        let temp_dir = TempDir::new().unwrap();
        let store = EventStore::with_config(EventStoreConfig::with_persistence(temp_dir.path()));

        // Interleave: alice, bob, alice, bob, alice. After
        // evicting alice, the events Vec compacts to [bob, bob]
        // and the index must reflect the new layout.
        for i in 0..3 {
            store
                .ingest(
                    &Event::from_strings(
                        "test.event".to_string(),
                        format!("a-{i}"),
                        "alice".to_string(),
                        serde_json::json!({"i": i}),
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
            if i < 2 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("b-{i}"),
                            "bob".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
        }
        // Mark both as loaded for accurate eviction bookkeeping.
        store.tenant_loader.mark_loaded("alice");
        store.tenant_loader.mark_loaded("bob");

        store.evict_tenant("alice");

        let bob_results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("bob".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(bob_results.len(), 2);
        for e in &bob_results {
            assert_eq!(e.tenant_id_str(), "bob");
        }
    }

    #[test]
    fn test_budget_eviction_keeps_resident_set_bounded() {
        // Configure a tiny budget. Load three tenants in sequence;
        // the third load must evict the LRU tenant, keeping the
        // resident set under (or near) the budget.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        // Persist 5 events per tenant with ~1 KiB payloads. Each
        // tenant ends up at ~5 KiB + overhead.
        let big_payload = serde_json::json!({"data": "x".repeat(1000)});
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for tenant in ["alice", "bob", "carol"] {
                for i in 0..5 {
                    store
                        .ingest(
                            &Event::from_strings(
                                "test.event".to_string(),
                                format!("{tenant}-{i}"),
                                tenant.to_string(),
                                big_payload.clone(),
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap();
                }
            }
            store.flush_storage().unwrap();
        }

        // Budget = 12 KiB. Two tenants (~6 KiB each = ~12 KiB) is
        // tight; loading a third must evict.
        let mut config = EventStoreConfig::with_persistence(&storage_dir);
        config.cache_byte_budget = Some(12_000);
        let store = EventStore::with_config(config);

        // Load alice — under budget, no eviction.
        store.ensure_tenant_loaded("alice").unwrap();
        assert!(store.is_tenant_loaded("alice"));

        // Touch alice and immediately load bob. Bob is the
        // freshly-loaded one, so bob is excluded from eviction.
        // Alice is the next-oldest. After the load, total may
        // exceed budget — if so, evict alice.
        store.tenant_loader.touch("alice");
        std::thread::sleep(std::time::Duration::from_millis(10));
        store.ensure_tenant_loaded("bob").unwrap();
        assert!(store.is_tenant_loaded("bob"));

        // Touch bob, load carol. Carol is freshly-loaded; the LRU
        // candidate is the older of {alice, bob} — alice (since
        // bob was just touched).
        store.tenant_loader.touch("bob");
        std::thread::sleep(std::time::Duration::from_millis(10));
        store.ensure_tenant_loaded("carol").unwrap();
        assert!(store.is_tenant_loaded("carol"));

        // After all loads, the cache must respect the budget OR
        // (if a single tenant alone exceeds it) we should at most
        // hold the just-loaded tenant. The test budget is small
        // enough that we expect at least one eviction.
        let resident = store.cache_resident_bytes();
        let budget = 12_000u64;

        // Either we're within the budget, or only the freshly-loaded
        // tenant is left (the "single oversized tenant" fallback).
        if resident > budget {
            let loaded_count = ["alice", "bob", "carol"]
                .iter()
                .filter(|t| store.is_tenant_loaded(t))
                .count();
            assert_eq!(
                loaded_count, 1,
                "over budget but more than one tenant loaded — eviction policy didn't fire"
            );
        }

        // Carol must still be loaded — it's the most recent and
        // never picked as a victim.
        assert!(store.is_tenant_loaded("carol"));
    }

    #[test]
    fn test_query_after_eviction_re_loads_transparently() {
        // The end-to-end shape of AC #5: query → evict → query
        // again returns the right data.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        let big_payload = serde_json::json!({"data": "x".repeat(2000)});
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for tenant in ["alice", "bob"] {
                for i in 0..3 {
                    store
                        .ingest(
                            &Event::from_strings(
                                "test.event".to_string(),
                                format!("{tenant}-{i}"),
                                tenant.to_string(),
                                big_payload.clone(),
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap();
                }
            }
            store.flush_storage().unwrap();
        }

        // Budget = 5 KiB — one tenant fits, two don't.
        let mut config = EventStoreConfig::with_persistence(&storage_dir);
        config.cache_byte_budget = Some(5_000);
        let store = EventStore::with_config(config);

        // Query alice — sized at ~6 KiB, so over budget but no
        // peer to evict; alice stays as the single-oversized-tenant
        // case.
        let alice_first = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(alice_first.len(), 3);

        // Sleep to make alice older than bob in the LRU ordering.
        std::thread::sleep(std::time::Duration::from_millis(15));
        // Query bob — alice will get evicted.
        let _bob = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("bob".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert!(
            !store.is_tenant_loaded("alice"),
            "alice should have been evicted"
        );

        // Re-query alice — must transparently re-load.
        let alice_second = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(
            alice_second.len(),
            3,
            "alice's events come back via re-load"
        );
        assert!(store.is_tenant_loaded("alice"));
    }

    #[test]
    #[cfg(feature = "server")]
    fn test_cache_metrics_track_evictions_and_bytes() {
        // Smoke test for the Step 3 #4 Prometheus metrics —
        // confirms the counter increments on eviction and the
        // gauge tracks the resident bytes.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        let big_payload = serde_json::json!({"data": "x".repeat(2000)});
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for tenant in ["alice", "bob"] {
                for i in 0..3 {
                    store
                        .ingest(
                            &Event::from_strings(
                                "test.event".to_string(),
                                format!("{tenant}-{i}"),
                                tenant.to_string(),
                                big_payload.clone(),
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap();
                }
            }
            store.flush_storage().unwrap();
        }

        let mut config = EventStoreConfig::with_persistence(&storage_dir);
        config.cache_byte_budget = Some(5_000); // forces eviction
        let store = EventStore::with_config(config);

        assert_eq!(store.metrics.cache_evictions_total.get(), 0);
        assert_eq!(store.metrics.cache_bytes.get(), 0);

        store.ensure_tenant_loaded("alice").unwrap();
        // After loading alice, gauge reflects her bytes.
        let after_alice = store.metrics.cache_bytes.get();
        assert!(after_alice > 0, "gauge should reflect alice's bytes");
        // Single oversized tenant — no eviction yet.
        assert_eq!(store.metrics.cache_evictions_total.get(), 0);

        std::thread::sleep(std::time::Duration::from_millis(10));
        store.ensure_tenant_loaded("bob").unwrap();

        // Bob's load pushed total over budget; alice (older) was
        // evicted. Counter increments.
        assert_eq!(
            store.metrics.cache_evictions_total.get(),
            1,
            "exactly one tenant evicted after bob's load"
        );
        // Gauge now reflects only bob's bytes.
        let after_bob = store.metrics.cache_bytes.get();
        assert!(after_bob > 0);
        assert!(after_bob <= after_alice, "gauge dropped after eviction");
    }

    #[test]
    #[cfg(feature = "server")]
    fn test_storage_size_gauge_populated_from_on_disk_bytes() {
        // The allsource_storage_size_bytes / _parquet_files_total / _wal_segments_total
        // gauges used to be registered but never set (constant 0), so the dashboard's
        // "storage" card showed "—". refresh_storage_metrics must populate them from
        // the real on-disk footprint (Parquet bytes + WAL segment bytes).
        let temp_dir = TempDir::new().unwrap();
        // Configure BOTH Parquet persistence and a WAL so the gauge exercises the
        // full `parquet_bytes + wal_bytes` summation (production runs with both).
        let config = EventStoreConfig {
            storage_dir: Some(temp_dir.path().join("parquet")),
            wal_dir: Some(temp_dir.path().join("wal")),
            ..EventStoreConfig::default()
        };
        let store = EventStore::with_config(config);

        // Gauge starts at 0 before anything is written/refreshed.
        assert_eq!(store.metrics.storage_size_bytes.get(), 0);

        let payload = serde_json::json!({ "data": "x".repeat(2000) });
        for i in 0..10 {
            store
                .ingest(
                    &Event::from_strings(
                        "test.event".to_string(),
                        format!("entity-{i}"),
                        "tenant-a".to_string(),
                        payload.clone(),
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        store.flush_storage().unwrap();

        // Populate the gauges from disk (what the boot hook + checkpoint loop call).
        store.refresh_storage_metrics_now();

        let size = store.metrics.storage_size_bytes.get();
        assert!(
            size > 0,
            "storage_size_bytes must reflect real on-disk bytes, got {size}"
        );
        assert!(
            store.metrics.parquet_files_total.get() >= 1,
            "at least one Parquet file should exist after a flush"
        );

        // WAL segment count is surfaced too: with a WAL configured and writes done,
        // there is at least one segment on disk.
        assert!(
            store.metrics.wal_segments_total.get() >= 1,
            "at least one WAL segment should exist after writes"
        );

        // Sanity: the reported size is the Parquet bytes plus the WAL bytes — i.e.
        // it's the real on-disk footprint, not a stale/placeholder value.
        let parquet_stats = store.storage.as_ref().unwrap().read().stats().unwrap();
        let (wal_bytes, _) = store.wal.as_ref().unwrap().on_disk_stats().unwrap();
        assert_eq!(
            size as u64,
            parquet_stats.total_size_bytes + wal_bytes,
            "gauge should equal Parquet bytes ({}) + WAL bytes ({wal_bytes})",
            parquet_stats.total_size_bytes
        );
    }

    #[test]
    fn budget_enforced_without_hydration() {
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();
        let big_payload = serde_json::json!({"data": "x".repeat(1000)});
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for tenant in ["alice", "bob"] {
                for i in 0..5 {
                    store
                        .ingest(
                            &Event::from_strings(
                                "test.event".to_string(),
                                format!("{tenant}-{i}"),
                                tenant.to_string(),
                                big_payload.clone(),
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap();
                }
            }
            store.flush_storage().unwrap();
        }

        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        store.ensure_tenant_loaded("alice").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        store.ensure_tenant_loaded("bob").unwrap();
        assert!(store.is_tenant_loaded("alice") && store.is_tenant_loaded("bob"));

        // A budget one byte under what both tenants hold: no hydration runs,
        // so only the timer's enforcement can evict.
        store
            .tenant_loader
            .set_byte_budget(store.tenant_loader.total_bytes() - 1);
        store.enforce_cache_budget_now();

        assert!(!store.is_tenant_loaded("alice"), "LRU tenant is evicted");
        assert!(store.is_tenant_loaded("bob"), "the newer tenant stays");
    }

    #[test]
    fn test_stress_resident_set_stays_near_budget_under_rolling_queries() {
        // Scaled-down version of the bead's stress test: the
        // bead's 10 × 50 MB / 100 MB ratio (10× tenants vs
        // budget-headroom) preserved at 500 KB / 1 MB to stay
        // unit-test-fast. The same correctness property: after
        // many rolling queries across more tenants than fit, the
        // resident set must stay at-or-near the budget.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        const TENANT_COUNT: usize = 10;
        const EVENTS_PER_TENANT: usize = 50;
        // Per-event payload ~10 KiB → tenant ~ 500 KiB.
        let big_payload = serde_json::json!({"data": "x".repeat(10_000)});

        // Persist all tenants. Each ends up at ~500 KiB on disk
        // (and roughly the same in memory once loaded).
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for t in 0..TENANT_COUNT {
                let tenant = format!("tenant-{t}");
                for i in 0..EVENTS_PER_TENANT {
                    store
                        .ingest(
                            &Event::from_strings(
                                "test.event".to_string(),
                                format!("{tenant}-{i}"),
                                tenant.clone(),
                                big_payload.clone(),
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap();
                }
            }
            store.flush_storage().unwrap();
        }

        // Budget = 1 MiB → fits ~2 tenants. We're going to query
        // all 10, so the LRU policy must hold the resident set
        // near 1 MiB across the rolling sequence.
        const BUDGET: u64 = 1_048_576;
        let mut config = EventStoreConfig::with_persistence(&storage_dir);
        config.cache_byte_budget = Some(BUDGET);
        let store = EventStore::with_config(config);

        // Sweep through tenants in order. Each query loads its
        // tenant; if budget is exceeded after the load, an LRU
        // eviction fires.
        let mut peak_resident: u64 = 0;
        for t in 0..TENANT_COUNT {
            let tenant = format!("tenant-{t}");
            let results = store
                .query(&QueryEventsRequest {
                    as_of_valid: None,
                    since_valid: None,
                    until_valid: None,
                    entity_id: None,
                    event_type: None,
                    tenant_id: Some(tenant.clone()),
                    as_of: None,
                    since: None,
                    until: None,
                    limit: None,
                    event_type_prefix: None,
                    exclude_event_type_prefix: None,
                    payload_filter: None,
                })
                .unwrap();
            assert_eq!(
                results.len(),
                EVENTS_PER_TENANT,
                "every per-tenant query must return all of that tenant's events"
            );
            // Track peak resident bytes seen during the sweep.
            let resident = store.cache_resident_bytes();
            if resident > peak_resident {
                peak_resident = resident;
            }
        }

        let final_resident = store.cache_resident_bytes();

        // Tolerance: a tenant's bytes get added before eviction
        // fires, so peak transiently exceeds the budget by at
        // most one tenant's worth (~500 KiB). The final state
        // after the sweep should be well-bounded.
        let tolerance = BUDGET; // generous: 2× budget upper bound
        assert!(
            peak_resident <= BUDGET + tolerance,
            "peak resident {peak_resident} exceeds budget {BUDGET} by more than {tolerance} \
             — eviction policy not keeping up with the working-set churn"
        );
        assert!(
            final_resident <= BUDGET + tolerance,
            "final resident {final_resident} exceeds budget {BUDGET} by more than {tolerance}"
        );

        // The most-recently-queried tenant must still be loaded
        // (it was just touched).
        let last_tenant = format!("tenant-{}", TENANT_COUNT - 1);
        assert!(
            store.is_tenant_loaded(&last_tenant),
            "the most-recent tenant must remain loaded after the sweep"
        );

        // At least some tenants must have been evicted — otherwise
        // the budget didn't fire.
        let still_loaded = (0..TENANT_COUNT)
            .filter(|t| store.is_tenant_loaded(&format!("tenant-{t}")))
            .count();
        assert!(
            still_loaded < TENANT_COUNT,
            "no tenants evicted ({still_loaded}/{TENANT_COUNT} still loaded) — \
             budget enforcement didn't engage"
        );
    }

    #[test]
    fn test_evict_tenant_when_not_loaded_is_a_noop() {
        // Eviction of a never-loaded tenant must not panic and
        // must not affect other tenants.
        let store = EventStore::new();
        store.evict_tenant("nobody"); // should not panic
        assert!(!store.is_tenant_loaded("nobody"));
    }

    #[test]
    fn test_lazy_load_accounts_bytes_per_tenant() {
        // Step 3 #1: per-tenant byte tracking. Loading a tenant
        // should accumulate bytes proportional to its event
        // payload sizes; another tenant's counter must stay 0.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        // Persist 5 events for alice with measurable-size payloads.
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for i in 0..5 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("a-{i}"),
                            "alice".to_string(),
                            serde_json::json!({"data": "x".repeat(1000)}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            store.flush_storage().unwrap();
        }

        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        // Cold: zero bytes accounted.
        assert_eq!(store.tenant_resident_bytes("alice"), 0);
        assert_eq!(store.cache_resident_bytes(), 0);

        store.ensure_tenant_loaded("alice").unwrap();

        // After load: alice's counter is non-trivial (5 events
        // each carrying ~1000 bytes of payload + overhead).
        let alice_bytes = store.tenant_resident_bytes("alice");
        assert!(
            alice_bytes >= 5 * 1000,
            "alice should have at least 5 KiB resident; got {alice_bytes}"
        );
        // Bob never loaded → 0.
        assert_eq!(store.tenant_resident_bytes("bob"), 0);
        // Total equals alice's portion (only loaded tenant).
        assert_eq!(store.cache_resident_bytes(), alice_bytes);
    }

    #[test]
    fn test_query_lazy_loads_tenant_on_first_call() {
        // The end-to-end shape of Step 2: persist events for a
        // tenant in session 1, restart, and confirm session 2 boots
        // empty but a query for that tenant pulls them in.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        // Session 1: ingest 3 events for tenant "alice", flush, drop.
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for i in 0..3 {
                let event = Event::from_strings(
                    "test.event".to_string(),
                    format!("e-{i}"),
                    "alice".to_string(),
                    serde_json::json!({"i": i}),
                    None,
                )
                .unwrap();
                store.ingest(&event).unwrap();
            }
            store.flush_storage().unwrap();
        }

        // Session 2: fresh boot. Events on disk, nothing in memory.
        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        assert_eq!(
            store.stats().total_events,
            0,
            "boot must be O(1) — no Parquet pre-load"
        );
        assert!(!store.is_tenant_loaded("alice"));
        assert!(!store.is_tenant_loaded("bob"));

        // First query for alice: triggers ensure_tenant_loaded.
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(results.len(), 3, "alice's 3 events are returned");
        assert!(store.is_tenant_loaded("alice"), "alice now warm");
        // bob untouched — load is per-tenant, so a query for alice
        // must not have hydrated bob.
        assert!(!store.is_tenant_loaded("bob"), "bob still cold");
    }

    #[test]
    fn test_query_invalid_tenant_id_returns_error_no_hang() {
        // Step 2 acceptance criterion: in-flight load failures
        // surface as errors, not infinite hangs. Path-traversal
        // input fails fast at sanitization and propagates.
        let temp_dir = TempDir::new().unwrap();
        let store = EventStore::with_config(EventStoreConfig::with_persistence(temp_dir.path()));

        let result = store.query(&QueryEventsRequest {
            as_of_valid: None,
            since_valid: None,
            until_valid: None,
            entity_id: None,
            event_type: None,
            tenant_id: Some("../etc".to_string()),
            as_of: None,
            since: None,
            until: None,
            limit: None,
            event_type_prefix: None,
            exclude_event_type_prefix: None,
            payload_filter: None,
        });
        assert!(result.is_err(), "unsafe tenant_id must surface as error");
    }

    #[test]
    fn test_query_concurrent_first_queries_for_same_tenant_all_succeed() {
        // Singleflight: N threads racing to query the same cold
        // tenant must all return the same correct result. The
        // tenant-load must happen exactly once (verified
        // structurally by the per-tenant Mutex in tenant_loader,
        // tested directly in test_singleflight_blocks_second_caller).
        // This integration test confirms the wiring at the query
        // level — no thread observes a half-loaded state.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        // Persist 25 events for tenant "alice".
        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for i in 0..25 {
                let event = Event::from_strings(
                    "test.event".to_string(),
                    format!("e-{i}"),
                    "alice".to_string(),
                    serde_json::json!({"i": i}),
                    None,
                )
                .unwrap();
                store.ingest(&event).unwrap();
            }
            store.flush_storage().unwrap();
        }

        // Fresh boot, then 8 threads simultaneously query alice.
        let store = Arc::new(EventStore::with_config(EventStoreConfig::with_persistence(
            &storage_dir,
        )));
        assert!(!store.is_tenant_loaded("alice"));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = store.clone();
            handles.push(std::thread::spawn(move || {
                s.query(&QueryEventsRequest {
                    as_of_valid: None,
                    since_valid: None,
                    until_valid: None,
                    entity_id: None,
                    event_type: None,
                    tenant_id: Some("alice".to_string()),
                    as_of: None,
                    since: None,
                    until: None,
                    limit: None,
                    event_type_prefix: None,
                    exclude_event_type_prefix: None,
                    payload_filter: None,
                })
            }));
        }

        for h in handles {
            let result = h.join().unwrap().unwrap();
            assert_eq!(
                result.len(),
                25,
                "every concurrent caller must see all 25 events"
            );
        }
        assert!(store.is_tenant_loaded("alice"));
        // Memory has exactly 25 events — no double-load.
        assert_eq!(store.stats().total_events, 25);
    }

    #[test]
    fn test_query_two_cold_tenants_load_independently() {
        // Querying tenant A loads only A; querying B then loads
        // only B. State after both queries: both tenants warm,
        // memory has exactly the expected event counts.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for i in 0..3 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("a-{i}"),
                            "alice".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            for i in 0..5 {
                store
                    .ingest(
                        &Event::from_strings(
                            "test.event".to_string(),
                            format!("b-{i}"),
                            "bob".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            store.flush_storage().unwrap();
        }

        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        assert_eq!(store.stats().total_events, 0);

        // Query alice — bob stays cold.
        let alice = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(alice.len(), 3);
        assert!(store.is_tenant_loaded("alice"));
        assert!(!store.is_tenant_loaded("bob"));
        assert_eq!(store.stats().total_events, 3);

        // Query bob — both warm now.
        let bob = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("bob".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(bob.len(), 5);
        assert!(store.is_tenant_loaded("bob"));
        assert_eq!(store.stats().total_events, 8);
    }

    #[test]
    fn test_boot_with_persisted_data_is_o1() {
        // Step 2's headline acceptance criterion: boot time does
        // not scale with persisted-data size. The 5M-events / <2s
        // target is too large for a unit test, so this asserts the
        // weaker but structural property: boot reads zero events
        // into memory regardless of how many are on disk.
        //
        // We persist 50 events across 3 tenants in session 1,
        // restart in session 2, and verify session 2's
        // total_events is 0. The actual boot wall-clock isn't
        // asserted here — it's machine-dependent — but the absence
        // of any in-memory data is the structural proxy that the
        // boot path no longer iterates Parquet.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        {
            let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
            for tenant in ["alice", "bob", "carol"] {
                for i in 0..50 / 3 {
                    store
                        .ingest(
                            &Event::from_strings(
                                "test.event".to_string(),
                                format!("{tenant}-{i}"),
                                tenant.to_string(),
                                serde_json::json!({"i": i}),
                                None,
                            )
                            .unwrap(),
                        )
                        .unwrap();
                }
            }
            store.flush_storage().unwrap();
        }

        // Confirm there is in fact data on disk to load.
        let on_disk = find_parquet_files(&storage_dir);
        assert!(
            !on_disk.is_empty(),
            "session 1 should have produced parquet files; pre-condition for the test"
        );

        let started = std::time::Instant::now();
        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        let boot_elapsed = started.elapsed();

        assert_eq!(
            store.stats().total_events,
            0,
            "boot must not pre-load any Parquet events"
        );

        // Sanity: even on a slow CI box, an O(1) boot finishes in
        // well under a second. If this trips it's a strong signal
        // the boot path regressed to scanning the Parquet tree.
        assert!(
            boot_elapsed < std::time::Duration::from_secs(2),
            "boot took {boot_elapsed:?} — Step 2 boot should be O(1)"
        );
    }

    #[test]
    fn test_query_warm_tenant_does_not_re_read_disk() {
        // Performance contract: a warm tenant query goes through the
        // DashMap fast path. We can't easily assert "no disk read"
        // directly in a unit test, but we CAN assert the call
        // succeeds in O(in-memory-events) time even after the
        // on-disk file is removed — proving we didn't re-walk it.
        let temp_dir = TempDir::new().unwrap();
        let storage_dir = temp_dir.path().to_path_buf();

        let store = EventStore::with_config(EventStoreConfig::with_persistence(&storage_dir));
        for i in 0..3 {
            let event = Event::from_strings(
                "test.event".to_string(),
                format!("e-{i}"),
                "alice".to_string(),
                serde_json::json!({"i": i}),
                None,
            )
            .unwrap();
            store.ingest(&event).unwrap();
        }
        store.flush_storage().unwrap();

        // First query: cold, hits disk.
        let _ = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert!(store.is_tenant_loaded("alice"));

        // Now wipe the on-disk file. A warm-path query must still
        // succeed because it doesn't need disk.
        let parquet_files = find_parquet_files(&storage_dir);
        for f in parquet_files {
            std::fs::remove_file(&f).unwrap();
        }

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: Some("alice".to_string()),
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();
        assert_eq!(
            results.len(),
            3,
            "warm tenant query must not need disk; got {} events from a deleted parquet",
            results.len()
        );
    }

    #[test]
    fn test_event_store_default() {
        let store = EventStore::default();
        assert_eq!(store.stats().total_events, 0);
    }

    #[test]
    fn test_ingest_single_event() {
        let store = EventStore::new();
        let event = create_test_event("entity-1", "user.created");

        store.ingest(&event).unwrap();

        assert_eq!(store.stats().total_events, 1);
        assert_eq!(store.stats().total_ingested, 1);
    }

    #[test]
    fn test_ingest_multiple_events() {
        let store = EventStore::new();

        for i in 0..10 {
            let event = create_test_event(&format!("entity-{i}"), "user.created");
            store.ingest(&event).unwrap();
        }

        assert_eq!(store.stats().total_events, 10);
        assert_eq!(store.stats().total_ingested, 10);
    }

    #[test]
    fn test_query_by_entity_id() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "user.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "user.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-1", "user.updated"))
            .unwrap();

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: Some("entity-1".to_string()),
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_query_by_event_type() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "user.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "user.updated"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-3", "user.created"))
            .unwrap();

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: Some("user.created".to_string()),
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_query_with_limit() {
        let store = EventStore::new();

        for i in 0..10 {
            let event = create_test_event(&format!("entity-{i}"), "user.created");
            store.ingest(&event).unwrap();
        }

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: Some(5),
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 5);
    }

    #[test]
    fn test_query_empty_store() {
        let store = EventStore::new();

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: Some("non-existent".to_string()),
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert!(results.is_empty());
    }

    #[test]
    fn test_reconstruct_state() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "user.created"))
            .unwrap();

        let state = store.reconstruct_state("entity-1", None).unwrap();
        // The state is wrapped with metadata
        assert_eq!(state["current_state"]["name"], "Test");
        assert_eq!(state["current_state"]["value"], 42);
    }

    #[test]
    fn test_reconstruct_state_not_found() {
        let store = EventStore::new();

        let result = store.reconstruct_state("non-existent", None);
        assert!(result.is_err());
    }

    #[test]
    fn test_get_snapshot_empty() {
        let store = EventStore::new();

        let result = store.get_snapshot("non-existent");
        // Entity not found error is expected
        assert!(result.is_err());
    }

    #[test]
    fn entity_state_without_history_omits_history_and_reports_version() {
        let store = EventStore::new();
        for _ in 0..3 {
            store
                .ingest(&create_test_event("entity-1", "user.updated"))
                .unwrap();
        }

        let state = store.entity_state("entity-1", None, None, false).unwrap();

        assert!(state.get("history").is_none());
        assert_eq!(state["event_count"], 3);
        assert_eq!(state["version"], 3);
        assert_eq!(state["current_state"]["name"], "Test");
    }

    #[test]
    fn entity_state_with_history_lists_every_folded_event() {
        let store = EventStore::new();
        for _ in 0..2 {
            store
                .ingest(&create_test_event("entity-1", "user.updated"))
                .unwrap();
        }

        let state = store.entity_state("entity-1", None, None, true).unwrap();

        assert_eq!(state["history"].as_array().unwrap().len(), 2);
        assert_eq!(state["version"], 2);
    }

    #[test]
    fn reconstruct_state_folds_every_event_on_each_read() {
        let store = EventStore::new();
        for _ in 0..250 {
            store
                .ingest(&create_test_event("entity-1", "user.updated"))
                .unwrap();
        }

        let state = store.reconstruct_state("entity-1", None).unwrap();

        assert_eq!(state["event_count"], 250);
        assert_eq!(state["history"].as_array().unwrap().len(), 250);
    }

    #[test]
    fn entity_state_at_answers_what_was_believed_and_what_was_true() {
        let store = EventStore::new();
        let base = Utc::now() - chrono::Duration::hours(24);
        let at = |minutes: i64| base + chrono::Duration::minutes(minutes);

        // Filed at 0 and true from 0: the renewal is in June.
        let mut original = create_test_event("contract-1", "contract.renewal");
        original.timestamp = at(0);
        original.version = 1;
        original.payload = serde_json::json!({"renews": "june"});
        let original = original.with_valid_time(Some(at(0)), None).unwrap();
        store.ingest(&original).unwrap();

        // Filed at 300, same valid time: the renewal is in September.
        let mut correction = create_test_event("contract-1", "contract.renewal");
        correction.timestamp = at(300);
        correction.version = 2;
        correction.payload = serde_json::json!({"renews": "september"});
        let correction = correction.with_valid_time(Some(at(0)), None).unwrap();
        store.ingest(&correction).unwrap();

        // What we believed at 100: only the original was on file.
        let believed = store
            .entity_state_at("contract-1", Some(at(100)), None, None, false)
            .unwrap();
        assert_eq!(believed["current_state"]["renews"], "june");

        // What was true at 50, given everything filed so far.
        let now_known = store
            .entity_state_at("contract-1", None, Some(at(50)), None, false)
            .unwrap();
        assert_eq!(now_known["current_state"]["renews"], "september");
        assert_eq!(now_known["as_of_valid"], serde_json::json!(at(50)));

        // What was true at 50, as far as we knew at 100: the correction is not on file yet.
        let both = store
            .entity_state_at("contract-1", Some(at(100)), Some(at(50)), None, false)
            .unwrap();
        assert_eq!(both["current_state"]["renews"], "june");
    }

    #[test]
    fn entity_state_at_valid_fold_orders_by_valid_from_not_record_time() {
        let store = EventStore::new();
        let base = Utc::now() - chrono::Duration::hours(24);
        let at = |minutes: i64| base + chrono::Duration::minutes(minutes);

        // Recorded first, but true only from 90.
        let mut later_fact = create_test_event("contract-2", "contract.renewal");
        later_fact.timestamp = at(0);
        later_fact.version = 1;
        later_fact.payload = serde_json::json!({"renews": "june"});
        let later_fact = later_fact.with_valid_time(Some(at(90)), None).unwrap();
        store.ingest(&later_fact).unwrap();

        // Recorded last, but true from 0: it is the earlier fact.
        let mut earlier_fact = create_test_event("contract-2", "contract.renewal");
        earlier_fact.timestamp = at(300);
        earlier_fact.version = 2;
        earlier_fact.payload = serde_json::json!({"renews": "september"});
        let earlier_fact = earlier_fact.with_valid_time(Some(at(0)), None).unwrap();
        store.ingest(&earlier_fact).unwrap();

        let by_valid = store
            .entity_state_at("contract-2", None, Some(at(200)), None, true)
            .unwrap();
        assert_eq!(by_valid["current_state"]["renews"], "june");
        assert_eq!(
            by_valid["history"][0]["event_id"],
            serde_json::json!(earlier_fact.id)
        );

        let by_record = store.entity_state("contract-2", None, None, true).unwrap();
        assert_eq!(by_record["current_state"]["renews"], "september");
        assert!(by_record.get("as_of_valid").is_none());
    }

    #[test]
    fn test_websocket_manager() {
        let store = EventStore::new();
        let manager = store.websocket_manager();
        // Manager should be accessible
        assert!(Arc::strong_count(&manager) >= 1);
    }

    #[test]
    fn test_compaction_manager_none() {
        let store = EventStore::new();
        // Without storage_dir, compaction manager should be None
        assert!(store.compaction_manager().is_none());
    }

    #[test]
    fn test_schema_registry() {
        let store = EventStore::new();
        let registry = store.schema_registry();
        assert!(Arc::strong_count(&registry) >= 1);
    }

    #[test]
    fn test_replay_manager() {
        let store = EventStore::new();
        let manager = store.replay_manager();
        assert!(Arc::strong_count(&manager) >= 1);
    }

    #[test]
    fn test_pipeline_manager() {
        let store = EventStore::new();
        let manager = store.pipeline_manager();
        assert!(Arc::strong_count(&manager) >= 1);
    }

    #[test]
    fn test_projection_manager() {
        let store = EventStore::new();
        let manager = store.projection_manager();
        assert!(manager.get_projection("event_counters").is_some());
        assert!(manager.get_projection("entity_snapshots").is_none());
    }

    #[test]
    fn test_metrics() {
        let store = EventStore::new();
        let metrics = store.metrics();
        assert!(Arc::strong_count(&metrics) >= 1);
    }

    #[test]
    fn test_store_stats() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "user.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "order.placed"))
            .unwrap();

        let stats = store.stats();
        assert_eq!(stats.total_events, 2);
        assert_eq!(stats.total_entities, 2);
        assert_eq!(stats.total_event_types, 2);
        assert_eq!(stats.total_ingested, 2);
    }

    #[test]
    fn test_event_store_config_default() {
        let config = EventStoreConfig::default();
        assert!(config.storage_dir.is_none());
        assert!(config.wal_dir.is_none());
    }

    #[test]
    fn test_event_store_config_with_persistence() {
        let temp_dir = TempDir::new().unwrap();
        let config = EventStoreConfig::with_persistence(temp_dir.path());

        assert!(config.storage_dir.is_some());
        assert!(config.wal_dir.is_none());
    }

    #[test]
    fn test_event_store_config_with_wal() {
        let temp_dir = TempDir::new().unwrap();
        let config = EventStoreConfig::with_wal(temp_dir.path(), WALConfig::default());

        assert!(config.storage_dir.is_none());
        assert!(config.wal_dir.is_some());
    }

    #[test]
    fn test_event_store_config_production() {
        let storage_dir = TempDir::new().unwrap();
        let wal_dir = TempDir::new().unwrap();
        let config = EventStoreConfig::production(
            storage_dir.path(),
            wal_dir.path(),
            WALConfig::default(),
            CompactionConfig::default(),
        );

        assert!(config.storage_dir.is_some());
        assert!(config.wal_dir.is_some());
    }

    // -----------------------------------------------------------------------
    // from_env_vars tests — verifies the env-var-to-config wiring that
    // caused the durability bug (events lost on restart) in v0.10.3.
    // -----------------------------------------------------------------------

    #[test]
    fn test_from_env_vars_data_dir_enables_full_persistence() {
        let (config, mode) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(mode, "wal+parquet");
        assert_eq!(
            config.storage_dir.unwrap().to_str().unwrap(),
            "/app/data/storage"
        );
        assert_eq!(config.wal_dir.unwrap().to_str().unwrap(), "/app/data/wal");
    }

    #[test]
    fn test_from_env_vars_explicit_dirs() {
        let (config, mode) = EventStoreConfig::from_env_vars(
            None,
            Some("/custom/storage".to_string()),
            Some("/custom/wal".to_string()),
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(mode, "wal+parquet");
        assert_eq!(
            config.storage_dir.unwrap().to_str().unwrap(),
            "/custom/storage"
        );
        assert_eq!(config.wal_dir.unwrap().to_str().unwrap(), "/custom/wal");
    }

    #[test]
    fn test_from_env_vars_wal_disabled() {
        let (config, mode) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            Some("false".to_string()),
            None,
            None,
            None,
            None,
        );
        assert_eq!(mode, "parquet-only");
        assert!(config.storage_dir.is_some());
        assert!(config.wal_dir.is_none());
    }

    #[test]
    fn test_from_env_vars_no_dirs_is_in_memory() {
        let (config, mode) =
            EventStoreConfig::from_env_vars(None, None, None, None, None, None, None, None);
        assert_eq!(mode, "in-memory");
        assert!(config.storage_dir.is_none());
        assert!(config.wal_dir.is_none());
    }

    #[test]
    fn test_from_env_vars_empty_strings_treated_as_none() {
        let (_, mode) = EventStoreConfig::from_env_vars(
            Some(String::new()),
            Some(String::new()),
            Some(String::new()),
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(mode, "in-memory");
    }

    #[test]
    fn test_from_env_vars_explicit_overrides_data_dir() {
        let (config, mode) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            Some("/override/storage".to_string()),
            Some("/override/wal".to_string()),
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(mode, "wal+parquet");
        assert_eq!(
            config.storage_dir.unwrap().to_str().unwrap(),
            "/override/storage"
        );
        assert_eq!(config.wal_dir.unwrap().to_str().unwrap(), "/override/wal");
    }

    #[test]
    fn test_from_env_vars_wal_only() {
        let (config, mode) = EventStoreConfig::from_env_vars(
            None,
            None,
            Some("/wal/only".to_string()),
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(mode, "wal-only");
        assert!(config.storage_dir.is_none());
        assert_eq!(config.wal_dir.unwrap().to_str().unwrap(), "/wal/only");
    }

    #[test]
    fn test_from_env_vars_cache_bytes_parses_decimal() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            Some("536870912".to_string()),
            // 512 MiB
            None,
            None,
            None,
        );
        assert_eq!(config.cache_byte_budget, Some(536_870_912));
    }

    #[test]
    fn test_from_env_vars_cache_bytes_unparseable_disables_budget() {
        // Garbage in CACHE_BYTES doesn't fail boot — we log and
        // fall back to no-budget. The unbounded fallback is safe
        // (just the pre-Step-3 behavior).
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            Some("not-a-number".to_string()),
            None,
            None,
            None,
        );
        assert_eq!(config.cache_byte_budget, None);
    }

    #[test]
    fn test_from_env_vars_cache_bytes_empty_disables_budget() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            Some(String::new()),
            None,
            None,
            None,
        );
        assert_eq!(config.cache_byte_budget, None);
    }

    #[test]
    fn test_from_env_vars_snapshot_interval_overrides_default() {
        // ALLSOURCE_SNAPSHOT_INTERVAL_SECONDS plumbs through to
        // CompactionConfig.compaction_interval_seconds. Default is
        // 3600s (hourly) per the bead.
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            Some("60".to_string()),
            None,
            None,
        );
        assert_eq!(config.compaction_config.compaction_interval_seconds, 60);
    }

    #[test]
    fn test_from_env_vars_snapshot_interval_default_is_hourly() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config.compaction_config.compaction_interval_seconds, 3600);
    }

    #[test]
    fn test_from_env_vars_snapshot_interval_unparseable_falls_back() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            Some("not-a-number".to_string()),
            None,
            None,
        );
        assert_eq!(config.compaction_config.compaction_interval_seconds, 3600);
    }

    #[test]
    fn test_from_env_vars_retention_system_days_overrides_default() {
        // Step 5: ALLSOURCE_RETENTION_SYSTEM_DAYS overrides the
        // default 30-day TTL for the system tenant.
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            Some("7".to_string()),
            None,
        );
        let ttl = config
            .compaction_config
            .retention
            .ttl_for("system")
            .unwrap();
        assert_eq!(ttl.as_secs(), 7 * 24 * 3600);
    }

    #[test]
    fn test_from_env_vars_retention_default_is_30_days_for_system() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let ttl = config
            .compaction_config
            .retention
            .ttl_for("system")
            .unwrap();
        assert_eq!(ttl.as_secs(), 30 * 24 * 3600);
        // Other tenants keep forever by default.
        assert!(config.compaction_config.retention.ttl_for("acme").is_none());
    }

    #[test]
    fn test_store_stats_serde() {
        let stats = StoreStats {
            total_events: 100,
            total_entities: 50,
            total_event_types: 10,
            total_ingested: 100,
        };

        let json = serde_json::to_string(&stats).unwrap();
        assert!(json.contains("\"total_events\":100"));
        assert!(json.contains("\"total_entities\":50"));
    }

    #[test]
    fn test_query_with_entity_and_type() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "user.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-1", "user.updated"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "user.created"))
            .unwrap();

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: Some("entity-1".to_string()),
                event_type: Some("user.created".to_string()),
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].event_type_str(), "user.created");
    }

    #[test]
    fn test_query_by_event_type_prefix() {
        let store = EventStore::new();

        // Ingest events with various types
        store
            .ingest(&create_test_event("entity-1", "index.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "index.updated"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-3", "trade.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-4", "trade.completed"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-5", "balance.updated"))
            .unwrap();

        // Query with prefix "index." should return exactly 2
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: Some("index.".to_string()),
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .all(|e| e.event_type_str().starts_with("index."))
        );
    }

    #[test]
    fn test_query_by_event_type_prefix_empty_returns_all() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "index.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "trade.created"))
            .unwrap();

        // Empty prefix matches all types
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: Some(String::new()),
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_query_by_event_type_prefix_no_match() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "index.created"))
            .unwrap();

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: Some("nonexistent.".to_string()),
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert!(results.is_empty());
    }

    #[test]
    fn test_query_by_entity_with_type_prefix() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "index.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-1", "trade.created"))
            .unwrap();
        store
            .ingest(&create_test_event("entity-2", "index.updated"))
            .unwrap();

        // Query entity-1 with prefix "index." should return 1
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: Some("entity-1".to_string()),
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: Some("index.".to_string()),
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].event_type_str(), "index.created");
    }

    #[test]
    fn test_query_prefix_with_limit() {
        let store = EventStore::new();

        for i in 0..5 {
            store
                .ingest(&create_test_event(&format!("entity-{i}"), "index.created"))
                .unwrap();
        }

        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: Some(3),
                event_type_prefix: Some("index.".to_string()),
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 3);
    }

    #[test]
    fn test_query_prefix_alongside_existing_filters() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event("entity-1", "index.created"))
            .unwrap();
        // Sleep briefly to ensure different timestamps
        std::thread::sleep(std::time::Duration::from_millis(10));
        store
            .ingest(&create_test_event("entity-2", "index.strategy.updated"))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        store
            .ingest(&create_test_event("entity-3", "index.deleted"))
            .unwrap();

        // Prefix with limit
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: Some(2),
                event_type_prefix: Some("index.".to_string()),
                exclude_event_type_prefix: None,
                payload_filter: None,
            })
            .unwrap();

        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_query_with_payload_filter() {
        let store = EventStore::new();

        // Ingest 5 events with user_id=alice
        for i in 0..5 {
            store
                .ingest(&create_test_event_with_payload(
                    &format!("entity-{i}"),
                    "user.action",
                    serde_json::json!({"user_id": "alice", "action": "click"}),
                ))
                .unwrap();
        }
        // Ingest 5 events with user_id=bob
        for i in 5..10 {
            store
                .ingest(&create_test_event_with_payload(
                    &format!("entity-{i}"),
                    "user.action",
                    serde_json::json!({"user_id": "bob", "action": "view"}),
                ))
                .unwrap();
        }

        // Filter for alice
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: Some("user.action".to_string()),
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: Some(r#"{"user_id":"alice"}"#.to_string()),
            })
            .unwrap();

        assert_eq!(results.len(), 5);
    }

    #[test]
    fn test_query_payload_filter_non_existent_field() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event_with_payload(
                "entity-1",
                "user.action",
                serde_json::json!({"user_id": "alice"}),
            ))
            .unwrap();

        // Filter for a field that doesn't exist — returns 0, not error
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: None,
                exclude_event_type_prefix: None,
                payload_filter: Some(r#"{"nonexistent":"value"}"#.to_string()),
            })
            .unwrap();

        assert!(results.is_empty());
    }

    #[test]
    fn test_query_payload_filter_with_prefix() {
        let store = EventStore::new();

        store
            .ingest(&create_test_event_with_payload(
                "entity-1",
                "index.created",
                serde_json::json!({"status": "active"}),
            ))
            .unwrap();
        store
            .ingest(&create_test_event_with_payload(
                "entity-2",
                "index.created",
                serde_json::json!({"status": "inactive"}),
            ))
            .unwrap();
        store
            .ingest(&create_test_event_with_payload(
                "entity-3",
                "trade.created",
                serde_json::json!({"status": "active"}),
            ))
            .unwrap();

        // Combine prefix + payload filter
        let results = store
            .query(&QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                entity_id: None,
                event_type: None,
                tenant_id: None,
                as_of: None,
                since: None,
                until: None,
                limit: None,
                event_type_prefix: Some("index.".to_string()),
                exclude_event_type_prefix: None,
                payload_filter: Some(r#"{"status":"active"}"#.to_string()),
            })
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entity_id().to_string(), "entity-1");
    }

    #[test]
    fn test_flush_storage_no_storage() {
        let store = EventStore::new();
        // Without storage, flush should succeed (no-op)
        let result = store.flush_storage();
        assert!(result.is_ok());
    }

    #[test]
    fn test_state_evolution() {
        let store = EventStore::new();

        // Initial state
        store
            .ingest(
                &Event::from_strings(
                    "user.created".to_string(),
                    "user-1".to_string(),
                    "default".to_string(),
                    serde_json::json!({"name": "Alice", "age": 25}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();

        // Update state
        store
            .ingest(
                &Event::from_strings(
                    "user.updated".to_string(),
                    "user-1".to_string(),
                    "default".to_string(),
                    serde_json::json!({"age": 26}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();

        let state = store.reconstruct_state("user-1", None).unwrap();
        // The state is wrapped with metadata
        assert_eq!(state["current_state"]["name"], "Alice");
        assert_eq!(state["current_state"]["age"], 26);
    }

    #[test]
    fn test_reject_system_event_types() {
        let store = EventStore::new();

        // System event types should be rejected via user-facing ingestion
        let event = Event::reconstruct_from_strings(
            uuid::Uuid::new_v4(),
            "_system.tenant.created".to_string(),
            "_system:tenant:acme".to_string(),
            "_system".to_string(),
            serde_json::json!({"name": "ACME"}),
            chrono::Utc::now(),
            None,
            1,
        );

        let result = store.ingest(&event);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("reserved for internal use"),
            "Expected system namespace rejection, got: {err}"
        );
    }

    // -----------------------------------------------------------------------
    // Crash recovery: WAL events survive restart via Parquet checkpoint.
    // Regression test for GitHub issue #84 — flush_storage() was a no-op
    // during recovery because events were never buffered into Parquet's
    // current_batch before flushing.
    // -----------------------------------------------------------------------

    #[test]
    fn test_wal_recovery_checkpoints_to_parquet() {
        let data_dir = TempDir::new().unwrap();
        let storage_dir = data_dir.path().join("storage");
        let wal_dir = data_dir.path().join("wal");

        // Session 1: ingest events with WAL + Parquet
        {
            let config = EventStoreConfig::production(
                &storage_dir,
                &wal_dir,
                WALConfig {
                    sync_on_write: true,
                    ..WALConfig::default()
                },
                CompactionConfig::default(),
            );
            let store = EventStore::with_config(config);

            for i in 0..5 {
                let event = Event::from_strings(
                    "test.created".to_string(),
                    format!("entity-{i}"),
                    "default".to_string(),
                    serde_json::json!({"index": i}),
                    None,
                )
                .unwrap();
                store.ingest(&event).unwrap();
            }

            assert_eq!(store.stats().total_events, 5);

            // Do NOT call flush_storage or shutdown — simulate a crash.
            // Events are in WAL (sync_on_write: true) but NOT in Parquet.
        }

        // Verify WAL file has data
        let wal_files: Vec<_> = std::fs::read_dir(&wal_dir)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "log"))
            .collect();
        assert!(!wal_files.is_empty(), "WAL file should exist");
        let wal_size = wal_files[0].metadata().unwrap().len();
        assert!(wal_size > 0, "WAL file should have data (got 0 bytes)");

        // Session 2: reopen — recovery should checkpoint WAL to Parquet, then truncate
        {
            let config = EventStoreConfig::production(
                &storage_dir,
                &wal_dir,
                WALConfig {
                    sync_on_write: true,
                    ..WALConfig::default()
                },
                CompactionConfig::default(),
            );
            let store = EventStore::with_config(config);

            // Events should be recovered
            assert_eq!(
                store.stats().total_events,
                5,
                "Session 2 should have all 5 events after WAL recovery"
            );

            // Parquet should now have files (checkpoint happened).
            // After Step 1, files live under <root>/<tenant>/<yyyy-mm>/,
            // so walk recursively.
            let parquet_files = find_parquet_files(&storage_dir);
            assert!(
                !parquet_files.is_empty(),
                "Parquet file should exist after WAL checkpoint"
            );
        }

        // Session 3: reopen again — events should be reachable via
        // lazy-load (Step 2: boot does not pre-load Parquet).
        {
            let config = EventStoreConfig::production(
                &storage_dir,
                &wal_dir,
                WALConfig {
                    sync_on_write: true,
                    ..WALConfig::default()
                },
                CompactionConfig::default(),
            );
            let store = EventStore::with_config(config);

            // Boot is now O(1) — Parquet stays cold until first
            // per-tenant query. WAL was truncated in session 2,
            // so nothing is pre-loaded.
            assert_eq!(
                store.stats().total_events,
                0,
                "Session 3 boot should not pre-load Parquet (lazy-load mode)"
            );

            // Trigger lazy load for the test tenant (events were
            // ingested with tenant_id=\"default\").
            store.ensure_tenant_loaded("default").unwrap();
            assert_eq!(
                store.stats().total_events,
                5,
                "Session 3 should have all 5 events after ensure_tenant_loaded"
            );
        }
    }

    #[test]
    fn test_parquet_restore_surfaces_errors_not_silent() {
        // Write events with WAL+Parquet, flush to Parquet, then corrupt the
        // Parquet file. On reload, the error must be logged (not silently
        // swallowed as 0 events).
        let data_dir = TempDir::new().unwrap();
        let storage_dir = data_dir.path().join("storage");
        let wal_dir = data_dir.path().join("wal");

        // Session 1: write events and flush to Parquet
        {
            let config = EventStoreConfig::production(
                &storage_dir,
                &wal_dir,
                WALConfig {
                    sync_on_write: true,
                    ..WALConfig::default()
                },
                CompactionConfig::default(),
            );
            let store = EventStore::with_config(config);

            for i in 0..3 {
                let event = Event::from_strings(
                    "test.created".to_string(),
                    format!("entity-{i}"),
                    "default".to_string(),
                    serde_json::json!({"i": i}),
                    None,
                )
                .unwrap();
                store.ingest(&event).unwrap();
            }

            store.flush_storage().unwrap();
            assert_eq!(store.stats().total_events, 3);
        }

        // Verify parquet file exists. After Step 1 the file lives
        // under <root>/<tenant>/<yyyy-mm>/, so walk recursively.
        let parquet_files = find_parquet_files(&storage_dir);
        assert!(!parquet_files.is_empty(), "Parquet file must exist");

        // Corrupt the parquet file
        std::fs::write(&parquet_files[0], b"corrupted data").unwrap();

        // Truncate WAL so only Parquet matters
        for entry in std::fs::read_dir(&wal_dir).unwrap().flatten() {
            std::fs::write(entry.path(), b"").unwrap();
        }

        // Session 2: reload — should NOT silently report 0 events.
        // The error is logged via tracing::error! which we can't capture in a
        // unit test, but we CAN verify the store has 0 events (previously this
        // looked identical to "no data on disk" — now there's an error log).
        // The key behavioral change is that with_config no longer uses a
        // let-chain that silently drops the Err variant.
        {
            let config = EventStoreConfig::production(
                &storage_dir,
                &wal_dir,
                WALConfig::default(),
                CompactionConfig::default(),
            );
            let store = EventStore::with_config(config);

            // Store has 0 events because Parquet is corrupted — but the error
            // is now logged (not silently swallowed).
            assert_eq!(store.stats().total_events, 0);
        }
    }

    // -----------------------------------------------------------------------
    // Step 6: Bounded WAL replay. Each successful checkpoint truncates the
    // WAL so cold-start replay is O(one checkpoint interval) regardless of
    // total dataset size.
    // -----------------------------------------------------------------------

    /// Count entries in every WAL file under `wal_dir` (any line that
    /// parses as a valid JSON object — the line format is one
    /// JSON-serialized WALEntry per line, see WALFile::write_entry).
    fn count_wal_entries(wal_dir: &std::path::Path) -> usize {
        use std::io::{BufRead, BufReader};
        let mut total = 0usize;
        let Ok(entries) = std::fs::read_dir(wal_dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "log") {
                continue;
            }
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            for line in BufReader::new(file)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if !line.trim().is_empty() {
                    total += 1;
                }
            }
        }
        total
    }

    #[test]
    fn test_checkpoint_truncates_wal_after_flush() {
        // After a successful checkpoint, every previously-ingested event
        // should be in Parquet, and the WAL should be empty (truncated).
        // This is the load-bearing invariant for Step 6's bounded-replay
        // promise — without truncation, the WAL grows unboundedly.
        let data_dir = TempDir::new().unwrap();
        let storage_dir = data_dir.path().join("storage");
        let wal_dir = data_dir.path().join("wal");

        let config = EventStoreConfig::production(
            &storage_dir,
            &wal_dir,
            WALConfig {
                sync_on_write: true,
                ..WALConfig::default()
            },
            CompactionConfig::default(),
        );
        let store = EventStore::with_config(config);

        for i in 0..10 {
            let event = Event::from_strings(
                "test.created".to_string(),
                format!("entity-{i}"),
                "default".to_string(),
                serde_json::json!({"i": i}),
                None,
            )
            .unwrap();
            store.ingest(&event).unwrap();
        }

        // Sanity: all 10 events are in the WAL pre-checkpoint.
        assert_eq!(
            count_wal_entries(&wal_dir),
            10,
            "WAL should have 10 events before checkpoint"
        );

        store.checkpoint().unwrap();

        assert_eq!(
            count_wal_entries(&wal_dir),
            0,
            "WAL should be empty after successful checkpoint"
        );
        let parquet_files = find_parquet_files(&storage_dir);
        assert!(!parquet_files.is_empty(), "Parquet should hold the events");
    }

    #[test]
    fn test_replay_only_post_checkpoint_events_after_crash() {
        // Headline AC for the bead: write N events, checkpoint, write K
        // more, simulate a crash, restart, and verify only K events go
        // through replay (not N+K).
        //
        // Uses small N (50) and K (5) for test speed — the property
        // is the same as the spec's 1M+10k example, just scaled down.
        let data_dir = TempDir::new().unwrap();
        let storage_dir = data_dir.path().join("storage");
        let wal_dir = data_dir.path().join("wal");

        let config_factory = || {
            EventStoreConfig::production(
                &storage_dir,
                &wal_dir,
                WALConfig {
                    sync_on_write: true,
                    ..WALConfig::default()
                },
                CompactionConfig::default(),
            )
        };

        // Session 1: ingest N, checkpoint, ingest K, then drop without
        // a graceful shutdown — that's the crash.
        const N: usize = 50;
        const K: usize = 5;
        {
            let store = EventStore::with_config(config_factory());
            for i in 0..N {
                store
                    .ingest(
                        &Event::from_strings(
                            "pre.checkpoint".to_string(),
                            format!("e-{i}"),
                            "default".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            store.checkpoint().unwrap();
            assert_eq!(
                count_wal_entries(&wal_dir),
                0,
                "WAL should be empty immediately after checkpoint"
            );

            for i in 0..K {
                store
                    .ingest(
                        &Event::from_strings(
                            "post.checkpoint".to_string(),
                            format!("p-{i}"),
                            "default".to_string(),
                            serde_json::json!({"i": i}),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            assert_eq!(
                count_wal_entries(&wal_dir),
                K,
                "WAL should hold only post-checkpoint events"
            );
            // Drop without flushing — simulates a crash mid-write.
        }

        // Session 2: reopen. Recovery should replay only the K post-
        // checkpoint events from the WAL — the N pre-checkpoint events
        // are durable in Parquet and lazy-loaded on demand.
        {
            let store = EventStore::with_config(config_factory());
            // total_events reflects only WAL-recovered events at boot
            // (Step 2 — Parquet stays cold until first per-tenant
            // query). So the WAL replay size IS exactly K.
            assert_eq!(
                store.stats().total_events,
                K,
                "Boot should replay exactly K events from WAL (the post-checkpoint window), not N+K"
            );

            // Lazy-load brings the rest in.
            store.ensure_tenant_loaded("default").unwrap();
            assert_eq!(
                store.stats().total_events,
                N + K,
                "After lazy-load, both pre- and post-checkpoint events should be reachable"
            );
        }
    }

    #[test]
    fn test_checkpoint_is_idempotent() {
        // Calling checkpoint() twice in a row is safe: the second call
        // finds an empty WAL and an empty Parquet batch, and no-ops.
        let data_dir = TempDir::new().unwrap();
        let storage_dir = data_dir.path().join("storage");
        let wal_dir = data_dir.path().join("wal");

        let store = EventStore::with_config(EventStoreConfig::production(
            &storage_dir,
            &wal_dir,
            WALConfig::default(),
            CompactionConfig::default(),
        ));

        for i in 0..5 {
            store
                .ingest(
                    &Event::from_strings(
                        "x".to_string(),
                        format!("e-{i}"),
                        "default".to_string(),
                        serde_json::json!({}),
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
        }

        store.checkpoint().unwrap();
        // Second call is a no-op and must not error.
        store.checkpoint().unwrap();
        assert_eq!(count_wal_entries(&wal_dir), 0);
    }

    #[test]
    fn test_checkpoint_noop_in_memory_only_mode() {
        // Without WAL configured, checkpoint() is a no-op.
        let store = EventStore::new();
        store.checkpoint().unwrap();
    }

    #[test]
    fn test_checkpoint_interval_from_env_defaults_to_60s_when_wal_enabled() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(config.checkpoint_interval_secs, Some(60));
    }

    #[test]
    fn test_checkpoint_interval_from_env_overrides_default() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("15".to_string()),
        );
        assert_eq!(config.checkpoint_interval_secs, Some(15));
    }

    #[test]
    fn test_checkpoint_interval_disabled_when_wal_disabled() {
        // No WAL → no checkpoint loop, regardless of env var value.
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            Some("false".to_string()),
            None,
            None,
            None,
            Some("15".to_string()),
        );
        assert_eq!(config.checkpoint_interval_secs, None);
    }

    #[test]
    fn test_checkpoint_interval_unparseable_falls_back_to_default() {
        let (config, _) = EventStoreConfig::from_env_vars(
            Some("/app/data".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("not-a-number".to_string()),
        );
        assert_eq!(config.checkpoint_interval_secs, Some(60));
    }

    // ── Tenant-scoped stats + state reconstruction (#230) ──────────────────
    //
    // `stats()` and `reconstruct_state()` are global. The gateway exposes the
    // scoped variants below to tenants, so cross-tenant isolation is the
    // property that matters most here.

    fn seed_two_tenants() -> EventStore {
        let store = EventStore::new();

        // alice: 3 events, 2 entities, 2 types
        for (entity, etype, payload) in [
            (
                "a-1",
                "created",
                serde_json::json!({"colour": "red", "size": 1}),
            ),
            ("a-1", "updated", serde_json::json!({"colour": "blue"})),
            ("a-2", "created", serde_json::json!({"colour": "green"})),
        ] {
            store
                .ingest(
                    &Event::from_strings(
                        etype.to_string(),
                        entity.to_string(),
                        "alice".to_string(),
                        payload,
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
        }

        // bob: 1 event, and it deliberately reuses alice's entity_id "a-1"
        store
            .ingest(
                &Event::from_strings(
                    "created".to_string(),
                    "a-1".to_string(),
                    "bob".to_string(),
                    serde_json::json!({"colour": "BOB_SECRET", "bob_only": true}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();

        store
    }

    #[test]
    fn test_stats_for_tenant_counts_only_that_tenant() {
        let store = seed_two_tenants();

        let alice = store.stats_for_tenant("alice").unwrap();
        assert_eq!(alice.total_events, 3);
        assert_eq!(alice.total_entities, 2);
        assert_eq!(alice.total_event_types, 2);
        assert_eq!(alice.event_types.get("created"), Some(&2));
        assert_eq!(alice.event_types.get("updated"), Some(&1));

        let bob = store.stats_for_tenant("bob").unwrap();
        assert_eq!(bob.total_events, 1);
        assert_eq!(bob.total_entities, 1);
        assert_eq!(bob.total_event_types, 1);
    }

    #[test]
    fn test_stats_for_tenant_never_reports_global_totals() {
        let store = seed_two_tenants();

        // The global view sees all 4; neither tenant may.
        assert_eq!(store.stats().total_events, 4);
        assert_eq!(store.stats_for_tenant("alice").unwrap().total_events, 3);
        assert_eq!(store.stats_for_tenant("bob").unwrap().total_events, 1);

        // total_ingested is a global process counter, so the scoped form must
        // report the tenant's own total rather than leaking the fleet tally.
        assert_eq!(store.stats_for_tenant("bob").unwrap().total_ingested, 1);
    }

    #[test]
    fn test_stats_for_tenant_unknown_tenant_is_empty_not_global() {
        let store = seed_two_tenants();
        let nobody = store.stats_for_tenant("does-not-exist").unwrap();

        assert_eq!(nobody.total_events, 0);
        assert_eq!(nobody.total_entities, 0);
        assert!(nobody.event_types.is_empty());
        assert!(nobody.oldest_event.is_none());
        assert!(nobody.newest_event.is_none());
    }

    #[test]
    fn test_stats_for_tenant_reports_time_range() {
        let store = seed_two_tenants();
        let alice = store.stats_for_tenant("alice").unwrap();

        let oldest = alice.oldest_event.expect("oldest");
        let newest = alice.newest_event.expect("newest");
        assert!(oldest <= newest);
    }

    #[test]
    fn test_reconstruct_state_for_tenant_isolates_shared_entity_id() {
        let store = seed_two_tenants();

        // Both tenants have an entity called "a-1". Each must see only its own.
        let alice = store
            .reconstruct_state_for_tenant("a-1", None, "alice")
            .unwrap();
        let alice_state = alice.get("current_state").unwrap();
        assert_eq!(alice_state.get("colour").unwrap(), "blue"); // last write wins
        assert_eq!(alice_state.get("size").unwrap(), 1);
        assert!(
            alice_state.get("bob_only").is_none(),
            "alice must not see bob's payload keys: {alice_state:?}"
        );
        assert_eq!(alice.get("event_count").unwrap(), 2);

        let bob = store
            .reconstruct_state_for_tenant("a-1", None, "bob")
            .unwrap();
        let bob_state = bob.get("current_state").unwrap();
        assert_eq!(bob_state.get("colour").unwrap(), "BOB_SECRET");
        assert_eq!(bob.get("event_count").unwrap(), 1);
    }

    #[test]
    fn test_reconstruct_state_for_tenant_rejects_another_tenants_entity() {
        let store = seed_two_tenants();

        // "a-2" belongs to alice only.
        assert!(
            store
                .reconstruct_state_for_tenant("a-2", None, "alice")
                .is_ok()
        );
        assert!(
            store
                .reconstruct_state_for_tenant("a-2", None, "bob")
                .is_err(),
            "bob must not be able to read alice's entity"
        );
    }

    #[test]
    fn test_global_reconstruct_state_still_spans_tenants() {
        // The unscoped form is unchanged — it is the internal/admin path and the
        // gateway never exposes it without a tenant_id.
        let store = seed_two_tenants();
        let all = store.reconstruct_state("a-1", None).unwrap();
        assert_eq!(all.get("event_count").unwrap(), 3);
    }

    // -----------------------------------------------------------------
    // Issue #251: `limit` must bound the store's work, not just its
    // response. These guards count `Event` CLONES (crate::clone_probe),
    // not returned rows — `query_results_total` is incremented with
    // `results.len()`, so it reads 1 both when the store clones one event
    // and when it clones the whole history and throws the rest away.
    // Revert `query_window` to "clone every match, sort all N, truncate"
    // and these go red; row-shaped assertions alone would not.
    // -----------------------------------------------------------------

    fn seed_hot_entity(history: usize) -> EventStore {
        let store = EventStore::new();
        for _ in 0..history {
            store
                .ingest(&create_test_event("entity-hot", "user.updated"))
                .unwrap();
        }
        store
    }

    fn hot_request(limit: Option<usize>) -> QueryEventsRequest {
        QueryEventsRequest {
            as_of_valid: None,
            since_valid: None,
            until_valid: None,
            entity_id: Some("entity-hot".to_string()),
            limit,
            ..QueryEventsRequest::default()
        }
    }

    #[test]
    fn query_window_limit_bounds_materialization_not_just_the_response() {
        const HISTORY: usize = 400;
        let store = seed_hot_entity(HISTORY);

        // The documented "latest event for an entity" read.
        let ((page, total), materialized) = crate::clone_probe::measure(|| {
            store.query_window(&hot_request(Some(1)), 0, true).unwrap()
        });
        assert_eq!(page.len(), 1, "limit=1 returns one event");
        assert_eq!(total, HISTORY, "total is still the full match count");
        assert_eq!(
            materialized, 1,
            "limit=1 cloned {materialized} of {HISTORY} events: `limit` must \
             bound what the store materializes, not just what it returns"
        );

        // An offset page materializes the page, not everything up to it.
        let ((page, _), materialized) = crate::clone_probe::measure(|| {
            store
                .query_window(&hot_request(Some(5)), 300, false)
                .unwrap()
        });
        assert_eq!(page.len(), 5);
        assert_eq!(
            materialized, 5,
            "offset=300&limit=5 cloned {materialized} events, expected 5"
        );

        // The unbounded query legitimately materializes everything — the
        // ceiling only applies where the caller asked for a window.
        let ((all, _), materialized) = crate::clone_probe::measure(|| {
            store.query_window(&hot_request(None), 0, true).unwrap()
        });
        assert_eq!(all.len(), HISTORY);
        assert_eq!(materialized, HISTORY as u64);
    }

    #[test]
    fn query_window_cost_does_not_grow_with_entity_history() {
        // The same bounded page against a 10x longer history. Materialization
        // is bounded by the window, so history length must not show up in the
        // clone count — only the O(N) index scan that `total` inherently needs
        // still scales, and that clones no events.
        let short = seed_hot_entity(40);
        let long = seed_hot_entity(400);

        let (_, short_cost) = crate::clone_probe::measure(|| {
            short.query_window(&hot_request(Some(1)), 0, true).unwrap()
        });
        let (_, long_cost) = crate::clone_probe::measure(|| {
            long.query_window(&hot_request(Some(1)), 0, true).unwrap()
        });

        assert_eq!(
            (short_cost, long_cost),
            (1, 1),
            "a limit=1 page materialized {short_cost} events over a 40-event \
             history and {long_cost} over 400 — cost is tracking history length"
        );
    }

    #[test]
    fn select_window_orders_only_the_window() {
        // The complexity claim in `select_window`'s doc comment, made
        // observable: counting comparisons. A full sort of N items costs
        // ~N·log2(N); partial selection of a small window costs ~N. Replace the
        // `select_nth_unstable_by` with a plain `sort_unstable_by` over all N
        // and the ratio collapses, failing this test.
        use std::cell::Cell;
        const N: usize = 4096;

        let comparisons = Cell::new(0usize);
        let order = |a: &u64, b: &u64| {
            comparisons.set(comparisons.get() + 1);
            a.cmp(b)
        };
        let shuffled = || -> Vec<u64> {
            (0..N as u64)
                .map(|i| (i * 2_654_435_761) % 1_000_003)
                .collect()
        };

        let mut bounded = shuffled();
        select_window(&mut bounded, 0, Some(1), order);
        let bounded_cost = comparisons.replace(0);
        assert_eq!(bounded.len(), 1, "window of 1 keeps 1 item");

        let mut everything = shuffled();
        select_window(&mut everything, 0, None, order);
        let full_sort_cost = comparisons.get();
        assert_eq!(everything.len(), N);

        assert!(
            bounded_cost < 4 * N,
            "selecting a 1-item window out of {N} took {bounded_cost} comparisons \
             (~{}·N) — that is sort-shaped, not selection-shaped",
            bounded_cost / N
        );
        assert!(
            bounded_cost * 3 < full_sort_cost,
            "a 1-item window cost {bounded_cost} comparisons against \
             {full_sort_cost} for sorting all {N}: the window is not bounding \
             the ordering work"
        );
    }

    #[test]
    fn select_window_is_equivalent_to_sort_then_window() {
        // Exhaustive small-input check that partial selection cannot diverge
        // from sort-then-window, including duplicate keys (the total order is
        // supplied by the caller — here (key, position)).
        let order = |a: &(u32, usize), b: &(u32, usize)| a.cmp(b);
        let source: Vec<(u32, usize)> = [7, 3, 3, 9, 1, 3, 5, 9, 0, 2]
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, i))
            .collect();

        let mut sorted = source.clone();
        sorted.sort_by(order);

        for offset in 0..12 {
            for limit in [None, Some(0), Some(1), Some(3), Some(10), Some(50)] {
                let mut got = source.clone();
                select_window(&mut got, offset, limit, order);
                let got: Vec<_> = got.into_iter().skip(offset).collect();
                let expected: Vec<_> = sorted
                    .iter()
                    .copied()
                    .skip(offset)
                    .take(limit.unwrap_or(usize::MAX))
                    .collect();
                assert_eq!(got, expected, "offset={offset} limit={limit:?}");
            }
        }
    }

    // `as_of`/`since`/`until` are applied in `filter_entries`, which only runs
    // on the three INDEXED branches (entity_id / event_type / event_type_prefix).
    // The full-scan branch — a query scoped only by tenant, or only by
    // `payload_filter`/`exclude_event_type_prefix`, which is exactly what the
    // gateway sends for "this tenant's activity since T" — builds its offsets
    // as `(0..events.len())` and never calls it, and `apply_filters` did not
    // check timestamps either. So the time window was silently dropped: the
    // query returned the whole history, and `total`/`has_more` described that
    // whole history too. Same class of "the parameter never reaches the code
    // that would honour it" as #250's offset.
    #[test]
    fn query_window_applies_time_filters_on_the_full_scan_path() {
        let store = EventStore::new();
        let base = Utc::now() - chrono::Duration::hours(24);
        let mut ids = Vec::new();
        for i in 0..5i64 {
            let mut event = create_test_event(&format!("e-{i}"), "user.created");
            event.timestamp = base + chrono::Duration::hours(i);
            event.version = i + 1;
            ids.push(event.id);
            store.ingest(&event).unwrap();
        }
        let at = |h: i64| base + chrono::Duration::hours(h);

        // Tenant-only: no entity_id, no event_type, no event_type_prefix, so
        // nothing narrows the scan.
        let scoped = |mutate: &dyn Fn(&mut QueryEventsRequest)| {
            let mut req = QueryEventsRequest {
                as_of_valid: None,
                since_valid: None,
                until_valid: None,
                tenant_id: Some("default".to_string()),
                ..QueryEventsRequest::default()
            };
            mutate(&mut req);
            req
        };

        for (label, req, expected) in [
            (
                "since=T+2 keeps only events at or after T+2",
                scoped(&|r| r.since = Some(at(2))),
                vec![ids[2], ids[3], ids[4]],
            ),
            (
                "until=T+1 keeps only events at or before T+1",
                scoped(&|r| r.until = Some(at(1))),
                vec![ids[0], ids[1]],
            ),
            (
                "as_of=T+1 is time travel: nothing newer than T+1",
                scoped(&|r| r.as_of = Some(at(1))),
                vec![ids[0], ids[1]],
            ),
            (
                "since+until compose into a closed window",
                scoped(&|r| {
                    r.since = Some(at(1));
                    r.until = Some(at(3));
                }),
                vec![ids[1], ids[2], ids[3]],
            ),
        ] {
            let (events, total) = store.query_window(&req, 0, false).unwrap();
            let got: Vec<_> = events.iter().map(|e| e.id).collect();
            assert_eq!(got, expected, "{label}");
            assert_eq!(
                total,
                expected.len(),
                "{label}: total counts the events INSIDE the window — \
                 has_more is derived from it, so a full-history total makes a \
                 paginator walk events the caller filtered out"
            );
        }

        // The indexed branches must keep agreeing with the full scan — the same
        // window asked for with an entity filter is the same window.
        let (indexed, total) = store
            .query_window(
                &scoped(&|r| {
                    r.entity_id = Some("e-3".to_string());
                    r.since = Some(at(2));
                }),
                0,
                false,
            )
            .unwrap();
        assert_eq!(
            indexed.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![ids[3]]
        );
        assert_eq!(total, 1);

        // And the window composes with the #251 selection: a bounded page taken
        // out of a time window is a page of that window, not of the history.
        let (page, total) = store
            .query_window(&scoped(&|r| r.since = Some(at(2))), 1, true)
            .unwrap();
        assert_eq!(
            page.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![ids[3], ids[2]],
            "order=desc + offset=1 inside a since window"
        );
        assert_eq!(total, 3);
    }

    #[test]
    fn valid_time_axes_agree_across_index_and_full_scan_paths() {
        let store = EventStore::new();
        let base = Utc::now() - chrono::Duration::hours(24);
        let at = |minutes: i64| base + chrono::Duration::minutes(minutes);
        // (recorded, valid_from, valid_to) in minutes from `base`. The last
        // fact is a backdated correction: filed at 300, true from 90.
        let facts = [
            (0, None, None),
            (60, Some(60), None),
            (120, Some(0), Some(120)),
            (240, Some(180), None),
            (300, Some(90), None),
        ];
        let mut ids = Vec::new();
        for (i, (recorded, valid_from, valid_to)) in facts.into_iter().enumerate() {
            let mut event = create_test_event("e-1", "user.created");
            event.timestamp = at(recorded);
            event.version = i as i64 + 1;
            let event = event
                .with_valid_time(valid_from.map(&at), valid_to.map(&at))
                .unwrap();
            ids.push(event.id);
            store.ingest(&event).unwrap();
        }

        // Each query runs through the entity, type, type-prefix and tenant-only
        // (full scan) branches; all four must return the same set.
        let paths: [fn(&mut QueryEventsRequest); 4] = [
            |r| r.entity_id = Some("e-1".to_string()),
            |r| r.event_type = Some("user.created".to_string()),
            |r| r.event_type_prefix = Some("user.".to_string()),
            |_| {},
        ];
        let check =
            |label: &str, mutate: &dyn Fn(&mut QueryEventsRequest), expected: Vec<uuid::Uuid>| {
                let mut want = expected;
                want.sort();
                for path in paths {
                    let mut req = QueryEventsRequest {
                        as_of_valid: None,
                        since_valid: None,
                        until_valid: None,
                        tenant_id: Some("default".to_string()),
                        ..QueryEventsRequest::default()
                    };
                    path(&mut req);
                    mutate(&mut req);
                    let (events, _) = store.query_window(&req, 0, false).unwrap();
                    let mut got: Vec<uuid::Uuid> = events.iter().map(|e| e.id).collect();
                    got.sort();
                    assert_eq!(got, want, "{label} via {req:?}");
                }
            };

        check(
            "as_of_valid inside an open fact and a closed one",
            &|r| r.as_of_valid = Some(at(72)),
            vec![ids[0], ids[1], ids[2]],
        );
        check(
            "as_of_valid excludes a fact whose valid_to equals the instant",
            &|r| r.as_of_valid = Some(at(120)),
            vec![ids[0], ids[1], ids[4]],
        );
        check(
            "backdated correction is invisible to a record bound before it was filed",
            &|r| {
                r.as_of = Some(at(270));
                r.as_of_valid = Some(at(210));
            },
            vec![ids[0], ids[1], ids[3]],
        );
        check(
            "since_valid is inclusive on valid_from",
            &|r| r.since_valid = Some(at(90)),
            vec![ids[3], ids[4]],
        );
        check(
            "until_valid is inclusive on valid_from",
            &|r| r.until_valid = Some(at(60)),
            vec![ids[0], ids[1], ids[2]],
        );
        check(
            "since_valid and until_valid compose",
            &|r| {
                r.since_valid = Some(at(60));
                r.until_valid = Some(at(90));
            },
            vec![ids[1], ids[4]],
        );
        check(
            "as_of_valid at the base instant",
            &|r| r.as_of_valid = Some(at(0)),
            vec![ids[0], ids[2]],
        );
        check(
            "record axis is unchanged: as_of bounds recorded time",
            &|r| r.as_of = Some(at(240)),
            vec![ids[0], ids[1], ids[2], ids[3]],
        );
        check(
            "record axis is unchanged: since bounds recorded time",
            &|r| r.since = Some(at(240)),
            vec![ids[3], ids[4]],
        );
    }

    #[test]
    fn query_window_bounded_selection_matches_a_full_sort() {
        // Bounded selection (partial select + sort of the window only) must be
        // observationally identical to sort-everything-then-window, including
        // ties and the descending path — otherwise the perf win silently
        // changes pagination.
        let store = EventStore::new();
        for i in 0..50 {
            store
                .ingest(&create_test_event(&format!("e-{i:02}"), "user.created"))
                .unwrap();
        }
        let all = |descending: bool| {
            let (events, _) = store
                .query_window(&QueryEventsRequest::default(), 0, descending)
                .unwrap();
            events
        };

        for descending in [false, true] {
            let reference = all(descending);
            for offset in [0, 1, 7, 49, 50, 100] {
                for limit in [1, 3, 10, 50, 100] {
                    let (page, total) = store
                        .query_window(
                            &QueryEventsRequest {
                                as_of_valid: None,
                                since_valid: None,
                                until_valid: None,
                                limit: Some(limit),
                                ..QueryEventsRequest::default()
                            },
                            offset,
                            descending,
                        )
                        .unwrap();
                    let expected: Vec<_> = reference
                        .iter()
                        .skip(offset)
                        .take(limit)
                        .map(|e| e.id)
                        .collect();
                    let got: Vec<_> = page.iter().map(|e| e.id).collect();
                    assert_eq!(
                        got, expected,
                        "desc={descending} offset={offset} limit={limit}: windowed \
                         selection must match a full sort"
                    );
                    assert_eq!(total, 50, "total is always the full match count");
                }
            }
        }
    }
}
