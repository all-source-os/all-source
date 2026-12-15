use super::*;
use crate::domain::value_objects::system_stream::system_entity_id_value;
use tempfile::TempDir;

fn system(dir: &TempDir) -> Arc<SystemMetadataStore> {
    Arc::new(SystemMetadataStore::new(dir.path()).unwrap())
}

fn events(store: &SystemMetadataStore, event_type: &str) -> Vec<String> {
    store
        .read_stream(SystemDomain::Search)
        .into_iter()
        .filter(|e| e.event_type_str() == event_type)
        .map(|e| e.payload()["tenant_id"].as_str().unwrap().to_string())
        .collect()
}

fn at(day: u32) -> DateTime<Utc> {
    format!("2026-12-{day:02}T10:00:00Z").parse().unwrap()
}

fn booted(store: &Arc<SystemMetadataStore>, now: DateTime<Utc>) -> Enrollment {
    Enrollment::boot(
        Some(Arc::clone(store)),
        now,
        Duration::days(DEFAULT_IDLE_DAYS),
    )
}

#[test]
fn enrollment_first_admit_records_one_event_and_backfills() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    let enrollment = booted(&store, at(1));

    assert_eq!(
        enrollment.admit("t1", at(1)).unwrap(),
        TenantSearchState::Backfilling
    );
    assert_eq!(
        enrollment.admit("t1", at(1)).unwrap(),
        TenantSearchState::Backfilling
    );

    assert_eq!(events(&store, search_events::TENANT_ENROLLED), vec!["t1"]);
    assert!(enrollment.indexes("t1"));
    assert!(!enrollment.indexes("t2"));
    let event = &store.read_stream(SystemDomain::Search)[0];
    assert_eq!(event.entity_id_str(), "_system:search:t1");
    assert_eq!(event.payload()["at"], serde_json::json!(at(1)));
}

#[test]
fn enrollment_concurrent_first_admits_write_one_event() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    let enrollment = Arc::new(booted(&store, at(1)));

    let threads: Vec<_> = (0..8)
        .map(|_| {
            let enrollment = Arc::clone(&enrollment);
            std::thread::spawn(move || enrollment.admit("t1", at(1)).unwrap())
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    assert_eq!(events(&store, search_events::TENANT_ENROLLED), vec!["t1"]);
}

#[test]
fn enrollment_boot_fold_restores_tenants_cold_and_survives_reopen() {
    let dir = TempDir::new().unwrap();
    {
        let store = system(&dir);
        let enrollment = booted(&store, at(1));
        enrollment.admit("t1", at(1)).unwrap();
        enrollment.admit("t2", at(1)).unwrap();
        enrollment.unenroll("t2", at(2)).unwrap();
    }

    let store = system(&dir);
    let enrollment = booted(&store, at(3));

    assert_eq!(enrollment.state("t1"), Some(TenantSearchState::Cold));
    assert_eq!(enrollment.state("t2"), None);
    assert!(enrollment.indexes("t1"));
    assert_eq!(
        enrollment.admit("t1", at(3)).unwrap(),
        TenantSearchState::Backfilling
    );
    assert_eq!(
        events(&store, search_events::TENANT_ENROLLED),
        vec!["t1", "t2"]
    );
}

#[test]
fn enrollment_survives_a_checkpoint_and_the_event_store_system_retention() {
    let dir = TempDir::new().unwrap();
    {
        let store = system(&dir);
        booted(&store, at(1)).admit("t1", at(1)).unwrap();
        // Event-store retention applies to the event store's `_system` tenant,
        // never to this store: only a checkpoint compacts it.
        let capture = store.capture(0).unwrap();
        assert_eq!(capture.verbatim.len(), 1);
    }
    let store = system(&dir);
    assert_eq!(
        booted(&store, at(1) + Duration::days(29)).state("t1"),
        Some(TenantSearchState::Cold)
    );
}

#[test]
fn enrollment_checkpoint_keeps_the_latest_events_per_tenant() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    let enrollment = booted(&store, at(1));
    enrollment.admit("t1", at(1)).unwrap();
    for day in 2..6 {
        enrollment.admit("t1", at(day)).unwrap();
    }
    enrollment.admit("t2", at(1)).unwrap();
    enrollment.unenroll("t2", at(2)).unwrap();
    assert_eq!(store.read_stream(SystemDomain::Search).len(), 7);

    let capture = store.capture(0).unwrap();
    let kept: Vec<(String, String)> = capture
        .verbatim
        .iter()
        .map(|(_, e)| {
            (
                e.payload()["tenant_id"].as_str().unwrap().to_string(),
                e.event_type_str().to_string(),
            )
        })
        .collect();

    assert_eq!(
        kept,
        vec![
            ("t1".to_string(), search_events::TENANT_ENROLLED.to_string()),
            ("t1".to_string(), search_events::TENANT_SEARCHED.to_string()),
            (
                "t2".to_string(),
                search_events::TENANT_UNENROLLED.to_string()
            ),
        ]
    );
    assert_eq!(
        capture.verbatim[1].1.payload()["at"],
        serde_json::json!(at(5))
    );
}

