//! `read-models --check-trim`: what the read-model trim would remove from one
//! tenant's archive, measured on a copy. Indexes the archive with Core's own
//! reader, folds every model from revision 0 and from its newest archived reset
//! and compares them, classifies each candidate-holding file as reachable or
//! not, and, given a scratch directory, rewrites a copy to time the rewrite and
//! the index that follows it. Never writes under `storage`.

use crate::text_storage::tree_bytes;
use allsource_core::{
    infrastructure::persistence::{
        ArchiveReadLimits,
        storage_model_journal::{
            self as journal, IndexEntry, Outcome, Refusal, TenantIndex, UnindexedReason,
        },
    },
    store::{EventStore, EventStoreConfig, feed::MODEL_EVENT, read_model::fold_journal},
};
use anyhow::{Context, bail};
use arrow::{
    array::{Array, BooleanArray, StringArray, UInt64Array},
    compute::filter_record_batch,
};
use parquet::{
    arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder},
    file::properties::WriterProperties,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Production's strict archive decode limit (`apps/core/fly.toml`).
const STRICT_DECODED_BYTES: u64 = 805_306_368;
/// `erasure::MAX_FILE_BYTES` and `erasure::MAX_DECODED_BYTES`.
const REWRITE_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const REWRITE_MAX_DECODED_BYTES: u64 = 128 * 1024 * 1024;
const INDEX_DEADLINE: Duration = Duration::from_secs(3600);

pub struct Options<'a> {
    /// Archive root, laid out `<tenant>/<yyyy-mm>/*.parquet`.
    pub storage: &'a Path,
    pub tenant: &'a str,
    /// Empty or absent directory that receives the trimmed copy.
    pub scratch: Option<&'a Path>,
}

#[derive(Serialize, Default, Debug)]
pub struct IndexRun {
    pub files: u64,
    pub commits: u64,
    pub commit_payload_bytes: u64,
    pub wall_ms: u64,
    /// Process peak RSS when the phase ended; it never falls.
    pub peak_rss_bytes: u64,
    pub unindexed: Vec<UnindexedFile>,
}

#[derive(Serialize, Debug)]
pub struct UnindexedFile {
    pub file: String,
    pub reason: String,
    pub on_disk_bytes: u64,
}

#[derive(Serialize, Default, Debug)]
pub struct ModelReport {
    pub entity: String,
    pub commits: u64,
    pub max_version: u64,
    /// `trim`, `no_candidates`, or `refused:<reason>`.
    pub verdict: String,
    pub floor_version: Option<u64>,
    /// Fold from revision 0 and from the newest archived reset compare equal.
    pub folds_equal: Option<bool>,
    pub fold_from_zero_error: Option<String>,
    pub journal_bytes: u64,
    pub journal_over_strict_budget: bool,
    pub candidate_commits: u64,
    pub candidate_bytes: u64,
    pub candidate_tree_bytes: u64,
    pub reachable_candidate_bytes: u64,
    pub reachable_candidate_tree_bytes: u64,
    pub unreachable_bytes_by_reason: BTreeMap<String, u64>,
}

#[derive(Serialize, Default, Debug)]
pub struct FileReport {
    pub file: String,
    pub on_disk_bytes: u64,
    pub declared_decoded_bytes: u64,
    pub row_groups: u64,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    /// `None` when the trim could rewrite the file.
    pub unreachable: Option<String>,
    pub rewrite_ms: Option<u64>,
    pub rows_after_rewrite: Option<u64>,
}

#[derive(Serialize, Default, Debug)]
pub struct Report {
    pub tenant: String,
    pub index: IndexRun,
    pub models: Vec<ModelReport>,
    pub files: Vec<FileReport>,
    pub rewrite_peak_rss_bytes: Option<u64>,
    pub steady_state_index: Option<IndexRun>,
    /// First `tenant_feed` call on a fresh store over the trimmed copy, which
    /// builds the narrow feed index from a whole-tenant key scan.
    pub feed_scan_ms: Option<u64>,
    pub feed_scan_error: Option<String>,
}

