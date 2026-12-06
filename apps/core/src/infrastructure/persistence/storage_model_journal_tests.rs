use super::*;
use crate::{
    domain::entities::Event,
    infrastructure::persistence::storage::ParquetStorage,
    store::{
        EventStore, EventStoreConfig,
        feed::{FeedCursor, MODEL_EVENT},
        read_model::ModelCommit,
    },
};
use arrow::{
    array::{StringArray, TimestampMicrosecondArray, UInt64Array},
    datatypes::{DataType, Field, Schema, TimeUnit},
    record_batch::RecordBatch,
};
use parquet::arrow::ArrowWriter;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;

const TENANT: &str = "trim-index";

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn index(files: &[PathBuf]) -> TenantIndex {
    index_tenant(
        files,
        deadline(),
        &ArchiveReadLimits::maintenance_file(),
        &ArchiveReadLimits::maintenance_batch(),
    )
    .unwrap()
    .unwrap()
}

fn commit(expected_revision: u64, reset: bool, checkpoint: FeedCursor) -> ModelCommit {
    ModelCommit {
        expected_revision,
        checkpoint,
        ready: true,
        reset,
        prune: false,
        changes: [(
            format!("k{expected_revision}"),
            Some(json!(expected_revision)),
        )]
        .into_iter()
        .collect(),
    }
}

/// Writes `resets.len()` commits to model `name`, a reset wherever `resets` is
/// true, plus unrelated events with large payloads, and flushes.
fn archive_with_model(directory: &Path, name: &str, resets: &[bool]) -> Vec<PathBuf> {
    let store = EventStore::with_config(EventStoreConfig::with_persistence(directory));
    for index in 0..20 {
        store
            .ingest(
                &Event::from_strings(
                    "synthetic.updated".into(),
                    format!("unrelated-{index}"),
                    TENANT.into(),
                    json!({"text": "x".repeat(8192)}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();
    }
    for (revision, reset) in resets.iter().enumerate() {
        let head = store.tenant_feed(TENANT, None, 0).unwrap().head;
        store
            .commit_read_model(TENANT, name, commit(revision as u64, *reset, head))
            .unwrap();
    }
    store.flush_storage().unwrap();
    ParquetStorage::open_existing(directory)
        .unwrap()
        .list_parquet_files_for_tenant(TENANT)
        .unwrap()
}

fn write_rows(path: &Path, rows: &[(&str, &str, &str, u64)]) {
    let schema = Arc::new(Schema::new(vec![
        Field::new("event_id", DataType::Utf8, false),
        Field::new("event_type", DataType::Utf8, false),
        Field::new("entity_id", DataType::Utf8, false),
        Field::new("payload", DataType::Utf8, false),
        Field::new(
            "timestamp",
            DataType::Timestamp(TimeUnit::Microsecond, None),
            false,
        ),
        Field::new("metadata", DataType::Utf8, true),
        Field::new("version", DataType::UInt64, false),
    ]));
    let ids: Vec<String> = rows.iter().map(|_| Uuid::new_v4().to_string()).collect();
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(
                ids.iter().map(String::as_str).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                rows.iter().map(|row| row.0).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                rows.iter().map(|row| row.1).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                rows.iter().map(|row| row.2).collect::<Vec<_>>(),
            )),
            Arc::new(TimestampMicrosecondArray::from(vec![
                1_700_000_000_000_000_i64;
                rows.len()
            ])),
            Arc::new(StringArray::from(vec![None::<&str>; rows.len()])),
            Arc::new(UInt64Array::from(
                rows.iter().map(|row| row.3).collect::<Vec<_>>(),
            )),
        ],
    )
    .unwrap();
    let mut writer =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, None).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
}

fn entry(version: u64, expected_revision: u64, reset: bool) -> IndexEntry {
    IndexEntry {
        entity: Arc::from("read-model:a"),
        file: Arc::from(Path::new("f.parquet")),
        version,
        id: Uuid::new_v4(),
        head: Some(CommitHead {
            expected_revision,
            reset,
        }),
        payload_bytes: 10,
    }
}

/// Commits as the store writes them: version = expected_revision + 1.
fn journal(resets: &[bool]) -> Vec<IndexEntry> {
    resets
        .iter()
        .enumerate()
        .map(|(revision, reset)| entry(revision as u64 + 1, revision as u64, *reset))
        .collect()
}

fn outcome(entries: &[IndexEntry]) -> Outcome {
    let mut verdicts = verdicts(entries);
    assert_eq!(verdicts.len(), 1);
    verdicts.remove(0).outcome
}

#[test]
fn the_index_keeps_only_read_model_commits() {
    let directory = TempDir::new().unwrap();
    let files = archive_with_model(directory.path(), "m", &[false, true, false]);
    let index = index(&files);
    assert_eq!(index.entries.len(), 3);
    assert!(
        index
            .entries
            .iter()
            .all(|entry| entry.entity.starts_with("read-model:"))
    );
    let mut versions: Vec<u64> = index.entries.iter().map(|entry| entry.version).collect();
    versions.sort_unstable();
    assert_eq!(versions, vec![1, 2, 3]);
    assert!(index.unindexed.is_empty());
    assert_eq!(index.files.len(), files.len());
}

