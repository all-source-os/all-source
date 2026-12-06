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

fn storage_root(store: &EventStore) -> PathBuf {
    store
        .parquet_storage()
        .unwrap()
        .read()
        .storage_dir()
        .canonicalize()
        .unwrap()
}

/// A non-empty directory where the record goes, so the next record write fails.
fn block_record(tenant_dir: &Path) {
    let record = tenant_dir.join(record::RECORD_FILE_NAME);
    if record.is_file() {
        fs::remove_file(&record).unwrap();
    }
    fs::create_dir_all(record.join("blocker")).unwrap();
}

fn errors_metric(store: &EventStore, stage: &str) -> u64 {
    store
        .metrics()
        .read_model_trim()
        .errors_total
        .with_label_values(&[stage])
        .get()
}

#[test]
fn a_failed_tenant_is_counted_and_the_pass_moves_on() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_models(directory.path(), &["alice", "bob"]);
    block_record(&storage_root(&store).join("alice"));
    let before = errors_metric(&store, "tenant");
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
    assert_eq!(report.errors, BTreeMap::from([("tenant", 1)]), "{report:?}");
    assert_eq!(errors_metric(&store, "tenant") - before, 1);
    assert_eq!(report.rows_removed, 2, "bob is still trimmed: {report:?}");
}

#[test]
fn a_record_write_failure_after_the_renames_still_counts_them() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_models(directory.path(), &["alice"]);
    let root = storage_root(&store);
    let leader = || true;
    let report = run_pass(
        &root,
        &mut TrimPassState::default(),
        &PassOptions {
            deadline: soon(),
            is_leader: &leader,
            limits: TrimLimits::default(),
        },
        || (),
        |tenant: &str| block_record(&root.join(tenant)),
    )
    .unwrap();
    assert_eq!(report.errors, BTreeMap::from([("tenant", 1)]), "{report:?}");
    assert!(report.files_rewritten > 0, "{report:?}");
    assert_eq!(report.rows_removed, 2, "{report:?}");
}

#[test]
fn a_failed_rewrite_is_counted() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_models(directory.path(), &["alice"]);
    let root = storage_root(&store);
    // Removing the rewrite's temporary just before its rename fails the rename.
    let remove_pending = |tenant: &str| {
        for partition in fs::read_dir(root.join(tenant)).unwrap().flatten() {
            let Ok(entries) = fs::read_dir(partition.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with(".erasure-") {
                    fs::remove_file(entry.path()).unwrap();
                }
            }
        }
    };
    let leader = || true;
    let report = run_pass(
        &root,
        &mut TrimPassState::default(),
        &PassOptions {
            deadline: soon(),
            is_leader: &leader,
            limits: TrimLimits::default(),
        },
        || (),
        remove_pending,
    )
    .unwrap();
    assert_eq!(
        report.errors,
        BTreeMap::from([("rewrite", 1)]),
        "{report:?}"
    );
    assert_eq!(report.rows_removed, 0, "{report:?}");
}

#[test]
fn a_failed_pass_is_counted() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_models(directory.path(), &["alice"]);
    let root = storage_root(&store);
    let before = errors_metric(&store, "pass");
    fs::rename(&root, root.with_extension("moved")).unwrap();
    let leader = || true;
    let result = store.trim_read_models(
        &mut TrimPassState::default(),
        &PassOptions {
            deadline: soon(),
            is_leader: &leader,
            limits: TrimLimits::default(),
        },
    );
    fs::rename(root.with_extension("moved"), &root).unwrap();
    assert!(result.is_err());
    assert_eq!(errors_metric(&store, "pass") - before, 1);
}
