use super::*;
use crate::{
    domain::entities::Event,
    infrastructure::persistence::{
        archive_budget::{ArchiveReadLimits, MAX_DECODED_BYTES_PER_FILE, declared_bytes},
        archive_repack::{archive_directory_guard, mutation_guard_for_test},
        storage::ParquetStorage,
        storage_model_journal::{self as journal, Outcome, fingerprint},
    },
    store::{EventStore, EventStoreConfig, feed::MODEL_EVENT},
};
use arrow::array::StringArray;
use parquet::{arrow::arrow_reader::ParquetRecordBatchReaderBuilder, basic::Compression};
use serde_json::json;
use std::{
    fs::{self, File},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const TENANT: &str = "trim-tenant";
const MODEL: &str = "read-model:trimtest";

use crate::infrastructure::persistence::archive_repack::MUTATION_GUARD_TESTS as SERIAL;

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
    ids: HashSet<Uuid>,
    rows: u64,
    floors: HashMap<String, u64>,
    other_id: Uuid,
}

/// One archive file holding four commits of one model (a reset at the third)
/// and five ordinary events.
fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let store = EventStore::with_config(EventStoreConfig::with_persistence(&root));
    let mut other_id = Uuid::nil();
    for index in 0..5 {
        let event = Event::from_strings(
            "item.changed".into(),
            format!("item-{index}"),
            TENANT.into(),
            json!({"n": index}),
            None,
        )
        .unwrap();
        other_id = event.id;
        store.ingest(&event).unwrap();
    }
    for (revision, reset) in [false, false, true, false].into_iter().enumerate() {
        store
            .ingest_commit_for_test(
                &Event::from_strings(
                    MODEL_EVENT.into(),
                    MODEL.into(),
                    TENANT.into(),
                    json!({"expected_revision": revision, "reset": reset,
                           "checkpoint": {"epoch": 1, "position": 0},
                           "ready": true, "changes": {}}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();
    }
    store.flush_storage().unwrap();
    drop(store);
    indexed(directory, root, other_id)
}

fn indexed(directory: tempfile::TempDir, root: PathBuf, other_id: Uuid) -> Fixture {
    let files = ParquetStorage::open_existing(&root)
        .unwrap()
        .list_parquet_files_for_tenant(TENANT)
        .unwrap();
    assert_eq!(files.len(), 1);
    let index = journal::index_tenant(
        &files,
        Instant::now() + Duration::from_secs(30),
        &ArchiveReadLimits::maintenance_file(),
        &ArchiveReadLimits::maintenance_batch(),
    )
    .unwrap()
    .unwrap();
    let verdicts = journal::verdicts(&index.entries);
    let Outcome::Trim {
        floor_version,
        candidates,
        ..
    } = &verdicts[0].outcome
    else {
        panic!("expected a trim, got {:?}", verdicts[0].outcome);
    };
    Fixture {
        _directory: directory,
        root,
        file: files[0].clone(),
        ids: candidates.iter().map(|(_, id)| *id).collect(),
        rows: candidates.len() as u64,
        floors: HashMap::from([(MODEL.to_owned(), *floor_version)]),
        other_id,
    }
}

fn model_commits() -> Vec<Event> {
    [false, false, true, false]
        .into_iter()
        .enumerate()
        .map(|(revision, reset)| {
            let mut event = Event::from_strings(
                MODEL_EVENT.into(),
                MODEL.into(),
                TENANT.into(),
                json!({"expected_revision": revision, "reset": reset,
                       "checkpoint": {"epoch": 1, "position": 0},
                       "ready": true, "changes": {}}),
                None,
            )
            .unwrap();
            event.version = revision as i64 + 1;
            event
        })
        .collect()
}

/// Filler events of `payload_bytes` each, then the model commits, written as one
/// archive file. Snappy shrinks the repeated payloads far below their declared size.
fn written_archive(fillers: usize, payload_bytes: usize) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let notes = "x".repeat(payload_bytes);
    let mut events = (0..fillers)
        .map(|index| {
            Event::from_strings(
                "item.changed".into(),
                format!("item-{index}"),
                TENANT.into(),
                json!({"notes": format!("{index}{notes}")}),
                None,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let other_id = events[0].id;
    events.extend(model_commits());
    ParquetStorage::new(&root)
        .unwrap()
        .write_atomic_parquet(TENANT, "snapshot.trim-large", &events)
        .unwrap();
    indexed(directory, root, other_id)
}

fn declared(path: &Path) -> u64 {
    let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    declared_bytes(builder.metadata().row_groups()).unwrap()
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn trim(
    f: &Fixture,
    path: &Path,
    limits: &TrimLimits,
    ids: &HashSet<Uuid>,
    rows: u64,
) -> TrimOutcome {
    let expected = fingerprint(path).unwrap();
    let mutation = mutation_guard_for_test();
    trim_parquet_file(
        &mutation,
        &f.root,
        path,
        TENANT,
        &TrimRequest {
            ids,
            candidate_rows: rows,
            floors: &f.floors,
            expected: &expected,
        },
        limits,
        soon(),
        || (),
    )
    .unwrap()
}

fn event_ids(path: &Path) -> Vec<String> {
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap())
        .unwrap()
        .build()
        .unwrap();
    let mut ids = Vec::new();
    for batch in reader {
        let batch = batch.unwrap();
        let column = batch
            .column_by_name("event_id")
            .unwrap()
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap()
            .clone();
        ids.extend(column.iter().map(|id| id.unwrap().to_owned()));
    }
    ids
}

fn codec(path: &Path) -> Compression {
    let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    builder.metadata().row_groups()[0].columns()[0].compression()
}

#[test]
fn the_rewrite_drops_exactly_the_candidates_and_keeps_everything_else() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let before = event_ids(&f.file);
    let source_codec = codec(&f.file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&f.file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    static RENAMES: AtomicUsize = AtomicUsize::new(0);
    let expected = fingerprint(&f.file).unwrap();
    let mutation = mutation_guard_for_test();
    let outcome = trim_parquet_file(
        &mutation,
        &f.root,
        &f.file,
        TENANT,
        &TrimRequest {
            ids: &f.ids,
            candidate_rows: f.rows,
            floors: &f.floors,
            expected: &expected,
        },
        &TrimLimits::default(),
        soon(),
        || RENAMES.fetch_add(1, Ordering::SeqCst),
    )
    .unwrap();
    assert_eq!(outcome, TrimOutcome::Rewritten { removed: 2 });
    assert_eq!(RENAMES.load(Ordering::SeqCst), 1);
    let after = event_ids(&f.file);
    let kept: Vec<String> = before
        .iter()
        .filter(|id| !f.ids.contains(&Uuid::parse_str(id).unwrap()))
        .cloned()
        .collect();
    assert_eq!(after, kept);
    assert_eq!(codec(&f.file), source_codec);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&f.file).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}

#[test]
fn an_id_that_is_not_a_candidate_commit_refuses_the_file() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let before = fs::read(&f.file).unwrap();
    let mut ids = f.ids.clone();
    ids.insert(f.other_id);
    let outcome = trim(&f, &f.file, &TrimLimits::default(), &ids, f.rows + 1);
    assert_eq!(outcome, TrimOutcome::Skipped(Skipped::Transform));
    assert_eq!(fs::read(&f.file).unwrap(), before);
}

#[test]
fn a_removed_count_that_differs_from_the_index_refuses_the_file() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let before = fs::read(&f.file).unwrap();
    let outcome = trim(&f, &f.file, &TrimLimits::default(), &f.ids, f.rows + 1);
    assert_eq!(outcome, TrimOutcome::Skipped(Skipped::Transform));
    assert_eq!(fs::read(&f.file).unwrap(), before);
}

#[test]
fn a_changed_file_is_left_for_the_next_pass() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let mut expected = fingerprint(&f.file).unwrap();
    expected.len += 1;
    let mutation = mutation_guard_for_test();
    let outcome = trim_parquet_file(
        &mutation,
        &f.root,
        &f.file,
        TENANT,
        &TrimRequest {
            ids: &f.ids,
            candidate_rows: f.rows,
            floors: &f.floors,
            expected: &expected,
        },
        &TrimLimits::default(),
        soon(),
        || (),
    )
    .unwrap();
    assert_eq!(outcome, TrimOutcome::Skipped(Skipped::Changed));
}

