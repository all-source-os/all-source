//! When a backup is due, and one full run: freeze, stage, upload, clean up.
//!
//! The bucket, not process memory, says when the last backup was taken: a deploy
//! restarts every timer. Only manifests that verify count, so a forged or
//! future-dated object cannot make Core skip a backup or hold the age gauge up.

use super::{
    Failure, Stage, manifest,
    manifest::{BackupId, Manifest},
    stage::{self, Staged},
    target::BackupTarget,
    upload::{self, Limits},
};
use crate::{
    infrastructure::persistence::{
        system_checkpointer::SystemCheckpointer, system_store::SystemMetadataStore,
    },
    store::EventStore,
};
use chrono::{DateTime, Utc};
use object_store::{ObjectStoreExt, path::Path as Key};
use prometheus::{Histogram, HistogramOpts, IntCounter, IntCounterVec, IntGauge, Opts, Registry};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub const TICK_VAR: &str = "ALLSOURCE_BACKUP_TICK_SECONDS";
pub const MAX_AGE_VAR: &str = "ALLSOURCE_BACKUP_MAX_AGE_HOURS";
pub const DEFAULT_TICK: Duration = Duration::from_mins(15);
pub const DEFAULT_MAX_AGE: Duration = Duration::from_hours(20);
pub const UPLOAD_DEADLINE: Duration = Duration::from_hours(3);
const CHECKPOINT_WAIT: Duration = Duration::from_secs(30);
const ARCHIVE_WAIT: Duration = Duration::from_secs(5);

pub struct BackupMetrics {
    pub last_success_timestamp_seconds: IntGauge,
    pub freeze_seconds: Histogram,
    pub failures_total: IntCounterVec,
    pub rejected_manifests_total: IntCounter,
}

impl BackupMetrics {
    pub fn register(registry: &Registry) -> prometheus::Result<Self> {
        let metrics = Self {
            last_success_timestamp_seconds: IntGauge::with_opts(Opts::new(
                "allsource_backup_last_success_timestamp_seconds",
                "Freeze time of the newest off-site backup whose manifest verifies",
            ))?,
            freeze_seconds: Histogram::with_opts(
                HistogramOpts::new(
                    "allsource_backup_freeze_seconds",
                    "How long an off-site backup held every writer frozen",
                )
                .buckets(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0]),
            )?,
            failures_total: IntCounterVec::new(
                Opts::new(
                    "allsource_backup_failures_total",
                    "Off-site backups that failed, by the stage they failed at",
                ),
                &["stage"],
            )?,
            rejected_manifests_total: IntCounter::with_opts(Opts::new(
                "allsource_backup_rejected_manifests_total",
                "Manifests in the backup bucket that did not verify and were ignored",
            ))?,
        };
        registry.register(Box::new(metrics.last_success_timestamp_seconds.clone()))?;
        registry.register(Box::new(metrics.freeze_seconds.clone()))?;
        registry.register(Box::new(metrics.failures_total.clone()))?;
        registry.register(Box::new(metrics.rejected_manifests_total.clone()))?;
        Ok(metrics)
    }
}

/// `env` value of `name` in whole seconds or hours, else the default.
pub fn duration_from(value: Option<String>, unit_secs: u64, default: Duration) -> Duration {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .map_or(default, |v| Duration::from_secs(v * unit_secs))
}

/// A backup is due when there is none or the newest is older than `max_age`.
pub fn is_due(newest: Option<BackupId>, now: DateTime<Utc>, max_age: Duration) -> bool {
    newest.is_none_or(|id| {
        now.signed_duration_since(id.time())
            .to_std()
            .is_ok_and(|age| age > max_age)
    })
}

/// Every backup id under the target's prefix, newest first. Keys that are not
/// backup ids (`erasures/`) are skipped.
pub async fn list_ids(target: &BackupTarget) -> Result<Vec<BackupId>, Failure> {
    let listed = target
        .store
        .list_with_delimiter(Some(&target.prefix))
        .await
        .map_err(|e| Failure::new(Stage::List, e))?;
    let mut ids: Vec<BackupId> = listed
        .common_prefixes
        .iter()
        .filter_map(|p| p.filename())
        .filter_map(|name| BackupId::parse(name).ok())
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    Ok(ids)
}