pub fn check_trim(options: &Options<'_>) -> anyhow::Result<Report> {
    if let Some(scratch) = options.scratch {
        refuse_overlap(options.storage, scratch)?;
    }
    let tenant_root = options.storage.join(options.tenant);
    let files = parquet_files(&tenant_root)?;
    let (index, index_run) = run_index(&files)?;
    let verdicts = journal::verdicts(&index.entries);

    let mut file_reports: BTreeMap<PathBuf, FileReport> = BTreeMap::new();
    for (path, fingerprint) in &index.files {
        file_reports.insert(path.clone(), describe_file(path, fingerprint.len)?);
    }

    let sizes: HashMap<(&Path, Uuid), u64> = index
        .entries
        .iter()
        .map(|entry| ((&*entry.file, entry.id), entry.payload_bytes))
        .collect();
    let mut drops: HashMap<PathBuf, HashSet<Uuid>> = HashMap::new();
    for verdict in &verdicts {
        let Outcome::Trim { candidates, .. } = &verdict.outcome else {
            continue;
        };
        for (file, id) in candidates {
            let report = file_reports
                .get_mut(&file.to_path_buf())
                .context("candidate in an unlisted file")?;
            report.candidate_rows += 1;
            report.candidate_bytes += sizes.get(&(&**file, *id)).copied().unwrap_or(0);
            if report.unreachable.is_none() {
                drops.entry(file.to_path_buf()).or_default().insert(*id);
            }
        }
    }

    // The rewrite runs before any payload is folded, so its peak RSS is the
    // index's and the rewrite's, not the folds'.
    let mut report = Report {
        tenant: options.tenant.to_owned(),
        index: index_run,
        ..Report::default()
    };
    if let Some(scratch) = options.scratch {
        rewrite_copy(options, scratch, &drops, &mut file_reports, &mut report)?;
    }

    let mut models = Vec::new();
    for verdict in &verdicts {
        let entries: Vec<&IndexEntry> = index
            .entries
            .iter()
            .filter(|entry| entry.entity == verdict.entity)
            .collect();
        let mut model = ModelReport {
            entity: verdict.entity.to_string(),
            max_version: verdict.max_version,
            verdict: verdict_name(&verdict.outcome),
            ..ModelReport::default()
        };
        let unique = unique_by_id(&entries);
        model.commits = unique.len() as u64;
        model.journal_bytes = unique.iter().map(|entry| entry.payload_bytes).sum();
        model.journal_over_strict_budget = model.journal_bytes > STRICT_DECODED_BYTES;

        let payloads = entity_payloads(&entries, &verdict.entity)?;
        let ordered: Vec<&Value> = payloads.values().collect();
        let from_zero = fold_journal(0, ordered.iter().copied());
        if let Err(error) = &from_zero {
            model.fold_from_zero_error = Some(error.to_string());
        }

        if let Outcome::Trim {
            floor_version,
            floor_id,
            candidates,
        } = &verdict.outcome
        {
            model.floor_version = Some(*floor_version);
            let seed = entries
                .iter()
                .find(|entry| entry.id == *floor_id)
                .and_then(|entry| entry.head)
                .map(|head| head.expected_revision)
                .context("floor commit has no head")?;
            let from_reset = fold_journal(
                seed,
                payloads
                    .range((*floor_version, Uuid::nil())..)
                    .map(|(_, payload)| payload),
            )?;
            model.folds_equal = from_zero
                .as_ref()
                .ok()
                .map(|folded| folded.same_fold_state(&from_reset));

            let trees: HashMap<Uuid, u64> = payloads
                .iter()
                .map(|((_, id), payload)| (*id, tree_bytes(payload)))
                .collect();
            count_candidates(&mut model, candidates, &sizes, &trees, &file_reports)?;
        }
        models.push(model);
    }

    report.models = models;
    report.files = file_reports.into_values().collect();
    Ok(report)
}

