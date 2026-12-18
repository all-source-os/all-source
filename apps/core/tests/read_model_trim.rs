#![cfg(feature = "server")]

use allsource_core::{
    domain::entities::Event,
    infrastructure::persistence::{
        LocalFsArchive,
        storage_trim::TrimLimits,
        storage_trim_pass::{PassOptions, PassReport, TenantResult, TrimPassState},
        storage_trim_record::RECORD_FILE_NAME,
    },
    store::{
        EventStore, EventStoreConfig,
        feed::{FeedCursor, MODEL_EVENT},
        read_model::ModelCommit,
    },
};
use arrow::array::{Array, StringArray, UInt64Array};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// Every pass takes the process-wide archive mutation guard, so passes in
/// parallel tests would see each other as `busy`.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn open(dir: &Path) -> EventStore {
    EventStore::with_config(EventStoreConfig::with_persistence(dir))
}

fn head(store: &EventStore, tenant: &str) -> FeedCursor {
    store.tenant_feed(tenant, None, 0).unwrap().head
}

fn commit(store: &EventStore, tenant: &str, name: &str, revision: u64, reset: bool) -> u64 {
    let key = format!("k/{revision}");
    store
        .commit_read_model(
            tenant,
            name,
            ModelCommit {
                expected_revision: revision,
                checkpoint: head(store, tenant),
                ready: true,
                reset,
                prune: false,
                changes: BTreeMap::from([(key.clone(), Some(json!(key)))]),
            },
        )
        .unwrap()
}

/// The next commit after a restart. A restart starts a new feed epoch, so the
/// consumer rebuilds with a reset at the restored revision.
fn commit_after_restart(store: &EventStore, tenant: &str, name: &str, revision: u64) -> u64 {
    store
        .commit_read_model(
            tenant,
            name,
            ModelCommit {
                expected_revision: revision,
                checkpoint: head(store, tenant),
                ready: true,
                reset: true,
                prune: false,
                changes: BTreeMap::from([("after".to_owned(), Some(json!("restart")))]),
            },
        )
        .unwrap()
}

/// Commits revisions `from..to` of `name`, the ones in `resets` as resets.
fn journal(store: &EventStore, tenant: &str, name: &str, from: u64, to: u64, resets: &[u64]) {
    for revision in from..to {
        commit(store, tenant, name, revision, resets.contains(&revision));
    }
}

fn append(store: &EventStore, tenant: &str, entity: &str) {
    store
        .ingest(
            &Event::from_strings(
                "item.changed".into(),
                entity.into(),
                tenant.into(),
                json!({"id": entity}),
                None,
            )
            .unwrap(),
        )
        .unwrap();
}

fn model_entity(tenant: &str, name: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut identity = Sha256::new();
    identity.update(tenant.as_bytes());
    identity.update([0]);
    identity.update(name.as_bytes());
    format!("read-model:{:x}", identity.finalize())
}

fn planted(expected_revision: u64, reset: bool) -> Value {
    serde_json::to_value(ModelCommit {
        expected_revision,
        checkpoint: FeedCursor::default(),
        ready: true,
        reset,
        prune: false,
        changes: BTreeMap::from([(
            format!("k/{expected_revision}"),
            Some(json!(expected_revision)),
        )]),
    })
    .unwrap()
}

/// Writes `payloads` as `name`'s journal, versions 1..=n, straight into the
/// archive: no ingest path accepts a commit outside the commit API, and the
/// journal must hold what that API refuses.
fn plant(dir: &Path, tenant: &str, name: &str, payloads: &[Value]) {
    let journal: Vec<Event> = payloads
        .iter()
        .zip(1..)
        .map(|(payload, version)| {
            Event::reconstruct_from_strings(
                uuid::Uuid::new_v4(),
                MODEL_EVENT.into(),
                model_entity(tenant, name),
                tenant.into(),
                payload.clone(),
                chrono::Utc::now(),
                None,
                version,
            )
        })
        .collect();
    allsource_core::infrastructure::persistence::ParquetStorage::open_existing(dir)
        .unwrap()
        .write_atomic_parquet(
            tenant,
            &format!("planted-{}", uuid::Uuid::new_v4()),
            &journal,
        )
        .unwrap();
}

fn options(is_leader: &dyn Fn() -> bool, deadline: Instant) -> PassOptions<'_> {
    PassOptions {
        deadline,
        is_leader,
        limits: TrimLimits::default(),
    }
}

