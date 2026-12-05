use allsource_core::{
    domain::entities::Event,
    error::AllSourceError,
    infrastructure::persistence::{WALConfig, compaction::CompactionConfig},
    store::{EventStore, EventStoreConfig},
};
use serde_json::json;
use std::path::Path;
use tempfile::TempDir;

const SHARED_ENTITY: &str = "shared-entity";

fn event(tenant: &str, entity: &str) -> Event {
    Event::from_strings(
        "synthetic.v1.touched".into(),
        entity.into(),
        tenant.into(),
        json!({"synthetic": true}),
        None,
    )
    .unwrap()
}

fn write(store: &EventStore, tenant: &str, expected: Option<u64>) -> Result<u64, AllSourceError> {
    store.ingest_with_expected_version(&event(tenant, SHARED_ENTITY), expected)
}

fn assert_conflict(result: Result<u64, AllSourceError>, expected: u64, current: u64) {
    match result {
        Err(AllSourceError::VersionConflict {
            expected: got_expected,
            current: got_current,
        }) => assert_eq!((got_expected, got_current), (expected, current)),
        other => panic!("expected VersionConflict {{ {expected}, {current} }}, got {other:?}"),
    }
}

#[test]
fn another_tenants_writes_do_not_move_the_version_a_conditional_write_checks() {
    let store = EventStore::new();
    write(&store, "tenant-a", None).unwrap();
    write(&store, "tenant-a", None).unwrap();

    assert_eq!(write(&store, "tenant-b", Some(0)).unwrap(), 1);
    assert_eq!(write(&store, "tenant-a", Some(2)).unwrap(), 3);
}

#[test]
fn a_conflict_reports_only_the_callers_own_version() {
    let store = EventStore::new();
    for previous in 0..3 {
        write(&store, "tenant-a", Some(previous)).unwrap();
    }
    write(&store, "tenant-b", Some(0)).unwrap();

    assert_conflict(write(&store, "tenant-b", Some(0)), 0, 1);
}

#[test]
fn wal_recovery_keeps_versions_per_tenant() {
    let directory = TempDir::new().unwrap();
    let open = || {
        EventStore::with_config(EventStoreConfig::with_wal(
            directory.path(),
            WALConfig::default(),
        ))
    };
    {
        let store = open();
        write(&store, "tenant-a", Some(0)).unwrap();
        write(&store, "tenant-a", Some(1)).unwrap();
        write(&store, "tenant-b", Some(0)).unwrap();
    }
    let store = open();
    assert_eq!(write(&store, "tenant-b", Some(1)).unwrap(), 2);
    assert_eq!(write(&store, "tenant-a", Some(2)).unwrap(), 3);
}

#[test]
fn wal_tail_above_a_checkpoint_recovers_its_stamped_version() {
    let directory = TempDir::new().unwrap();
    let open = || {
        EventStore::with_config(EventStoreConfig::production(
            directory.path().join("storage"),
            directory.path().join("wal"),
            WALConfig::default(),
            CompactionConfig::default(),
        ))
    };
    {
        let store = open();
        for previous in 0..3 {
            write(&store, "tenant-b", Some(previous)).unwrap();
        }
        store.checkpoint().unwrap();
        write(&store, "tenant-b", Some(3)).unwrap();
        write(&store, "tenant-b", Some(4)).unwrap();
    }
    let store = open();
    assert_eq!(store.get_entity_version("tenant-b", SHARED_ENTITY), 5);
    assert_eq!(store.get_entity_version("tenant-a", SHARED_ENTITY), 0);
    assert_eq!(write(&store, "tenant-b", None).unwrap(), 6);
}

#[test]
fn archive_resolve_for_one_tenant_does_not_stand_in_for_another() {
    let directory = TempDir::new().unwrap();
    let open = || EventStore::with_config(EventStoreConfig::with_persistence(directory.path()));
    {
        let store = open();
        write(&store, "tenant-a", Some(0)).unwrap();
        write(&store, "tenant-b", Some(0)).unwrap();
        write(&store, "tenant-b", Some(1)).unwrap();
        store.flush_storage().unwrap();
    }
    let store = open();
    assert_eq!(write(&store, "tenant-a", Some(1)).unwrap(), 2);

    // tenant-b's archive holds versions 1 and 2. Reissuing 1 would put two
    // events at one version on disk.
    assert_conflict(write(&store, "tenant-b", Some(0)), 0, 2);
    assert_eq!(write(&store, "tenant-b", Some(2)).unwrap(), 3);
}

fn raise_manifest_version(tenant_dir: &Path, entity: &str, version: u64) {
    let path = tenant_dir.join("_version_manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["entities"][entity] = json!(version);
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
}

#[test]
fn a_manifest_written_under_the_shared_counter_never_lowers_a_version() {
    let directory = TempDir::new().unwrap();
    let open = || EventStore::with_config(EventStoreConfig::with_persistence(directory.path()));
    {
        let store = open();
        write(&store, "tenant-b", Some(0)).unwrap();
        store.flush_storage().unwrap();
    }
    // Under the shared counter tenant-b's stored versions carry tenant-a's
    // writes too, so its manifest can hold a version above its own count.
    raise_manifest_version(&directory.path().join("tenant-b"), SHARED_ENTITY, 5);

    let store = open();
    assert_conflict(write(&store, "tenant-b", Some(1)), 1, 5);
    assert_eq!(write(&store, "tenant-b", Some(5)).unwrap(), 6);
    assert_eq!(write(&store, "tenant-a", Some(0)).unwrap(), 1);
}