#[test]
fn an_archived_journal_trims_below_its_newest_reset() {
    let directory = TempDir::new().unwrap();
    let files = archive_with_model(directory.path(), "m", &[false, false, true, false]);
    let index = index(&files);
    match outcome(&index.entries) {
        Outcome::Trim {
            floor_version,
            candidates,
            ..
        } => {
            assert_eq!(floor_version, 3);
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected a trim, got {other:?}"),
    }
}

#[test]
fn an_undecodable_head_is_indexed_without_a_head() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("rows.parquet");
    write_rows(
        &path,
        &[
            (MODEL_EVENT, "read-model:a", "not json", 1),
            ("synthetic.updated", "read-model:a", "{}", 2),
        ],
    );
    let index = index(&[path]);
    assert_eq!(index.entries.len(), 1);
    assert!(index.entries[0].head.is_none());
}

#[test]
fn an_unreadable_file_is_recorded_unindexed() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("broken.parquet");
    std::fs::write(&path, b"not parquet").unwrap();
    let index = index(std::slice::from_ref(&path));
    assert_eq!(index.unindexed.len(), 1);
    assert_eq!(index.unindexed[0].file, path);
    assert_eq!(index.unindexed[0].reason, UnindexedReason::Unreadable);
}

#[test]
fn a_file_over_the_size_limit_is_recorded_unindexed() {
    let directory = TempDir::new().unwrap();
    let files = archive_with_model(directory.path(), "m", &[true]);
    let limits = ArchiveReadLimits {
        max_file_bytes: 1,
        ..ArchiveReadLimits::maintenance_file()
    };
    let index = index_tenant(
        &files,
        deadline(),
        &limits,
        &ArchiveReadLimits::maintenance_batch(),
    )
    .unwrap()
    .unwrap();
    assert!(index.entries.is_empty());
    assert!(
        index
            .unindexed
            .iter()
            .all(|file| file.reason == UnindexedReason::IndexSize)
    );
    assert_eq!(index.unindexed.len(), files.len());
}

#[test]
fn a_file_over_the_decode_budget_is_recorded_unindexed() {
    let directory = TempDir::new().unwrap();
    let files = archive_with_model(directory.path(), "m", &[true]);
    let limits = ArchiveReadLimits {
        max_uncompressed_bytes: 1,
        ..ArchiveReadLimits::maintenance_file()
    };
    let index = index_tenant(
        &files,
        deadline(),
        &limits,
        &ArchiveReadLimits::maintenance_batch(),
    )
    .unwrap()
    .unwrap();
    assert!(index.entries.is_empty());
    assert!(
        index
            .unindexed
            .iter()
            .all(|file| file.reason == UnindexedReason::Budget)
    );
}

#[test]
fn a_vanished_file_skips_the_tenant() {
    let directory = TempDir::new().unwrap();
    let missing = directory.path().join("gone.parquet");
    let skip = index_tenant(
        std::slice::from_ref(&missing),
        deadline(),
        &ArchiveReadLimits::maintenance_file(),
        &ArchiveReadLimits::maintenance_batch(),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(skip, IndexSkip::FileChanged(missing));
}

#[test]
fn a_journal_without_a_reset_has_no_candidates() {
    assert_eq!(outcome(&journal(&[false, false])), Outcome::NoCandidates);
}

#[test]
fn a_journal_starting_at_its_reset_has_no_candidates() {
    let mut entries = journal(&[false, false, true, false]);
    entries.drain(..2);
    assert_eq!(outcome(&entries), Outcome::NoCandidates);
}

#[test]
fn every_copy_of_a_candidate_is_dropped_and_duplicates_above_r_pass() {
    let mut entries = journal(&[false, true, false]);
    let mut copy = entries[0].clone();
    copy.file = Arc::from(Path::new("g.parquet"));
    entries.push(copy);
    entries.push(entries[2].clone());
    match outcome(&entries) {
        Outcome::Trim { candidates, .. } => assert_eq!(candidates.len(), 2),
        other => panic!("expected a trim, got {other:?}"),
    }
}

#[test]
fn a_gap_after_r_refuses() {
    let mut entries = journal(&[false, true, false, false]);
    entries.remove(2);
    assert_eq!(
        outcome(&entries),
        Outcome::Refused(Refusal::BrokenContinuity)
    );
}

#[test]
fn a_version_that_skips_the_counter_refuses() {
    let mut entries = journal(&[false, true, false]);
    entries[2].version = 9;
    assert_eq!(
        outcome(&entries),
        Outcome::Refused(Refusal::VersionMismatch)
    );
}

#[test]
fn two_ids_at_one_version_above_r_refuse() {
    let mut entries = journal(&[false, true, false]);
    entries.push(entry(3, 2, false));
    assert_eq!(
        outcome(&entries),
        Outcome::Refused(Refusal::DuplicateVersion)
    );
}

#[test]
fn an_undecodable_row_at_or_above_r_refuses() {
    let mut entries = journal(&[false, true, false]);
    entries[2].head = None;
    assert_eq!(outcome(&entries), Outcome::Refused(Refusal::Undecodable));
}

#[test]
fn an_undecodable_row_below_r_is_a_candidate() {
    let mut entries = journal(&[false, false, true, false]);
    entries[0].head = None;
    match outcome(&entries) {
        Outcome::Trim {
            floor_version,
            candidates,
            ..
        } => {
            assert_eq!(floor_version, 3);
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected a trim, got {other:?}"),
    }
}

#[test]
fn verdicts_report_each_entity_and_its_max_version() {
    let mut entries = journal(&[false, true]);
    let mut other = journal(&[false, false, false]);
    for entry in &mut other {
        entry.entity = Arc::from("read-model:b");
    }
    entries.extend(other);
    let mut verdicts = verdicts(&entries);
    verdicts.sort_by(|a, b| a.entity.cmp(&b.entity));
    assert_eq!(verdicts.len(), 2);
    assert_eq!(verdicts[0].max_version, 2);
    assert_eq!(verdicts[1].max_version, 3);
}
