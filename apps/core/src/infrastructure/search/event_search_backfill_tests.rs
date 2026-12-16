use super::*;
use crate::infrastructure::search::{
    backfill::BackfillPage, remote_embedder::EMBEDDING_DIMENSIONS,
};
use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicBool, AtomicUsize},
};

/// Bag-of-words hashed into the embedding space; records every text it saw.
#[derive(Default)]
struct Recording {
    seen: StdMutex<Vec<String>>,
    down: AtomicBool,
    /// Panics on any text containing "boom": an internal failure of the
    /// embedding task rather than a refused input.
    boom: AtomicBool,
}

impl QueryEmbedder for Recording {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        if self.down.load(Ordering::SeqCst) {
            return Err(AllSourceError::InternalError(
                "embedding service down".into(),
            ));
        }
        assert!(
            !(self.boom.load(Ordering::SeqCst) && text.contains("boom")),
            "embedder crashed"
        );
        if text.contains("poison") {
            return Err(AllSourceError::InvalidInput("refused".into()));
        }
        self.seen.lock().unwrap().push(text.to_string());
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

fn ingest(store: &EventStore, tenant: &str, text: &str) -> Uuid {
    let event = Event::from_strings(
        "note.added".to_string(),
        "n-1".to_string(),
        tenant.to_string(),
        serde_json::json!({ "text": text }),
        None,
    )
    .unwrap();
    let id = event.id();
    store.ingest(&event).unwrap();
    id
}

fn state_of(search: &EventSearch, tenant: &str) -> Option<TenantSearchState> {
    search.enrollment().state(tenant)
}

#[tokio::test]
async fn backfill_pages_one_tenant_through_its_feed_and_only_that_tenant() {
    let store = Arc::new(EventStore::new());
    for i in 0..1200 {
        ingest(&store, "t1", &format!("note {i}"));
    }
    ingest(&store, "t2", "other tenant secret");
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);

    assert!(matches!(
        search.admit("t1"),
        Err(EventSearchError::IndexBuilding(_))
    ));
    assert_eq!(search.catch_up().await.unwrap(), 1200);

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert!(search.admit("t1").is_ok());
    assert_eq!(search.indexed_len().await, 1200);
    assert!(
        !embedder
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.contains("other tenant"))
    );
}

/// Serves scripted pages and records the cursor of each call.
struct ScriptedSource {
    pages: StdMutex<VecDeque<Result<BackfillPage>>>,
    cursors: StdMutex<Vec<Option<FeedCursor>>>,
    loads: AtomicUsize,
}

impl BackfillSource for ScriptedSource {
    fn load(&self, _tenant_id: &str) -> Result<()> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn page(&self, _tenant_id: &str, cursor: Option<FeedCursor>) -> Result<BackfillPage> {
        self.cursors.lock().unwrap().push(cursor);
        self.pages.lock().unwrap().pop_front().unwrap()
    }
}

fn note(tenant: &str, n: u128) -> Event {
    Event::reconstruct_from_strings(
        Uuid::from_u128(n),
        "note.added".into(),
        "n".into(),
        tenant.into(),
        serde_json::json!({ "text": format!("note {n}") }),
        Utc::now(),
        None,
        1,
    )
}

fn page(events: Vec<Event>, epoch: u64, position: usize, caught_up: bool) -> Result<BackfillPage> {
    Ok(BackfillPage {
        events,
        cursor: FeedCursor { epoch, position },
        caught_up,
    })
}