fn count_candidates(
    model: &mut ModelReport,
    candidates: &[(Arc<Path>, Uuid)],
    sizes: &HashMap<(&Path, Uuid), u64>,
    trees: &HashMap<Uuid, u64>,
    file_reports: &BTreeMap<PathBuf, FileReport>,
) -> anyhow::Result<()> {
    for (file, id) in candidates {
        let bytes = sizes.get(&(&**file, *id)).copied().unwrap_or(0);
        let tree = trees.get(id).copied().unwrap_or(0);
        model.candidate_commits += 1;
        model.candidate_bytes += bytes;
        model.candidate_tree_bytes += tree;
        let file_report = file_reports
            .get(&file.to_path_buf())
            .context("candidate in an unlisted file")?;
        if let Some(reason) = &file_report.unreachable {
            *model
                .unreachable_bytes_by_reason
                .entry(reason.clone())
                .or_insert(0) += bytes;
        } else {
            model.reachable_candidate_bytes += bytes;
            model.reachable_candidate_tree_bytes += tree;
        }
    }
    Ok(())
}

fn rewrite_copy(
    options: &Options<'_>,
    scratch: &Path,
    drops: &HashMap<PathBuf, HashSet<Uuid>>,
    file_reports: &mut BTreeMap<PathBuf, FileReport>,
    report: &mut Report,
) -> anyhow::Result<()> {
    let source_root = options.storage.join(options.tenant);
    let copy_root = scratch.join(options.tenant);
    if copy_root.exists() {
        bail!(
            "{} already exists; --scratch must not hold this tenant",
            copy_root.display()
        );
    }
    copy_tree(&source_root, &copy_root)?;
    for (source, ids) in drops {
        let copy = copy_root.join(source.strip_prefix(&source_root)?);
        let started = Instant::now();
        let rows = rewrite_without(&copy, ids)?;
        if let Some(file) = file_reports.get_mut(source) {
            file.rewrite_ms = Some(elapsed_ms(started));
            file.rows_after_rewrite = Some(rows);
        }
    }
    report.rewrite_peak_rss_bytes = Some(peak_rss_bytes());

    let (_, steady) = run_index(&parquet_files(&copy_root)?)?;
    report.steady_state_index = Some(steady);

    let started = Instant::now();
    let store = EventStore::with_config(EventStoreConfig::with_persistence(scratch));
    match store.tenant_feed(options.tenant, None, 1) {
        Ok(_) => report.feed_scan_ms = Some(elapsed_ms(started)),
        Err(error) => report.feed_scan_error = Some(error.to_string()),
    }
    Ok(())
}

fn run_index(files: &[PathBuf]) -> anyhow::Result<(TenantIndex, IndexRun)> {
    let started = Instant::now();
    let index = match journal::index_tenant(
        files,
        started + INDEX_DEADLINE,
        &ArchiveReadLimits::maintenance_file(),
        &ArchiveReadLimits::maintenance_batch(),
    )? {
        Ok(index) => index,
        Err(skip) => bail!("archive changed while it was indexed: {skip:?}"),
    };
    let run = IndexRun {
        files: index.files.len() as u64,
        commits: index.entries.len() as u64,
        commit_payload_bytes: index.entries.iter().map(|entry| entry.payload_bytes).sum(),
        wall_ms: elapsed_ms(started),
        peak_rss_bytes: peak_rss_bytes(),
        unindexed: index
            .unindexed
            .iter()
            .map(|file| UnindexedFile {
                file: file.file.display().to_string(),
                reason: match file.reason {
                    UnindexedReason::IndexSize => "index_size",
                    UnindexedReason::Unreadable => "unreadable",
                    UnindexedReason::Budget => "budget",
                }
                .to_owned(),
                on_disk_bytes: file.fingerprint.as_ref().map_or(0, |print| print.len),
            })
            .collect(),
    };
    Ok((index, run))
}

fn verdict_name(outcome: &Outcome) -> String {
    match outcome {
        Outcome::NoCandidates => "no_candidates".to_owned(),
        Outcome::Trim { .. } => "trim".to_owned(),
        Outcome::Refused(refusal) => format!(
            "refused:{}",
            match refusal {
                Refusal::BrokenContinuity => "broken_continuity",
                Refusal::VersionMismatch => "version_mismatch",
                Refusal::DuplicateVersion => "duplicate_version",
                Refusal::Undecodable => "undecodable",
            }
        ),
    }
}

