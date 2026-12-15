//! The design's ISA matrix rows, one test each, named `resident_commits_<row>`
//! (docs/plans/2026-12-08-read-model-resident-commits-design.md).

use super::*;
use crate::infrastructure::persistence::storage::{Durability, Pause};
use tempfile::TempDir;

const TENANT: &str = "synthetic-resident";

struct Fixture {
    _dir: TempDir,
    storage_dir: std::path::PathBuf,
    wal_dir: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        Self {
            storage_dir: dir.path().join("storage"),
            wal_dir: dir.path().join("wal"),
            _dir: dir,
        }
    }

    fn config(&self) -> EventStoreConfig {
        EventStoreConfig::production(
            &self.storage_dir,
            &self.wal_dir,
            WALConfig {
                sync_on_write: true,
                ..WALConfig::default()
            },
            CompactionConfig::default(),
        )
    }

    fn open(&self) -> Arc<EventStore> {
        Arc::new(EventStore::with_config(self.config()))
    }

    fn open_replica(&self) -> Arc<EventStore> {
        Arc::new(EventStore::with_config(EventStoreConfig {
            read_only: true,
            ..self.config()
        }))
    }

    /// Whether any WAL segment still holds an event of `entity`.
    fn wal_holds(&self, entity: &str) -> bool {
        std::fs::read_dir(&self.wal_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| std::fs::read(entry.path()).ok())
            .any(|bytes| {
                bytes
                    .windows(entity.len())
                    .any(|window| window == entity.as_bytes())
            })
    }
}

fn event(entity: &str) -> Event {
    Event::from_strings(
        "synthetic.updated".into(),
        entity.into(),
        TENANT.into(),
        serde_json::json!({"synthetic": true}),
        None,
    )
    .unwrap()
}

fn storage(store: &EventStore) -> Arc<RwLock<ParquetStorage>> {
    Arc::clone(store.storage.as_ref().unwrap())
}

/// A flush on its own thread that takes the batch and parks before writing.
fn parked_flush(
    store: &EventStore,
    fail_writes: usize,
) -> (Arc<Pause>, std::thread::JoinHandle<Result<()>>) {
    let storage = storage(store);
    let pause = Pause::new();
    {
        let guard = storage.read();
        let mut hooks = guard.hooks.lock().unwrap();
        hooks.after_take = Some(Arc::clone(&pause));
        hooks.fail_writes = fail_writes;
    }
    let flusher = std::thread::spawn(move || storage.read().flush());
    (pause, flusher)
}

fn spawn_checkpoint(store: &Arc<EventStore>) -> std::thread::JoinHandle<Result<()>> {
    let store = Arc::clone(store);
    std::thread::spawn(move || store.checkpoint())
}

fn let_checkpoint_reach_its_wait() {
    std::thread::sleep(std::time::Duration::from_millis(100));
}

#[test]
fn resident_commits_checkpoint_pre_seal() {
    let fixture = Fixture::new();
    let store = fixture.open();
    store.ingest(&event("pre-seal")).unwrap();
    let (pause, flusher) = parked_flush(&store, 2);
    pause.wait_reached();
    let checkpoint = spawn_checkpoint(&store);
    let_checkpoint_reach_its_wait();
    pause.release();
    assert!(flusher.join().unwrap().is_err());
    assert!(checkpoint.join().unwrap().is_err());
    assert!(fixture.wal_holds("pre-seal"), "checkpoint retired the WAL");
}

#[test]
fn resident_commits_checkpoint_post_seal() {
    let fixture = Fixture::new();
    let store = fixture.open();
    store.ingest(&event("post-seal")).unwrap();
    let sealed = Pause::new();
    store.test_hooks.lock().checkpoint_after_seal = Some(Arc::clone(&sealed));
    let checkpoint = spawn_checkpoint(&store);
    sealed.wait_reached();
    let (pause, flusher) = parked_flush(&store, 2);
    pause.wait_reached();
    sealed.release();
    let_checkpoint_reach_its_wait();
    pause.release();
    assert!(flusher.join().unwrap().is_err());
    assert!(checkpoint.join().unwrap().is_err());
    assert!(fixture.wal_holds("post-seal"), "checkpoint retired the WAL");
}

