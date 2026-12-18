//! A backup of a live multi-tenant store, restored into an empty directory,
//! reopens with every event's id, timestamp, version and payload and with the
//! system store's tenants, including while writers keep ingesting and
//! checkpointing during the backup (ADR-025).
#![cfg(feature = "offsite-backup")]

use allsource_core::{
    QueryEventsRequest,
    domain::{
        entities::{Event, Tenant, TenantQuotas},
        repositories::TenantRepository,
        value_objects::TenantId,
    },
    infrastructure::{
        persistence::{
            CompactionConfig, SystemMetadataStore, WALConfig,
            offsite_backup::{
                manifest::{ErasureRecord, FORMAT, Signed},
                restore::{RestoreOptions, record_erasure, restore},
                schedule::{Outcome, Writers, run_backup},
                target::BackupTarget,
            },
            restore_marker::RESTORE_MARKER,
            system_checkpointer::{SystemCheckpointSettings, SystemCheckpointer},
        },
        repositories::EventSourcedTenantRepository,
    },
    store::{EventStore, EventStoreConfig},
};
use chrono::Utc;
use object_store::ObjectStoreExt;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;

const TENANTS: [&str; 3] = ["acme", "globex", "initech"];
const KEY_HEX: &str = "0707070707070707070707070707070707070707070707070707070707070707";

type Row = (String, String, i64, String);

fn open(data: &Path) -> EventStore {
    EventStore::with_config(EventStoreConfig::production(
        data.join("storage"),
        data.join("wal"),
        WALConfig::default(),
        CompactionConfig::default(),
    ))
}

fn event(tenant: &str, entity: &str, n: usize) -> Event {
    Event::from_strings(
        "synthetic.updated".into(),
        entity.into(),
        tenant.into(),
        serde_json::json!({"n": n, "tenant": tenant}),
        None,
    )
    .unwrap()
}

fn rows(store: &EventStore) -> BTreeMap<String, Vec<Row>> {
    TENANTS
        .iter()
        .map(|tenant| {
            let mut rows: Vec<Row> = store
                .query(&QueryEventsRequest {
                    tenant_id: Some((*tenant).into()),
                    ..Default::default()
                })
                .unwrap()
                .iter()
                .map(|e| {
                    (
                        e.id().to_string(),
                        e.timestamp().to_rfc3339(),
                        e.version,
                        e.payload().to_string(),
                    )
                })
                .collect();
            rows.sort();
            ((*tenant).to_string(), rows)
        })
        .collect()
}

fn target(bucket: &Path) -> BackupTarget {
    let url = format!("file://{}", bucket.display());
    BackupTarget::from_lookup(|name| match name {
        "ALLSOURCE_BACKUP_URL" => Some(url.clone()),
        "ALLSOURCE_BACKUP_SIGNING_KEY" => Some(KEY_HEX.into()),
        _ => None,
    })
    .unwrap()
    .unwrap()
}

struct Live {
    store: Arc<EventStore>,
    system: Arc<SystemMetadataStore>,
    checkpointer: Arc<SystemCheckpointer>,
}

async fn seeded(data: &Path) -> Live {
    let store = Arc::new(open(data));
    let system = Arc::new(SystemMetadataStore::new(data.join("__system")).unwrap());
    let repo = EventSourcedTenantRepository::new(Arc::clone(&system));
    for tenant in TENANTS {
        let tenant = Tenant::new(
            TenantId::new(tenant.into()).unwrap(),
            tenant.into(),
            TenantQuotas::standard(),
        )
        .unwrap();
        repo.create_initialized(tenant).await.unwrap();
    }
    for (i, tenant) in TENANTS.iter().enumerate() {
        for n in 0..20 {
            store
                .ingest(&event(tenant, &format!("e{}", n % 4), n))
                .unwrap();
        }
        if i == 0 {
            // acme: everything in Parquet, sealed segments retired.
            store.checkpoint().unwrap();
        }
    }
    // globex and initech stay in the active WAL segment, unflushed.
    let checkpointer = Arc::new(SystemCheckpointer::new(
        Arc::clone(&system),
        SystemCheckpointSettings::default(),
    ));
    Live {
        store,
        system,
        checkpointer,
    }
}