#[test]
fn enrollment_records_a_search_at_most_once_a_day() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    let enrollment = booted(&store, at(1));

    enrollment.admit("t1", at(1)).unwrap();
    enrollment.admit("t1", at(1) + Duration::hours(3)).unwrap();
    assert!(events(&store, search_events::TENANT_SEARCHED).is_empty());

    enrollment.admit("t1", at(2)).unwrap();
    enrollment.admit("t1", at(2) + Duration::hours(5)).unwrap();
    assert_eq!(events(&store, search_events::TENANT_SEARCHED).len(), 1);

    enrollment.admit("t1", at(3)).unwrap();
    assert_eq!(events(&store, search_events::TENANT_SEARCHED).len(), 2);
}

#[test]
fn enrollment_idle_tenant_is_unenrolled_at_boot() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    {
        let enrollment = booted(&store, at(1));
        enrollment.admit("idle", at(1)).unwrap();
        enrollment.admit("active", at(1)).unwrap();
        enrollment.admit("active", at(10)).unwrap();
    }

    let enrollment = booted(&store, at(1) + Duration::days(DEFAULT_IDLE_DAYS));

    assert_eq!(enrollment.state("idle"), None);
    assert_eq!(enrollment.state("active"), Some(TenantSearchState::Cold));
    assert_eq!(
        events(&store, search_events::TENANT_UNENROLLED),
        vec!["idle"]
    );
    // The unenrollment is durable: the next boot does not see it again.
    let again = booted(&store, at(1) + Duration::days(DEFAULT_IDLE_DAYS));
    assert_eq!(again.state("idle"), None);
}

#[test]
fn enrollment_deleted_tenant_is_unenrolled_at_boot() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    booted(&store, at(1)).admit("gone", at(1)).unwrap();
    store
        .append_system_event(
            tenant_events::DELETED,
            system_entity_id_value(SystemDomain::Tenant, "gone"),
            serde_json::json!({}),
            None,
        )
        .unwrap();

    let enrollment = booted(&store, Utc::now());

    assert_eq!(enrollment.state("gone"), None);
    assert_eq!(
        events(&store, search_events::TENANT_UNENROLLED),
        vec!["gone"]
    );
}

#[tokio::test]
async fn enrollment_tenant_delete_unenrolls_at_runtime_and_stops_indexing() {
    let dir = TempDir::new().unwrap();
    let store = system(&dir);
    let events_store = Arc::new(crate::store::EventStore::new());
    let search = crate::infrastructure::search::EventSearch::boot(
        Arc::clone(&events_store),
        Some(Arc::clone(&store)),
    )
    .unwrap();
    let _ = search.admit("t1");
    assert!(search.enrollment().indexes("t1"));

    assert!(search.unenroll("t1").unwrap());

    assert!(!search.enrollment().indexes("t1"));
    assert_eq!(events(&store, search_events::TENANT_UNENROLLED), vec!["t1"]);
    assert!(!search.unenroll("t1").unwrap());
}

#[test]
fn enrollment_without_a_system_store_is_in_memory() {
    let enrollment = Enrollment::boot(None, at(1), Duration::days(DEFAULT_IDLE_DAYS));
    assert_eq!(
        enrollment.admit("t1", at(1)).unwrap(),
        TenantSearchState::Backfilling
    );
    assert!(enrollment.indexes("t1"));
}

#[test]
fn enrollment_idle_days_env_defaults_to_30() {
    assert_eq!(idle_from_env(), Duration::days(DEFAULT_IDLE_DAYS));
}