#[test]
fn resident_commits_checkpoint_requeue_race() {
    let fixture = Fixture::new();
    let store = fixture.open();
    store.ingest(&event("requeue")).unwrap();
    let (first, flusher) = parked_flush(&store, 2);
    first.wait_reached();
    let checkpoint = spawn_checkpoint(&store);
    let_checkpoint_reach_its_wait();
    let second = Pause::new();
    storage(&store).read().hooks.lock().unwrap().after_take = Some(Arc::clone(&second));
    first.release();
    assert!(flusher.join().unwrap().is_err());
    second.wait_reached();
    assert_eq!(
        storage(&store).read().durability_through(1),
        Durability::InFlight
    );
    second.release();
    assert!(checkpoint.join().unwrap().is_err());
    assert!(fixture.wal_holds("requeue"), "checkpoint retired the WAL");
}

#[test]
fn resident_commits_checkpoint_ok() {
    let fixture = Fixture::new();
    let store = fixture.open();
    store.ingest(&event("durable")).unwrap();
    let (pause, flusher) = parked_flush(&store, 0);
    pause.wait_reached();
    let checkpoint = spawn_checkpoint(&store);
    let_checkpoint_reach_its_wait();
    pause.release();
    flusher.join().unwrap().unwrap();
    checkpoint.join().unwrap().unwrap();
    let storage = storage(&store);
    let last = storage.read().last_seq();
    assert_eq!(storage.read().durability_through(last), Durability::Durable);
    assert!(!fixture.wal_holds("durable"));
}

fn model_commit(store: &EventStore, name: &str, revision: u64) -> Result<u64> {
    let checkpoint = store.tenant_feed(TENANT, None, 0)?.head;
    store.commit_read_model(
        TENANT,
        name,
        read_model::ModelCommit {
            expected_revision: revision,
            checkpoint,
            ready: true,
            reset: false,
            prune: false,
            changes: std::collections::BTreeMap::from([(
                format!("k/{revision}"),
                Some(serde_json::json!(revision)),
            )]),
        },
    )
}

fn reserved_events() -> Vec<Event> {
    ["allsource.read_model.committed", "synthetic.updated"]
        .into_iter()
        .map(|event_type| {
            Event::from_strings(
                event_type.into(),
                "read-model:forged".into(),
                TENANT.into(),
                serde_json::json!({"forged": true}),
                None,
            )
            .unwrap()
        })
        .collect()
}