fn pass(store: &EventStore, state: &mut TrimPassState) -> PassReport {
    let leader = || true;
    store
        .trim_read_models(
            state,
            &options(&leader, Instant::now() + Duration::from_secs(60)),
        )
        .unwrap()
}

fn rows(store: &EventStore, tenant: &str, name: &str) -> (u64, BTreeMap<String, Value>) {
    let page = store
        .read_model_page(tenant, name, "", None, 500, None)
        .unwrap();
    (page.revision, page.rows)
}

fn parquet_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "parquet") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// The versions of `entity`'s archived rows, every copy, sorted.
fn archived_versions(dir: &Path, tenant: &str, entity: &str) -> Vec<u64> {
    let mut versions = Vec::new();
    for file in parquet_files(&dir.join(tenant)) {
        let reader = ParquetRecordBatchReaderBuilder::try_new(fs::File::open(&file).unwrap())
            .unwrap()
            .build()
            .unwrap();
        for batch in reader {
            let batch = batch.unwrap();
            let entities = batch
                .column_by_name("entity_id")
                .unwrap()
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .clone();
            let version = batch
                .column_by_name("version")
                .unwrap()
                .as_any()
                .downcast_ref::<UInt64Array>()
                .unwrap()
                .clone();
            for row in 0..batch.num_rows() {
                if !entities.is_null(row) && entities.value(row) == entity {
                    versions.push(version.value(row));
                }
            }
        }
    }
    versions.sort_unstable();
    versions
}

fn partition(dir: &Path, tenant: &str) -> PathBuf {
    let file = parquet_files(&dir.join(tenant)).remove(0);
    file.parent().unwrap().to_path_buf()
}

#[test]
fn a_pass_drops_commits_below_the_newest_reset_and_restore_is_unchanged() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let before;
    {
        let store = open(dir.path());
        journal(&store, "alice", "board", 0, 6, &[3]);
        store.flush_storage().unwrap();
        before = rows(&store, "alice", "board");
        let report = pass(&store, &mut TrimPassState::default());
        assert_eq!(report.rows_removed, 3, "{report:?}");
        assert_eq!(report.files_rewritten, 1, "{report:?}");
        assert!(report.refused.is_empty(), "{report:?}");
    }
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "board")),
        vec![4, 5, 6]
    );
    let store = open(dir.path());
    assert_eq!(rows(&store, "alice", "board"), before);
    assert_eq!(commit_after_restart(&store, "alice", "board", 6), 7);
}

#[test]
fn a_pass_after_a_trimming_pass_skips_the_unchanged_tenant() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let mut state = TrimPassState::default();
    pass(&store, &mut state);
    let second = pass(&store, &mut state);
    assert_eq!(
        second.tenants,
        vec![("alice".to_owned(), TenantResult::Skipped("unchanged"))]
    );
    assert_eq!(second.rows_removed, 0);
}

#[test]
fn a_new_reset_between_passes_trims_to_it() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let entity = model_entity("alice", "board");
    let mut state = TrimPassState::default();
    journal(&store, "alice", "board", 0, 3, &[1]);
    store.flush_storage().unwrap();
    pass(&store, &mut state);
    assert_eq!(archived_versions(dir.path(), "alice", &entity), vec![2, 3]);
    journal(&store, "alice", "board", 3, 6, &[4]);
    store.flush_storage().unwrap();
    pass(&store, &mut state);
    assert_eq!(archived_versions(dir.path(), "alice", &entity), vec![5, 6]);
}

#[test]
fn two_models_with_candidates_in_one_file_are_trimmed_by_one_rewrite() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 3, &[2]);
    journal(&store, "alice", "queue", 0, 4, &[1]);
    store.flush_storage().unwrap();
    let report = pass(&store, &mut TrimPassState::default());
    assert_eq!(report.files_rewritten, 1, "{report:?}");
    assert_eq!(report.rows_removed, 3, "{report:?}");
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "board")),
        vec![3]
    );
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "queue")),
        vec![2, 3, 4]
    );
}

#[test]
fn a_model_without_an_archived_reset_has_no_candidates_and_is_settled() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 3, &[]);
    store.flush_storage().unwrap();
    let report = pass(&store, &mut TrimPassState::default());
    assert_eq!(
        report.tenants,
        vec![(
            "alice".to_owned(),
            TenantResult::Indexed {
                files_rewritten: 0,
                rows_removed: 0,
                settled: true
            }
        )]
    );
}

