use allsource_core::{
    QueryEventsRequest,
    domain::entities::Event,
    infrastructure::persistence::{
        ParquetStorage, WALConfig, WriteAheadLog,
        archive_budget::MAX_DECODED_BYTES_PER_FILE,
        erasure::{ErasureScope, erase_parquet_file, erase_wal_segment},
        erasure_redaction::{EventRedaction, content_sha256},
        wal::CoveredSegment,
    },
    store::{EventStore, EventStoreConfig},
};
use parquet::{
    arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder},
    basic::Compression,
    file::properties::WriterProperties,
};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn declared(path: &Path) -> u64 {
    ParquetRecordBatchReaderBuilder::try_new(fs::File::open(path).unwrap())
        .unwrap()
        .metadata()
        .row_groups()
        .iter()
        .map(|group| u64::try_from(group.total_byte_size()).unwrap())
        .sum()
}

fn scope() -> ErasureScope {
    ErasureScope::new("alpha".into(), vec!["trainee-private".into()]).unwrap()
}

fn event(tenant: &str, entity: &str) -> Event {
    Event::from_strings(
        "workout.logged".into(),
        entity.into(),
        tenant.into(),
        serde_json::json!({"notes": format!("synthetic {tenant}/{entity}")}),
        None,
    )
    .unwrap()
}

fn ids_after_restart(root: &Path, tenant: &str) -> Vec<uuid::Uuid> {
    let store = EventStore::with_config(EventStoreConfig {
        storage_dir: Some(root.join("storage")),
        wal_dir: Some(root.join("wal")),
        ..Default::default()
    });
    let mut ids = store
        .query(&QueryEventsRequest {
            tenant_id: Some(tenant.into()),
            limit: Some(100),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|event| event.id)
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    ids
}

#[test]
fn wal_archives_and_snapshots_stay_erased_across_repeated_restarts() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage_root = root.join("storage");
    let storage = ParquetStorage::new(&storage_root).unwrap();
    let wal = WriteAheadLog::new(root.join("wal"), WALConfig::default()).unwrap();
    let owned = event("alpha", "trainee-private");
    let keep = event("alpha", "trainee-other");
    let other_tenant = event("beta", "trainee-private");
    let mut owned_tail = event("alpha", "trainee-private");
    owned_tail.version = 2;
    for event in [&owned, &keep, &other_tenant, &owned_tail] {
        storage.append_event(event.clone()).unwrap();
        wal.append(event.clone()).unwrap();
    }
    storage.flush().unwrap();
    storage
        .write_atomic_parquet(
            "alpha",
            "snapshot.alpha.synthetic",
            &[owned, keep.clone(), owned_tail],
        )
        .unwrap();
    wal.sync().unwrap();
    let segments = wal.segment_stamps().unwrap();
    drop(wal);
    let files = storage.list_parquet_files_for_tenant("alpha").unwrap();
    drop(storage);

    for path in &files {
        assert!(
            erase_parquet_file(
                &storage_root,
                path,
                &scope(),
                MAX_DECODED_BYTES_PER_FILE,
                deadline()
            )
            .unwrap()
            .removed
                > 0
        );
        assert_eq!(
            erase_parquet_file(
                &storage_root,
                path,
                &scope(),
                MAX_DECODED_BYTES_PER_FILE,
                deadline()
            )
            .unwrap()
            .removed,
            0
        );
    }
    for segment in segments {
        assert_eq!(
            erase_wal_segment(&segment.path, &scope(), deadline())
                .unwrap()
                .removed,
            2
        );
        assert_eq!(
            erase_wal_segment(&segment.path, &scope(), deadline())
                .unwrap()
                .removed,
            0
        );
    }
    for _ in 0..2 {
        assert_eq!(ids_after_restart(&root, "alpha"), vec![keep.id]);
        assert_eq!(ids_after_restart(&root, "beta"), vec![other_tenant.id]);
    }
}

#[test]
fn erasing_every_wal_entry_preserves_the_next_sequence() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let wal = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    assert_eq!(wal.append(event("alpha", "trainee-private")).unwrap(), 1);
    assert_eq!(wal.append(event("alpha", "trainee-private")).unwrap(), 2);
    wal.sync().unwrap();
    let path = wal.segment_stamps().unwrap()[0].path.clone();
    drop(wal);
    assert_eq!(
        erase_wal_segment(&path, &scope(), deadline())
            .unwrap()
            .removed,
        2
    );
    let reopened = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    assert!(reopened.recover_for_append().unwrap().is_empty());
    assert_eq!(reopened.append(event("alpha", "trainee-other")).unwrap(), 3);
}