#[tokio::test]
async fn backfill_restarts_from_the_start_on_an_evicted_feed_or_a_new_epoch() {
    let c = |epoch, position| Some(FeedCursor { epoch, position });
    let source = Arc::new(ScriptedSource {
        pages: StdMutex::new(VecDeque::from([
            page(vec![note("t1", 1)], 1, 1, false),
            Err(AllSourceError::StorageError(
                "feed index was evicted; retry".into(),
            )),
            page(vec![note("t1", 1), note("t1", 2)], 1, 2, false),
            page(vec![note("t1", 3)], 2, 1, false),
            page(
                vec![note("t1", 1), note("t1", 2), note("t1", 3)],
                2,
                3,
                true,
            ),
        ])),
        cursors: StdMutex::new(Vec::new()),
        loads: AtomicUsize::new(0),
    });
    let search = EventSearch::with_backfill_source(
        Arc::new(EventStore::new()),
        Enrollment::in_memory(),
        Arc::clone(&source) as Arc<dyn BackfillSource>,
    )
    .unwrap();
    search.set_embedder(Arc::new(Recording::default()));
    let _ = search.admit("t1");

    assert_eq!(search.catch_up().await.unwrap(), 3);

    assert_eq!(
        *source.cursors.lock().unwrap(),
        vec![None, c(1, 1), None, c(1, 2), None]
    );
    assert_eq!(source.loads.load(Ordering::SeqCst), 3);
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 3);
}

#[tokio::test]
async fn a_broadcast_lag_re_backfills_ready_tenants_while_they_keep_answering() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();
    assert!(search.admit("t1").is_ok());

    // More than the store's broadcast ring holds.
    for i in 0..1100 {
        ingest(&store, "t1", &format!("burst {i}"));
    }
    assert!(search.admit("t1").is_ok());
    search.catch_up().await.unwrap();

    assert!(search.admit("t1").is_ok());
    assert_eq!(search.indexed_len().await, 1100);
}

#[tokio::test]
async fn an_outage_pauses_without_strikes_and_keeps_draining_until_it_recovers() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);
    search.set_outage_pause(Duration::from_millis(40)).await;
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();

    embedder.down.store(true, Ordering::SeqCst);
    for i in 0..5 {
        ingest(&store, "t1", &format!("during outage {i}"));
    }
    assert_eq!(search.catch_up().await.unwrap(), 0);
    // Paused: drained into the retry set, nothing sent.
    for i in 0..3 {
        ingest(&store, "t1", &format!("during pause {i}"));
    }
    assert_eq!(search.catch_up().await.unwrap(), 0);
    // A long outage: every retry fails again, none counts as a strike.
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(search.catch_up().await.unwrap(), 0);
    }

    embedder.down.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(search.catch_up().await.unwrap(), 8);

    assert_eq!(search.skipped("t1").await, 0);
    assert_eq!(search.indexed_len().await, 8);
    assert!(search.admit("t1").is_ok());
}

#[tokio::test]
async fn a_refused_input_is_retried_and_skipped_on_its_third_strike_alone() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.set_embedder(Arc::new(Recording::default()));
    ingest(&store, "t1", "first note");
    let poison = ingest(&store, "t1", "poison pill");
    ingest(&store, "t1", "second note");
    let _ = search.admit("t1");

    assert_eq!(search.catch_up().await.unwrap(), 2);
    assert_eq!(
        state_of(&search, "t1"),
        Some(TenantSearchState::Backfilling)
    );
    search.catch_up().await.unwrap();
    assert_eq!(search.skipped("t1").await, 0);
    search.catch_up().await.unwrap();

    assert_eq!(search.skipped("t1").await, 1);
    assert!(!search.indexer.lock().await.indexed.contains(&poison));
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    search.catch_up().await.unwrap();
    assert_eq!(search.skipped("t1").await, 1);
}

#[tokio::test]
async fn nothing_is_indexed_before_an_expected_embedder_is_installed() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.expect_embedder();
    let id = ingest(&store, "t1", "quarterly forecast");
    let _ = search.admit("t1");

    assert_eq!(search.catch_up().await.unwrap(), 0);
    assert_eq!(
        state_of(&search, "t1"),
        Some(TenantSearchState::Backfilling)
    );
    assert_eq!(search.indexed_len().await, 0);

    search.set_embedder(Arc::new(Recording::default()));
    assert_eq!(search.catch_up().await.unwrap(), 1);
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    let hits = search
        .semantic(
            "t1",
            &SemanticSearchParams {
                query: "quarterly forecast".into(),
                ..SemanticSearchParams::default()
            },
        )
        .unwrap();
    assert_eq!(hits[0].event_id, id);
}