fn unique_by_id<'a>(entries: &[&'a IndexEntry]) -> Vec<&'a IndexEntry> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|entry| seen.insert(entry.id))
        .copied()
        .collect()
}

/// Every commit payload of `entity`, keyed by `(version, id)` so iteration is
/// journal order and duplicate copies collapse.
pub(crate) fn entity_payloads(
    entries: &[&IndexEntry],
    entity: &str,
) -> anyhow::Result<BTreeMap<(u64, Uuid), Value>> {
    let files: HashSet<&Path> = entries.iter().map(|entry| &*entry.file).collect();
    let mut payloads = BTreeMap::new();
    for file in files {
        let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(file)?)?.build()?;
        for batch in reader {
            let batch = batch?;
            let column = |name: &str| {
                batch
                    .column_by_name(name)
                    .and_then(|column| column.as_any().downcast_ref::<StringArray>())
                    .with_context(|| format!("{} has no string column {name}", file.display()))
            };
            let (ids, types, entities, texts) = (
                column("event_id")?,
                column("event_type")?,
                column("entity_id")?,
                column("payload")?,
            );
            let versions = batch
                .column_by_name("version")
                .and_then(|column| column.as_any().downcast_ref::<UInt64Array>())
                .context("no version column")?;
            for row in 0..batch.num_rows() {
                if types.value(row) != MODEL_EVENT || entities.value(row) != entity {
                    continue;
                }
                let Ok(payload) = serde_json::from_str::<Value>(texts.value(row)) else {
                    continue;
                };
                payloads.insert(
                    (versions.value(row), Uuid::parse_str(ids.value(row))?),
                    payload,
                );
            }
        }
    }
    Ok(payloads)
}

fn describe_file(path: &Path, on_disk_bytes: u64) -> anyhow::Result<FileReport> {
    let mut report = FileReport {
        file: path.display().to_string(),
        on_disk_bytes,
        ..FileReport::default()
    };
    if let Ok(builder) = File::open(path)
        .map_err(anyhow::Error::from)
        .and_then(|file| Ok(ParquetRecordBatchReaderBuilder::try_new(file)?))
    {
        let groups = builder.metadata().row_groups();
        report.row_groups = groups.len() as u64;
        report.declared_decoded_bytes = groups
            .iter()
            .map(|group| u64::try_from(group.total_byte_size()).unwrap_or(0))
            .sum();
    }
    report.unreachable = unreachable_reason(path, &report)?;
    Ok(report)
}