/// Read and admit `<id>/manifest.json`. `Ok(None)` when there is no manifest
/// (an incomplete upload), `Err` with stage `manifest` when one exists and does
/// not verify, oversized included, so a planted object is skipped, not obeyed.
pub async fn read_manifest(
    target: &BackupTarget,
    id: BackupId,
    now: DateTime<Utc>,
) -> Result<Option<Manifest>, Failure> {
    let key = target.key(&format!("{id}/manifest.json"));
    let head = match target.store.head(&key).await {
        Ok(head) => head,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(e) => return Err(Failure::new(Stage::List, e)),
    };
    if head.size > manifest::MAX_MANIFEST_BYTES as u64 {
        return Err(Failure::new(
            Stage::Manifest,
            "manifest exceeds its size limit",
        ));
    }
    let bytes = match target.store.get(&key).await {
        Ok(got) => got
            .bytes()
            .await
            .map_err(|e| Failure::new(Stage::List, e))?,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(e) => return Err(Failure::new(Stage::List, e)),
    };
    if bytes.len() as u64 > manifest::MAX_MANIFEST_BYTES as u64 {
        return Err(Failure::new(
            Stage::Manifest,
            "manifest exceeds its size limit",
        ));
    }
    manifest::admit(&bytes, &id.to_string(), &target.signing_key, now)
        .map(Some)
        .map_err(|e| Failure::new(Stage::Manifest, e))
}

/// The object's bytes, refused before download when larger than `max`.
pub async fn get_bounded(
    target: &BackupTarget,
    key: &Key,
    max: u64,
) -> object_store::Result<bytes::Bytes> {
    let head = target.store.head(key).await?;
    if head.size > max {
        return Err(object_store::Error::Generic {
            store: "backup",
            source: "object exceeds its size limit".into(),
        });
    }
    target.store.get(key).await?.bytes().await
}

/// The newest backup whose manifest verifies, and how many newer manifests
/// were rejected on the way to it.
pub async fn newest_verified(
    target: &BackupTarget,
    now: DateTime<Utc>,
) -> Result<(Option<(BackupId, Manifest)>, u64), Failure> {
    let mut rejected = 0;
    let latest = now + chrono::Duration::seconds(manifest::FUTURE_SKEW_SECONDS);
    for id in list_ids(target).await? {
        if id.time() > latest {
            rejected += 1;
            continue;
        }
        match read_manifest(target, id, now).await {
            Ok(Some(manifest)) => return Ok((Some((id, manifest)), rejected)),
            Ok(None) => {}
            Err(failure) if failure.stage == Stage::Manifest => rejected += 1,
            Err(failure) => return Err(failure),
        }
    }
    Ok((None, rejected))
}

/// The writers a freeze stops. The system store and its checkpointer are
/// absent when Core runs without a system data directory.
#[derive(Clone)]
pub struct Writers {
    pub store: Arc<EventStore>,
    pub system: Option<Arc<SystemMetadataStore>>,
    pub checkpointer: Option<Arc<SystemCheckpointer>>,
    /// `stage::MIN_FREE_PERCENT` in Core; a test on a shared disk lowers it.
    pub min_free_percent: u64,
}

impl Writers {
    /// Freeze in the ADR's order, stage, release. `Ok(None)` when a checkpoint
    /// or compaction held its lock too long; the next tick retries.
    pub fn freeze_and_stage(
        &self,
        data_dir: &Path,
        id: BackupId,
    ) -> Result<Option<(Staged, Duration)>, Failure> {
        let stage_all =
            || -> crate::error::Result<std::result::Result<(Staged, Duration), Failure>> {
                let started = Instant::now();
                let staged = match &self.system {
                    Some(system) => system.with_appends_frozen(|| {
                        Ok(match &self.checkpointer {
                            Some(cp) => cp.with_writes_frozen(|| stage::stage_files(data_dir, id)),
                            None => stage::stage_files(data_dir, id),
                        })
                    })?,
                    None => stage::stage_files(data_dir, id),
                };
                Ok(staged.map(|s| (s, started.elapsed())))
            };
        match self
            .store
            .with_backup_freeze(CHECKPOINT_WAIT, ARCHIVE_WAIT, stage_all)
        {
            Ok(Some(Ok(staged))) => Ok(Some(staged)),
            Ok(Some(Err(failure))) => Err(failure),
            Ok(None) => Ok(None),
            Err(e) => Err(Failure::new(Stage::Freeze, e)),
        }
    }
}

