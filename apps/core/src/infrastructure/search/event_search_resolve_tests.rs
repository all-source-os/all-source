use super::*;
use crate::{
    infrastructure::search::{backfill::BackfillPage, remote_embedder::EMBEDDING_DIMENSIONS},
    store::EventStoreConfig,
};
use std::sync::Mutex as StdMutex;

struct Words;

impl QueryEmbedder for Words {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut v = vec![0.0f32; EMBEDDING_DIMENSIONS];
        for word in text.split_whitespace() {
            let bucket = word
                .bytes()
                .fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
            v[bucket % EMBEDDING_DIMENSIONS] += 1.0;
        }
        v[0] += 0.01;
        Ok(v)
    }
}

fn event(tenant: &str, entity: &str, text: &str) -> Event {
    Event::from_strings(
        "note.added".to_string(),
        entity.to_string(),
        tenant.to_string(),
        serde_json::json!({ "text": text }),
        None,
    )
    .unwrap()
}

/// Backfill from fixed events, so a store whose loads are blocked can
/// still be indexed.
struct Fixed(StdMutex<Option<Vec<Event>>>);

impl BackfillSource for Fixed {
    fn load(&self, _tenant_id: &str) -> Result<()> {
        Ok(())
    }

    fn page(&self, _tenant_id: &str, _cursor: Option<FeedCursor>) -> Result<BackfillPage> {
        Ok(BackfillPage {
            events: self.0.lock().unwrap().take().unwrap_or_default(),
            cursor: FeedCursor::default(),
            caught_up: true,
        })
    }
}

fn hybrid(search: &EventSearch, tenant: &str, query: &str) -> Vec<EventSearchHit> {
    search
        .hybrid(
            tenant,
            HybridSearchParams {
                query: query.into(),
                ..HybridSearchParams::default()
            },
        )
        .unwrap()
        .hits
}

fn drops(store: &EventStore) -> (u64, u64) {
    let metrics = store.metrics();
    (
        metrics.search().cross_tenant_drops_total.get(),
        metrics.search().stale_drops_total.get(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_hydrates_an_evicted_tenant_and_purges_nothing() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(EventStore::with_config(EventStoreConfig::with_persistence(
        dir.path(),
    )));
    let first = event("t1", "n-1", "quarterly forecast");
    store.ingest(&first).unwrap();
    store
        .ingest(&event("t1", "n-2", "release checklist"))
        .unwrap();
    store.flush_storage().unwrap();
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.set_embedder(Arc::new(Words));
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();
    assert_eq!(search.indexed_len().await, 2);

    store.evict_tenant("t1");
    assert!(store.resident_event_for_tenant(&first.id(), "t1").is_none());

    let found = tokio::task::spawn_blocking({
        let search = Arc::clone(&search);
        move || hybrid(&search, "t1", "quarterly forecast")
    })
    .await
    .unwrap();

    assert_eq!(found[0].event_id, first.id());
    assert_eq!(
        found[0].payload,
        serde_json::json!({ "text": "quarterly forecast" })
    );
    assert_eq!(drops(&store), (0, 0));
    assert_eq!(search.indexed_len().await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_answers_unavailable_when_hydration_fails_and_purges_nothing() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut store = EventStore::with_config(EventStoreConfig::with_persistence(dir.path()));
    let note = event("t1", "n-1", "quarterly forecast");
    store.ingest(&note).unwrap();
    store.flush_storage().unwrap();
    store.evict_tenant("t1");
    store.block_tenant_loads_for_test("t1", Duration::from_millis(20));
    let store = Arc::new(store);
    let search = EventSearch::with_backfill_source(
        Arc::clone(&store),
        Enrollment::in_memory(),
        Arc::new(Fixed(StdMutex::new(Some(vec![note])))),
    )
    .unwrap();
    search.set_embedder(Arc::new(Words));
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();
    assert_eq!(search.indexed_len().await, 1);

    let result = tokio::task::spawn_blocking({
        let search = Arc::clone(&search);
        move || {
            search.hybrid(
                "t1",
                HybridSearchParams {
                    query: "quarterly".into(),
                    ..HybridSearchParams::default()
                },
            )
        }
    })
    .await
    .unwrap();

    assert!(matches!(result, Err(EventSearchError::Unavailable(_))));
    assert_eq!(search.indexed_len().await, 1);
    assert_eq!(drops(&store), (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_drops_and_counts_a_hit_the_store_holds_under_another_tenant() {
    let store = Arc::new(EventStore::new());
    let theirs = event("t2", "n-1", "secret merger plans");
    store.ingest(&theirs).unwrap();
    // The index claims the same id for t1.
    let claimed = Event::reconstruct_from_strings(
        theirs.id(),
        "note.added".into(),
        "n-1".into(),
        "t1".into(),
        serde_json::json!({ "text": "secret merger plans" }),
        Utc::now(),
        None,
        1,
    );
    let search = EventSearch::with_backfill_source(
        Arc::clone(&store),
        Enrollment::in_memory(),
        Arc::new(Fixed(StdMutex::new(Some(vec![claimed])))),
    )
    .unwrap();
    search.set_embedder(Arc::new(Words));
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();

    let found = tokio::task::spawn_blocking({
        let search = Arc::clone(&search);
        move || hybrid(&search, "t1", "secret merger plans")
    })
    .await
    .unwrap();

    assert!(found.is_empty());
    assert_eq!(drops(&store), (1, 0));
    // Never purged: the entry may be the evidence of a defect.
    assert_eq!(search.indexed_len().await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_purges_an_event_that_left_the_store_once_confirmed_and_counts_it() {
    let store = Arc::new(EventStore::new());
    let kept = event("t1", "kept", "quarterly forecast kept");
    store.ingest(&kept).unwrap();
    store
        .ingest(&event("t1", "gone", "quarterly forecast gone"))
        .unwrap();
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.set_embedder(Arc::new(Words));
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();
    let bytes_before = search.tenant_bytes("t1").await;

    store.remove_entity_for_test("gone");
    let found = tokio::task::spawn_blocking({
        let search = Arc::clone(&search);
        move || hybrid(&search, "t1", "quarterly forecast")
    })
    .await
    .unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].event_id, kept.id());
    assert_eq!(drops(&store), (0, 1));
    assert_eq!(search.indexed_len().await, 1);
    assert!(search.tenant_bytes("t1").await < bytes_before);
    assert_eq!(search.total_bytes(), search.tenant_bytes("t1").await);

    tokio::task::spawn_blocking({
        let search = Arc::clone(&search);
        move || hybrid(&search, "t1", "quarterly forecast")
    })
    .await
    .unwrap();
    assert_eq!(drops(&store), (0, 1));
}
