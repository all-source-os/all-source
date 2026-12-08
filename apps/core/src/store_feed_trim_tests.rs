use super::*;
use crate::{
    infrastructure::persistence::storage::ParquetStorage,
    store::{EventStore, EventStoreConfig},
};
use arrow::{array::StringArray, compute::filter_record_batch};
use parquet::arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder};
use serde_json::json;
use std::fs::File;

const TENANT: &str = "feed-trim";

fn event(event_type: &str, entity: &str, blob: usize) -> Event {
    Event::from_strings(
        event_type.into(),
        entity.into(),
        TENANT.into(),
        json!({"blob": "x".repeat(blob)}),
        None,
    )
    .unwrap()
}

/// One archive file: 10 filler events, 5 read-model commits, then 3 tail
/// events, so removing the commits leaves the tail's rows past the file's end.
/// Returns the file and the tail's ids.
fn archive(directory: &Path) -> (PathBuf, Vec<Uuid>) {
    let store = EventStore::with_config(EventStoreConfig::with_persistence(directory));
    for index in 0..10 {
        store
            .ingest(&event("item.changed", &format!("filler-{index}"), 2048))
            .unwrap();
    }
    for _ in 0..5 {
        store
            .ingest_commit_for_test(&event(MODEL_EVENT, "read-model:feedtrim", 16))
            .unwrap();
    }
    let mut tail = Vec::new();
    for index in 0..3 {
        let event = event("item.changed", &format!("tail-{index}"), 64);
        tail.push(event.id);
        store.ingest(&event).unwrap();
    }
    store.flush_storage().unwrap();
    let files = ParquetStorage::open_existing(directory)
        .unwrap()
        .list_parquet_files_for_tenant(TENANT)
        .unwrap();
    assert_eq!(files.len(), 1);
    (files[0].clone(), tail)
}

fn cold_store(directory: &Path) -> EventStore {
    let mut config = EventStoreConfig::with_persistence(directory);
    config.strict_archive_limits.max_uncompressed_bytes = 16 * 1024;
    EventStore::with_config(config)
}

/// Rewrites `path` in place without the rows `drop` selects.
fn remove_rows(path: &Path, drop: impl Fn(&str, &str) -> bool) {
    let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    let schema = builder.schema().clone();
    let temporary = path.with_extension("rewrite");
    let mut writer = ArrowWriter::try_new(File::create(&temporary).unwrap(), schema, None).unwrap();
    for batch in builder.build().unwrap() {
        let batch = batch.unwrap();
        let column = |name: &str| {
            batch
                .column_by_name(name)
                .unwrap()
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .clone()
        };
        let (types, ids) = (column("event_type"), column("event_id"));
        let keep: arrow::array::BooleanArray = (0..batch.num_rows())
            .map(|row| Some(!drop(types.value(row), ids.value(row))))
            .collect();
        writer
            .write(&filter_record_batch(&batch, &keep).unwrap())
            .unwrap();
    }
    writer.close().unwrap();
    std::fs::rename(&temporary, path).unwrap();
}

fn tail_page(store: &EventStore) -> FeedPage {
    let head = store.tenant_feed(TENANT, None, 0).unwrap().head;
    store
        .tenant_feed(
            TENANT,
            Some(FeedCursor {
                epoch: head.epoch,
                position: head.position - 3,
            }),
            3,
        )
        .unwrap()
}

#[test]
fn a_row_past_the_end_of_a_trimmed_file_is_remapped() {
    let directory = tempfile::tempdir().unwrap();
    let (file, tail) = archive(directory.path());
    let store = cold_store(directory.path());
    let before = tail_page(&store);
    assert_eq!(before.events.iter().map(|e| e.id).collect::<Vec<_>>(), tail);

    remove_rows(&file, |event_type, _| event_type == MODEL_EVENT);

    let head = store.tenant_feed(TENANT, None, 0).unwrap().head;
    let after = store
        .tenant_feed(
            TENANT,
            Some(FeedCursor {
                epoch: head.epoch,
                position: head.position - 3,
            }),
            3,
        )
        .unwrap();
    assert_eq!(after.events.iter().map(|e| e.id).collect::<Vec<_>>(), tail);
    assert_eq!(after.head.epoch, before.head.epoch);
    assert_eq!(after.positions, before.positions);
}

#[test]
fn a_miss_while_a_rename_is_in_progress_keeps_the_index() {
    let directory = tempfile::tempdir().unwrap();
    let (file, tail) = archive(directory.path());
    let store = cold_store(directory.path());
    let before = tail_page(&store);
    let gone = tail[2].to_string();
    remove_rows(&file, |_, id| id == gone);

    let rename = store.begin_archive_rename(TENANT);
    let cursor = FeedCursor {
        epoch: before.head.epoch,
        position: before.head.position - 3,
    };
    let error = store.tenant_feed(TENANT, Some(cursor), 3).unwrap_err();
    assert!(error.to_string().contains("retry"), "{error}");
    drop(rename);
    assert_eq!(
        store.tenant_feed(TENANT, None, 0).unwrap().head.epoch,
        before.head.epoch,
        "a miss during a rename must not drop the feed index"
    );
}

#[test]
fn a_miss_with_no_rename_drops_the_index_as_before() {
    let directory = tempfile::tempdir().unwrap();
    let (file, tail) = archive(directory.path());
    let store = cold_store(directory.path());
    let before = tail_page(&store);
    let gone = tail[2].to_string();
    remove_rows(&file, |_, id| id == gone);

    let cursor = FeedCursor {
        epoch: before.head.epoch,
        position: before.head.position - 3,
    };
    assert!(store.tenant_feed(TENANT, Some(cursor), 3).is_err());
    assert_ne!(
        store.tenant_feed(TENANT, None, 0).unwrap().head.epoch,
        before.head.epoch
    );
}

#[test]
fn a_rename_in_another_tenant_does_not_change_this_tenants_miss() {
    let directory = tempfile::tempdir().unwrap();
    let (file, tail) = archive(directory.path());
    let store = cold_store(directory.path());
    let before = tail_page(&store);
    let gone = tail[2].to_string();
    remove_rows(&file, |_, id| id == gone);

    let _rename = store.begin_archive_rename("another-tenant");
    let cursor = FeedCursor {
        epoch: before.head.epoch,
        position: before.head.position - 3,
    };
    assert!(store.tenant_feed(TENANT, Some(cursor), 3).is_err());
    assert_ne!(
        store.tenant_feed(TENANT, None, 0).unwrap().head.epoch,
        before.head.epoch,
        "this tenant's miss drops its index as today"
    );
}

#[test]
fn the_generation_is_even_again_after_a_rename_panics() {
    let store = EventStore::new();
    let start = store.archive_generation(TENANT);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _rename = store.begin_archive_rename(TENANT);
        assert_eq!(store.archive_generation(TENANT) % 2, 1);
        panic!("rename failed");
    }));
    assert!(result.is_err());
    assert_eq!(store.archive_generation(TENANT), start + 2);
    assert_eq!(store.archive_generation("another-tenant"), 0);
}
