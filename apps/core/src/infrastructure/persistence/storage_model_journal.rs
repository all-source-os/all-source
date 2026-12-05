//! Indexes a tenant's read-model commits from its archive without decoding
//! their changes, and decides per model which commits lie below its newest
//! archived reset. Shared by the read-model trim and `allsource-inspect
//! read-models --check-trim`; nothing here mutates the archive.

use super::archive_budget::{ArchiveReadBudget, ArchiveReadLimits};
use crate::{
    error::{AllSourceError, Result},
    store::{
        feed::MODEL_EVENT,
        read_model::{CommitHead, commit_head_json},
    },
};
use arrow::{
    array::{Array, BooleanArray, StringArray, UInt64Array},
    error::ArrowError,
    record_batch::RecordBatch,
};
use parquet::arrow::{
    ProjectionMask,
    arrow_reader::{
        ArrowPredicateFn, ArrowReaderOptions, ParquetRecordBatchReaderBuilder, RowFilter,
    },
};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Instant, SystemTime},
};
use uuid::Uuid;

pub(crate) const MODEL_ENTITY_PREFIX: &str = "read-model:";
const BATCH_ROWS: usize = 256;

/// What `erasure::unchanged` compares.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fingerprint {
    pub len: u64,
    pub mtime: Option<SystemTime>,
    pub inode: u64,
    pub dev: u64,
}

#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub entity: Arc<str>,
    pub file: Arc<Path>,
    pub version: u64,
    pub id: Uuid,
    /// `None` when `expected_revision` or `reset` cannot be decoded.
    pub head: Option<CommitHead>,
    pub payload_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnindexedReason {
    IndexSize,
    Unreadable,
    Budget,
}

#[derive(Debug, Clone)]
pub struct Unindexed {
    pub file: PathBuf,
    pub fingerprint: Option<Fingerprint>,
    pub reason: UnindexedReason,
}

