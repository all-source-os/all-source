use super::*;
use chrono::{TimeZone, Utc};
use serde_json::json;
use uuid::Uuid;

fn commit(entity: &str, version: i64, day: u32, reset: bool, changes: &Value) -> EventView {
    serde_json::from_value(json!({
        "id": Uuid::new_v4(),
        "event_type": MODEL_EVENT,
        "entity_id": entity,
        "tenant_id": "default",
        "payload": {
            "expected_revision": version - 1,
            "checkpoint": { "epoch": 1, "position": 0 },
            "ready": true,
            "reset": reset,
            "changes": changes,
        },
        "metadata": null,
        "timestamp": Utc.with_ymd_and_hms(2026, 12, day, 0, 0, 0).unwrap(),
        "version": version,
    }))
    .unwrap()
}

#[test]
fn a_reset_makes_every_earlier_commit_dead() {
    let events = vec![
        commit("read-model:a", 1, 1, false, &json!({ "k1": { "n": 1 } })),
        commit("read-model:a", 2, 1, false, &json!({ "k2": { "n": 2 } })),
        commit("read-model:a", 3, 2, true, &json!({ "k1": { "n": 1 } })),
    ];
    let report = measure(&events);
    let model = &report.per_model[0];
    assert_eq!(model.commits, 3);
    assert_eq!(model.resets, 1);
    assert_eq!(model.commits_before_last_reset, 2);
    assert!(model.bytes_before_last_reset > 0);
    assert!(model.bytes_before_last_reset < model.journal_bytes);
    assert_eq!(model.rows, 1);
    assert_eq!(report.resets_by_day["2026-12-02"], 1);
}

#[test]
fn rewriting_a_row_with_its_own_value_is_a_noop() {
    let events = vec![
        commit(
            "read-model:a",
            1,
            1,
            false,
            &json!({ "k1": { "n": 1 }, "k2": null }),
        ),
        commit("read-model:a", 2, 1, false, &json!({ "k1": { "n": 1 } })),
        commit("read-model:a", 3, 1, false, &json!({ "k1": { "n": 2 } })),
    ];
    let model = &measure(&events).per_model[0];
    assert_eq!(model.changes, 4);
    assert_eq!(model.noop_changes, 2);
    assert_eq!(model.rows, 1);
}

#[test]
fn journals_are_replayed_in_version_order_per_model() {
    let events = vec![
        commit("read-model:b", 2, 2, false, &json!({ "k": null })),
        commit("read-model:b", 1, 1, false, &json!({ "k": { "n": 1 } })),
        commit("read-model:c", 1, 1, false, &json!({ "k": { "n": 1 } })),
    ];
    let report = measure(&events);
    assert_eq!(report.models, 2);
    let b = report
        .per_model
        .iter()
        .find(|m| m.entity_id == "read-model:b")
        .unwrap();
    assert_eq!(b.rows, 0);
    assert_eq!(b.noop_changes, 0);
}