fn drain(receiver: &mut tokio::sync::broadcast::Receiver<Arc<Event>>) -> Vec<Arc<Event>> {
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

#[test]
fn resident_commits_refuse_public() {
    let fixture = Fixture::new();
    let store = fixture.open();
    for event in reserved_events() {
        assert!(matches!(
            store.ingest(&event),
            Err(AllSourceError::InvalidInput(_))
        ));
        assert!(matches!(
            store.ingest_batch(vec![event.clone()]),
            Err(AllSourceError::InvalidInput(_))
        ));
        assert!(matches!(
            store.ingest_with_expected_version(&event, Some(0)),
            Err(AllSourceError::InvalidInput(_))
        ));
    }
    assert_eq!(store.total_events(), 0);
    assert_eq!(storage(&store).read().pending_count(), 0);
    assert!(!fixture.wal_holds("read-model:forged"));
}

#[test]
fn resident_commits_refuse_read_only() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    model_commit(&writer, "board", 0).unwrap();
    writer.flush_storage().unwrap();
    let replica = EventStore::with_config(EventStoreConfig {
        read_only: true,
        ..fixture.config()
    });
    let mut receiver = replica.subscribe_events();
    let held = replica.resident_commits.lock().entries();
    let error = model_commit(&replica, "board", 1).unwrap_err();
    assert!(matches!(error, AllSourceError::ReadOnly(_)), "{error}");
    assert_eq!(replica.resident_commits.lock().entries(), held);
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn resident_commits_primary_once() {
    let fixture = Fixture::new();
    let store = fixture.open();
    let (tx, mut deliveries) = tokio::sync::mpsc::unbounded_channel();
    store.set_webhook_tx(tx);
    store.webhook_registry().register(
        crate::application::services::webhook::RegisterWebhookRequest {
            tenant_id: TENANT.into(),
            url: "https://example.invalid/hook".into(),
            event_types: vec![feed::MODEL_EVENT.into()],
            entity_ids: Vec::new(),
            secret: None,
            description: None,
        },
    );
    let mut receiver = store.subscribe_events();
    model_commit(&store, "board", 0).unwrap();

    let broadcast = drain(&mut receiver);
    assert_eq!(broadcast.len(), 1);
    assert_eq!(broadcast[0].event_type_str(), feed::MODEL_EVENT);
    assert_eq!(std::iter::from_fn(|| deliveries.try_recv().ok()).count(), 1);
    assert_eq!(store.total_events(), 0);
    assert!(store.index.get_by_id(&broadcast[0].id).is_none());
    let entity = broadcast[0].entity_id_str().to_owned();
    assert_eq!(
        storage(&store)
            .read()
            .pending_for_entity(TENANT, &entity)
            .len(),
        1
    );
    assert_eq!(store.resident_commits.lock().entries(), 0);
}

#[test]
fn resident_commits_projections_quiet() {
    let store = Fixture::new().open();
    model_commit(&store, "board", 0).unwrap();
    for (name, projection) in store.projections.read().list_projections() {
        assert!(
            projection.get_state(feed::MODEL_EVENT).is_none(),
            "projection {name} saw a commit"
        );
    }
}

#[test]
fn resident_commits_pipelines_quiet() {
    let store = Fixture::new().open();
    let pipeline =
        store
            .pipeline_manager()
            .register(crate::application::services::pipeline::PipelineConfig {
                id: uuid::Uuid::new_v4(),
                name: "synthetic".into(),
                description: None,
                source_event_types: vec![feed::MODEL_EVENT.into()],
                operators: Vec::new(),
                enabled: true,
                output: "synthetic".into(),
            });
    model_commit(&store, "board", 0).unwrap();
    let stats = store
        .pipeline_manager()
        .all_stats()
        .into_iter()
        .find(|stats| stats.pipeline_id == pipeline)
        .unwrap();
    assert_eq!(stats.events_processed, 0);
}

#[test]
fn resident_commits_schema_quiet() {
    let store = Fixture::new().open();
    let geo_before = store.geo_index().stats().indexed_events;
    model_commit(&store, "board", 0).unwrap();
    assert!(
        !store
            .schema_evolution()
            .list_event_types()
            .iter()
            .any(|event_type| event_type == feed::MODEL_EVENT)
    );
    assert_eq!(store.geo_index().stats().indexed_events, geo_before);
}

/// Commits `count` revisions of model `board` and returns its entity id.
fn commit_board(store: &EventStore, count: u64) -> String {
    let mut receiver = store.subscribe_events();
    for revision in 0..count {
        model_commit(store, "board", revision).unwrap();
    }
    drain(&mut receiver)
        .first()
        .map(|event| event.entity_id_str().to_owned())
        .unwrap()
}

fn board_revision(store: &EventStore) -> Result<u64> {
    store
        .read_model_meta(TENANT, "board")
        .map(|meta| meta.revision)
}

fn join_within<T: Send + 'static>(handle: std::thread::JoinHandle<T>, what: &str) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(handle.join()).ok());
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} did not finish: deadlock"))
        .unwrap()
}

