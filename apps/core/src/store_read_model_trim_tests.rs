use super::*;
use crate::{
    domain::entities::Event,
    infrastructure::persistence::{
        archive_repack::{MUTATION_GUARD_TESTS as SERIAL, archive_mutation_guard},
        storage_trim::TrimLimits,
        storage_trim_pass::{TenantResult, run_pass},
    },
    store::{EventStoreConfig, read_model::ModelCommit},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const TENANT: &str = "alice";

fn open(dir: &Path) -> EventStore {
    EventStore::with_config(EventStoreConfig::with_persistence(dir))
}

fn commit(store: &EventStore, revision: u64, reset: bool) {
    let checkpoint = store.tenant_feed(TENANT, None, 0).unwrap().head;
    store
        .commit_read_model(
            TENANT,
            "board",
            ModelCommit {
                expected_revision: revision,
                checkpoint,
                ready: true,
                reset,
                prune: false,
                changes: BTreeMap::from([(
                    format!("k/{revision}"),
                    Some(serde_json::json!(revision)),
                )]),
            },
        )
        .unwrap();
}

fn append(store: &EventStore, entity: &str) {
    store
        .ingest(
            &Event::from_strings(
                "item.changed".into(),
                entity.into(),
                TENANT.into(),
                serde_json::json!({"id": entity}),
                None,
            )
            .unwrap(),
        )
        .unwrap();
}

/// Each slice of revisions becomes its own archive file, beside one unrelated
/// event, so a tenant gets one small file per slice.
fn flushed(store: &EventStore, slices: &[(u64, u64)], reset: u64) {
    for (index, &(from, to)) in slices.iter().enumerate() {
        append(store, &format!("item-{index}"));
        for revision in from..to {
            commit(store, revision, revision == reset);
        }
        store.flush_storage().unwrap();
    }
}

fn entity() -> String {
    use sha2::{Digest, Sha256};
    let mut identity = Sha256::new();
    identity.update(TENANT.as_bytes());
    identity.update([0]);
    identity.update(b"board");
    format!("read-model:{:x}", identity.finalize())
}

fn root(store: &EventStore) -> PathBuf {
    store
        .parquet_storage()
        .unwrap()
        .read()
        .storage_dir()
        .to_path_buf()
}

/// The model as Core restores it from the archive alone.
fn restored(dir: &Path) -> (u64, BTreeMap<String, serde_json::Value>) {
    let mut config = EventStoreConfig::with_persistence(dir);
    config.read_only = true;
    let model = EventStore::with_config(config)
        .restore_read_model_entity(TENANT, &entity())
        .unwrap();
    (model.revision, model.rows)
}

/// Archived rows of the tenant: the model's versions, and every other row.
fn archived(dir: &Path) -> (Vec<u64>, u64) {
    use arrow::array::{Array, StringArray, UInt64Array};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let model = entity();
    let (mut versions, mut others) = (Vec::new(), 0);
    let mut stack = vec![dir.join(TENANT)];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path
                .extension()
                .is_none_or(|extension| extension != "parquet")
            {
                continue;
            }
            let reader =
                ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(&path).unwrap())
                    .unwrap()
                    .build()
                    .unwrap();
            for batch in reader {
                let batch = batch.unwrap();
                let entities = batch.column_by_name("entity_id").unwrap();
                let entities = entities.as_any().downcast_ref::<StringArray>().unwrap();
                let version = batch.column_by_name("version").unwrap();
                let version = version.as_any().downcast_ref::<UInt64Array>().unwrap();
                for row in 0..batch.num_rows() {
                    if entities.value(row) == model {
                        versions.push(version.value(row));
                    } else {
                        others += 1;
                    }
                }
            }
        }
    }
    versions.sort_unstable();
    (versions, others)
}

fn pending_temporaries(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.join(TENANT)];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                stack.push(path);
            } else if name.starts_with(".erasure-") && name.ends_with(".pending") {
                found.push(path);
            }
        }
    }
    found
}

fn options(leader: &dyn Fn() -> bool) -> PassOptions<'_> {
    PassOptions {
        deadline: Instant::now() + Duration::from_secs(60),
        is_leader: leader,
        limits: TrimLimits::default(),
    }
}

/// Runs on drop, so a listing guard can act after the listing and before the
/// index.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

