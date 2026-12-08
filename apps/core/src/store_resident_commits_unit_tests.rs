use super::*;
use crate::store::feed::MODEL_EVENT;

fn commit(tenant: &str, entity: &str, version: i64) -> Event {
    let mut event = Event::from_strings(
        MODEL_EVENT.into(),
        entity.into(),
        tenant.into(),
        serde_json::json!({"synthetic": true}),
        None,
    )
    .unwrap();
    event.version = version;
    event
}

#[test]
fn placing_the_same_commit_twice_charges_once() {
    let mut commits = ResidentCommits::default();
    let event = commit("t", "read-model:a", 1);
    assert!(commits.place(&event));
    let charged = commits.bytes();
    assert!(charged > 0);
    assert!(!commits.place(&event));
    assert_eq!(commits.bytes(), charged);
    assert_eq!(commits.entries(), 1);
}

#[test]
fn a_wal_read_replaces_the_tail_and_clears_absent_tenants() {
    let mut commits = ResidentCommits::default();
    let first = commit("t1", "read-model:a", 1);
    let other = commit("t2", "read-model:b", 1);
    assert_eq!(commits.replace_wal_tail([first.clone(), other]), 2);
    let charged = commits.bytes();
    assert_eq!(commits.replace_wal_tail([first.clone()]), 0);
    assert_eq!(commits.entries(), 1);
    assert!(commits.bytes() < charged);
    assert!(commits.journal("t2", "read-model:b").is_empty());
    assert_eq!(commits.replace_wal_tail([first]), 0);
    assert_eq!(commits.replace_wal_tail(Vec::new()), 0);
    assert_eq!(commits.entries(), 0);
    assert_eq!(commits.bytes(), 0);
}

#[test]
fn the_journal_merges_both_views_in_version_order_once_per_id() {
    let mut commits = ResidentCommits::default();
    let second = commit("t", "read-model:a", 2);
    let first = commit("t", "read-model:a", 1);
    commits.place(&second);
    commits.replace_wal_tail([first.clone(), second.clone()]);
    let ids: Vec<_> = commits
        .journal("t", "read-model:a")
        .into_iter()
        .map(|event| event.id)
        .collect();
    assert_eq!(ids, vec![first.id, second.id]);
}
