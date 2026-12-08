//! One pass of the read-model trim over every tenant's archive: index each
//! tenant's commits, verify continuity from each model's newest archived
//! reset, write the record, then rewrite each file holding candidates once.

use super::{
    archive_budget::{ArchiveReadBudget, ArchiveReadLimits},
    archive_output::{pending_marker, pending_part},
    archive_repack::try_archive_mutation_guard,
    storage_model_journal::{
        self as journal, Fingerprint, IndexSkip, Outcome, Refusal, UnindexedReason, fingerprint,
    },
    storage_trim::{self, Skipped, TrimLimits, TrimOutcome, TrimRequest, Unreachable},
    storage_trim_record::{
        self as record, EntityRecord, Floor, TrimRecord, UnindexedFile, UnreachableFile,
    },
};
use crate::error::{AllSourceError, Result};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use uuid::Uuid;

/// What a pass carries to the next one.
#[derive(Debug, Default)]
pub struct TrimPassState {
    /// The tenant the next pass starts at.
    pub cursor: Option<String>,
    gauges: BTreeMap<String, TenantGauges>,
    /// Files skipped `transform` per tenant, under the digest they were
    /// counted for, so each is counted once per digest.
    transform_counted: BTreeMap<String, (String, BTreeSet<PathBuf>)>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TenantGauges {
    unindexed_files: u64,
    unreachable_bytes: u64,
}

impl TenantGauges {
    fn of(record: &TrimRecord) -> Self {
        let mut unreachable: BTreeMap<&Path, u64> = BTreeMap::new();
        for file in record
            .entities
            .values()
            .flat_map(|entity| &entity.unreachable)
        {
            unreachable.insert(&file.path, file.fingerprint.len);
        }
        Self {
            unindexed_files: record.unindexed.len() as u64,
            unreachable_bytes: unreachable.values().sum(),
        }
    }
}

pub struct PassOptions<'a> {
    pub deadline: Instant,
    /// Read before each tenant; the pass stops at the first `false`.
    pub is_leader: &'a dyn Fn() -> bool,
    pub limits: TrimLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TenantResult {
    /// The metric label of the reason, or `unchanged` for a digest skip,
    /// which is not counted.
    Skipped(&'static str),
    Indexed {
        files_rewritten: u64,
        rows_removed: u64,
        /// Every entity is complete or refused.
        settled: bool,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PassReport {
    pub tenants: Vec<(String, TenantResult)>,
    /// `read_model_trim_skipped_total` increments, by reason.
    pub skipped: BTreeMap<&'static str, u64>,
    /// `read_model_trim_refused_total` increments, by reason.
    pub refused: BTreeMap<&'static str, u64>,
    /// `read_model_trim_errors_total` increments, by stage (`tenant`,
    /// `rewrite`).
    pub errors: BTreeMap<&'static str, u64>,
    pub files_rewritten: u64,
    pub rows_removed: u64,
    /// Across every tenant the pass state knows, visited this pass or not.
    pub unindexed_files: u64,
    pub unreachable_bytes: u64,
    pub stopped_not_leader: bool,
}

impl PassReport {
    fn skip(&mut self, reason: &'static str) {
        *self.skipped.entry(reason).or_default() += 1;
    }

    fn error(&mut self, stage: &'static str) {
        *self.errors.entry(stage).or_default() += 1;
    }
}

/// Runs one pass over the tenant directories under `root`. `listing` returns
/// a guard held while one tenant's files are listed; `on_rename` returns the
/// guard `trim_parquet_file` holds around each rename.
pub fn run_pass<L, LG, R, RG>(
    root: &Path,
    state: &mut TrimPassState,
    options: &PassOptions<'_>,
    listing: L,
    on_rename: R,
) -> Result<PassReport>
where
    L: Fn() -> LG,
    R: Fn(&str) -> RG,
{
    let root = root.canonicalize().map_err(|error| {
        AllSourceError::StorageError(format!("Cannot resolve storage root: {error}"))
    })?;
    let tenants = rotate(tenants(&root), state.cursor.as_deref());
    let mut report = PassReport::default();
    let mut resume_at: Option<&String> = None;
    let mut passed_leader = false;
    for (position, tenant) in tenants.iter().enumerate() {
        if Instant::now() >= options.deadline {
            resume_at = resume_at.or(Some(tenant));
            continue;
        }
        if !(options.is_leader)() {
            report.stopped_not_leader = true;
            resume_at = resume_at.or(Some(tenant));
            break;
        }
        let mut pass = Tenant {
            root: &root,
            tenant,
            state,
            options,
            report: &mut report,
        };
        let result = match pass.run(&listing, &on_rename) {
            Ok(result) => result,
            Err(_) if Instant::now() >= options.deadline => TenantResult::Skipped("deadline"),
            Err(error) => {
                tracing::warn!(tenant_id = %tenant, "read-model trim failed: {error}");
                report.error("tenant");
                resume_at = resume_at.or(Some(tenant));
                continue;
            }
        };
        if result == TenantResult::Skipped("deadline") {
            if position == 0 {
                report.skip("deadline");
                passed_leader = true;
            } else {
                resume_at = resume_at.or(Some(tenant));
                continue;
            }
        }
        report.tenants.push((tenant.clone(), result));
    }
    let next = if passed_leader {
        tenants.get(1).or(tenants.first())
    } else {
        tenants.first()
    };
    state.cursor = resume_at.or(next).cloned();
    for gauges in state.gauges.values() {
        report.unindexed_files += gauges.unindexed_files;
        report.unreachable_bytes += gauges.unreachable_bytes;
    }
    Ok(report)
}

/// Tenant directories as compaction finds them: every directory under the
/// root but hidden ones and the system subtree, sorted.
fn tenants(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut tenants: Vec<String> = entries
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.') && name != "__system")
        .collect();
    tenants.sort();
    tenants
}

fn rotate(mut tenants: Vec<String>, cursor: Option<&str>) -> Vec<String> {
    if let Some(position) =
        cursor.and_then(|cursor| tenants.iter().position(|tenant| tenant == cursor))
    {
        tenants.rotate_left(position);
    }
    tenants
}

struct Tenant<'p, 'o> {
    root: &'p Path,
    tenant: &'p str,
    state: &'p mut TrimPassState,
    options: &'p PassOptions<'o>,
    report: &'p mut PassReport,
}

/// One file holding candidates, and what its rewrite needs.
#[derive(Default)]
struct FileWork {
    ids: HashSet<Uuid>,
    rows: u64,
    entities: BTreeSet<Arc<str>>,
}

enum Listing {
    Files(Vec<PathBuf>),
    Publishing,
}

impl Tenant<'_, '_> {
    fn run<L, LG, R, RG>(&mut self, listing: &L, on_rename: &R) -> Result<TenantResult>
    where
        L: Fn() -> LG,
        R: Fn(&str) -> RG,
    {
        let dir = self.root.join(self.tenant);
        let Some(mutation) = try_archive_mutation_guard() else {
            return Ok(self.skip("busy"));
        };
        let cleanup = record::remove_stale_temporaries(&mutation, &dir)?;
        drop(mutation);
        if cleanup.busy {
            return Ok(self.skip("busy"));
        }
        if record::holds_no_model(&dir) {
            return Ok(self.skip("no_model"));
        }

        let files = {
            let _listing = listing();
            match list(
                &dir,
                self.tenant == "default",
                self.root,
                self.options.deadline,
            )? {
                Listing::Files(files) => files,
                Listing::Publishing => return Ok(self.skip("publishing")),
            }
        };
        let mut prints = Vec::with_capacity(files.len());
        for path in &files {
            match fingerprint(path) {
                Ok(print) => prints.push((path.clone(), print)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(self.skip("file_changed"));
                }
                Err(error) => return Err(io_failure(&error)),
            }
        }
        let digest = record::files_digest(&prints);
        let previous = record::read_record(&dir);
        if let Some(previous) = &previous
            && record::skip_tenant(previous, &digest)
        {
            self.state
                .gauges
                .insert(self.tenant.to_owned(), TenantGauges::of(previous));
            return Ok(TenantResult::Skipped("unchanged"));
        }

        let index = match journal::index_tenant(
            &files,
            self.options.deadline,
            &ArchiveReadLimits::maintenance_file(),
            &ArchiveReadLimits::maintenance_batch(),
        )? {
            Ok(index) => index,
            Err(IndexSkip::FileChanged(_)) => return Ok(self.skip("file_changed")),
        };
        for file in &index.unindexed {
            self.report.skip(unindexed_label(file.reason));
        }
        let indexed_digest = record::files_digest(&index.files);
        let verdicts = journal::verdicts(&index.entries);

        let mut current = TrimRecord {
            files: indexed_digest.clone(),
            unindexed: index
                .unindexed
                .iter()
                .map(|file| UnindexedFile {
                    path: file.file.clone(),
                    fingerprint: file.fingerprint.clone(),
                    reason: file.reason,
                })
                .collect(),
            entities: BTreeMap::new(),
        };
        let mut work: BTreeMap<Arc<Path>, FileWork> = BTreeMap::new();
        let mut floors: HashMap<String, u64> = HashMap::new();
        for verdict in &verdicts {
            let mut entity = EntityRecord {
                max_version: verdict.max_version,
                complete: true,
                ..EntityRecord::default()
            };
            match &verdict.outcome {
                Outcome::NoCandidates => {}
                Outcome::Refused(refusal) => {
                    entity.refused = Some(*refusal);
                    let unchanged = previous.as_ref().is_some_and(|previous| {
                        previous.files == indexed_digest
                            || previous
                                .entities
                                .get(&*verdict.entity)
                                .is_some_and(|before| {
                                    before.max_version == verdict.max_version
                                        && before.refused == Some(*refusal)
                                })
                    });
                    if !unchanged {
                        *self
                            .report
                            .refused
                            .entry(refusal_label(*refusal))
                            .or_default() += 1;
                        tracing::warn!(
                            tenant_id = %self.tenant,
                            entity = %verdict.entity,
                            reason = refusal_label(*refusal),
                            max_version = verdict.max_version,
                            "read-model trim refused a model"
                        );
                    }
                }
                Outcome::Trim {
                    floor_version,
                    floor_id,
                    candidates,
                } => {
                    entity.floor = Some(Floor {
                        version: *floor_version,
                        id: *floor_id,
                    });
                    entity.complete = false;
                    floors.insert(verdict.entity.to_string(), *floor_version);
                    for (file, id) in candidates {
                        let unit = work.entry(Arc::clone(file)).or_default();
                        unit.ids.insert(*id);
                        unit.rows += 1;
                        unit.entities.insert(Arc::clone(&verdict.entity));
                    }
                }
            }
            current.entities.insert(verdict.entity.to_string(), entity);
        }
        record::write_record(&dir, &current)?;

        let expected: HashMap<&Path, &Fingerprint> = index
            .files
            .iter()
            .map(|(path, print)| (path.as_path(), print))
            .collect();
        let mut new_prints: HashMap<PathBuf, Fingerprint> = HashMap::new();
        let mut finished: HashMap<Arc<str>, bool> = HashMap::new();
        let mut files_rewritten = 0;
        let mut rows_removed = 0;
        let mut out_of_time = false;
        for (file, unit) in &work {
            let done = if Instant::now() >= self.options.deadline {
                out_of_time = true;
                false
            } else if let Some(print) = expected.get(&**file) {
                match self.rewrite(file, unit, print, &floors, &indexed_digest, on_rename) {
                    Ok(FileDone::Rewritten(removed)) => {
                        files_rewritten += 1;
                        rows_removed += removed;
                        if let Ok(print) = fingerprint(file) {
                            new_prints.insert(file.to_path_buf(), print);
                        }
                        true
                    }
                    Ok(FileDone::Unreachable(reason)) => {
                        for entity in &unit.entities {
                            if let Some(entry) = current.entities.get_mut(&**entity) {
                                entry.unreachable.push(UnreachableFile {
                                    path: file.to_path_buf(),
                                    fingerprint: (*print).clone(),
                                    reason,
                                });
                            }
                        }
                        true
                    }
                    Ok(FileDone::Left) => false,
                    Err(_) if Instant::now() >= self.options.deadline => {
                        out_of_time = true;
                        false
                    }
                    Err(error) => {
                        tracing::warn!(
                            tenant_id = %self.tenant,
                            file = %file.display(),
                            "read-model trim rewrite failed: {error}"
                        );
                        self.report.error("rewrite");
                        false
                    }
                }
            } else {
                false
            };
            for entity in &unit.entities {
                let all = finished.entry(Arc::clone(entity)).or_insert(true);
                *all = *all && done;
            }
        }
        for (entity, done) in finished {
            if let Some(entry) = current.entities.get_mut(&*entity) {
                entry.complete = done;
            }
        }
        // Counted before the record write: the renames have happened even when
        // that write fails.
        self.report.files_rewritten += files_rewritten;
        self.report.rows_removed += rows_removed;
        if !work.is_empty() {
            let prints: Vec<(PathBuf, Fingerprint)> = index
                .files
                .iter()
                .map(|(path, print)| {
                    (
                        path.clone(),
                        new_prints
                            .get(path)
                            .cloned()
                            .unwrap_or_else(|| print.clone()),
                    )
                })
                .collect();
            current.files = record::files_digest(&prints);
            record::write_record(&dir, &current)?;
        }
        self.state
            .gauges
            .insert(self.tenant.to_owned(), TenantGauges::of(&current));
        if out_of_time {
            return Ok(TenantResult::Skipped("deadline"));
        }
        Ok(TenantResult::Indexed {
            files_rewritten,
            rows_removed,
            settled: current
                .entities
                .values()
                .all(|entity| entity.complete || entity.refused.is_some()),
        })
    }

    fn rewrite<R, RG>(
        &mut self,
        file: &Path,
        unit: &FileWork,
        expected: &Fingerprint,
        floors: &HashMap<String, u64>,
        digest: &str,
        on_rename: &R,
    ) -> Result<FileDone>
    where
        R: Fn(&str) -> RG,
    {
        let Some(mutation) = try_archive_mutation_guard() else {
            self.report.skip("busy");
            return Ok(FileDone::Left);
        };
        let outcome = storage_trim::trim_parquet_file(
            &mutation,
            self.root,
            file,
            self.tenant,
            &TrimRequest {
                ids: &unit.ids,
                candidate_rows: unit.rows,
                floors,
                expected,
            },
            &self.options.limits,
            self.options.deadline,
            || on_rename(self.tenant),
        )?;
        drop(mutation);
        Ok(match outcome {
            TrimOutcome::Rewritten { removed } => FileDone::Rewritten(removed),
            TrimOutcome::Unreachable(reason) => {
                self.report.skip(unreachable_label(reason));
                FileDone::Unreachable(reason)
            }
            TrimOutcome::Skipped(Skipped::Transform) => {
                let counted = self
                    .state
                    .transform_counted
                    .entry(self.tenant.to_owned())
                    .or_default();
                if counted.0 != digest {
                    *counted = (digest.to_owned(), BTreeSet::new());
                }
                if counted.1.insert(file.to_path_buf()) {
                    self.report.skip("transform");
                }
                FileDone::Left
            }
            TrimOutcome::Skipped(reason) => {
                self.report.skip(skipped_label(reason));
                FileDone::Left
            }
        })
    }

    fn skip(&mut self, reason: &'static str) -> TenantResult {
        self.report.skip(reason);
        TenantResult::Skipped(reason)
    }
}

enum FileDone {
    Rewritten(u64),
    /// Recorded unreachable; the entity can still complete.
    Unreachable(Unreachable),
    /// Left for the next pass; the entity stays incomplete.
    Left,
}

/// The tenant's `.parquet` files, plus the legacy flat files under the root
/// for tenant `default`. A publication in progress answers `Publishing`.
fn list(dir: &Path, default: bool, root: &Path, deadline: Instant) -> Result<Listing> {
    let mut budget = ArchiveReadBudget::new(ArchiveReadLimits {
        timeout: deadline.saturating_duration_since(Instant::now()),
        ..ArchiveReadLimits::maintenance_listing()
    });
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(directory) = stack.pop() {
        budget.check()?;
        for entry in fs::read_dir(&directory).map_err(|error| io_failure(&error))? {
            budget.entry()?;
            let entry = entry.map_err(|error| io_failure(&error))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|error| io_failure(&error))?;
            if pending_marker(&path) || (kind.is_file() && pending_part(&path)) {
                return Ok(Listing::Publishing);
            }
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() && is_parquet(&path) {
                budget.file()?;
                files.push(path);
            }
        }
    }
    if default {
        for entry in fs::read_dir(root).map_err(|error| io_failure(&error))? {
            let entry = entry.map_err(|error| io_failure(&error))?;
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_file()) && is_parquet(&path) {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(Listing::Files(files))
}

fn is_parquet(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "parquet")
}

fn io_failure(error: &io::Error) -> AllSourceError {
    AllSourceError::StorageError(format!("read-model trim: {error}"))
}

fn refusal_label(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::BrokenContinuity => "broken_continuity",
        Refusal::VersionMismatch => "version_mismatch",
        Refusal::DuplicateVersion => "duplicate_version",
        Refusal::Undecodable => "undecodable",
    }
}

fn unindexed_label(reason: UnindexedReason) -> &'static str {
    match reason {
        UnindexedReason::IndexSize => "index_size",
        UnindexedReason::Unreadable => "unreadable",
        UnindexedReason::Budget => "budget",
    }
}

fn unreachable_label(reason: Unreachable) -> &'static str {
    match reason {
        Unreachable::OnDisk => "on_disk",
        Unreachable::Decoded => "decoded",
        Unreachable::HardLink => "hard_link",
        Unreachable::Layout => "layout",
        Unreachable::PendingRepack => "pending_repack",
    }
}

fn skipped_label(reason: Skipped) -> &'static str {
    match reason {
        Skipped::Busy => "busy",
        Skipped::Disk => "disk",
        Skipped::ReceiptUnreadable => "receipt_unreadable",
        Skipped::Changed => "file_changed",
        Skipped::Transform => "transform",
    }
}

#[cfg(all(test, feature = "server"))]
#[path = "storage_trim_pass_tests.rs"]
mod tests;
