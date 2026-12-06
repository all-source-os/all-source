use super::*;
use serde_json::json;

fn commit(expected_revision: u64, reset: bool, changes: &[(&str, Option<Value>)]) -> Value {
    serde_json::to_value(ModelCommit {
        expected_revision,
        checkpoint: FeedCursor::default(),
        ready: true,
        reset,
        prune: false,
        changes: changes
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect(),
    })
    .unwrap()
}

#[test]
fn commit_head_reads_revision_and_reset() {
    let head = commit_head(&commit(7, true, &[("a", Some(json!(1)))])).unwrap();
    assert_eq!(
        head,
        CommitHead {
            expected_revision: 7,
            reset: true
        }
    );
}

#[test]
fn commit_head_defaults_a_missing_reset_to_false() {
    let head = commit_head(&json!({"expected_revision": 3, "changes": {"a": 1}})).unwrap();
    assert!(!head.reset);
    assert_eq!(head.expected_revision, 3);
}

#[test]
fn commit_head_refuses_a_payload_without_a_revision() {
    assert!(commit_head(&json!({"reset": true})).is_err());
}

#[test]
fn fold_journal_from_zero_matches_the_journal() {
    let journal = [
        commit(0, false, &[("a", Some(json!(1)))]),
        commit(1, false, &[("b", Some(json!(2)))]),
    ];
    let model = fold_journal(0, &journal).unwrap();
    assert_eq!(model.revision, 2);
    assert_eq!(model.rows.len(), 2);
}

#[test]
fn fold_journal_refuses_a_gap() {
    let journal = [
        commit(0, false, &[("a", Some(json!(1)))]),
        commit(2, false, &[("b", Some(json!(2)))]),
    ];
    assert!(fold_journal(0, &journal).is_err());
}

#[test]
fn fold_from_the_newest_reset_is_the_same_fold_state() {
    let journal = [
        commit(0, false, &[("a", Some(json!("large old row")))]),
        commit(1, false, &[("b", Some(json!(2)))]),
        commit(2, true, &[("c", Some(json!(3)))]),
        commit(3, false, &[("d", Some(json!(4)))]),
    ];
    let from_zero = fold_journal(0, &journal).unwrap();
    let from_reset = fold_journal(2, &journal[2..]).unwrap();
    assert!(from_zero.same_fold_state(&from_reset));
}

#[test]
fn same_fold_state_compares_bytes() {
    let journal = [commit(0, false, &[("a", Some(json!(1)))])];
    let model = fold_journal(0, &journal).unwrap();
    let mut other = model.clone();
    other.bytes += 1;
    assert!(!model.same_fold_state(&other));
}

#[test]
fn same_fold_state_ignores_accessed() {
    let journal = [commit(0, false, &[("a", Some(json!(1)))])];
    let model = fold_journal(0, &journal).unwrap();
    let mut other = model.clone();
    other.accessed = None;
    assert!(model.same_fold_state(&other));
}