#[test]
fn resident_commits_recovery_quiet() {
    let fixture = Fixture::new();
    {
        let store = fixture.open();
        commit_board(&store, 1);
        // A crash: the batch is never flushed and nothing shuts down.
        std::mem::forget(store);
    }
    let store = fixture.open();
    assert_eq!(store.metrics().events_ingested_total.get(), 0);
    assert_eq!(store.total_events(), 0);
    let archived = ParquetStorage::open_existing(&fixture.storage_dir)
        .unwrap()
        .load_events_for_tenant(TENANT)
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type_str() == feed::MODEL_EVENT)
        .count();
    assert_eq!(archived, 1);
    assert_eq!(board_revision(&store).unwrap(), 1);
}

#[test]
fn resident_commits_replicated() {
    let leader = Fixture::new().open();
    let follower = Fixture::new().open();
    let mut from_leader = leader.subscribe_events();
    model_commit(&leader, "board", 0).unwrap();
    let commit = drain(&mut from_leader).remove(0);

    let (tx, mut deliveries) = tokio::sync::mpsc::unbounded_channel();
    follower.set_webhook_tx(tx);
    follower.webhook_registry().register(
        crate::application::services::webhook::RegisterWebhookRequest {
            tenant_id: TENANT.into(),
            url: "https://example.invalid/hook".into(),
            event_types: vec![feed::MODEL_EVENT.into()],
            entity_ids: Vec::new(),
            secret: None,
            description: None,
        },
    );
    assert_eq!(board_revision(&follower).unwrap(), 0);
    let mut on_follower = follower.subscribe_events();
    follower.ingest_replicated(&commit).unwrap();

    assert_eq!(drain(&mut on_follower).len(), 1);
    assert_eq!(std::iter::from_fn(|| deliveries.try_recv().ok()).count(), 0);
    assert_eq!(follower.total_events(), 0);
    assert_eq!(board_revision(&follower).unwrap(), 1);
}