#[tokio::test]
async fn a_cold_tenant_is_backfilled_only_after_its_first_search() {
    let dir = tempfile::TempDir::new().unwrap();
    let system = Arc::new(SystemMetadataStore::new(dir.path()).unwrap());
    Enrollment::boot(
        Some(Arc::clone(&system)),
        Utc::now(),
        chrono::Duration::days(30),
    )
    .admit("t1", Utc::now())
    .unwrap();
    let store = Arc::new(EventStore::new());
    for i in 0..3 {
        ingest(&store, "t1", &format!("history {i}"));
    }
    let search = EventSearch::boot(Arc::clone(&store), Some(system)).unwrap();
    search.set_embedder(Arc::new(Recording::default()));

    assert_eq!(search.catch_up().await.unwrap(), 0);
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Cold));

    assert!(matches!(
        search.admit("t1"),
        Err(EventSearchError::IndexBuilding(_))
    ));
    assert_eq!(search.catch_up().await.unwrap(), 3);
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
}

#[tokio::test]
async fn live_events_of_unenrolled_tenants_never_reach_the_embedder() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();

    ingest(&store, "t1", "enrolled text");
    ingest(&store, "t2", "unenrolled secret");
    assert_eq!(search.catch_up().await.unwrap(), 1);

    let seen = embedder.seen.lock().unwrap().clone();
    assert_eq!(seen, vec!["enrolled text".to_string()]);
}

#[tokio::test]
async fn a_retry_overflow_while_finishing_pages_the_tenant_again() {
    let store = Arc::new(EventStore::new());
    ingest(&store, "t1", "before enrollment");
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);
    search.set_outage_pause(Duration::from_millis(1)).await;
    let _ = search.admit("t1");

    // The feed is paged while the service is down: its one event waits in the
    // retry set and the tenant is finishing, not ready.
    embedder.down.store(true, Ordering::SeqCst);
    search.catch_up().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    search.catch_up().await.unwrap();
    assert_eq!(
        state_of(&search, "t1"),
        Some(TenantSearchState::Backfilling)
    );

    // More live events than the retry set holds, drained in chunks smaller
    // than the broadcast ring so none is lost to a lag.
    let live = MAX_RETRY_PER_TENANT + 50;
    for chunk in 0..live.div_ceil(900) {
        for i in 0..900.min(live - chunk * 900) {
            ingest(&store, "t1", &format!("live {chunk} {i}"));
        }
        search.catch_up().await.unwrap();
    }

    embedder.down.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(5)).await;
    for _ in 0..10 {
        search.catch_up().await.unwrap();
    }

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 1 + live);
    assert_eq!(search.skipped("t1").await, 0);
}

#[tokio::test]
async fn a_retry_overflow_mid_paging_pages_the_tenant_from_the_start() {
    let store = Arc::new(EventStore::new());
    // Two feed pages: the first one fails to embed and its cursor moves on.
    let history = 600;
    for i in 0..history {
        ingest(&store, "t1", &format!("history {i}"));
    }
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);
    // A pause longer than the whole burst: paging stays behind its first
    // page while the retry set overflows.
    search.set_outage_pause(Duration::from_secs(3)).await;
    let _ = search.admit("t1");

    embedder.down.store(true, Ordering::SeqCst);
    search.catch_up().await.unwrap();
    assert_eq!(search.indexed_len().await, 0);

    let live = MAX_RETRY_PER_TENANT + 50;
    for chunk in 0..live.div_ceil(900) {
        for i in 0..900.min(live - chunk * 900) {
            ingest(&store, "t1", &format!("live {chunk} {i}"));
        }
        search.catch_up().await.unwrap();
    }

    embedder.down.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(3100)).await;
    for _ in 0..10 {
        search.catch_up().await.unwrap();
    }

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, history + live);
    assert_eq!(search.skipped("t1").await, 0);
}