/// The reasons `trim_parquet_file` would refuse a file, as the design names them.
fn unreachable_reason(path: &Path, file: &FileReport) -> anyhow::Result<Option<String>> {
    if file.on_disk_bytes > REWRITE_MAX_FILE_BYTES {
        return Ok(Some("on_disk".to_owned()));
    }
    if file.declared_decoded_bytes > REWRITE_MAX_DECODED_BYTES {
        return Ok(Some("decoded".to_owned()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(path)?.nlink() > 1 {
            return Ok(Some("hard_link".to_owned()));
        }
    }
    match in_pending_repack(path) {
        Ok(true) => Ok(Some("pending_repack".to_owned())),
        Ok(false) => Ok(None),
        Err(_) => Ok(Some("receipt_unreadable".to_owned())),
    }
}

#[derive(Deserialize)]
struct Receipt {
    source: String,
    outputs: Vec<String>,
}

fn in_pending_repack(path: &Path) -> anyhow::Result<bool> {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(false);
    };
    let name = name.to_string_lossy();
    for entry in std::fs::read_dir(directory)? {
        let receipt_path = entry?.path();
        let receipt_name = receipt_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if !(receipt_name.contains(".parquet.repair.") && receipt_name.ends_with(".json")) {
            continue;
        }
        let receipt: Receipt = serde_json::from_slice(&std::fs::read(&receipt_path)?)
            .with_context(|| format!("unreadable receipt {}", receipt_path.display()))?;
        let pending = directory.join(&receipt.source).exists();
        if pending
            && (receipt.source == name || receipt.outputs.iter().any(|output| *output == name))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Drops the rows whose `event_id` is in `ids`, keeping each source row group
/// with kept rows as its own output row group and the source's codec, as
/// `trim_parquet_file` will. Returns the rows kept.
fn rewrite_without(path: &Path, ids: &HashSet<Uuid>) -> anyhow::Result<u64> {
    let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path)?)?;
    let schema = builder.schema().clone();
    let groups = builder.metadata().num_row_groups();
    let codec = builder
        .metadata()
        .row_groups()
        .first()
        .and_then(|group| group.columns().first())
        .map_or(
            parquet::basic::Compression::SNAPPY,
            parquet::file::metadata::ColumnChunkMetaData::compression,
        );
    drop(builder);
    let properties = WriterProperties::builder()
        .set_compression(codec)
        .set_statistics_truncate_length(None)
        .build();
    let temporary = path.with_extension("parquet.check-trim");
    let mut writer = ArrowWriter::try_new(File::create(&temporary)?, schema, Some(properties))?;
    let mut kept = 0u64;
    for group in 0..groups {
        let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path)?)?
            .with_row_groups(vec![group])
            .with_batch_size(64)
            .build()?;
        for batch in reader {
            let batch = batch?;
            let event_ids = batch
                .column_by_name("event_id")
                .and_then(|column| column.as_any().downcast_ref::<StringArray>())
                .context("no event_id column")?;
            let keep: BooleanArray = (0..batch.num_rows())
                .map(|row| {
                    Some(
                        Uuid::parse_str(event_ids.value(row)).map_or(true, |id| !ids.contains(&id)),
                    )
                })
                .collect();
            let batch = filter_record_batch(&batch, &keep)?;
            kept += batch.num_rows() as u64;
            if batch.num_rows() > 0 {
                writer.write(&batch)?;
            }
        }
        if writer.in_progress_rows() > 0 {
            writer.flush()?;
        }
    }
    writer.close()?;
    std::fs::rename(&temporary, path)?;
    Ok(kept)
}

pub(crate) fn parquet_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory)
            .with_context(|| format!("cannot list {}", directory.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "parquet") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Refuses a scratch directory inside the storage root or containing it: the
/// copy and the trim would then write under the archive being read.
pub(crate) fn refuse_overlap(storage: &Path, scratch: &Path) -> anyhow::Result<()> {
    let storage = resolve(storage)?;
    let scratch = resolve(scratch)?;
    if scratch.starts_with(&storage) || storage.starts_with(&scratch) {
        bail!(
            "--scratch {} and --storage {} overlap; the scratch must be outside the archive",
            scratch.display(),
            storage.display()
        );
    }
    Ok(())
}

/// `path` with symlinks resolved, through its nearest existing ancestor when
/// it does not exist yet.
fn resolve(path: &Path) -> anyhow::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    loop {
        if let Ok(mut resolved) = existing.canonicalize() {
            resolved.extend(missing.iter().rev());
            return Ok(resolved);
        }
        missing.push(
            existing
                .file_name()
                .context("path has no existing ancestor")?,
        );
        existing = existing.parent().context("path has no existing ancestor")?;
    }
}

pub(crate) fn copy_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let path = entry?.path();
        let target = to.join(path.file_name().context("unnamed entry")?);
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// `ru_maxrss` is bytes on macOS and KiB on Linux.
fn peak_rss_bytes() -> u64 {
    // SAFETY: getrusage writes into the zeroed struct it is given.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        libc::getrusage(libc::RUSAGE_SELF, &raw mut usage);
        usage
    };
    let max = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    if cfg!(target_os = "macos") {
        max
    } else {
        max * 1024
    }
}

#[cfg(test)]
#[path = "read_models_check_trim_tests.rs"]
mod tests;