#[test]
fn a_gap_after_the_reset_is_refused_once_and_nothing_is_dropped() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    plant(
        dir.path(),
        "alice",
        "board",
        &[planted(0, false), planted(1, true), planted(3, false)],
    );
    store.flush_storage().unwrap();
    let mut state = TrimPassState::default();
    let first = pass(&store, &mut state);
    assert_eq!(
        first.refused,
        BTreeMap::from([("broken_continuity", 1)]),
        "{first:?}"
    );
    assert_eq!(first.rows_removed, 0);
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "board")),
        vec![1, 2, 3]
    );
    let second = pass(&store, &mut state);
    assert!(second.refused.is_empty(), "{second:?}");
}

#[test]
fn a_version_that_skips_at_the_reset_is_refused_version_mismatch() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    plant(
        dir.path(),
        "alice",
        "board",
        &[planted(0, false), planted(5, true), planted(6, false)],
    );
    store.flush_storage().unwrap();
    let report = pass(&store, &mut TrimPassState::default());
    assert_eq!(
        report.refused,
        BTreeMap::from([("version_mismatch", 1)]),
        "{report:?}"
    );
}

#[test]
fn a_follower_never_starts_a_pass() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let follower = || false;
    let report = store
        .trim_read_models(
            &mut TrimPassState::default(),
            &options(&follower, Instant::now() + Duration::from_secs(60)),
        )
        .unwrap();
    assert!(report.stopped_not_leader);
    assert!(report.tenants.is_empty());
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "board")),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn a_cold_tier_store_trims_nothing() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let cold = tempfile::tempdir().unwrap();
    let mut config = EventStoreConfig::with_persistence(dir.path());
    config.compaction_config.archive = Some(Arc::new(LocalFsArchive::new(cold.path()).unwrap()));
    let store = EventStore::with_config(config);
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let report = pass(&store, &mut TrimPassState::default());
    assert_eq!(report.skipped, BTreeMap::from([("cold_tier", 1)]));
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "board")),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn a_tenant_whose_manifest_holds_no_model_is_skipped_before_listing() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    append(&store, "bob", "order-1");
    store.flush_storage().unwrap();
    let report = pass(&store, &mut TrimPassState::default());
    assert_eq!(
        report.tenants,
        vec![("bob".to_owned(), TenantResult::Skipped("no_model"))]
    );
    assert_eq!(report.skipped, BTreeMap::from([("no_model", 1)]));
}

#[test]
fn a_publishing_marker_skips_the_tenant_until_it_is_gone() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let marker = partition(dir.path(), "alice").join(".archive-output.abc.pending");
    fs::write(&marker, b"{}").unwrap();
    let mut state = TrimPassState::default();
    let blocked = pass(&store, &mut state);
    assert_eq!(blocked.skipped, BTreeMap::from([("publishing", 1)]));
    assert_eq!(blocked.rows_removed, 0);
    fs::remove_file(&marker).unwrap();
    assert_eq!(pass(&store, &mut state).rows_removed, 2);
}

/// The listing starts after the pass deadline. A publishing marker makes any
/// listing that runs report `publishing`, so `deadline` shows it never ran.
#[test]
fn a_listing_that_starts_after_the_pass_deadline_does_not_outlive_it() {
    use allsource_core::infrastructure::persistence::storage_trim_pass::run_pass;
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    fs::write(
        partition(dir.path(), "alice").join(".archive-output.abc.pending"),
        b"{}",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_millis(200);
    let leader = || true;
    let report = run_pass(
        dir.path(),
        &mut TrimPassState::default(),
        &options(&leader, deadline),
        || std::thread::sleep(deadline.saturating_duration_since(Instant::now())),
        |_| (),
    )
    .unwrap();
    assert_eq!(
        report.tenants,
        vec![("alice".to_owned(), TenantResult::Skipped("deadline"))],
        "{report:?}"
    );
}

#[test]
fn a_crashed_rewrite_temporary_is_removed_at_tenant_start() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 3, &[]);
    store.flush_storage().unwrap();
    let partition = partition(dir.path(), "alice");
    let id = uuid::Uuid::new_v4();
    let crashed = partition.join(format!(".erasure-{id}.pending"));
    let offline = partition.join(format!(".erasure-meta-{id}.pending"));
    let record_temporary = dir
        .path()
        .join("alice")
        .join(format!("{RECORD_FILE_NAME}.{id}.tmp"));
    for path in [&crashed, &offline, &record_temporary] {
        fs::write(path, b"x").unwrap();
    }
    pass(&store, &mut TrimPassState::default());
    assert!(!crashed.exists());
    assert!(!record_temporary.exists());
    assert!(offline.exists());
}

