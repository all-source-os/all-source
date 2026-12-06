use super::*;
use crate::{
    infrastructure::persistence::archive_repack::{
        MUTATION_GUARD_TESTS as SERIAL, archive_mutation_guard, mutation_guard_for_test,
    },
    store::{EventStore, EventStoreConfig, read_model::ModelCommit},
};
use std::{cell::Cell, collections::BTreeMap, time::Duration};

fn store_with_models(dir: &Path, tenants: &[&str]) -> EventStore {
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir));
    for tenant in tenants {
        for revision in 0..4 {
            let checkpoint = store.tenant_feed(tenant, None, 0).unwrap().head;
            store
                .commit_read_model(
                    tenant,
                    "board",
                    ModelCommit {
                        expected_revision: revision,
                        checkpoint,
                        ready: true,
                        reset: revision == 2,
                        prune: false,
                        changes: BTreeMap::from([(
                            format!("k/{revision}"),
                            Some(serde_json::json!(revision)),
                        )]),
                    },
                )
                .unwrap();
        }
    }
    store.flush_storage().unwrap();
    store
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

#[test]
fn the_mutation_guard_is_free_before_each_tenant() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_models(directory.path(), &["alice", "bob"]);
    let visits = Cell::new(0);
    let held_between = Cell::new(false);
    // Waits, so another module's test holding the guard briefly is not read as
    // the pass holding it; the pass runs on this thread, so a guard it held
    // would time this wait out.
    let leader = || {
        visits.set(visits.get() + 1);
        if archive_mutation_guard(Some(Instant::now() + Duration::from_secs(5))).is_none() {
            held_between.set(true);
        }
        true
    };
    let report = store
        .trim_read_models(
            &mut TrimPassState::default(),
            &PassOptions {
                deadline: soon(),
                is_leader: &leader,
                limits: TrimLimits::default(),
            },
        )
        .unwrap();
    assert_eq!(visits.get(), 2);
    assert!(!held_between.get());
    assert_eq!(report.rows_removed, 4, "{report:?}");
}

#[test]
fn a_mutation_guard_held_at_tenant_start_skips_the_tenant_busy() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_models(directory.path(), &["alice"]);
    let held = mutation_guard_for_test();
    let leader = || true;
    let report = store
        .trim_read_models(
            &mut TrimPassState::default(),
            &PassOptions {
                deadline: soon(),
                is_leader: &leader,
                limits: TrimLimits::default(),
            },
        )
        .unwrap();
    drop(held);
    assert_eq!(
        report.tenants,
        vec![("alice".to_owned(), TenantResult::Skipped("busy"))]
    );
    assert_eq!(report.skipped, BTreeMap::from([("busy", 1)]));
}