#[test]
fn resident_commits_replicated_eviction() {
    let leader = Fixture::new().open();
    let follower = Fixture::new().open();
    let mut from_leader = leader.subscribe_events();
    model_commit(&leader, "board", 0).unwrap();
    let commit = drain(&mut from_leader).remove(0);
    follower.ingest(&event("resident")).unwrap();

    let restoring = Pause::new();
    follower.test_hooks.lock().restore_after_lock = Some(Arc::clone(&restoring));
    let restore = std::thread::spawn({
        let follower = Arc::clone(&follower);
        move || board_revision(&follower)
    });
    restoring.wait_reached();
    let evict = std::thread::spawn({
        let follower = Arc::clone(&follower);
        move || follower.try_evict_tenant(TENANT)
    });
    let replicate = std::thread::spawn({
        let follower = Arc::clone(&follower);
        move || follower.ingest_replicated(&commit)
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    restoring.release();
    join_within(restore, "restore").unwrap();
    join_within(evict, "eviction");
    join_within(replicate, "replicated commit").unwrap();
    assert_eq!(board_revision(&follower).unwrap(), 1);
}

#[test]
fn resident_commits_overlap_flush() {
    let store = Fixture::new().open();
    commit_board(&store, 1);
    let (first, first_flush) = parked_flush(&store, 0);
    first.wait_reached();
    model_commit(&store, "board", 1).unwrap();
    let (second, second_flush) = parked_flush(&store, 0);
    second.wait_reached();
    store.read_models.lock().clear();
    assert_eq!(board_revision(&store).unwrap(), 2);
    first.release();
    second.release();
    first_flush.join().unwrap().unwrap();
    second_flush.join().unwrap().unwrap();
}

#[test]
fn resident_commits_rename_window() {
    let store = Fixture::new().open();
    commit_board(&store, 1);
    store.read_models.lock().clear();
    let read = Pause::new();
    store.test_hooks.lock().restore_after_resident_read = Some(Arc::clone(&read));
    let restore = std::thread::spawn({
        let store = Arc::clone(&store);
        move || board_revision(&store)
    });
    read.wait_reached();
    store.flush_storage().unwrap();
    read.release();
    assert_eq!(join_within(restore, "restore").unwrap(), 1);
}

#[test]
fn resident_commits_missing() {
    let store = Arc::new(EventStore::new());
    let entity = commit_board(&store, 2);
    store.resident_commits.lock().forget_placed(TENANT, &entity);
    store.read_models.lock().clear();
    let error = board_revision(&store).unwrap_err();
    assert!(error.to_string().contains("incomplete"), "{error}");
    assert!(store.read_models.lock().is_empty());
    assert_eq!(store.metrics().read_model_restore().refused_total.get(), 1);
}

#[test]
fn resident_commits_index_incomplete() {
    let store = Arc::new(EventStore::new());
    let entity = commit_board(&store, 2);
    store.resident_commits.lock().forget_placed(TENANT, &entity);
    let model = store.restore_read_model(TENANT, &entity, false).unwrap();
    assert_eq!(model.revision, 0);
    assert_eq!(
        store
            .metrics()
            .read_model_restore()
            .tail_check_skipped_total
            .get(),
        1
    );
}

#[test]
fn resident_commits_after_wal_failure() {
    let store = Fixture::new().open();
    commit_board(&store, 1);
    store.test_hooks.lock().fail_next_place = true;
    assert!(model_commit(&store, "board", 1).is_err());
    assert!(store.read_models.lock().is_empty());
    assert_eq!(model_commit(&store, "board", 2).unwrap(), 3);
}

#[test]
fn resident_commits_memory_only_restore() {
    let store = Arc::new(EventStore::new());
    commit_board(&store, 2);
    store.read_models.lock().clear();
    assert_eq!(board_revision(&store).unwrap(), 2);
    assert_eq!(store.total_events(), 0);
    assert_eq!(store.resident_commits.lock().entries(), 2);
}

#[test]
fn resident_commits_hydration() {
    let fixture = Fixture::new();
    {
        let writer = fixture.open();
        writer.ingest(&event("plain")).unwrap();
        commit_board(&writer, 3);
        writer.checkpoint().unwrap();
    }
    let store = fixture.open();
    store.ensure_tenant_loaded(TENANT).unwrap();
    assert_eq!(store.total_events(), 1);
    assert_eq!(store.resident_commits.lock().entries(), 0);
    let archived = ParquetStorage::open_existing(&fixture.storage_dir)
        .unwrap()
        .load_events_for_tenant_without_commits(TENANT, None)
        .unwrap();
    assert_eq!((archived.0.len(), archived.1.len()), (1, 3));
    assert_eq!(board_revision(&store).unwrap(), 3);
}

#[test]
fn resident_commits_refresh_idempotent() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    commit_board(&writer, 1);
    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    let (entries, bytes) = {
        let commits = replica.resident_commits.lock();
        (commits.entries(), commits.bytes())
    };
    assert_eq!(entries, 1);
    writer.ingest(&event("stamp-change")).unwrap();
    let report = replica.refresh_from_disk().unwrap();
    assert!(report.wal_changed);
    let commits = replica.resident_commits.lock();
    assert_eq!((commits.entries(), commits.bytes()), (entries, bytes));
}

#[test]
fn resident_commits_refresh_retired() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    commit_board(&writer, 1);
    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    assert_eq!(replica.resident_commits.lock().entries(), 1);
    writer.checkpoint().unwrap();
    replica.refresh_from_disk().unwrap();
    assert_eq!(replica.resident_commits.lock().entries(), 0);
    assert_eq!(board_revision(&replica).unwrap(), 1);
}

#[test]
fn resident_commits_refresh_between_reads() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    commit_board(&writer, 1);
    let replica = fixture.open_replica();
    let between = Pause::new();
    replica.test_hooks.lock().refresh_after_wal_read = Some(Arc::clone(&between));
    let refresh = std::thread::spawn({
        let replica = Arc::clone(&replica);
        move || replica.refresh_from_disk()
    });
    between.wait_reached();
    writer.checkpoint().unwrap();
    between.release();
    join_within(refresh, "refresh").unwrap();
    assert_eq!(board_revision(&replica).unwrap(), 1);
}