#[test]
fn a_deleted_or_unparseable_record_costs_a_full_index_and_no_refusal() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let mut state = TrimPassState::default();
    pass(&store, &mut state);
    let record = dir.path().join("alice").join(RECORD_FILE_NAME);
    fs::remove_file(&record).unwrap();
    let after_delete = pass(&store, &mut state);
    assert!(matches!(
        after_delete.tenants[0].1,
        TenantResult::Indexed { settled: true, .. }
    ));
    assert!(after_delete.refused.is_empty());
    fs::write(&record, b"{not json").unwrap();
    let after_garbage = pass(&store, &mut state);
    assert!(matches!(
        after_garbage.tenants[0].1,
        TenantResult::Indexed { settled: true, .. }
    ));
    assert!(after_garbage.refused.is_empty());
}

#[test]
fn the_feed_returns_the_same_event_at_the_same_position_after_a_trim() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    append(&store, "alice", "one");
    journal(&store, "alice", "board", 0, 4, &[2]);
    let cursor = head(&store, "alice");
    append(&store, "alice", "two");
    store.flush_storage().unwrap();
    let before = store.tenant_feed("alice", Some(cursor), 100).unwrap();
    assert_eq!(pass(&store, &mut TrimPassState::default()).rows_removed, 2);
    let after = store.tenant_feed("alice", Some(cursor), 100).unwrap();
    assert_eq!(after.events.len(), 1);
    assert_eq!(after.events[0].entity_id, before.events[0].entity_id);
    assert_eq!(after.head, before.head);
}

#[test]
fn a_file_whose_rows_are_all_candidates_stays_readable_and_compactable() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    {
        let store = open(dir.path());
        journal(&store, "alice", "board", 0, 2, &[]);
        store.flush_storage().unwrap();
        journal(&store, "alice", "board", 2, 4, &[2]);
        store.flush_storage().unwrap();
        let report = pass(&store, &mut TrimPassState::default());
        assert_eq!(report.rows_removed, 2, "{report:?}");
    }
    let store = open(dir.path());
    assert_eq!(rows(&store, "alice", "board").0, 4);
    store
        .compaction_manager()
        .expect("persistent stores compact")
        .compact()
        .unwrap();
    assert_eq!(commit_after_restart(&store, "alice", "board", 4), 5);
}

#[test]
fn a_follower_bootstrapped_from_a_trimmed_leader_restores_the_same_model() {
    let _serial = serial();
    let leader = tempfile::tempdir().unwrap();
    let before;
    {
        let store = open(leader.path());
        journal(&store, "alice", "board", 0, 5, &[3]);
        store.flush_storage().unwrap();
        before = rows(&store, "alice", "board");
        pass(&store, &mut TrimPassState::default());
    }
    let follower = tempfile::tempdir().unwrap();
    for file in parquet_files(leader.path()) {
        let target = follower
            .path()
            .join(file.strip_prefix(leader.path()).unwrap());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&file, &target).unwrap();
    }
    let store = open(follower.path());
    assert_eq!(rows(&store, "alice", "board"), before);
    assert_eq!(commit_after_restart(&store, "alice", "board", 5), 6);
}

#[test]
fn a_tenant_that_runs_out_of_time_after_leading_is_skipped_and_passed() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    journal(&store, "bob", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let deadline = Instant::now() + Duration::from_millis(200);
    let late_leader = || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        true
    };
    let mut state = TrimPassState::default();
    let report = store
        .trim_read_models(&mut state, &options(&late_leader, deadline))
        .unwrap();
    assert_eq!(
        report.skipped,
        BTreeMap::from([("deadline", 1)]),
        "{report:?}"
    );
    assert_eq!(state.cursor.as_deref(), Some("bob"));
}

