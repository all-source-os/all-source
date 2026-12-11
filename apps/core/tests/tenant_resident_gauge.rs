//! Measured resident bytes per tenant, and the bounded, fingerprinted gauge
//! that exports them.

use allsource_core::{
    domain::entities::Event,
    infrastructure::{
        memory::tenant_resident::{OVERFLOW_LABEL, TenantResident, fingerprint},
        persistence::{compaction::CompactionConfig, wal::WALConfig},
    },
    store::{EventStore, EventStoreConfig},
};
use tempfile::TempDir;

fn event(tenant: &str, entity: &str) -> Event {
    Event::from_strings(
        "thing.happened".to_string(),
        entity.to_string(),
        tenant.to_string(),
        serde_json::json!({ "entity": entity, "padding": "x".repeat(256) }),
        None,
    )
    .expect("event")
}

fn persistent(dir: &std::path::Path) -> EventStoreConfig {
    EventStoreConfig::production(
        dir.join("storage"),
        dir.join("wal"),
        WALConfig::default(),
        CompactionConfig::default(),
    )
}

#[test]
fn tally_adds_releases_and_forgets_an_empty_tenant() {
    let tally = TenantResident::new();
    tally.add("alpha", 100);
    tally.add("alpha", 50);
    tally.add("beta", 10);
    assert_eq!(tally.bytes_for("alpha"), 150);
    assert_eq!(tally.total_bytes(), 160);

    tally.sub("alpha", 150);
    assert_eq!(tally.bytes_for("alpha"), 0);
    assert_eq!(tally.labelled(8), [(fingerprint("beta"), 10)]);

    tally.sub("beta", 99);
    assert_eq!(tally.total_bytes(), 0, "a release saturates at zero");
    assert!(tally.labelled(8).is_empty());
}

#[test]
fn labels_are_fingerprints_capped_with_the_rest_in_other() {
    let tally = TenantResident::new();
    tally.add("tenant-small", 1);
    tally.add("tenant-medium", 20);
    tally.add("tenant-large", 300);
    tally.add("tenant-tiny", 4);

    let rows = tally.labelled(2);
    assert_eq!(
        rows,
        [
            (fingerprint("tenant-large"), 300),
            (fingerprint("tenant-medium"), 20),
            (OVERFLOW_LABEL.to_string(), 5),
        ]
    );
    assert!(rows.iter().all(|(label, _)| !label.contains("tenant")));
    assert_eq!(fingerprint("tenant-large").len(), 12);

    assert_eq!(tally.labelled(4).len(), 4, "no other row when all fit");
}

#[test]
fn store_counts_ingested_events_per_tenant_and_releases_on_evict() {
    let tmp = TempDir::new().unwrap();
    let store = EventStore::with_config(persistent(tmp.path()));
    let mut alpha = 0;
    for i in 0..5 {
        let e = event("alpha", &format!("a-{i}"));
        alpha += e.resident_bytes();
        store.ingest(&e).unwrap();
    }
    let b = event("beta", "b-0");
    let beta = b.resident_bytes();
    store.ingest(&b).unwrap();

    let measured = store.tenant_measured_resident();
    assert_eq!(measured.bytes_for("alpha"), alpha);
    assert_eq!(measured.bytes_for("beta"), beta);
    store.checkpoint().unwrap();

    store.evict_tenant("alpha");
    assert_eq!(measured.bytes_for("alpha"), 0);
    assert_eq!(measured.bytes_for("beta"), beta);
}

#[test]
fn store_counts_recovered_and_hydrated_events() {
    let tmp = TempDir::new().unwrap();
    let config = || persistent(tmp.path());
    let mut expected = 0;
    {
        let store = EventStore::with_config(config());
        for i in 0..4 {
            let e = event("gamma", &format!("g-{i}"));
            expected += e.resident_bytes();
            store.ingest(&e).unwrap();
        }
        store.checkpoint().unwrap();
    }

    let store = EventStore::with_config(config());
    store.evict_tenant("gamma");
    assert_eq!(store.tenant_measured_resident().bytes_for("gamma"), 0);
    store.ensure_tenant_loaded("gamma").unwrap();
    assert_eq!(
        store.tenant_measured_resident().bytes_for("gamma"),
        expected
    );
}

#[cfg(feature = "server")]
#[test]
fn gauge_exports_fingerprints_and_drops_evicted_tenants() {
    let tmp = TempDir::new().unwrap();
    let store = EventStore::with_config(persistent(tmp.path()));
    store.ingest(&event("raw-tenant-one", "e-1")).unwrap();
    store.ingest(&event("raw-tenant-two", "e-2")).unwrap();
    let metrics = store.metrics();

    metrics.record_tenant_resident(&store.tenant_measured_resident().labelled(1));
    let text = metrics.encode().unwrap();
    let series: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("allsource_core_tenant_resident_bytes{"))
        .collect();
    assert_eq!(series.len(), 2, "{series:?}");
    assert!(series.iter().any(|l| l.contains("tenant_fp=\"other\"")));
    assert!(!text.contains("raw-tenant"), "no raw tenant id in metrics");

    store.checkpoint().unwrap();
    store.evict_tenant("raw-tenant-one");
    store.evict_tenant("raw-tenant-two");
    metrics.record_tenant_resident(&store.tenant_measured_resident().labelled(1));
    let text = metrics.encode().unwrap();
    assert!(
        !text
            .lines()
            .any(|l| l.starts_with("allsource_core_tenant_resident_bytes{")),
        "evicted tenants leave no series"
    );
}