pub enum Outcome {
    Written(Manifest),
    /// A writer held its lock past the wait; retried next tick.
    Busy,
}

/// One backup, start to finish. The staging directory is gone afterwards
/// whatever happened.
pub async fn run_backup(
    writers: &Writers,
    target: &BackupTarget,
    data_dir: &Path,
    now: DateTime<Utc>,
    metrics: Option<&BackupMetrics>,
) -> Result<Outcome, Failure> {
    let result = run_inner(writers, target, data_dir, now, metrics).await;
    if let Err(e) = stage::remove_staging(data_dir) {
        tracing::warn!("backup staging not removed: {e}");
    }
    if let (Err(failure), Some(m)) = (&result, metrics) {
        m.failures_total
            .with_label_values(&[failure.stage.as_str()])
            .inc();
    }
    result
}

async fn run_inner(
    writers: &Writers,
    target: &BackupTarget,
    data_dir: &Path,
    now: DateTime<Utc>,
    metrics: Option<&BackupMetrics>,
) -> Result<Outcome, Failure> {
    stage::check_space(data_dir, writers.min_free_percent)?;
    let id = BackupId::at(now);
    let frozen = {
        let writers = writers.clone();
        let dir: PathBuf = data_dir.to_path_buf();
        tokio::task::spawn_blocking(move || writers.freeze_and_stage(&dir, id))
            .await
            .map_err(|e| Failure::new(Stage::Freeze, e))??
    };
    let Some((staged, freeze)) = frozen else {
        return Ok(Outcome::Busy);
    };
    if let Some(m) = metrics {
        m.freeze_seconds.observe(freeze.as_secs_f64());
    }
    let limits = Limits {
        deadline: Instant::now() + UPLOAD_DEADLINE,
        min_free_bytes: upload::MIN_UPLOAD_FREE_BYTES,
    };
    let manifest = upload::upload(
        target,
        data_dir,
        &staged,
        u64::try_from(freeze.as_millis()).unwrap_or(u64::MAX),
        &limits,
    )
    .await?;
    if let Some(m) = metrics {
        m.last_success_timestamp_seconds.set(id.time().timestamp());
    }
    Ok(Outcome::Written(manifest))
}

/// One scheduler tick: back up when due. Logs carry the stage and backup id,
/// never a path.
pub async fn tick(
    writers: &Writers,
    target: &BackupTarget,
    data_dir: &Path,
    max_age: Duration,
    metrics: Option<&BackupMetrics>,
) {
    let now = Utc::now();
    let newest = match newest_verified(target, now).await {
        Ok((newest, rejected)) => {
            if let Some(m) = metrics {
                m.rejected_manifests_total.inc_by(rejected);
                if let Some((id, _)) = &newest {
                    m.last_success_timestamp_seconds.set(id.time().timestamp());
                }
            }
            if rejected > 0 {
                tracing::warn!(rejected, "backup manifests that do not verify were ignored");
            }
            newest.map(|(id, _)| id)
        }
        Err(failure) => {
            if let Some(m) = metrics {
                m.failures_total
                    .with_label_values(&[failure.stage.as_str()])
                    .inc();
            }
            tracing::warn!(
                stage = failure.stage.as_str(),
                "backup listing failed: {}",
                failure.detail
            );
            return;
        }
    };
    if !is_due(newest, now, max_age) {
        return;
    }
    match run_backup(writers, target, data_dir, now, metrics).await {
        Ok(Outcome::Written(manifest)) => tracing::info!(
            backup_id = manifest.backup_id.as_str(),
            files = manifest.files.len(),
            bytes = manifest.total_bytes,
            freeze_ms = manifest.freeze_ms,
            "off-site backup written"
        ),
        Ok(Outcome::Busy) => tracing::info!("off-site backup deferred: a writer held its lock"),
        Err(failure) => tracing::warn!(
            stage = failure.stage.as_str(),
            backup_id = %BackupId::at(now),
            "{}",
            failure.detail
        ),
    }
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;