#[test]
fn corrupt_wal_refuses_erasure_without_losing_valid_entries() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let wal = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    wal.append(event("alpha", "trainee-private")).unwrap();
    wal.sync().unwrap();
    let path = wal.segment_stamps().unwrap()[0].path.clone();
    drop(wal);
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "unreadable retained record").unwrap();
    file.sync_all().unwrap();
    drop(file);
    let original = fs::read(&path).unwrap();
    assert!(erase_wal_segment(&path, &scope(), deadline()).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(fs::read_dir(root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".pending")
    }));
}

#[test]
fn wal_lines_with_floats_unicode_and_nested_payloads_erase_cleanly() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let payload = serde_json::json!({
        "ratio": 0.1 + 0.2,
        "huge": 1.5e300,
        "label": "ünïcödé ✓ \"quoted\" \n tab\t",
        "nested": {"values": [1, -2, null, true, {"deep": [0.5, "x"]}]}
    });
    let mut matched = event("alpha", "trainee-private");
    matched.payload = payload.clone();
    let mut kept = event("alpha", "trainee-other");
    kept.payload = payload.clone();
    let wal = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    wal.append(matched).unwrap();
    wal.append(kept).unwrap();
    wal.sync().unwrap();
    let path = wal.segment_stamps().unwrap()[0].path.clone();
    drop(wal);
    assert_eq!(
        erase_wal_segment(&path, &scope(), deadline())
            .unwrap()
            .removed,
        1
    );
    let remaining = WriteAheadLog::new(&root, WALConfig::default())
        .unwrap()
        .read_all_entries()
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].event.entity_id_str(), "trainee-other");
    assert_eq!(remaining[0].event.payload, payload);
}

#[test]
fn system_checkpoint_recovery_keeps_erased_tail_sequence_floor() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let wal = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    wal.append(event("alpha", "trainee-other")).unwrap();
    wal.append(event("alpha", "trainee-other")).unwrap();
    wal.sync().unwrap();
    let covered_segment = wal.segment_stamps().unwrap()[0].clone();
    let covered = vec![CoveredSegment {
        name: covered_segment
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        len: covered_segment.len,
    }];
    wal.append(event("alpha", "trainee-private")).unwrap();
    wal.append(event("alpha", "trainee-private")).unwrap();
    wal.sync().unwrap();
    drop(wal);
    assert_eq!(
        erase_wal_segment(&covered_segment.path, &scope(), deadline())
            .unwrap()
            .removed,
        2
    );
    let reopened = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    assert!(
        reopened
            .recover_for_append_after(2, &covered)
            .unwrap()
            .is_empty()
    );
    assert_eq!(reopened.append(event("alpha", "trainee-new")).unwrap(), 5);
}

#[test]
fn erased_archive_keeps_its_source_codec() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage = ParquetStorage::new(&root).unwrap();
    let path = storage
        .write_atomic_parquet(
            "alpha",
            "events.synthetic",
            &[
                event("alpha", "trainee-private"),
                event("alpha", "trainee-other"),
            ],
        )
        .unwrap();
    drop(storage);
    let codec = |path: &Path| {
        ParquetRecordBatchReaderBuilder::try_new(fs::File::open(path).unwrap())
            .unwrap()
            .metadata()
            .row_group(0)
            .column(0)
            .compression()
    };
    let source = codec(&path);
    assert_eq!(source, Compression::SNAPPY);
    assert_eq!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .unwrap()
        .removed,
        1
    );
    assert_eq!(codec(&path), source);
}

#[test]
fn archive_declaring_more_than_128_mib_is_erased() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage = ParquetStorage::new(&root).unwrap();
    let notes = "x".repeat(1024 * 1024);
    let mut events = (0..150)
        .map(|n| {
            Event::from_strings(
                "workout.logged".into(),
                format!("trainee-other-{n}"),
                "alpha".into(),
                serde_json::json!({"notes": format!("{n}{notes}")}),
                None,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    events.push(event("alpha", "trainee-private"));
    let path = storage
        .write_atomic_parquet("alpha", "snapshot.synthetic", &events)
        .unwrap();
    drop((storage, events));
    let declared = |path: &Path| {
        ParquetRecordBatchReaderBuilder::try_new(fs::File::open(path).unwrap())
            .unwrap()
            .metadata()
            .row_groups()
            .iter()
            .map(parquet::file::metadata::RowGroupMetaData::total_byte_size)
            .sum::<i64>()
    };
    let before = declared(&path) as usize;
    assert!(before > 128 * 1024 * 1024 && before <= 256 * 1024 * 1024);
    let deadline = || Instant::now() + Duration::from_secs(120);
    assert_eq!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .unwrap()
        .removed,
        1
    );
    assert_eq!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .unwrap()
        .removed,
        0
    );
}