#[test]
fn a_pass_out_of_time_before_a_tenant_leaves_the_cursor_on_it() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    journal(&store, "bob", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let leader = || true;
    let mut state = TrimPassState::default();
    let report = store
        .trim_read_models(&mut state, &options(&leader, Instant::now()))
        .unwrap();
    assert!(report.tenants.is_empty(), "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(state.cursor.as_deref(), Some("alice"));
    let next = pass(&store, &mut state);
    assert_eq!(next.rows_removed, 4, "{next:?}");
}

#[test]
fn commits_arriving_after_the_index_are_never_dropped() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    pass(&store, &mut TrimPassState::default());
    journal(&store, "alice", "board", 4, 6, &[]);
    store.flush_storage().unwrap();
    pass(&store, &mut TrimPassState::default());
    assert_eq!(
        archived_versions(dir.path(), "alice", &model_entity("alice", "board")),
        vec![3, 4, 5, 6]
    );
}

/// `/internal/promote` exists only with `replication`, which the enterprise
/// image builds and `cargo test -p allsource-core` does not.
#[cfg(feature = "replication")]
#[test]
fn a_follower_promoted_through_the_api_trims_from_the_next_tick() {
    let _serial = serial();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(promoted_follower_trims_from_the_next_tick());
}

#[cfg(feature = "replication")]
async fn promoted_follower_trims_from_the_next_tick() {
    use allsource_core::{
        AuthManager, RateLimiter, Role,
        api_v1::{AtomicNodeRole, NodeRole},
        infrastructure::{
            di::ContainerBuilder, repositories::InMemoryTenantRepository,
            web::api_v1::build_v1_router_with_role,
        },
        rate_limit::RateLimitConfig,
    };
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open(dir.path()));
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let entity = model_entity("alice", "board");

    let role = AtomicNodeRole::new(NodeRole::Follower);
    let auth = Arc::new(AuthManager::default());
    let (_, key) = auth.create_api_key("operator".into(), "alice".into(), Role::Admin, None);
    let app = build_v1_router_with_role(
        Arc::clone(&store),
        Arc::clone(&auth),
        Arc::new(InMemoryTenantRepository::new()),
        Arc::new(RateLimiter::new(RateLimitConfig::dev_mode())),
        ContainerBuilder::new()
            .with_in_memory_repositories()
            .build(),
        role.clone(),
        None,
        None,
        0,
        None,
        None,
    )
    .await;

    let mut state = TrimPassState::default();
    let as_follower = store.trim_read_models_on_tick(&role, &mut state).unwrap();
    assert!(as_follower.stopped_not_leader, "{as_follower:?}");
    assert_eq!(
        archived_versions(dir.path(), "alice", &entity),
        vec![1, 2, 3, 4]
    );

    let promoted = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/promote")
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(promoted.status().is_success(), "{}", promoted.status());

    let as_leader = store.trim_read_models_on_tick(&role, &mut state).unwrap();
    assert_eq!(as_leader.rows_removed, 2, "{as_leader:?}");
    assert_eq!(archived_versions(dir.path(), "alice", &entity), vec![3, 4]);
}

/// The model as Core restores it from the archive alone, on a fresh
/// read-only store.
fn restored(storage: &Path) -> (u64, BTreeMap<String, Value>) {
    let mut config = EventStoreConfig::with_persistence(storage);
    config.read_only = true;
    let model = EventStore::with_config(config)
        .restore_read_model_entity("alice", &model_entity("alice", "board"))
        .unwrap();
    (model.revision, model.rows)
}

#[test]
fn trimmed_commits_reflushed_from_the_wal_on_boot_are_trimmed_by_the_next_pass() {
    use allsource_core::infrastructure::persistence::{CompactionConfig, WALConfig};
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("storage");
    let open_with_wal = || {
        EventStore::with_config(EventStoreConfig::production(
            &storage,
            dir.path().join("wal"),
            WALConfig::default(),
            CompactionConfig::default(),
        ))
    };
    let entity = model_entity("alice", "board");
    let before;
    {
        let store = open_with_wal();
        journal(&store, "alice", "board", 0, 4, &[2]);
        store.flush_storage().unwrap();
        before = restored(&storage);
        assert_eq!(pass(&store, &mut TrimPassState::default()).rows_removed, 2);
        assert_eq!(archived_versions(&storage, "alice", &entity), vec![3, 4]);
    }
    let store = open_with_wal();
    store.flush_storage().unwrap();
    let reflushed = archived_versions(&storage, "alice", &entity);
    assert!(
        reflushed.contains(&1) && reflushed.contains(&2),
        "the WAL replay re-flushes the trimmed commits: {reflushed:?}"
    );
    assert_eq!(restored(&storage), before);

    let next = pass(&store, &mut TrimPassState::default());
    assert!(next.refused.is_empty(), "{next:?}");
    let after = archived_versions(&storage, "alice", &entity);
    assert!(after.iter().all(|version| *version >= 3), "{after:?}");
    assert!(after.contains(&3) && after.contains(&4), "{after:?}");
    assert_eq!(restored(&storage), before);
}