#[derive(Debug, Default)]
pub struct TenantIndex {
    pub entries: Vec<IndexEntry>,
    pub unindexed: Vec<Unindexed>,
    pub files: Vec<(PathBuf, Fingerprint)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexSkip {
    /// A file changed or vanished while the tenant was indexed.
    FileChanged(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    BrokenContinuity,
    VersionMismatch,
    DuplicateVersion,
    Undecodable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    NoCandidates,
    Trim {
        floor_version: u64,
        floor_id: Uuid,
        /// Every archived copy of every commit below the floor.
        candidates: Vec<(Arc<Path>, Uuid)>,
    },
    Refused(Refusal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityVerdict {
    pub entity: Arc<str>,
    pub max_version: u64,
    pub outcome: Outcome,
}

/// Indexes `files`, one tenant's `.parquet` listing. `file_limits` bounds one
/// file's predicate decode and refuses files over its `max_file_bytes`;
/// `batch_limits` bounds one 256-row output batch of kept payloads.
pub fn index_tenant(
    files: &[PathBuf],
    deadline: Instant,
    file_limits: &ArchiveReadLimits,
    batch_limits: &ArchiveReadLimits,
) -> Result<std::result::Result<TenantIndex, IndexSkip>> {
    let mut index = TenantIndex::default();
    let mut entities: HashMap<String, Arc<str>> = HashMap::new();
    for path in files {
        check_deadline(deadline)?;
        let before = match fingerprint(path) {
            Ok(fingerprint) => fingerprint,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Err(IndexSkip::FileChanged(path.clone())));
            }
            Err(_) => {
                index.unindexed.push(Unindexed {
                    file: path.clone(),
                    fingerprint: None,
                    reason: UnindexedReason::Unreadable,
                });
                continue;
            }
        };
        let read = if before.len > file_limits.max_file_bytes {
            Err(FileError::Unindexed(UnindexedReason::IndexSize))
        } else {
            index_file(path, deadline, file_limits, batch_limits, &mut entities)
        };
        match read {
            Ok(entries) => {
                match fingerprint(path) {
                    Ok(after) if after == before => {}
                    _ => return Ok(Err(IndexSkip::FileChanged(path.clone()))),
                }
                index.entries.extend(entries);
            }
            Err(FileError::Vanished) => return Ok(Err(IndexSkip::FileChanged(path.clone()))),
            Err(FileError::Deadline) => return Err(deadline_exceeded()),
            Err(FileError::Unindexed(reason)) => index.unindexed.push(Unindexed {
                file: path.clone(),
                fingerprint: Some(before.clone()),
                reason,
            }),
        }
        index.files.push((path.clone(), before));
    }
    Ok(Ok(index))
}

pub fn verdicts(entries: &[IndexEntry]) -> Vec<EntityVerdict> {
    let mut by_entity: BTreeMap<&Arc<str>, Vec<&IndexEntry>> = BTreeMap::new();
    for entry in entries {
        by_entity.entry(&entry.entity).or_default().push(entry);
    }
    by_entity
        .into_iter()
        .map(|(entity, entries)| EntityVerdict {
            entity: Arc::clone(entity),
            max_version: entries.iter().map(|entry| entry.version).max().unwrap_or(0),
            outcome: entity_outcome(&entries),
        })
        .collect()
}

fn entity_outcome(entries: &[&IndexEntry]) -> Outcome {
    let newest_reset = entries
        .iter()
        .filter(|entry| entry.head.is_some_and(|head| head.reset))
        .max_by_key(|entry| (entry.version, entry.id));
    let Some(reset) = newest_reset else {
        return Outcome::NoCandidates;
    };
    let candidates: Vec<(Arc<Path>, Uuid)> = entries
        .iter()
        .filter(|entry| entry.version < reset.version)
        .map(|entry| (Arc::clone(&entry.file), entry.id))
        .collect();

    let mut from_reset: BTreeMap<(u64, Uuid), &IndexEntry> = BTreeMap::new();
    for entry in entries.iter().filter(|entry| entry.version >= reset.version) {
        from_reset.entry((entry.version, entry.id)).or_insert(*entry);
    }
    let versions: Vec<u64> = from_reset.keys().map(|(version, _)| *version).collect();
    if versions.windows(2).any(|pair| pair[0] == pair[1]) {
        return Outcome::Refused(Refusal::DuplicateVersion);
    }
    let mut counter = match reset.head {
        Some(head) => head.expected_revision,
        None => return Outcome::Refused(Refusal::Undecodable),
    };
    for entry in from_reset.values() {
        let Some(head) = entry.head else {
            return Outcome::Refused(Refusal::Undecodable);
        };
        if head.expected_revision != counter {
            return Outcome::Refused(Refusal::BrokenContinuity);
        }
        if entry.version != counter + 1 {
            return Outcome::Refused(Refusal::VersionMismatch);
        }
        counter += 1;
    }

    if candidates.is_empty() {
        Outcome::NoCandidates
    } else {
        Outcome::Trim {
            floor_version: reset.version,
            floor_id: reset.id,
            candidates,
        }
    }
}

pub fn fingerprint(path: &Path) -> std::io::Result<Fingerprint> {
    let metadata = std::fs::metadata(path)?;
    #[cfg(unix)]
    let (inode, dev) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.dev())
    };
    #[cfg(not(unix))]
    let (inode, dev) = (0, 0);
    Ok(Fingerprint {
        len: metadata.len(),
        mtime: metadata.modified().ok(),
        inode,
        dev,
    })
}

enum FileError {
    Vanished,
    Deadline,
    Unindexed(UnindexedReason),
}

const UNREADABLE: FileError = FileError::Unindexed(UnindexedReason::Unreadable);
const OVER_BUDGET: FileError = FileError::Unindexed(UnindexedReason::Budget);

