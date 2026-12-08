use allsource_core::{
    domain::entities::Event,
    store::{
        EventStore, EventStoreConfig,
        feed::{FeedCursor, MODEL_EVENT},
        read_model::{MAX_PAGE_BYTES, ModelCommit},
    },
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn append(store: &EventStore, tenant: &str, entity: &str) {
    store
        .ingest(
            &Event::from_strings(
                "item.changed".into(),
                entity.into(),
                tenant.into(),
                json!({"id":entity}),
                None,
            )
            .unwrap(),
        )
        .unwrap();
}

fn commit(store: &EventStore, revision: u64, changes: BTreeMap<String, Option<Value>>) -> u64 {
    let head = store.tenant_feed("alice", None, 0).unwrap().head;
    store
        .commit_read_model(
            "alice",
            "board",
            ModelCommit {
                expected_revision: revision,
                checkpoint: head,
                ready: true,
                reset: false,
                prune: false,
                changes,
            },
        )
        .unwrap()
}

#[test]
fn feed_is_tenant_scoped_bounded_and_ignores_projection_writes() {
    let store = EventStore::new();
    append(&store, "bob", "private");
    append(&store, "alice", "one");
    append(&store, "alice", "two");
    let first = store.tenant_feed("alice", None, 1).unwrap();
    assert_eq!(first.events.len(), 1);
    assert_eq!(first.events[0].entity_id, "one");
    assert_eq!(first.positions, vec![1]);
    assert!(!first.caught_up);
    let second = store.tenant_feed("alice", Some(first.cursor), 1).unwrap();
    assert_eq!(second.events[0].entity_id, "two");
    assert_eq!(second.positions, vec![2]);
    assert!(second.caught_up);
    let head = second.head;
    commit(
        &store,
        0,
        BTreeMap::from([("q/one".into(), Some(json!({"status":"queued"})))]),
    );
    assert_eq!(store.tenant_feed("alice", None, 0).unwrap().head, head);
    assert!(
        store
            .tenant_feed("alice", Some(head), 500)
            .unwrap()
            .events
            .is_empty()
    );
    assert!(store.tenant_feed("alice", None, 501).is_err());
    assert!(
        store
            .read_model_page("bob", "board", "", None, 100, None)
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn filtered_feed_positions_preserve_source_gaps() {
    let store = EventStore::new();
    append(&store, "alice", "one");
    append(&store, "alice", "other");
    append(&store, "alice", "one");
    let page = store
        .tenant_feed_scoped("alice", None, 100, &[], Some("one"))
        .unwrap();
    assert_eq!(page.positions, vec![1, 3]);
    assert_eq!(page.cursor.position, 3);
    assert_eq!(page.events.len(), page.positions.len());
    assert!(
        store
            .tenant_feed("alice", None, 0)
            .unwrap()
            .positions
            .is_empty()
    );
}

#[test]
fn checkpoint_and_projection_commit_atomically_and_reject_stale_writers() {
    let store = EventStore::new();
    append(&store, "alice", "one");
    let head = store.tenant_feed("alice", None, 0).unwrap().head;
    commit(
        &store,
        0,
        BTreeMap::from([("q/one".into(), Some(json!(1)))]),
    );
    let rejected = ModelCommit {
        expected_revision: 0,
        checkpoint: head,
        ready: true,
        reset: false,
        prune: false,
        changes: BTreeMap::from([("q/one".into(), None)]),
    };
    assert!(store.commit_read_model("alice", "board", rejected).is_err());
    let page = store
        .read_model_page("alice", "board", "q/", None, 100, None)
        .unwrap();
    assert_eq!(page.rows["q/one"], 1);
    assert_eq!(page.checkpoint, Some(head));
    assert_eq!(page.revision, 1);
    let oversized = ModelCommit {
        expected_revision: 1,
        checkpoint: head,
        ready: true,
        reset: false,
        prune: false,
        changes: BTreeMap::from([
            ("q/one".into(), None),
            ("q/two".into(), Some(json!("x".repeat(128 * 1024)))),
        ]),
    };
    assert!(
        store
            .commit_read_model("alice", "board", oversized)
            .is_err()
    );
    assert_eq!(
        store
            .read_model_page("alice", "board", "q/", None, 100, None)
            .unwrap()
            .rows["q/one"],
        1
    );
}

fn try_commit(
    store: &EventStore,
    expected_revision: u64,
    reset: bool,
    prune: bool,
    changes: BTreeMap<String, Option<Value>>,
) -> allsource_core::Result<allsource_core::store::read_model::ModelMeta> {
    let head = store.tenant_feed("alice", None, 0).unwrap().head;
    store.commit_read_model_meta(
        "alice",
        "board",
        ModelCommit {
            expected_revision,
            checkpoint: head,
            ready: !prune,
            reset,
            prune,
            changes,
        },
    )
}

fn deleted_rows_store() -> EventStore {
    let store = EventStore::new();
    append(&store, "alice", "one");
    commit(
        &store,
        0,
        BTreeMap::from([
            ("q/a".into(), Some(json!(1))),
            ("q/b".into(), Some(json!(2))),
            ("q/c".into(), Some(json!(3))),
        ]),
    );
    commit(&store, 1, BTreeMap::from([("q/a".into(), None)]));
    store
}

#[test]
fn a_prune_drops_only_deleted_row_versions_and_changes_no_row() {
    use allsource_core::store::read_model::ModelChanges;
    let store = deleted_rows_store();
    let before = store.read_model_meta("alice", "board").unwrap();
    assert_eq!((before.keys, before.rows), (3, 2));
    let rows_before = store
        .read_model_page("alice", "board", "", None, 100, None)
        .unwrap()
        .rows;
    append(&store, "alice", "two");

    let meta = try_commit(&store, 2, false, true, BTreeMap::new()).unwrap();
    assert_eq!(meta.revision, 3);
    assert_eq!((meta.keys, meta.rows), (2, 2));
    assert_eq!(meta.reset_revision, 3);
    assert_eq!(
        meta.checkpoint, before.checkpoint,
        "a prune keeps the checkpoint"
    );
    assert!(meta.ready, "a prune keeps the ready flag");

    let page = store
        .read_model_page("alice", "board", "", None, 100, None)
        .unwrap();
    assert_eq!(page.rows, rows_before);
    assert_eq!((page.keys, page.row_count), (2, 2));
    assert_eq!(
        store.read_model_row("alice", "board", "q/b").unwrap().1,
        Some((json!(2), 1)),
        "a kept row keeps its version"
    );
    match store.read_model_changes("alice", "board", 2, 100).unwrap() {
        ModelChanges::Reset { reset_revision } => assert_eq!(reset_revision, 3),
        ModelChanges::Page(page) => panic!("a cursor from before the prune read {page:?}"),
    }
    match store.read_model_changes("alice", "board", 3, 100).unwrap() {
        ModelChanges::Page(page) => {
            assert!(page.changes.is_empty());
            assert!(page.caught_up);
        }
        ModelChanges::Reset { .. } => panic!("a cursor at the prune must not reset"),
    }

    let next = try_commit(
        &store,
        3,
        false,
        false,
        BTreeMap::from([("q/a".into(), Some(json!(9)))]),
    )
    .unwrap();
    assert_eq!((next.revision, next.keys, next.rows), (4, 3, 3));
}

#[test]
fn a_prune_with_changes_or_reset_is_invalid_and_a_stale_prune_conflicts() {
    use allsource_core::error::AllSourceError;
    let store = deleted_rows_store();
    let with_changes = try_commit(
        &store,
        2,
        false,
        true,
        BTreeMap::from([("q/b".into(), None)]),
    );
    assert!(matches!(with_changes, Err(AllSourceError::InvalidInput(_))));
    let with_reset = try_commit(&store, 2, true, true, BTreeMap::new());
    assert!(matches!(with_reset, Err(AllSourceError::InvalidInput(_))));
    let stale = try_commit(&store, 1, false, true, BTreeMap::new());
    assert!(matches!(
        stale,
        Err(AllSourceError::VersionConflict {
            expected: 1,
            current: 2
        })
    ));
    let meta = store.read_model_meta("alice", "board").unwrap();
    assert_eq!((meta.revision, meta.keys, meta.rows), (2, 3, 2));
}

#[test]
fn restore_replays_a_prune_into_the_same_model() {
    let dir = tempfile::tempdir().unwrap();
    let (meta, rows) = {
        let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
        append(&store, "alice", "one");
        commit(
            &store,
            0,
            BTreeMap::from([
                ("q/a".into(), Some(json!(1))),
                ("q/b".into(), Some(json!(2))),
            ]),
        );
        commit(&store, 1, BTreeMap::from([("q/a".into(), None)]));
        try_commit(&store, 2, false, true, BTreeMap::new()).unwrap();
        commit(&store, 3, BTreeMap::from([("q/c".into(), Some(json!(3)))]));
        store.checkpoint().unwrap();
        let rows = store
            .read_model_page("alice", "board", "", None, 100, None)
            .unwrap()
            .rows;
        (store.read_model_meta("alice", "board").unwrap(), rows)
    };
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
    let restored = store.read_model_meta("alice", "board").unwrap();
    assert_eq!(
        (
            restored.revision,
            restored.reset_revision,
            restored.keys,
            restored.rows
        ),
        (meta.revision, meta.reset_revision, meta.keys, meta.rows)
    );
    assert_eq!(
        (restored.revision, restored.reset_revision, restored.keys),
        (4, 3, 2)
    );
    assert_eq!(restored.checkpoint, meta.checkpoint);
    assert_eq!(restored.ready, meta.ready);
    assert_eq!(
        store
            .read_model_page("alice", "board", "", None, 100, None)
            .unwrap()
            .rows,
        rows
    );
}

/// Each commit writes 220 new 512-byte keys and deletes the previous 220, so
/// the model's bytes grow by the deleted rows' retained versions only.
fn tombstone_round(
    store: &EventStore,
    revision: &mut u64,
    first: usize,
    commits: usize,
) -> allsource_core::Result<()> {
    let key = |index: usize| format!("{index:0>512}");
    for step in 0..=commits {
        let mut changes = BTreeMap::new();
        if step < commits {
            for index in 0..220 {
                changes.insert(key(first + step * 220 + index), Some(json!(1)));
            }
        }
        if step > 0 {
            for index in 0..220 {
                changes.insert(key(first + (step - 1) * 220 + index), None);
            }
        }
        *revision = try_commit(store, *revision, false, false, changes)?.revision;
    }
    Ok(())
}

#[test]
fn a_prune_releases_the_bytes_of_deleted_row_versions() {
    let store = EventStore::new();
    append(&store, "alice", "one");
    let mut revision = 0;
    // 27,500 retained versions of 512-byte keys hold just over half of 32 MiB.
    tombstone_round(&store, &mut revision, 0, 125).unwrap();
    let meta = try_commit(&store, revision, false, true, BTreeMap::new()).unwrap();
    assert_eq!((meta.keys, meta.rows), (0, 0));
    revision = meta.revision;
    tombstone_round(&store, &mut revision, 27_500, 125)
        .expect("the pruned bytes are released, so a second round fits");
    assert!(
        tombstone_round(&store, &mut revision, 55_000, 125).is_err(),
        "without a prune the third round passes 32 MiB"
    );
}

#[test]
fn pages_bound_bytes_and_checkpoint_only_updates_preserve_content_revision() {
    let store = EventStore::new();
    append(&store, "alice", "one");
    let rows = (0..40)
        .map(|i| (format!("q/{i:03}"), Some(json!("x".repeat(4000)))))
        .collect();
    commit(&store, 0, rows);
    let page = store
        .read_model_page("alice", "board", "q/", None, 500, None)
        .unwrap();
    assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
    assert!(page.next.is_some());
    let next = store
        .read_model_page("alice", "board", "q/", page.next.as_deref(), 500, None)
        .unwrap();
    assert_eq!(page.rows.len() + next.rows.len(), 40);
    append(&store, "alice", "two");
    commit(&store, 1, BTreeMap::new());
    let same = store
        .read_model_page(
            "alice",
            "board",
            "q/",
            None,
            500,
            Some(page.content_revision),
        )
        .unwrap();
    assert!(same.unchanged);
    assert!(same.rows.is_empty());
    assert_eq!(same.revision, 2);
    commit(&store, 2, BTreeMap::from([("q/000".into(), None)]));
    assert!(
        !store
            .read_model_page(
                "alice",
                "board",
                "q/",
                None,
                500,
                Some(page.content_revision)
            )
            .unwrap()
            .unchanged
    );
}

#[test]
fn durable_journal_survives_restart_and_old_feed_cursor_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let old_head;
    {
        let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
        append(&store, "alice", "one");
        commit(
            &store,
            0,
            BTreeMap::from([("q/one".into(), Some(json!({"status":"queued"})))]),
        );
        old_head = store.tenant_feed("alice", None, 0).unwrap().head;
        store.checkpoint().unwrap();
    }
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
    let page = store
        .read_model_page("alice", "board", "q/", None, 100, None)
        .unwrap();
    assert_eq!(page.rows["q/one"]["status"], "queued");
    assert_eq!(page.checkpoint, Some(old_head));
    assert!(store.tenant_feed("alice", Some(old_head), 100).is_err());
    let head = store.tenant_feed("alice", None, 0).unwrap().head;
    assert_ne!(head.epoch, old_head.epoch);
}

#[test]
fn evicting_one_tenant_preserves_other_tenants_feed_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
    append(&store, "alice", "alice-one");
    append(&store, "bob", "bob-one");
    store.checkpoint().unwrap();
    store.flush_storage().unwrap();
    let alice = store.tenant_feed("alice", None, 0).unwrap().head;
    let bob = store.tenant_feed("bob", None, 0).unwrap().head;
    assert!(alice.epoch < 1_u64 << 53);
    store.evict_tenant("alice");
    assert!(!store.is_tenant_loaded("alice"));
    append(&store, "bob", "bob-two");
    let next = store.tenant_feed("bob", Some(bob), 100).unwrap();
    assert_eq!(next.events.len(), 1);
    assert_eq!(next.events[0].entity_id, "bob-two");
    assert!(store.tenant_feed("alice", Some(alice), 100).is_err());
}

#[test]
fn model_cache_eviction_restores_durable_state() {
    let store = EventStore::new();
    append(&store, "alice", "one");
    let checkpoint = store.tenant_feed("alice", None, 0).unwrap().head;
    for index in 0..40 {
        store
            .commit_read_model(
                "alice",
                &format!("board-{index}"),
                ModelCommit {
                    expected_revision: 0,
                    checkpoint,
                    ready: true,
                    reset: false,
                    prune: false,
                    changes: BTreeMap::from([("q/one".into(), Some(json!(index)))]),
                },
            )
            .unwrap();
    }
    assert_eq!(
        store
            .read_model_page("alice", "board-0", "q/", None, 10, None)
            .unwrap()
            .rows["q/one"],
        0
    );
    assert_eq!(
        store
            .read_model_page("alice", "board-39", "q/", None, 10, None)
            .unwrap()
            .rows["q/one"],
        39
    );
}

#[test]
fn same_model_name_has_independent_tenant_write_revisions() {
    let store = EventStore::new();
    for tenant in ["alice", "bob"] {
        append(&store, tenant, &format!("{tenant}-one"));
        let checkpoint = store.tenant_feed(tenant, None, 0).unwrap().head;
        let result = store.commit_read_model(
            tenant,
            "board",
            ModelCommit {
                expected_revision: 0,
                checkpoint,
                ready: true,
                reset: false,
                prune: false,
                changes: BTreeMap::from([("owner".into(), Some(json!(tenant)))]),
            },
        );
        assert_eq!(result.unwrap(), 1, "independent revision for {tenant}");
        assert_eq!(
            store
                .read_model_page(tenant, "board", "", None, 10, None)
                .unwrap()
                .rows["owner"],
            tenant
        );
    }
}

#[test]
fn read_model_restores_when_tenant_history_exceeds_strict_budget() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
        for index in 0..40 {
            store
                .ingest(
                    &Event::from_strings(
                        "item.changed".into(),
                        format!("bulk-{index}"),
                        "alice".into(),
                        json!({"blob": "x".repeat(2048)}),
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        commit(
            &store,
            0,
            BTreeMap::from([("q/one".into(), Some(json!({"status":"queued"})))]),
        );
        commit(
            &store,
            1,
            BTreeMap::from([("q/two".into(), Some(json!({"status":"done"})))]),
        );
        store.flush_storage().unwrap();
    }
    let mut config = EventStoreConfig::with_persistence(dir.path());
    config.strict_archive_limits.max_uncompressed_bytes = 16 * 1024;
    let store = EventStore::with_config(config);
    assert!(
        store.tenant_feed("alice", None, 40).is_err(),
        "the tenant's history must exceed the strict budget for this test to mean anything"
    );
    let page = store
        .read_model_page("alice", "board", "q/", None, 100, None)
        .unwrap();
    assert_eq!(page.revision, 2);
    assert_eq!(page.rows["q/one"]["status"], "queued");
    assert_eq!(page.rows["q/two"]["status"], "done");
}

fn model_entity(tenant: &str, name: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut identity = Sha256::new();
    identity.update(tenant.as_bytes());
    identity.update([0]);
    identity.update(name.as_bytes());
    format!("read-model:{:x}", identity.finalize())
}

fn planted(expected_revision: u64, reset: bool, key: &str) -> Value {
    serde_json::to_value(ModelCommit {
        expected_revision,
        checkpoint: FeedCursor::default(),
        ready: true,
        reset,
        prune: false,
        changes: BTreeMap::from([(key.to_owned(), Some(json!(key)))]),
    })
    .unwrap()
}

/// Writes `payloads` as model `board`'s journal, versions 1..=n, straight into
/// the archive so it can hold what the commit API would refuse, then reads the
/// model from a fresh store, which restores it from the archive.
fn restore_planted(payloads: Vec<Value>) -> allsource_core::Result<Vec<String>> {
    let dir = tempfile::tempdir().unwrap();
    let journal: Vec<Event> = payloads
        .into_iter()
        .zip(1..)
        .map(|(payload, version)| {
            Event::reconstruct_from_strings(
                uuid::Uuid::new_v4(),
                MODEL_EVENT.into(),
                model_entity("alice", "board"),
                "alice".into(),
                payload,
                chrono::Utc::now(),
                None,
                version,
            )
        })
        .collect();
    allsource_core::infrastructure::persistence::ParquetStorage::new(dir.path())
        .unwrap()
        .write_atomic_parquet("alice", "planted", &journal)
        .unwrap();
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
    let page = store.read_model_page("alice", "board", "", None, 100, None)?;
    Ok(page.rows.into_keys().collect())
}

#[test]
fn restore_folds_from_the_newest_reset_past_a_gap_below_it() {
    let rows = restore_planted(vec![
        planted(0, false, "old/a"),
        planted(7, false, "old/b"),
        planted(8, true, "new/c"),
        planted(9, false, "new/d"),
    ])
    .unwrap();
    assert_eq!(rows, vec!["new/c", "new/d"]);
}

#[test]
fn restore_folds_from_the_newest_reset_past_an_undecodable_payload_below_it() {
    let rows = restore_planted(vec![
        planted(0, false, "old/a"),
        json!({"not": "a commit"}),
        planted(5, true, "new/c"),
        planted(6, false, "new/d"),
    ])
    .unwrap();
    assert_eq!(rows, vec!["new/c", "new/d"]);
}

#[test]
fn restore_folds_from_the_newest_reset_past_a_rejected_change_below_it() {
    let rows = restore_planted(vec![
        planted(0, false, &"k".repeat(600)),
        planted(1, true, "new/c"),
        planted(2, false, "new/d"),
    ])
    .unwrap();
    assert_eq!(rows, vec!["new/c", "new/d"]);
}

/// Two commits share the newest reset's version and the lower id is not the
/// reset, a journal the trim refuses as `duplicate_version`. A fold from 0
/// reads it in (version, id) order; restore must reach the same state.
#[test]
fn restore_from_the_newest_reset_matches_a_fold_from_zero_on_a_duplicate_version() {
    use allsource_core::{
        infrastructure::persistence::ParquetStorage, store::read_model::fold_journal,
    };
    let entity = model_entity("alice", "board");
    let row = |id: u128, version: i64, payload: Value| {
        Event::reconstruct_from_strings(
            uuid::Uuid::from_u128(id),
            MODEL_EVENT.into(),
            entity.clone(),
            "alice".into(),
            payload,
            chrono::Utc::now(),
            None,
            version,
        )
    };
    let journal = vec![
        row(1, 1, planted(0, false, "old/a")),
        row(2, 2, planted(1, false, "old/b")),
        row(3, 2, planted(2, true, "new/c")),
        row(4, 3, planted(3, false, "new/d")),
    ];
    let from_zero = fold_journal(0, journal.iter().map(Event::payload)).unwrap();

    let dir = tempfile::tempdir().unwrap();
    ParquetStorage::new(dir.path())
        .unwrap()
        .write_atomic_parquet("alice", "snapshot.duplicate-version", &journal)
        .unwrap();
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
    let page = store
        .read_model_page("alice", "board", "", None, 100, None)
        .unwrap();
    assert_eq!(page.revision, from_zero.revision);
    assert_eq!(page.rows, from_zero.rows);
}

#[test]
fn restore_fails_closed_on_an_undecodable_payload_after_the_newest_reset() {
    let result = restore_planted(vec![planted(0, true, "new/c"), json!({"not": "a commit"})]);
    assert!(result.is_err());
}
