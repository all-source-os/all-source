use super::*;
use crate::infrastructure::search::remote_embedder::EMBEDDING_DIMENSIONS;

struct Constant;

impl QueryEmbedder for Constant {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut v = vec![0.5f32; EMBEDDING_DIMENSIONS];
        v[text.len() % EMBEDDING_DIMENSIONS] = 1.0;
        Ok(v)
    }
}

fn note(store: &EventStore, tenant: &str, text: &str) -> Event {
    let event = Event::from_strings(
        "note.added".to_string(),
        "n-1".to_string(),
        tenant.to_string(),
        serde_json::json!({ "text": text }),
        None,
    )
    .unwrap();
    store.ingest(&event).unwrap();
    event
}

/// What indexing `event` charges: backfill indexes the copy its feed serves.
fn cost(event: &Event) -> u64 {
    let dto = crate::application::dto::EventDto::from(event);
    let served = Event::reconstruct_from_strings(
        dto.id,
        dto.event_type,
        dto.entity_id,
        dto.tenant_id,
        dto.payload,
        dto.timestamp,
        dto.metadata,
        dto.version,
    );
    charge_for(&served, Some(&vec![0.0; EMBEDDING_DIMENSIONS]))
}

fn searching(store: &Arc<EventStore>) -> Arc<EventSearch> {
    let search = EventSearch::new(Arc::clone(store)).unwrap();
    search.set_embedder(Arc::new(Constant));
    search
}

fn state_of(search: &EventSearch, tenant: &str) -> Option<TenantSearchState> {
    search.enrollment().state(tenant)
}

#[tokio::test]
async fn caps_charge_the_event_both_embedding_copies_and_the_source_text() {
    let store = Arc::new(EventStore::new());
    let event = note(&store, "t1", "quarterly forecast");
    let search = searching(&store);
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();

    let text = VectorSearchEngine::extract_text_from_payload(event.payload());
    let embedded = 2 * (EMBEDDING_DIMENSIONS * 4) as u64 + text.len() as u64 + 32;
    let expected = cost(&event);
    assert!(expected > embedded);
    assert_eq!(search.tenant_bytes("t1").await, expected);
    assert_eq!(search.total_bytes(), expected);
    assert_eq!(store.metrics().search().bytes.get(), expected as i64);
}

#[tokio::test]
async fn caps_a_tenant_at_its_share_and_answers_partial() {
    let store = Arc::new(EventStore::new());
    let events: Vec<Event> = (0..3)
        .map(|i| note(&store, "t1", &format!("note number {i}")))
        .collect();
    let search = searching(&store);
    search
        .set_caps(cost(&events[0]) + cost(&events[1]), u64::MAX)
        .await;
    let _ = search.admit("t1");
    search.catch_up().await.unwrap();

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Capped));
    assert_eq!(search.indexed_len().await, 2);
    assert_eq!(search.admit("t1"), Ok(true));
    assert_eq!(
        store
            .metrics()
            .search()
            .tenant_capped
            .with_label_values(&["t1"])
            .get(),
        1
    );
    // New events of a capped tenant are not indexed.
    note(&store, "t1", "after the cap");
    search.catch_up().await.unwrap();
    assert_eq!(search.indexed_len().await, 2);
}

#[tokio::test]
async fn caps_refuse_an_insert_over_the_total_and_cap_the_inserting_tenant() {
    let store = Arc::new(EventStore::new());
    let a: Vec<Event> = (0..2)
        .map(|i| note(&store, "t1", &format!("alpha {i}")))
        .collect();
    let b: Vec<Event> = (0..2)
        .map(|i| note(&store, "t2", &format!("bravo {i}")))
        .collect();
    let search = searching(&store);
    let total = cost(&a[0]) + cost(&a[1]) + cost(&b[0]);
    let _ = search.admit("t1");
    let _ = search.admit("t2");
    search.set_caps(u64::MAX / 4, total).await;
    search.catch_up().await.unwrap();

    assert!(search.total_bytes() <= total);
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(state_of(&search, "t2"), Some(TenantSearchState::Capped));
    assert_eq!(search.indexed_len().await, 3);
}

#[tokio::test]
async fn caps_refuse_enrollment_without_room_and_record_nothing() {
    let dir = tempfile::TempDir::new().unwrap();
    let system = Arc::new(SystemMetadataStore::new(dir.path()).unwrap());
    let store = Arc::new(EventStore::new());
    let search = EventSearch::boot(Arc::clone(&store), Some(Arc::clone(&system))).unwrap();
    search.set_caps(2_000, 1_000).await;

    assert!(matches!(
        search.admit("t1"),
        Err(EventSearchError::Capacity(_))
    ));
    assert_eq!(state_of(&search, "t1"), None);
    assert!(
        system
            .read_stream(crate::domain::value_objects::system_stream::SystemDomain::Search)
            .is_empty()
    );
}

