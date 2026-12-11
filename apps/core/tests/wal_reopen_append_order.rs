//! The main event store boots with file-order `recover()`. A restart must not
//! leave the next append in a segment that replays before older entries,
//! with or without Parquet truncating the WAL at boot.

use allsource_core::{
    QueryEventsRequest,
    domain::entities::Event,
    infrastructure::persistence::{
        compaction::CompactionConfig,
        wal::{WALConfig, WriteAheadLog},
    },
    store::{EventStore, EventStoreConfig},
};
use std::path::Path;
use tempfile::TempDir;

fn wal_config() -> WALConfig {
    // One entry per segment, so every append after a restart can land in a
    // different segment from the ones before it.
    WALConfig {
        max_file_size: 1,
        sync_on_write: true,
        ..WALConfig::default()
    }
}

fn event(entity: &str) -> Event {
    Event::from_strings(
        "thing.happened".to_string(),
        entity.to_string(),
        "default".to_string(),
        serde_json::json!({ "entity": entity }),
        None,
    )
    .expect("event")
}

fn wal_file_order(wal_dir: &Path) -> Vec<String> {
    WriteAheadLog::open_read_only(wal_dir, wal_config())
        .unwrap()
        .recover()
        .unwrap()
        .iter()
        .map(|e| e.entity_id_str().to_string())
        .collect()
}

fn resident_entities(store: &EventStore) -> Vec<String> {
    store
        .query(&QueryEventsRequest {
            tenant_id: Some("default".to_string()),
            limit: Some(1000),
            ..Default::default()
        })
        .unwrap()
        .iter()
        .map(|e| e.entity_id_str().to_string())
        .collect()
}

fn reopen_append_reopen(config: impl Fn() -> EventStoreConfig, hydrate: bool) -> EventStore {
    let first = EventStore::with_config(config());
    first.ingest(&event("a")).unwrap();
    first.ingest(&event("b")).unwrap();
    drop(first);

    let second = EventStore::with_config(config());
    second.ingest(&event("c")).unwrap();
    drop(second);

    let third = EventStore::with_config(config());
    if hydrate {
        third.hydrate_all_from_storage().unwrap();
    }
    third
}

#[test]
fn wal_only_store_keeps_append_order_across_reopen() {
    let tmp = TempDir::new().unwrap();
    let wal_dir = tmp.path().join("wal");
    let store = reopen_append_reopen(|| EventStoreConfig::with_wal(&wal_dir, wal_config()), false);

    assert_eq!(wal_file_order(&wal_dir), ["a", "b", "c"]);
    assert_eq!(resident_entities(&store), ["a", "b", "c"]);
    store.ingest(&event("d")).unwrap();
    drop(store);
    assert_eq!(wal_file_order(&wal_dir), ["a", "b", "c", "d"]);
}

#[test]
fn persistent_store_keeps_append_order_across_reopen() {
    let tmp = TempDir::new().unwrap();
    let wal_dir = tmp.path().join("wal");
    let config = || {
        EventStoreConfig::production(
            tmp.path().join("storage"),
            &wal_dir,
            wal_config(),
            CompactionConfig::default(),
        )
    };
    let store = reopen_append_reopen(config, true);

    assert_eq!(resident_entities(&store), ["a", "b", "c"]);
    store.ingest(&event("d")).unwrap();
    drop(store);
    let tail = wal_file_order(&wal_dir);
    assert_eq!(
        tail.last().map(String::as_str),
        Some("d"),
        "WAL tail: {tail:?}"
    );
    let reopened = EventStore::with_config(config());
    reopened.hydrate_all_from_storage().unwrap();
    assert_eq!(resident_entities(&reopened), ["a", "b", "c", "d"]);
}