#[test]
fn erasure_whose_output_declares_over_the_decoded_limit_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage = ParquetStorage::new(&root).unwrap();
    let source = event("alpha", "shared");
    let path = storage
        .write_atomic_parquet(
            "alpha",
            "snapshot.redaction.limit",
            std::slice::from_ref(&source),
        )
        .unwrap();
    drop(storage);
    let original = fs::read(&path).unwrap();
    let redaction = EventRedaction {
        event_id: source.id,
        entity_id: "shared".into(),
        expected_content_sha256: content_sha256(&source.payload, source.metadata.as_ref()).unwrap(),
        payload: serde_json::json!({"notes": "x".repeat(512 * 1024)}),
        metadata: None,
    };
    let scope = ErasureScope::with_redactions(
        "alpha".into(),
        vec!["trainee-private".into()],
        vec![redaction],
    )
    .unwrap();
    let limit: u64 = 64 * 1024;
    assert!(declared(&path) <= limit);
    let error = erase_parquet_file(&root, &path, &scope, limit, deadline()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("erased archive exceeds decoded byte limit"),
        "{error}"
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(fs::read_dir(path.parent().unwrap()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".pending")
    }));
}

#[test]
fn untouched_file_is_not_refused_for_its_reencoded_size() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage = ParquetStorage::new(&root).unwrap();
    let events = (0..4096)
        .map(|n| {
            Event::from_strings(
                "workout.logged".into(),
                format!("entity-{n}"),
                "alpha".into(),
                serde_json::json!({"notes": format!("{}{}", n % 256, "x".repeat(8 * 1024))}),
                None,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let path = storage
        .write_atomic_parquet("alpha", "snapshot.untouched.limit", &events)
        .unwrap();
    drop((storage, events));
    // The source keeps a 2 MiB payload dictionary; erasure's writer, at the
    // default 1 MiB dictionary limit, falls back to plain encoding and declares
    // far more, so the limit below sits between the two.
    let reader = ParquetRecordBatchReaderBuilder::try_new(fs::File::open(&path).unwrap()).unwrap();
    let schema = reader.schema().clone();
    let batches = reader
        .with_batch_size(64)
        .build()
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let write = |path: &Path, properties: WriterProperties| {
        let mut writer = ArrowWriter::try_new(
            fs::File::create(path).unwrap(),
            schema.clone(),
            Some(properties),
        )
        .unwrap();
        for batch in &batches {
            writer.write(batch).unwrap();
        }
        writer.close().unwrap();
    };
    write(
        &path,
        WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .set_dictionary_page_size_limit(64 * 1024 * 1024)
            .build(),
    );
    let reencoded = temporary.path().join("reencoded.parquet");
    write(
        &reencoded,
        WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build(),
    );
    let batch_memory = batches
        .iter()
        .map(|batch| batch.get_array_memory_size() as u64)
        .max()
        .unwrap();
    let limit = declared(&path).max(batch_memory);
    assert!(
        declared(&reencoded) > limit,
        "re-encode {} source {} batch {batch_memory}",
        declared(&reencoded),
        declared(&path)
    );
    let original = fs::read(&path).unwrap();

    let report = erase_parquet_file(&root, &path, &scope(), limit, deadline()).unwrap();

    assert_eq!((report.removed, report.redacted), (0, 0));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn erased_data_wal_tail_keeps_sequence_floor_on_startup() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let wal = WriteAheadLog::new(root.join("wal"), WALConfig::default()).unwrap();
    wal.append(event("alpha", "trainee-other")).unwrap();
    wal.append(event("alpha", "trainee-private")).unwrap();
    wal.sync().unwrap();
    let path = wal.segment_stamps().unwrap()[0].path.clone();
    drop(wal);
    erase_wal_segment(&path, &scope(), deadline()).unwrap();
    let reopened = EventStore::with_config(EventStoreConfig {
        storage_dir: Some(root.join("storage")),
        wal_dir: Some(root.join("wal")),
        ..Default::default()
    });
    assert_eq!(reopened.wal().unwrap().current_sequence(), 2);
    assert_eq!(
        reopened
            .wal()
            .unwrap()
            .append(event("alpha", "trainee-new"))
            .unwrap(),
        3
    );
}

#[test]
fn expired_deadline_and_wrong_tenant_leave_archive_unchanged() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage = ParquetStorage::new(&root).unwrap();
    let path = storage
        .write_atomic_parquet(
            "beta",
            "events.synthetic",
            &[event("beta", "trainee-private")],
        )
        .unwrap();
    drop(storage);
    let original = fs::read(&path).unwrap();
    assert!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .is_err()
    );
    let beta_scope = ErasureScope::new("beta".into(), vec!["trainee-private".into()]).unwrap();
    assert!(
        erase_parquet_file(
            &root,
            &path,
            &beta_scope,
            MAX_DECODED_BYTES_PER_FILE,
            Instant::now()
        )
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn scope_rejects_empty_and_unsafe_identities() {
    assert!(ErasureScope::new("alpha".into(), vec![]).is_err());
    assert!(ErasureScope::new("../alpha".into(), vec!["owned".into()]).is_err());
    assert!(ErasureScope::new("alpha".into(), vec![String::new()]).is_err());
    assert!(ErasureScope::new("__system".into(), vec!["owned".into()]).is_err());
}

#[test]
fn an_entirely_erased_snapshot_remains_a_readable_empty_archive() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let storage = ParquetStorage::new(&root).unwrap();
    let path = storage
        .write_atomic_parquet(
            "alpha",
            "snapshot.alpha.synthetic",
            &[event("alpha", "trainee-private")],
        )
        .unwrap();
    drop(storage);
    assert_eq!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .unwrap()
        .removed,
        1
    );
    let reopened = ParquetStorage::new(&root).unwrap();
    assert!(
        reopened
            .load_events_from_file_path(&path, "alpha")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .unwrap()
        .removed,
        0
    );
}