#[test]
fn resident_commits_restore_vs_refresh() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    commit_board(&writer, 1);
    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    let read = Pause::new();
    replica.test_hooks.lock().restore_after_resident_read = Some(Arc::clone(&read));
    let restore = std::thread::spawn({
        let replica = Arc::clone(&replica);
        move || board_revision(&replica)
    });
    read.wait_reached();
    writer.checkpoint().unwrap();
    replica.refresh_from_disk().unwrap();
    assert_eq!(replica.resident_commits.lock().entries(), 0);
    read.release();
    assert_eq!(join_within(restore, "restore").unwrap(), 1);
}

#[test]
fn resident_commits_replica_cached_read() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    commit_board(&writer, 1);
    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    assert_eq!(board_revision(&replica).unwrap(), 1);
    model_commit(&writer, "board", 1).unwrap();
    writer.checkpoint().unwrap();
    replica.refresh_from_disk().unwrap();
    assert_eq!(board_revision(&replica).unwrap(), 2);
}

#[test]
fn resident_commits_compaction_keeps_commits() {
    let _serial = crate::infrastructure::persistence::archive_repack::MUTATION_GUARD_TESTS.lock();
    let fixture = Fixture::new();
    let store = Arc::new(EventStore::with_config(EventStoreConfig::production(
        &fixture.storage_dir,
        &fixture.wal_dir,
        WALConfig::default(),
        CompactionConfig {
            min_files_to_compact: 2,
            ..CompactionConfig::default()
        },
    )));
    let mut receiver = store.subscribe_events();
    for revision in 0..3 {
        model_commit(&store, "board", revision).unwrap();
        store.ingest(&event(&format!("plain-{revision}"))).unwrap();
        store.flush_storage().unwrap();
    }
    let ids: std::collections::BTreeSet<_> = drain(&mut receiver)
        .iter()
        .filter(|event| event.event_type_str() == feed::MODEL_EVENT)
        .map(|event| event.id)
        .collect();
    let storage = storage(&store);
    let files_before = storage
        .read()
        .list_parquet_files_for_tenant(TENANT)
        .unwrap()
        .len();
    store.compaction_manager().unwrap().compact().unwrap();
    let files_after = storage
        .read()
        .list_parquet_files_for_tenant(TENANT)
        .unwrap()
        .len();
    assert!(
        files_after < files_before,
        "{files_before} -> {files_after}"
    );
    let archived: std::collections::BTreeSet<_> = storage
        .read()
        .load_events_for_tenant(TENANT)
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type_str() == feed::MODEL_EVENT)
        .map(|event| event.id)
        .collect();
    assert_eq!(archived, ids);
    store.read_models.lock().clear();
    assert_eq!(board_revision(&store).unwrap(), 3);
}

fn entity_query(store: &EventStore, entity: &str) -> Vec<Event> {
    store
        .query(&QueryEventsRequest {
            entity_id: Some(entity.into()),
            tenant_id: Some(TENANT.into()),
            ..Default::default()
        })
        .unwrap()
}

#[test]
fn resident_commits_window_query() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    let entity = commit_board(&writer, 2);
    writer.checkpoint().unwrap();
    assert!(entity_query(&writer, &entity).is_empty());
    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    assert!(entity_query(&replica, &entity).is_empty());
    let restarted = fixture.open();
    assert!(entity_query(&restarted, &entity).is_empty());
}

#[tokio::test]
async fn resident_commits_search() {
    let store = Arc::new(EventStore::new());
    let search = crate::infrastructure::search::EventSearch::new(Arc::clone(&store)).unwrap();
    // Only enrolled tenants are indexed; enrolling also pages the tenant's
    // feed, so both the live drain and the backfill see the commits.
    let _ = search.admit(TENANT);
    store.ingest(&event("searchable")).unwrap();
    commit_board(&store, 2);
    assert_eq!(search.catch_up().await.unwrap(), 1);
    assert_eq!(search.catch_up().await.unwrap(), 0);
    assert_eq!(search.indexed_len().await, 1);
}