#[tokio::test]
async fn a_broadcast_lag_while_finishing_pages_the_tenant_again() {
    let store = Arc::new(EventStore::new());
    ingest(&store, "t1", "before enrollment");
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);
    search.set_outage_pause(Duration::from_millis(1)).await;
    let _ = search.admit("t1");

    embedder.down.store(true, Ordering::SeqCst);
    search.catch_up().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    search.catch_up().await.unwrap();
    assert_eq!(
        state_of(&search, "t1"),
        Some(TenantSearchState::Backfilling)
    );

    // More than the store's broadcast ring holds, with no drain in between.
    for i in 0..1100 {
        ingest(&store, "t1", &format!("burst {i}"));
    }

    embedder.down.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(5)).await;
    for _ in 0..10 {
        search.catch_up().await.unwrap();
    }

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 1 + 1100);
}

#[tokio::test]
async fn a_re_enrolled_tenant_tries_its_skipped_events_again() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.set_embedder(Arc::new(Recording::default()));
    ingest(&store, "t1", "first note");
    ingest(&store, "t1", "poison pill");
    let _ = search.admit("t1");
    for _ in 0..4 {
        search.catch_up().await.unwrap();
    }
    assert_eq!(search.skipped("t1").await, 1);

    let unenrolling = Arc::clone(&search);
    tokio::task::spawn_blocking(move || unenrolling.unenroll("t1"))
        .await
        .unwrap()
        .unwrap();
    let _ = search.admit("t1");
    for _ in 0..4 {
        search.catch_up().await.unwrap();
    }

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 1);
    assert_eq!(search.skipped("t1").await, 1);
}

#[tokio::test]
async fn a_purge_landing_after_re_enrollment_pages_the_tenant_again() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.set_embedder(Arc::new(Recording::default()));
    for i in 0..3 {
        ingest(&store, "t1", &format!("note {i}"));
    }
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));

    // The window between unenroll and its purge: the tenant re-enrolls and
    // turns ready on the entries the purge is about to delete.
    search.enrollment().unenroll("t1", Utc::now()).unwrap();
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    search.purge("t1").await.unwrap();

    assert_ne!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    for _ in 0..3 {
        search.catch_up().await.unwrap();
    }
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 3);
}

#[tokio::test]
async fn a_retry_batch_lost_to_an_internal_error_pages_its_tenant_again() {
    let store = Arc::new(EventStore::new());
    ingest(&store, "t1", "boom history");
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    let embedder = Arc::new(Recording::default());
    search.set_embedder(Arc::clone(&embedder) as Arc<dyn QueryEmbedder>);
    search.set_outage_pause(Duration::from_millis(1)).await;
    let _ = search.admit("t1");

    // The feed is paged during an outage: its event waits in the retry set.
    embedder.down.store(true, Ordering::SeqCst);
    search.catch_up().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    search.catch_up().await.unwrap();

    // The retry batch is taken and the embedding task panics on it.
    embedder.down.store(false, Ordering::SeqCst);
    embedder.boom.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(search.catch_up().await.is_err());

    embedder.boom.store(false, Ordering::SeqCst);
    for _ in 0..5 {
        let _ = search.catch_up().await;
    }
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 1);
}

#[tokio::test]
async fn a_re_enrolled_tenant_starts_its_refused_events_at_zero_strikes() {
    let store = Arc::new(EventStore::new());
    let search = EventSearch::new(Arc::clone(&store)).unwrap();
    search.set_embedder(Arc::new(Recording::default()));
    ingest(&store, "t1", "poison pill");
    let _ = search.admit("t1");
    // Two refusals: one short of being skipped.
    search.catch_up().await.unwrap();
    search.catch_up().await.unwrap();
    assert_eq!(search.skipped("t1").await, 0);

    let unenrolling = Arc::clone(&search);
    tokio::task::spawn_blocking(move || unenrolling.unenroll("t1"))
        .await
        .unwrap()
        .unwrap();
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();

    assert_eq!(search.skipped("t1").await, 0);
    search.catch_up().await.unwrap();
    search.catch_up().await.unwrap();
    assert_eq!(search.skipped("t1").await, 1);
}