#[test]
fn a_held_directory_guard_skips_without_waiting() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let _held = archive_directory_guard(f.file.parent().unwrap()).unwrap();
    let started = Instant::now();
    let outcome = trim(&f, &f.file, &TrimLimits::default(), &f.ids, f.rows);
    assert_eq!(outcome, TrimOutcome::Skipped(Skipped::Busy));
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[test]
fn size_and_link_limits_make_a_file_unreachable() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let on_disk = TrimLimits {
        max_file_bytes: 1,
        ..TrimLimits::default()
    };
    assert_eq!(
        trim(&f, &f.file, &on_disk, &f.ids, f.rows),
        TrimOutcome::Unreachable(Unreachable::OnDisk)
    );
    let decoded = TrimLimits {
        max_decoded_bytes: 1,
        ..TrimLimits::default()
    };
    assert_eq!(
        trim(&f, &f.file, &decoded, &f.ids, f.rows),
        TrimOutcome::Unreachable(Unreachable::Decoded)
    );
    let link = f.file.with_file_name("linked.parquet");
    fs::hard_link(&f.file, &link).unwrap();
    assert_eq!(
        trim(&f, &f.file, &TrimLimits::default(), &f.ids, f.rows),
        TrimOutcome::Unreachable(Unreachable::HardLink)
    );
}

#[test]
fn too_little_free_disk_skips_the_file() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let full = TrimLimits {
        free_space: |_| Ok(0),
        ..TrimLimits::default()
    };
    assert_eq!(
        trim(&f, &f.file, &full, &f.ids, f.rows),
        TrimOutcome::Skipped(Skipped::Disk)
    );
}