fn writers(live: &Live) -> Writers {
    Writers {
        store: Arc::clone(&live.store),
        system: Some(Arc::clone(&live.system)),
        checkpointer: Some(Arc::clone(&live.checkpointer)),
        // The 1 GiB floor still applies; 15% of a developer disk is not this test's subject.
        min_free_percent: 0,
    }
}

async fn restored(bucket: &Path, id: &str) -> TempDir {
    let out = TempDir::new().unwrap();
    restore(
        &target(bucket),
        id,
        out.path(),
        &RestoreOptions::default(),
        Utc::now() + chrono::Duration::seconds(1),
    )
    .await
    .unwrap();
    assert!(!out.path().join(RESTORE_MARKER).exists());
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_store_matches_the_freeze() {
    let data = TempDir::new().unwrap();
    let bucket = TempDir::new().unwrap();
    let live = seeded(data.path()).await;
    let expected = rows(&live.store);

    let Outcome::Written(manifest) = run_backup(
        &writers(&live),
        &target(bucket.path()),
        data.path(),
        Utc::now(),
        None,
    )
    .await
    .unwrap() else {
        panic!("backup deferred");
    };
    assert!(!data.path().join("backup-staging").exists());

    // Writes after the freeze are not in the backup.
    live.store.ingest(&event("acme", "late", 99)).unwrap();

    let out = restored(bucket.path(), &manifest.backup_id).await;
    let reopened = open(out.path());
    assert_eq!(rows(&reopened), expected);

    let system = Arc::new(SystemMetadataStore::new(out.path().join("__system")).unwrap());
    let repo = EventSourcedTenantRepository::new(system);
    for tenant in TENANTS {
        let found = repo
            .find_by_id(&TenantId::new(tenant.into()).unwrap())
            .await
            .unwrap();
        assert!(
            found.is_some(),
            "tenant {tenant} missing from the system store"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_under_concurrent_ingest_and_checkpoints_is_consistent() {
    let data = TempDir::new().unwrap();
    let bucket = TempDir::new().unwrap();
    let live = seeded(data.path()).await;
    let before = rows(&live.store);

    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let store = Arc::clone(&live.store);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut n = 100;
            while !stop.load(Ordering::SeqCst) {
                for tenant in TENANTS {
                    store.ingest(&event(tenant, "busy", n)).unwrap();
                }
                if n % 7 == 0 {
                    store.checkpoint().unwrap();
                }
                n += 1;
            }
        })
    };

    let outcome = run_backup(
        &writers(&live),
        &target(bucket.path()),
        data.path(),
        Utc::now(),
        None,
    )
    .await
    .unwrap();
    stop.store(true, Ordering::SeqCst);
    writer.join().unwrap();
    let Outcome::Written(manifest) = outcome else {
        panic!("backup deferred");
    };
    let after = rows(&live.store);

    let out = restored(bucket.path(), &manifest.backup_id).await;
    let got = rows(&open(out.path()));
    for tenant in TENANTS {
        let got = &got[tenant];
        for row in &before[tenant] {
            assert!(
                got.contains(row),
                "{tenant}: an event from before the backup is missing"
            );
        }
        for row in got {
            assert!(
                after[tenant].contains(row),
                "{tenant}: restored an event that never existed"
            );
        }
        let mut ids: Vec<&str> = got.iter().map(|(id, ..)| id.as_str()).collect();
        ids.dedup();
        assert_eq!(
            ids.len(),
            got.len(),
            "{tenant}: duplicated event after restore"
        );
        // The writer acknowledges n = 100, 101, ... in order, so the backup
        // holds a prefix of them; a gap is an acknowledged event lost.
        let mut busy: Vec<u64> = got
            .iter()
            .filter_map(|(.., payload)| {
                serde_json::from_str::<serde_json::Value>(payload).ok()?["n"].as_u64()
            })
            .filter(|n| *n >= 100)
            .collect();
        busy.sort_unstable();
        let expected: Vec<u64> = (100..100 + busy.len() as u64).collect();
        assert_eq!(busy, expected, "{tenant}: an acknowledged event is missing");
    }
}

/// Events of one acme entity, by version.
fn entity_versions(store: &EventStore, entity: &str) -> Vec<i64> {
    store
        .query(&QueryEventsRequest {
            tenant_id: Some("acme".into()),
            entity_id: Some(entity.into()),
            ..Default::default()
        })
        .unwrap()
        .iter()
        .map(|e| e.version)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_erasure_is_applied_again_on_restore() {
    let data = TempDir::new().unwrap();
    let bucket = TempDir::new().unwrap();
    let live = seeded(data.path()).await;
    let first = target(bucket.path());
    let Outcome::Written(manifest) =
        run_backup(&writers(&live), &first, data.path(), Utc::now(), None)
            .await
            .unwrap()
    else {
        panic!("backup deferred");
    };
    assert!(!entity_versions(&live.store, "e1").is_empty());

    // The roots are rebound to the restore directory, so production paths are fine.
    let erasure = TempDir::new().unwrap();
    let erasure_path = erasure.path().join("erase.json");
    let erasure_json = serde_json::json!({
        "version": 1,
        "tenant_id": "acme",
        "entity_ids": ["e1"],
        "copies": [{"wal_dir": "/app/data/wal", "storage_dir": "/app/data/storage", "backup_dir": null}],
        "external_copies": []
    });
    std::fs::write(&erasure_path, serde_json::to_vec(&erasure_json).unwrap()).unwrap();
    let after_backup = Utc::now() + chrono::Duration::seconds(2);
    let reapply = RestoreOptions {
        reapply: vec![erasure_path.clone()],
        ..Default::default()
    };

    // A verified record: the restore refuses without the manifest, erases with it.
    record_erasure(&first, &erasure_path, after_backup)
        .await
        .unwrap();
    let now = after_backup + chrono::Duration::seconds(1);
    let refused = TempDir::new().unwrap();
    assert!(
        restore(
            &first,
            &manifest.backup_id,
            refused.path(),
            &RestoreOptions::default(),
            now
        )
        .await
        .is_err()
    );
    let out = TempDir::new().unwrap();
    let report = restore(&first, &manifest.backup_id, out.path(), &reapply, now)
        .await
        .unwrap();
    assert_eq!(report.reapplied, 1);
    let reopened = open(out.path());
    assert!(
        entity_versions(&reopened, "e1").is_empty(),
        "erased entity restored"
    );
    assert!(!entity_versions(&reopened, "e0").is_empty());
    drop(reopened);

    // A record that does not verify, accepted by key: its --reapply file still applies.
    let other = TempDir::new().unwrap();
    let other_target = target(other.path());
    let Outcome::Written(other_manifest) = run_backup(
        &writers(&live),
        &other_target,
        data.path(),
        Utc::now(),
        None,
    )
    .await
    .unwrap() else {
        panic!("backup deferred");
    };
    let mut unverifiable = ErasureRecord {
        format: FORMAT,
        applied_at: after_backup,
        manifest: erasure_json,
        hmac_sha256: None,
    };
    unverifiable.sign(&[3u8; 32]).unwrap();
    let key = other_target.key("erasures/rotated.json");
    other_target
        .store
        .put(&key, serde_json::to_vec(&unverifiable).unwrap().into())
        .await
        .unwrap();
    let out = TempDir::new().unwrap();
    let options = RestoreOptions {
        accept_unverified: vec![key.to_string()],
        ..reapply
    };
    let report = restore(
        &other_target,
        &other_manifest.backup_id,
        out.path(),
        &options,
        now,
    )
    .await
    .unwrap();
    assert_eq!(report.reapplied, 1);
    assert!(
        entity_versions(&open(out.path()), "e1").is_empty(),
        "erased entity restored"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stores_refuse_a_directory_with_the_restore_marker() {
    let data = TempDir::new().unwrap();
    std::fs::write(data.path().join(RESTORE_MARKER), b"").unwrap();
    assert!(
        EventStore::try_with_config(EventStoreConfig::production(
            data.path().join("storage"),
            data.path().join("wal"),
            WALConfig::default(),
            CompactionConfig::default(),
        ))
        .is_err()
    );
    assert!(SystemMetadataStore::new(data.path().join("__system")).is_err());
}