#[cfg(feature = "embedded-sync")]
#[tokio::test]
async fn resident_commits_refuse_peer_sync() {
    use crate::{
        embedded::{Config, EmbeddedCore, Query},
        infrastructure::cluster::{HlcTimestamp, ReplicatedEvent},
    };
    let peer = EmbeddedCore::open(Config::builder().node_id(2).build().unwrap())
        .await
        .unwrap();
    let pushed = |id: u128, event_type: &str, entity: &str| ReplicatedEvent {
        event_id: uuid::Uuid::from_u128(id).to_string(),
        hlc_timestamp: HlcTimestamp::new(id as u64, 0, 1),
        origin_region: "node-1".into(),
        event_data: serde_json::json!({
            "event_type": event_type, "entity_id": entity, "tenant_id": TENANT,
            "payload": {"synthetic": true},
        }),
    };
    let (accepted, skipped) = peer
        .receive_sync_push(vec![
            pushed(1, feed::MODEL_EVENT, "read-model:forged"),
            pushed(2, "synthetic.updated", "read-model:forged"),
            pushed(3, "synthetic.updated", "plain"),
        ])
        .await
        .unwrap();
    assert_eq!((accepted, skipped), (1, 2));
    let stored = peer.query(Query::new().tenant_id(TENANT)).await.unwrap();
    assert_eq!(stored.len(), 1);
}

#[test]
fn resident_commits_consumer_replay() {
    let store = Fixture::new().open();
    let filters = vec!["allsource.read_model".to_string()];
    store.consumer_registry().register("models", &filters);
    commit_board(&store, 1);
    let mut live = store.subscribe_events();
    model_commit(&store, "board", 1).unwrap();
    assert!(
        store
            .events_after_offset(0, &filters, usize::MAX)
            .is_empty()
    );
    assert_eq!(drain(&mut live).len(), 1);
}

#[test]
fn resident_commits_equal_answers() {
    let fixture = Fixture::new();
    let writer = fixture.open();
    let memory_only = Arc::new(EventStore::new());
    for store in [&writer, &memory_only] {
        store.ingest(&event("plain")).unwrap();
        commit_board(store, 2);
    }
    writer.flush_storage().unwrap();
    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    replica.ensure_tenant_loaded(TENANT).unwrap();

    let answer = |store: &EventStore| {
        let events = store
            .query(&QueryEventsRequest {
                tenant_id: Some(TENANT.into()),
                ..Default::default()
            })
            .unwrap();
        let types: std::collections::BTreeSet<String> = events
            .iter()
            .map(|event| event.event_type_str().to_owned())
            .collect();
        (
            events.len(),
            types,
            store.total_events(),
            board_revision(store).unwrap(),
        )
    };
    let expected = answer(&writer);
    assert_eq!(expected.0, 1);
    assert_eq!(answer(&replica), expected);
    assert_eq!(answer(&memory_only), expected);
}

/// `VERIFY(internal_commit)` holds only while `commit_model` is the one
/// production caller of the path that skips the reserved-event refusal.
#[test]
fn ingest_internal_commit_has_one_production_caller() {
    fn calls(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                calls(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && !path.to_string_lossy().ends_with("_tests.rs")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                for _ in text
                    .lines()
                    .filter(|line| line.contains(".ingest_internal_commit("))
                {
                    found.push(name.clone());
                }
            }
        }
    }
    let mut found = Vec::new();
    calls(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    found.sort();
    // store_commit.rs: the #[cfg(test)] fixture helper.
    assert_eq!(found, ["store_commit.rs", "store_read_model.rs"]);
}