#[test]
fn a_legacy_flat_file_is_unreachable() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let flat = f.root.join("events-legacy.parquet");
    fs::copy(&f.file, &flat).unwrap();
    assert_eq!(
        trim(&f, &flat, &TrimLimits::default(), &f.ids, f.rows),
        TrimOutcome::Unreachable(Unreachable::Layout)
    );
}

#[test]
fn the_source_or_an_output_of_a_pending_repack_is_unreachable() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let directory = f.file.parent().unwrap();
    let name = f.file.file_name().unwrap().to_str().unwrap();
    let receipt = directory.join(format!("{name}.repair.{}.json", Uuid::new_v4().simple()));
    fs::write(&receipt, json!({"source": name, "outputs": []}).to_string()).unwrap();
    assert_eq!(
        trim(&f, &f.file, &TrimLimits::default(), &f.ids, f.rows),
        TrimOutcome::Unreachable(Unreachable::PendingRepack)
    );
    fs::write(
        &receipt,
        json!({"source": "events.gone.parquet", "outputs": [name]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        trim(&f, &f.file, &TrimLimits::default(), &f.ids, f.rows),
        TrimOutcome::Rewritten { removed: 2 },
        "a receipt whose source is gone is a completed repack; its outputs are trimmed"
    );
}

#[test]
fn an_unreadable_receipt_skips_the_file() {
    let _serial = SERIAL.lock();
    let f = fixture();
    let directory = f.file.parent().unwrap();
    fs::write(
        directory.join(format!("x.parquet.repair.{}.json", Uuid::new_v4().simple())),
        b"not json",
    )
    .unwrap();
    assert_eq!(
        trim(&f, &f.file, &TrimLimits::default(), &f.ids, f.rows),
        TrimOutcome::Skipped(Skipped::ReceiptUnreadable)
    );
}

#[test]
fn trim_default_decoded_limit_is_the_archive_limit() {
    assert_eq!(
        TrimLimits::default().max_decoded_bytes,
        MAX_DECODED_BYTES_PER_FILE
    );
}

#[test]
fn a_file_declaring_between_128_and_256_mib_is_trimmed_under_default_limits() {
    let _serial = SERIAL.lock();
    let f = written_archive(150, 1024 * 1024);
    let declared = declared(&f.file);
    let on_disk = fs::metadata(&f.file).unwrap().len();
    assert!(
        declared > 128 * 1024 * 1024 && declared <= MAX_DECODED_BYTES_PER_FILE,
        "declared {declared} bytes"
    );
    assert!(on_disk <= 32 * 1024 * 1024, "on disk {on_disk} bytes");
    let expected = fingerprint(&f.file).unwrap();
    let mutation = mutation_guard_for_test();
    let outcome = trim_parquet_file(
        &mutation,
        &f.root,
        &f.file,
        TENANT,
        &TrimRequest {
            ids: &f.ids,
            candidate_rows: f.rows,
            floors: &f.floors,
            expected: &expected,
        },
        &TrimLimits::default(),
        Instant::now() + Duration::from_secs(120),
        || (),
    )
    .unwrap();
    assert_eq!(outcome, TrimOutcome::Rewritten { removed: f.rows });
    assert_eq!(event_ids(&f.file).len(), 150 + 4 - f.rows as usize);
}

#[cfg(feature = "dhat-heap")]
#[test]
#[ignore = "heap measurement: run alone with --features dhat-heap"]
fn trim_rewrite_peak_on_a_256_mib_declared_file() {
    let _serial = SERIAL.lock();
    // Each 64-row batch of these 3.98 MiB rows is the bulk of the file.
    let f = written_archive(64, 4_080 * 1024);
    let declared = declared(&f.file);
    let on_disk = fs::metadata(&f.file).unwrap().len();
    assert!(
        declared < MAX_DECODED_BYTES_PER_FILE && declared > 250 * 1024 * 1024,
        "declared {declared} bytes"
    );
    assert!(on_disk <= 32 * 1024 * 1024, "on disk {on_disk} bytes");
    let expected = fingerprint(&f.file).unwrap();
    let mutation = mutation_guard_for_test();
    let profiler = dhat::Profiler::builder().testing().build();
    let started = Instant::now();
    let outcome = trim_parquet_file(
        &mutation,
        &f.root,
        &f.file,
        TENANT,
        &TrimRequest {
            ids: &f.ids,
            candidate_rows: f.rows,
            floors: &f.floors,
            expected: &expected,
        },
        &TrimLimits::default(),
        Instant::now() + Duration::from_secs(240),
        || (),
    )
    .unwrap();
    let elapsed = started.elapsed();
    let peak = dhat::HeapStats::get().max_bytes;
    drop(profiler);
    println!("trim_rewrite_peak max_bytes {peak}");
    println!("trim_rewrite_peak elapsed {elapsed:?}");
    assert_eq!(outcome, TrimOutcome::Rewritten { removed: f.rows });
    assert!(elapsed < Duration::from_secs(240));
}