#[test]
fn candidates_a_compaction_merges_into_a_new_file_are_trimmed_by_the_next_pass() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let entity = model_entity("alice", "board");
    let mut state = TrimPassState::default();
    journal(&store, "alice", "board", 0, 3, &[1]);
    store.flush_storage().unwrap();
    assert_eq!(pass(&store, &mut state).rows_removed, 1);
    assert_eq!(archived_versions(dir.path(), "alice", &entity), vec![2, 3]);

    for (from, to) in [(3, 5), (5, 7), (7, 9)] {
        append(&store, "alice", &format!("item-{from}"));
        journal(&store, "alice", "board", from, to, &[6]);
        store.flush_storage().unwrap();
    }
    let before = restored(dir.path());
    let merged = store
        .compaction_manager()
        .expect("persistent stores compact")
        .compact()
        .unwrap();
    assert!(merged.files_compacted >= 3, "{merged:?}");

    let next = pass(&store, &mut state);
    assert_eq!(next.rows_removed, 5, "{next:?}");
    assert!(next.refused.is_empty(), "{next:?}");
    assert_eq!(
        archived_versions(dir.path(), "alice", &entity),
        vec![7, 8, 9]
    );
    assert_eq!(restored(dir.path()), before);
}

static FREE_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn free_bytes(_: &Path) -> std::io::Result<u64> {
    Ok(FREE_BYTES.load(std::sync::atomic::Ordering::SeqCst))
}

#[test]
fn free_disk_recovering_on_an_unchanged_tenant_lets_the_next_pass_rewrite() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    journal(&store, "alice", "board", 0, 4, &[2]);
    store.flush_storage().unwrap();
    let leader = || true;
    let limits = || TrimLimits {
        free_space: free_bytes,
        ..TrimLimits::default()
    };
    let mut state = TrimPassState::default();
    FREE_BYTES.store(0, std::sync::atomic::Ordering::SeqCst);
    let full = store
        .trim_read_models(
            &mut state,
            &PassOptions {
                deadline: Instant::now() + Duration::from_secs(60),
                is_leader: &leader,
                limits: limits(),
            },
        )
        .unwrap();
    assert_eq!(full.skipped, BTreeMap::from([("disk", 1)]), "{full:?}");
    assert_eq!(full.rows_removed, 0);

    FREE_BYTES.store(u64::MAX, std::sync::atomic::Ordering::SeqCst);
    let recovered = store
        .trim_read_models(
            &mut state,
            &PassOptions {
                deadline: Instant::now() + Duration::from_secs(60),
                is_leader: &leader,
                limits: limits(),
            },
        )
        .unwrap();
    assert_eq!(recovered.rows_removed, 2, "{recovered:?}");
}

#[test]
fn an_unindexed_file_holding_a_commit_above_the_reset_refuses_broken_continuity() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut files = Vec::new();
    for (from, to) in [(0, 2), (2, 4), (4, 6), (6, 7)] {
        journal(&store, "alice", "board", from, to, &[2]);
        store.flush_storage().unwrap();
        let now = parquet_files(&dir.path().join("alice"));
        files.push(now.into_iter().find(|file| !files.contains(file)).unwrap());
    }
    let below_reset = fs::read(&files[0]).unwrap();
    fs::write(&files[2], b"not parquet").unwrap();

    let report = pass(&store, &mut TrimPassState::default());
    assert_eq!(
        report.refused,
        BTreeMap::from([("broken_continuity", 1)]),
        "{report:?}"
    );
    assert_eq!(report.unindexed_files, 1, "{report:?}");
    assert_eq!(report.rows_removed, 0);
    assert_eq!(fs::read(&files[0]).unwrap(), below_reset);
}