#[test]
fn a_compaction_between_the_listing_and_the_index_skips_the_tenant_and_drops_nothing() {
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 2), (2, 4), (4, 5)], 2);
    let before = restored(dir.path());
    let (_, others_before) = archived(dir.path());
    let manager = store.compaction_manager().unwrap();
    let merged = Cell::new(0);
    let leader = || true;
    let report = run_pass(
        &root(&store),
        &mut TrimPassState::default(),
        &options(&leader),
        || OnDrop(|| merged.set(manager.compact().unwrap().files_compacted)),
        |tenant| store.begin_archive_rename(tenant),
    )
    .unwrap();
    assert!(
        merged.get() >= 3,
        "the compaction merged {} files",
        merged.get()
    );
    assert_eq!(
        report.tenants,
        vec![(TENANT.to_owned(), TenantResult::Skipped("file_changed"))]
    );
    assert_eq!(report.rows_removed, 0);
    assert_eq!(archived(dir.path()), (vec![1, 2, 3, 4, 5], others_before));
    assert_eq!(restored(dir.path()), before);

    let next = store
        .trim_read_models(&mut TrimPassState::default(), &options(&leader))
        .unwrap();
    assert_eq!(next.rows_removed, 2, "{next:?}");
    assert_eq!(archived(dir.path()), (vec![3, 4, 5], others_before));
    assert_eq!(restored(dir.path()), before);
}

#[test]
fn a_compaction_triggered_during_a_rewrite_waits_for_the_rewrite_unit() {
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 2), (2, 4), (4, 5)], 2);
    let before = restored(dir.path());
    let manager = store.compaction_manager().unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let trigger = RefCell::new(None);
    let leader = || true;
    let report = run_pass(
        &root(&store),
        &mut TrimPassState::default(),
        &options(&leader),
        || (),
        |tenant| {
            let manager = Arc::clone(&manager);
            let released_seen = Arc::clone(&released);
            *trigger.borrow_mut() = Some(std::thread::spawn(move || {
                let result = manager.compact();
                (result, released_seen.load(Ordering::SeqCst))
            }));
            std::thread::sleep(Duration::from_millis(200));
            let released = Arc::clone(&released);
            (
                store.begin_archive_rename(tenant),
                OnDrop(move || released.store(true, Ordering::SeqCst)),
            )
        },
    )
    .unwrap();
    assert_eq!(report.rows_removed, 2, "{report:?}");
    let (compacted, waited) = trigger.into_inner().unwrap().join().unwrap();
    compacted.unwrap();
    assert!(
        waited,
        "the triggered compaction ran before the rewrite unit released"
    );
    assert_eq!(restored(dir.path()), before);

    let next = store
        .trim_read_models(&mut TrimPassState::default(), &options(&leader))
        .unwrap();
    assert!(next.refused.is_empty(), "{next:?}");
    assert!(
        matches!(
            next.tenants[0].1,
            TenantResult::Indexed { settled: true, .. }
        ),
        "{next:?}"
    );
    assert_eq!(archived(dir.path()).0, vec![3, 4, 5]);
}

#[test]
fn a_guard_taken_after_the_listing_skips_the_rewrite_busy_and_the_next_pass_completes() {
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 2), (2, 4)], 2);
    let (release, wait_for_release) = mpsc::channel::<()>();
    let wait_for_release = RefCell::new(Some(wait_for_release));
    let holder = RefCell::new(None);
    let leader = || true;
    let report = run_pass(
        &root(&store),
        &mut TrimPassState::default(),
        &options(&leader),
        || {
            OnDrop(|| {
                let Some(wait) = wait_for_release.borrow_mut().take() else {
                    return;
                };
                let (held, is_held) = mpsc::channel();
                *holder.borrow_mut() = Some(std::thread::spawn(move || {
                    let _guard = archive_mutation_guard(None).unwrap();
                    held.send(()).unwrap();
                    let _ = wait.recv();
                }));
                is_held.recv().unwrap();
            })
        },
        |tenant| store.begin_archive_rename(tenant),
    )
    .unwrap();
    release.send(()).unwrap();
    holder.into_inner().unwrap().join().unwrap();
    assert_eq!(report.skipped.get("busy"), Some(&1), "{report:?}");
    assert_eq!(
        report.tenants,
        vec![(
            TENANT.to_owned(),
            TenantResult::Indexed {
                files_rewritten: 0,
                rows_removed: 0,
                settled: false
            }
        )]
    );
    assert_eq!(archived(dir.path()).0, vec![1, 2, 3, 4]);

    let next = store
        .trim_read_models(&mut TrimPassState::default(), &options(&leader))
        .unwrap();
    assert_eq!(next.rows_removed, 2, "{next:?}");
    assert_eq!(archived(dir.path()).0, vec![3, 4]);
}