fn index_file(
    path: &Path,
    deadline: Instant,
    file_limits: &ArchiveReadLimits,
    batch_limits: &ArchiveReadLimits,
    entities: &mut HashMap<String, Arc<str>>,
) -> std::result::Result<Vec<IndexEntry>, FileError> {
    let file = File::open(path).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            FileError::Vanished
        } else {
            UNREADABLE
        }
    })?;
    let builder = ParquetRecordBatchReaderBuilder::try_new_with_options(
        file,
        ArrowReaderOptions::new().with_page_index(true),
    )
    .map_err(|_| UNREADABLE)?;
    let schema = builder.schema().clone();
    let column = |name: &str| schema.index_of(name).map_err(|_| UNREADABLE);
    let (id_column, type_column, entity_column, payload_column, version_column) = (
        column("event_id")?,
        column("event_type")?,
        column("entity_id")?,
        column("payload")?,
        column("version")?,
    );

    let mut file_budget = ArchiveReadBudget::new(ArchiveReadLimits {
        timeout: remaining(deadline)?,
        ..file_limits.clone()
    });
    for group in builder.metadata().row_groups() {
        for leaf in [type_column, entity_column] {
            file_budget
                .decoded_metadata(0, group.column(leaf).uncompressed_size())
                .map_err(|_| budget_or_deadline(deadline))?;
        }
    }

    let decoded = Arc::new(AtomicU64::new(0));
    let over_budget = Arc::new(AtomicBool::new(false));
    let decode_limit = file_limits.max_uncompressed_bytes;
    let predicate = {
        let decoded = Arc::clone(&decoded);
        let over_budget = Arc::clone(&over_budget);
        ArrowPredicateFn::new(
            ProjectionMask::leaves(builder.parquet_schema(), [type_column, entity_column]),
            move |batch: RecordBatch| {
                if Instant::now() >= deadline {
                    return Err(ArrowError::ComputeError("maintenance deadline".into()));
                }
                let bytes = batch.get_array_memory_size() as u64;
                if decoded.fetch_add(bytes, Ordering::Relaxed) + bytes > decode_limit {
                    over_budget.store(true, Ordering::Relaxed);
                    return Err(ArrowError::ComputeError("maintenance budget".into()));
                }
                let (Some(types), Some(entities)) = (
                    string_column(&batch, "event_type"),
                    string_column(&batch, "entity_id"),
                ) else {
                    return Err(ArrowError::SchemaError("predicate columns".into()));
                };
                Ok((0..batch.num_rows())
                    .map(|row| {
                        Some(
                            types.is_valid(row)
                                && entities.is_valid(row)
                                && types.value(row) == MODEL_EVENT
                                && entities.value(row).starts_with(MODEL_ENTITY_PREFIX),
                        )
                    })
                    .collect::<BooleanArray>())
            },
        )
    };
    let projection = ProjectionMask::leaves(
        builder.parquet_schema(),
        [id_column, entity_column, payload_column, version_column],
    );
    let read_error = |over_budget: &AtomicBool| {
        if Instant::now() >= deadline {
            FileError::Deadline
        } else if over_budget.load(Ordering::Relaxed) {
            OVER_BUDGET
        } else {
            UNREADABLE
        }
    };
    let reader = builder
        .with_projection(projection)
        .with_row_filter(RowFilter::new(vec![Box::new(predicate)]))
        .with_batch_size(BATCH_ROWS)
        .build()
        .map_err(|_| read_error(&over_budget))?;

    let file: Arc<Path> = Arc::from(path);
    let mut entries = Vec::new();
    for batch in reader {
        let batch = batch.map_err(|_| read_error(&over_budget))?;
        let (Some(ids), Some(entity_ids), Some(payloads), Some(versions)) = (
            string_column(&batch, "event_id"),
            string_column(&batch, "entity_id"),
            string_column(&batch, "payload"),
            batch
                .column_by_name("version")
                .and_then(|column| column.as_any().downcast_ref::<UInt64Array>()),
        ) else {
            return Err(UNREADABLE);
        };
        let mut batch_budget = ArchiveReadBudget::new(ArchiveReadLimits {
            timeout: remaining(deadline)?,
            ..batch_limits.clone()
        });
        batch_budget
            .decoded_payload(payloads.value_data().len() as u64)
            .map_err(|_| budget_or_deadline(deadline))?;
        for row in 0..batch.num_rows() {
            if ids.is_null(row) || entity_ids.is_null(row) || versions.is_null(row) {
                return Err(UNREADABLE);
            }
            let id = Uuid::parse_str(ids.value(row)).map_err(|_| UNREADABLE)?;
            let entity_id = entity_ids.value(row);
            let entity = match entities.get(entity_id) {
                Some(entity) => Arc::clone(entity),
                None => {
                    let entity: Arc<str> = Arc::from(entity_id);
                    entities.insert(entity_id.to_owned(), Arc::clone(&entity));
                    entity
                }
            };
            let payload = (!payloads.is_null(row)).then(|| payloads.value(row));
            entries.push(IndexEntry {
                entity,
                file: Arc::clone(&file),
                version: versions.value(row),
                id,
                head: payload.and_then(|text| commit_head_json(text).ok()),
                payload_bytes: payload.map_or(0, |text| text.len() as u64),
            });
        }
    }
    Ok(entries)
}

fn string_column<'a>(batch: &'a RecordBatch, name: &str) -> Option<&'a StringArray> {
    batch
        .column_by_name(name)
        .and_then(|column| column.as_any().downcast_ref::<StringArray>())
}

fn remaining(deadline: Instant) -> std::result::Result<std::time::Duration, FileError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(FileError::Deadline)
}

fn budget_or_deadline(deadline: Instant) -> FileError {
    if Instant::now() >= deadline {
        FileError::Deadline
    } else {
        OVER_BUDGET
    }
}

fn check_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(deadline_exceeded());
    }
    Ok(())
}

fn deadline_exceeded() -> AllSourceError {
    AllSourceError::ArchiveBudgetExceeded {
        dimension: "maintenance deadline".to_owned(),
    }
}

#[cfg(test)]
#[path = "storage_model_journal_tests.rs"]
mod tests;