/// Acceptance 2 on a synthetic commit-heavy tenant: what a hydrated writer
/// and a replica hold after commits leave the resident set. Prints JSON.
/// Run: `cargo test --lib measure_resident_commit_footprint -- --ignored --nocapture`.
#[test]
#[ignore = "measurement, run explicitly"]
fn measure_resident_commit_footprint() {
    const PLAIN: usize = 2_000;
    const COMMITS: u64 = 400;
    let fixture = Fixture::new();
    let mut commit_bytes = 0u64;
    let mut plain_bytes = 0u64;
    {
        let writer = fixture.open();
        for index in 0..PLAIN {
            let event = Event::from_strings(
                "synthetic.updated".into(),
                format!("entity-{}", index % 50),
                TENANT.into(),
                serde_json::json!({"text": "x".repeat(512)}),
                None,
            )
            .unwrap();
            writer.ingest(&event).unwrap();
        }
        for revision in 0..COMMITS {
            let checkpoint = writer.tenant_feed(TENANT, None, 0).unwrap().head;
            let changes = (0..40)
                .map(|row| {
                    (
                        format!("row/{row}"),
                        Some(serde_json::json!({"v": revision, "pad": "y".repeat(400)})),
                    )
                })
                .collect();
            writer
                .commit_read_model(
                    TENANT,
                    "board",
                    read_model::ModelCommit {
                        expected_revision: revision,
                        checkpoint,
                        ready: true,
                        reset: false,
                        prune: false,
                        changes,
                    },
                )
                .unwrap();
        }
        writer.checkpoint().unwrap();
        assert_eq!(storage(&writer).read().pending_bytes(), 0);
        for event in storage(&writer)
            .read()
            .load_events_for_tenant(TENANT)
            .unwrap()
        {
            if event.event_type_str() == feed::MODEL_EVENT {
                commit_bytes += event.resident_bytes();
            } else {
                plain_bytes += event.resident_bytes();
            }
        }
    }

    let writer = fixture.open();
    writer.ensure_tenant_loaded(TENANT).unwrap();
    let entity = {
        let mut receiver = writer.subscribe_events();
        let checkpoint = writer.tenant_feed(TENANT, None, 0).unwrap().head;
        writer
            .commit_read_model(
                TENANT,
                "board",
                read_model::ModelCommit {
                    expected_revision: COMMITS,
                    checkpoint,
                    ready: true,
                    reset: true,
                    prune: false,
                    changes: std::collections::BTreeMap::new(),
                },
            )
            .unwrap();
        drain(&mut receiver)[0].entity_id_str().to_owned()
    };
    let started = std::time::Instant::now();
    let pending = storage(&writer)
        .read()
        .pending_for_entity(TENANT, &entity)
        .len();
    let pending_clone = started.elapsed();
    writer.flush_storage().unwrap();
    let writer_events = writer.events_resident.bytes();
    let writer_commits = writer.resident_commits.lock().bytes();
    let writer_pending = storage(&writer).read().pending_bytes();
    writer.read_models.lock().clear();
    let writer_revision = board_revision(&writer).unwrap();

    let replica = fixture.open_replica();
    replica.refresh_from_disk().unwrap();
    replica.ensure_tenant_loaded(TENANT).unwrap();
    let replica_events = replica.events_resident.bytes();
    let replica_commits = replica.resident_commits.lock();
    let (replica_tail_entries, replica_tail_bytes) =
        (replica_commits.entries(), replica_commits.bytes());
    drop(replica_commits);
    let replica_revision = board_revision(&replica).unwrap();

    assert_eq!(writer_events, plain_bytes);
    assert_eq!(writer_commits, 0);
    assert_eq!(writer_pending, 0);
    assert_eq!(writer_revision, COMMITS + 1);
    assert_eq!(replica_revision, COMMITS + 1);
    assert_eq!(replica_events, plain_bytes);
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "plain_events": PLAIN,
            "commits": COMMITS + 1,
            "plain_resident_bytes": plain_bytes,
            "commit_resident_bytes_first_400": commit_bytes,
            "writer": {
                "events_resident_bytes": writer_events,
                "read_model_commits_bytes": writer_commits,
                "storage_pending_bytes_after_flush": writer_pending,
                "restored_revision": writer_revision,
            },
            "replica": {
                "events_resident_bytes": replica_events,
                "wal_tail_entries": replica_tail_entries,
                "wal_tail_bytes": replica_tail_bytes,
                "restored_revision": replica_revision,
            },
            "pending_for_entity": {"commits": pending, "micros": pending_clone.as_micros()},
        }))
        .unwrap()
    );
}