#[test]
fn a_crash_after_one_of_two_rewrites_is_completed_by_the_next_pass() {
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 2), (2, 4), (4, 6)], 4);
    let before = restored(dir.path());
    let renames = Cell::new(0);
    let leader = || true;
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_pass(
            &root(&store),
            &mut TrimPassState::default(),
            &options(&leader),
            || (),
            |tenant| {
                renames.set(renames.get() + 1);
                assert!(renames.get() < 2, "crash before the second rename");
                store.begin_archive_rename(tenant)
            },
        )
    }));
    assert!(crashed.is_err());
    let (versions, _) = archived(dir.path());
    assert_eq!(
        versions.len(),
        4,
        "one of the two files was rewritten: {versions:?}"
    );
    assert!(versions.ends_with(&[5, 6]), "{versions:?}");
    assert_eq!(pending_temporaries(dir.path()).len(), 1);
    assert_eq!(restored(dir.path()), before);

    let next = store
        .trim_read_models(&mut TrimPassState::default(), &options(&leader))
        .unwrap();
    assert_eq!(next.rows_removed, 2, "{next:?}");
    assert!(next.refused.is_empty(), "{next:?}");
    assert!(pending_temporaries(dir.path()).is_empty());
    assert_eq!(archived(dir.path()).0, vec![5, 6]);
    assert_eq!(restored(dir.path()), before);
}

fn only_archive_file(dir: &Path) -> PathBuf {
    let mut files = Vec::new();
    let mut stack = vec![dir.join(TENANT)];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "parquet")
            {
                files.push(path);
            }
        }
    }
    assert_eq!(files.len(), 1, "{files:?}");
    files.remove(0)
}

/// The backup a repack keeps, named from its receipt `<source>.repair.<id>.json`.
fn repack_backup(source: &Path, receipt: &Path) -> PathBuf {
    let source_name = source.file_name().unwrap().to_string_lossy().into_owned();
    let receipt_name = receipt.file_name().unwrap().to_string_lossy().into_owned();
    let id = receipt_name
        .strip_prefix(&format!("{source_name}.repair."))
        .and_then(|rest| rest.strip_suffix(".json"))
        .unwrap();
    source.with_file_name(format!("{source_name}.original.{id}"))
}

#[test]
fn a_completed_repack_output_is_trimmed_and_its_rollback_then_refuses() {
    use crate::infrastructure::persistence::archive_repack::{
        repack_archive_file_with_limit, rollback_archive_repack,
    };
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 4)], 2);
    let before = restored(dir.path());
    let source = only_archive_file(dir.path());
    let limit = std::fs::metadata(&source).unwrap().len() - 1;
    let receipt = repack_archive_file_with_limit(&source, limit).unwrap();
    assert!(
        !source.exists(),
        "a completed repack moves its source to the backup"
    );

    let leader = || true;
    let report = store
        .trim_read_models(&mut TrimPassState::default(), &options(&leader))
        .unwrap();
    assert_eq!(report.rows_removed, 2, "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(archived(dir.path()).0, vec![3, 4]);
    assert_eq!(restored(dir.path()), before);

    let refused = rollback_archive_repack(&receipt).unwrap_err().to_string();
    assert!(
        refused.contains("replacement fingerprint differs"),
        "{refused}"
    );
}

#[test]
fn a_pending_repack_is_left_unreachable_and_trimmed_after_it_resumes() {
    use crate::infrastructure::persistence::archive_repack::repack_archive_file_with_limit;
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 4)], 2);
    let before = restored(dir.path());
    let source = only_archive_file(dir.path());
    let limit = std::fs::metadata(&source).unwrap().len() - 1;
    let receipt = repack_archive_file_with_limit(&source, limit).unwrap();
    // The state a repack leaves when it stops after writing its outputs and
    // receipt but before moving the source: the receipt is pending while its
    // source exists.
    std::fs::rename(repack_backup(&source, &receipt), &source).unwrap();

    let leader = || true;
    let mut state = TrimPassState::default();
    let pending = store
        .trim_read_models(&mut state, &options(&leader))
        .unwrap();
    assert_eq!(pending.rows_removed, 0, "{pending:?}");
    assert!(
        pending
            .skipped
            .get("pending_repack")
            .is_some_and(|count| *count >= 1),
        "{pending:?}"
    );
    assert!(source.exists());
    assert_eq!(restored(dir.path()), before);

    repack_archive_file_with_limit(&source, limit).unwrap();
    assert!(
        !source.exists(),
        "the sweep's repack resumed and moved the source"
    );
    let resumed = store
        .trim_read_models(&mut state, &options(&leader))
        .unwrap();
    assert_eq!(resumed.rows_removed, 2, "{resumed:?}");
    assert_eq!(archived(dir.path()).0, vec![3, 4]);
    assert_eq!(restored(dir.path()), before);
}