#[test]
fn corrupt_archive_and_sequence_floor_fail_closed() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let partition = root.join("alpha/2026-11");
    fs::create_dir_all(&partition).unwrap();
    let path = partition.join("events.synthetic.parquet");
    fs::write(&path, b"corrupt synthetic archive").unwrap();
    assert!(
        erase_parquet_file(
            &root,
            &path,
            &scope(),
            MAX_DECODED_BYTES_PER_FILE,
            deadline()
        )
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), b"corrupt synthetic archive");

    let wal = WriteAheadLog::new(root.join("wal"), WALConfig::default()).unwrap();
    wal.append(event("alpha", "trainee-other")).unwrap();
    wal.sync().unwrap();
    drop(wal);
    fs::write(root.join("wal/.erasure-sequence-floor"), b"invalid").unwrap();
    let reopened = WriteAheadLog::new(root.join("wal"), WALConfig::default()).unwrap();
    assert!(reopened.recover_for_append().is_err());
    assert!(reopened.append(event("alpha", "trainee-new")).is_err());
    assert_eq!(reopened.read_all_entries().unwrap().len(), 1);
    drop(reopened);
    assert!(
        EventStore::try_with_config(EventStoreConfig {
            storage_dir: Some(root.join("storage")),
            wal_dir: Some(root.join("wal")),
            ..Default::default()
        })
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn symlinked_ancestor_directory_refuses_erasure() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let real = root.join("real");
    fs::create_dir(&real).unwrap();
    let wal = WriteAheadLog::new(&real, WALConfig::default()).unwrap();
    wal.append(event("alpha", "trainee-private")).unwrap();
    wal.sync().unwrap();
    let path = wal.segment_stamps().unwrap()[0].path.clone();
    drop(wal);
    let original = fs::read(&path).unwrap();
    std::os::unix::fs::symlink(&real, root.join("link")).unwrap();
    let through_link = root.join("link").join(path.file_name().unwrap());
    assert!(erase_wal_segment(&through_link, &scope(), deadline()).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn symlink_and_hardlink_sources_are_rejected() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let wal = WriteAheadLog::new(&root, WALConfig::default()).unwrap();
    wal.append(event("alpha", "trainee-private")).unwrap();
    wal.sync().unwrap();
    let path = wal.segment_stamps().unwrap()[0].path.clone();
    drop(wal);
    let link = root.join("linked.log");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(erase_wal_segment(&link, &scope(), deadline()).is_err());
    fs::hard_link(&path, root.join("other-copy.log")).unwrap();
    assert!(erase_wal_segment(&path, &scope(), deadline()).is_err());
}
