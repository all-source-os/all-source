// Persistence infrastructure layer
// Contains storage implementations, WAL, compaction, and indexing

pub mod archive_budget;
pub mod archive_copies;
mod archive_output;
pub mod archive_repack;
pub mod arena_pool;
pub mod backup;
pub mod batch_processor;
pub mod cold_tier;
#[cfg(any(feature = "cold-tier-s3", feature = "offsite-backup"))]
pub mod cold_tier_s3;
pub mod compaction;
pub mod erasure;
mod erasure_backup;
mod erasure_inventory;
pub mod erasure_maintenance;
pub mod erasure_redaction;
mod event_codec;
pub mod feed_log;
pub mod hydration_admission;
pub mod index;
pub mod lock_free;
#[cfg(feature = "offsite-backup")]
pub mod offsite_backup;
pub mod performance;
pub mod restore_marker;
pub mod simd_filter;
pub mod simd_json;
pub mod storage;
pub mod storage_integrity;
pub mod storage_model_journal;
pub mod storage_trim;
pub mod storage_trim_pass;
pub mod storage_trim_record;
pub mod system_bootstrap;
pub mod system_checkpoint;
pub mod system_checkpointer;
pub mod system_store;
pub mod tenant_loader;
pub mod version_manifest;
pub mod wal;
mod wal_sequence;

// Re-exports for convenience
pub use archive_budget::ArchiveReadLimits;
pub use arena_pool::{
    ArenaPoolStats, PooledArena, ScopedArena, SizedBufferPool, arena_stats, get_arena,
    get_arena_with_capacity,
};
pub use backup::*;
pub use batch_processor::{
    ArenaBatchBuffer, BatchProcessor, BatchProcessorConfig, BatchProcessorStats, BatchResult,
    RawEventData,
};
pub use cold_tier::{ArchiveTarget, LocalFsArchive};
pub use compaction::{CompactionConfig, CompactionManager, CompactionResult, CompactionStrategy};
pub use index::{EventIndex, IndexEntry};
pub use lock_free::{
    LockFreeEventQueue, LockFreeMetrics, MetricsSnapshot, ShardedEventQueue, ShardedQueueStats,
};
pub use performance::{BatchWriter, MemoryPool, PerformanceMetrics};
pub use simd_filter::{
    FilterPredicate, SimdEventFilter, SimdFilterStats, filter_events_simd,
    filter_events_simd_indices,
};
pub use simd_json::{BatchEventParser, SimdJsonError, SimdJsonParser, SimdJsonStats, ZeroCopyJson};
pub use storage::{
    BatchWriteResult, BatchWriteStats, DEFAULT_BATCH_SIZE, DEFAULT_FLUSH_TIMEOUT_MS, FileNamer,
    MigrationReport, ParquetStorage, ParquetStorageConfig,
};
pub use storage_integrity::{IntegrityCheckResult, StorageIntegrity};
pub use system_bootstrap::{SystemBootstrap, SystemRepositories};
pub use system_checkpointer::{
    CheckpointOutcome, SystemCheckpointSettings, SystemCheckpointer, VerifyOutcome,
};
pub use system_store::{SystemMetadataStore, SystemStoreOptions};
pub use tenant_loader::{DEFAULT_LOAD_TIMEOUT, TenantLoader};
pub use wal::{WALConfig, WriteAheadLog};