fn leader() -> crate::infrastructure::web::api_v1::AtomicNodeRole {
    crate::infrastructure::web::api_v1::AtomicNodeRole::new(
        crate::infrastructure::web::api_v1::NodeRole::Leader,
    )
}

#[test]
fn a_tick_trims_the_files_its_sweep_left() {
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    flushed(&store, &[(0, 2), (2, 4), (4, 5)], 2);
    let before = restored(dir.path());
    let manager = store.compaction_manager().unwrap();
    let role = leader();
    let mut state = TrimPassState::default();

    let (sweep, trim) = store.compaction_tick(&manager, Some((&role, &mut state)));
    assert!(sweep.unwrap().unwrap().files_compacted >= 3);
    let trim = trim.unwrap().unwrap();
    assert_eq!(trim.rows_removed, 2, "{trim:?}");
    assert!(trim.skipped.is_empty(), "{trim:?}");

    let (_, next) = store.compaction_tick(&manager, Some((&role, &mut state)));
    let next = next.unwrap().unwrap();
    assert_eq!(
        next.tenants,
        vec![(TENANT.to_owned(), TenantResult::Skipped("unchanged"))],
        "the first tick's trim recorded the files its sweep left"
    );
    assert_eq!(restored(dir.path()), before);
}

#[test]
fn three_ticks_on_an_active_tenant_complete_the_trim_without_busy_skips() {
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let manager = store.compaction_manager().unwrap();
    let role = leader();
    let mut state = TrimPassState::default();
    let mut next_revision = 0;
    for tick in 0..3u64 {
        let reset = next_revision + 1;
        for slice in 0..3 {
            append(&store, &format!("item-{tick}-{slice}"));
            commit(&store, next_revision, next_revision == reset);
            next_revision += 1;
            store.flush_storage().unwrap();
        }
        let (_, trim) = store.compaction_tick(&manager, Some((&role, &mut state)));
        let trim = trim.unwrap().unwrap();
        assert!(!trim.skipped.contains_key("busy"), "tick {tick}: {trim:?}");
        assert!(
            !trim.skipped.contains_key("file_changed"),
            "tick {tick}: {trim:?}"
        );
        assert!(trim.refused.is_empty(), "tick {tick}: {trim:?}");
    }
    let newest_reset_version = next_revision - 1;
    assert!(
        archived(dir.path())
            .0
            .iter()
            .all(|version| *version >= newest_reset_version),
        "{:?}",
        archived(dir.path()).0
    );
}

#[tokio::test]
async fn the_compaction_ticker_delays_after_a_late_tick() {
    let ticker = EventStore::compaction_ticker(Duration::from_secs(60));
    assert_eq!(
        ticker.missed_tick_behavior(),
        tokio::time::MissedTickBehavior::Delay
    );
}

/// The strict slot is the web layer's archive-work semaphore, which the trim
/// has no path to; this shows the strict read itself is served unchanged while
/// a rewrite unit holds its guards.
#[test]
fn a_strict_retained_query_during_a_rewrite_is_served_as_without_the_pass() {
    use crate::store::ReadScope;
    let _serial = SERIAL.lock();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open(dir.path()));
    flushed(&store, &[(0, 2), (2, 4)], 2);
    let query = |store: &EventStore| {
        store
            .query_retained_entity(TENANT, "item-0", 100, &ReadScope::unrestricted())
            .map(|(events, total)| {
                (
                    events.into_iter().map(|event| event.id).collect::<Vec<_>>(),
                    total,
                )
            })
            .map_err(|error| error.to_string())
    };
    let before = query(&store).unwrap();
    let during = RefCell::new(None);
    let storage = Arc::clone(store.parquet_storage().unwrap());
    let leader = || true;
    let report = run_pass(
        &root(&store),
        &mut TrimPassState::default(),
        &options(&leader),
        || storage.read(),
        |tenant| {
            let reader = Arc::clone(&store);
            let (sent, received) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = sent.send(query(&reader));
            });
            *during.borrow_mut() = Some(received.recv_timeout(Duration::from_secs(10)));
            store.begin_archive_rename(tenant)
        },
    )
    .unwrap();
    assert_eq!(report.rows_removed, 2, "{report:?}");
    let during = during.into_inner().expect("the rewrite unit ran");
    assert_eq!(
        during.expect("the strict query returned while the rewrite unit held its guards"),
        Ok(before)
    );
}