#[test]
fn a_follower_caught_up_by_snapshot_from_a_trimmed_leader_restores_and_commits() {
    use allsource_core::infrastructure::persistence::ParquetStorage;
    let _serial = serial();
    let leader = tempfile::tempdir().unwrap();
    let before;
    {
        let store = open(leader.path());
        journal(&store, "alice", "board", 0, 2, &[]);
        store.flush_storage().unwrap();
        journal(&store, "alice", "board", 2, 4, &[2]);
        store.flush_storage().unwrap();
        before = restored(leader.path());
        assert_eq!(pass(&store, &mut TrimPassState::default()).rows_removed, 2);
    }
    let zero_row = parquet_files(&leader.path().join("alice"))
        .into_iter()
        .any(|file| {
            ParquetRecordBatchReaderBuilder::try_new(fs::File::open(&file).unwrap())
                .unwrap()
                .metadata()
                .file_metadata()
                .num_rows()
                == 0
        });
    assert!(zero_row, "the trim left a zero-row file");

    let snapshot = tempfile::tempdir().unwrap();
    for file in parquet_files(leader.path()) {
        let target = snapshot
            .path()
            .join(file.strip_prefix(leader.path()).unwrap());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&file, &target).unwrap();
    }
    let events = ParquetStorage::new(snapshot.path())
        .unwrap()
        .load_all_events()
        .unwrap();
    let follower_dir = tempfile::tempdir().unwrap();
    let follower = open(follower_dir.path());
    for event in &events {
        follower.ingest_replicated(event).unwrap();
    }
    follower.flush_storage().unwrap();
    assert_eq!(restored(follower_dir.path()), before);

    let first = pass(&follower, &mut TrimPassState::default());
    assert!(first.refused.is_empty(), "{first:?}");
    assert!(
        matches!(first.tenants[0].1, TenantResult::Indexed { .. }),
        "the promoted follower's first pass indexes in full: {first:?}"
    );
    drop(follower);
    let follower = open(follower_dir.path());
    assert_eq!(commit_after_restart(&follower, "alice", "board", 4), 5);
}

#[test]
fn offline_erasure_of_a_trimmed_tenant_and_a_recreated_model_index_afresh() {
    use allsource_core::infrastructure::persistence::{
        CompactionConfig, WALConfig,
        erasure_maintenance::{ErasureManifest, LocalCopy, apply, preview},
    };
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("storage");
    let wal = dir.path().join("wal");
    let open_with_wal = || {
        EventStore::with_config(EventStoreConfig::production(
            &storage,
            &wal,
            WALConfig::default(),
            CompactionConfig::default(),
        ))
    };
    let entity = model_entity("alice", "board");
    {
        let store = open_with_wal();
        journal(&store, "alice", "board", 0, 4, &[2]);
        store.flush_storage().unwrap();
        assert_eq!(pass(&store, &mut TrimPassState::default()).rows_removed, 2);
        store.checkpoint().unwrap();
    }
    let record = storage.join("alice").join(RECORD_FILE_NAME);
    assert!(record.exists());

    let manifest = ErasureManifest {
        version: 1,
        tenant_id: "alice".into(),
        entity_ids: vec![entity.clone()],
        redactions: vec![],
        copies: vec![LocalCopy {
            wal_dir: wal.canonicalize().unwrap(),
            storage_dir: storage.canonicalize().unwrap(),
            backup_dir: None,
        }],
        external_copies: vec![],
        offsite_retention: None,
    };
    let deadline = || Instant::now() + Duration::from_secs(240);
    let previewed = preview(&manifest, deadline()).unwrap();
    assert!(previewed.matches > 0, "{previewed:?}");
    apply(&manifest, &previewed.inventory_sha256, true, deadline()).unwrap();
    assert!(
        !record.exists(),
        "offline erasure removes the derived trim record"
    );
    assert!(archived_versions(&storage, "alice", &entity).is_empty());

    let store = open_with_wal();
    journal(&store, "alice", "board", 0, 7, &[5]);
    store.flush_storage().unwrap();
    let report = pass(&store, &mut TrimPassState::default());
    assert!(report.refused.is_empty(), "{report:?}");
    assert_eq!(report.rows_removed, 5, "{report:?}");
    assert_eq!(archived_versions(&storage, "alice", &entity), vec![6, 7]);
}
