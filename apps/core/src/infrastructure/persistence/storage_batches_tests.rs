use super::{super::ParquetStorage, *};
use tempfile::TempDir;

const TENANT: &str = "synthetic-batches";
const MODEL: &str = "read-model:synthetic";

fn event(event_type: &str, entity: &str) -> Event {
    Event::from_strings(
        event_type.into(),
        entity.into(),
        TENANT.into(),
        serde_json::json!({"synthetic": true}),
        None,
    )
    .unwrap()
}

fn commit() -> Event {
    event(MODEL_EVENT, MODEL)
}

#[test]
fn sequence_orders_queued_events_and_batch_head_holds_the_lowest() {
    let mut batches = Batches::default();
    batches.push(
        TENANT,
        [event("synthetic.a", "e"), event("synthetic.b", "e")],
    );
    assert_eq!(batches.last_seq(), 2);
    assert_eq!(batches.durability_through(0), Durability::Durable);
    assert_eq!(batches.durability_through(1), Durability::Queued);

    let (id, taken) = batches.take(TENANT).unwrap();
    assert_eq!(batches.durability_through(2), Durability::InFlight);
    batches.push(TENANT, [event("synthetic.c", "e")]);
    batches.requeue(TENANT, id, taken);
    assert_eq!(batches[TENANT].len(), 3);
    assert_eq!(batches[TENANT][2].event_type_str(), "synthetic.c");
    assert_eq!(batches.durability_through(1), Durability::Queued);

    let (id, _) = batches.take(TENANT).unwrap();
    batches.finish(TENANT, id);
    assert_eq!(batches.durability_through(3), Durability::Durable);
}

#[test]
fn overlapping_takes_keep_separate_in_flight_entries() {
    let mut batches = Batches::default();
    batches.push(TENANT, [commit()]);
    let (first, _) = batches.take(TENANT).unwrap();
    batches.push(TENANT, [commit()]);
    let (second, _) = batches.take(TENANT).unwrap();
    assert_ne!(first, second);
    assert_eq!(batches.in_flight_count(TENANT), 2);
    assert_eq!(batches.pending_commits(TENANT, MODEL).len(), 2);
    batches.finish(TENANT, first);
    assert_eq!(batches.pending_commits(TENANT, MODEL).len(), 1);
}

#[test]
fn pending_commits_reads_only_that_entitys_commits() {
    let mut batches = Batches::default();
    batches.push(
        TENANT,
        [
            commit(),
            event("synthetic.a", MODEL),
            event(MODEL_EVENT, "read-model:other"),
        ],
    );
    assert_eq!(batches.pending_commits(TENANT, MODEL).len(), 1);
    assert!(batches.pending_commits("other-tenant", MODEL).is_empty());
}

#[test]
fn a_restore_during_a_flush_sees_the_batch_in_flight() {
    let directory = TempDir::new().unwrap();
    let storage = Arc::new(ParquetStorage::new(directory.path()).unwrap());
    storage.append_event(commit()).unwrap();
    let pause = Pause::new();
    storage.hooks.lock().unwrap().after_take = Some(Arc::clone(&pause));
    let flusher = {
        let storage = Arc::clone(&storage);
        std::thread::spawn(move || storage.flush())
    };
    pause.wait_reached();
    assert_eq!(storage.pending_for_entity(TENANT, MODEL).len(), 1);
    assert_eq!(storage.in_flight_count(TENANT), 1);
    pause.release();
    flusher.join().unwrap().unwrap();
    assert_eq!(storage.in_flight_count(TENANT), 0);
    assert!(storage.pending_for_entity(TENANT, MODEL).is_empty());
    assert_eq!(
        storage.durability_through(storage.last_seq()),
        Durability::Durable
    );
}

#[test]
fn a_failed_write_requeues_and_reports_queued() {
    let directory = TempDir::new().unwrap();
    let storage = ParquetStorage::new(directory.path()).unwrap();
    storage.append_event(commit()).unwrap();
    storage.hooks.lock().unwrap().fail_writes = 1;
    assert!(storage.flush().is_err());
    assert_eq!(
        storage.durability_through(storage.last_seq()),
        Durability::Queued
    );
    assert_eq!(storage.pending_for_entity(TENANT, MODEL).len(), 1);
    storage.flush().unwrap();
    assert_eq!(
        storage.durability_through(storage.last_seq()),
        Durability::Durable
    );
}