#[tokio::test]
async fn caps_unenroll_frees_the_bytes_purges_every_index_and_resumes_capped_tenants() {
    let store = Arc::new(EventStore::new());
    let a: Vec<Event> = (0..2)
        .map(|i| note(&store, "t1", &format!("alpha {i}")))
        .collect();
    let b: Vec<Event> = (0..2)
        .map(|i| note(&store, "t2", &format!("bravo {i}")))
        .collect();
    let search = searching(&store);
    let _ = search.admit("t1");
    let _ = search.admit("t2");
    search
        .set_caps(u64::MAX / 4, cost(&a[0]) + cost(&a[1]) + cost(&b[0]))
        .await;
    search.catch_up().await.unwrap();
    assert_eq!(state_of(&search, "t2"), Some(TenantSearchState::Capped));
    let cached_before = search.hybrid.cached_metadata_count();

    assert!(search.unenroll("t1").unwrap());

    assert_eq!(search.tenant_bytes("t1").await, 0);
    assert_eq!(search.total_bytes(), cost(&b[0]));
    assert_eq!(search.hybrid.cached_metadata_count(), cached_before - 2);
    let found = search
        .hybrid(
            "t1",
            HybridSearchParams {
                query: "alpha".into(),
                ..HybridSearchParams::default()
            },
        )
        .unwrap();
    assert!(found.hits.is_empty());
    assert_eq!(
        state_of(&search, "t2"),
        Some(TenantSearchState::Backfilling)
    );

    search.catch_up().await.unwrap();
    assert_eq!(state_of(&search, "t2"), Some(TenantSearchState::Ready));
    assert_eq!(search.total_bytes(), cost(&b[0]) + cost(&b[1]));
}

/// Bytes the index charges per 1,000 note events against the process RSS
/// growth. Run by hand: `cargo test -p allsource-core --lib
/// caps_measure -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "measurement, run by hand"]
async fn caps_measure_bytes_per_thousand_notes() {
    fn rss_kib() -> u64 {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    }
    let store = Arc::new(EventStore::new());
    for i in 0..10_000 {
        note(
            &store,
            "t1",
            &format!(
                "meeting note {i}: agreed the code freeze starts friday, owners review the release checklist"
            ),
        );
    }
    let search = searching(&store);
    let _ = search.admit("t1");
    let before = rss_kib();
    search.catch_up().await.unwrap();
    let after = rss_kib();
    println!(
        "charged {} bytes per 1000 notes; RSS grew {} KiB per 1000 notes",
        search.total_bytes() / 10,
        (after.saturating_sub(before)) / 10
    );
}

/// The store's feed, except one read after the first fails.
struct FailsSecondRead {
    store: Arc<EventStore>,
    reads: std::sync::atomic::AtomicUsize,
}

impl super::BackfillSource for FailsSecondRead {
    fn load(&self, tenant_id: &str) -> Result<()> {
        super::BackfillSource::load(&*self.store, tenant_id)
    }

    fn page(
        &self,
        tenant_id: &str,
        cursor: Option<FeedCursor>,
    ) -> Result<crate::infrastructure::search::backfill::BackfillPage> {
        if self.reads.fetch_add(1, Ordering::SeqCst) == 1 {
            return Err(AllSourceError::InternalError("feed read failed".into()));
        }
        super::BackfillSource::page(&*self.store, tenant_id, cursor)
    }
}

#[tokio::test]
async fn caps_an_uncapped_tenant_pages_its_history_from_the_start() {
    let store = Arc::new(EventStore::new());
    let events: Vec<Event> = (0..600)
        .map(|i| note(&store, "t1", &format!("history {i:03}")))
        .collect();
    let source = Arc::new(FailsSecondRead {
        store: Arc::clone(&store),
        reads: std::sync::atomic::AtomicUsize::new(0),
    });
    let search = EventSearch::with_backfill_source(
        Arc::clone(&store),
        Enrollment::in_memory(),
        source as Arc<dyn super::BackfillSource>,
    )
    .unwrap();
    search.set_embedder(Arc::new(Constant));
    let _ = search.admit("t1");
    // The tenant's share fills inside the first page.
    let share: u64 = events[..100].iter().map(cost).sum();
    search.set_caps(share, u64::MAX / 4).await;

    // Page 1 is cut at the cap; the read after it fails, so the job keeps the
    // cursor past page 1.
    search.catch_up().await.unwrap();
    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Capped));

    search.set_caps(u64::MAX / 4, u64::MAX / 4).await;
    for _ in 0..5 {
        search.catch_up().await.unwrap();
    }

    assert_eq!(state_of(&search, "t1"), Some(TenantSearchState::Ready));
    assert_eq!(search.indexed_len().await, 600);
}
