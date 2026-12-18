use allsource_core::{application::services::projection::Projection, domain::entities::Event};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{FoldWarning, TaskProjection};
use crate::domain::{
    task::{Confidence, Level, LinkKind},
    tolerant::read_task,
};

const ID: &str = "t-fold";

fn event(event_type: &str, payload: Value) -> Event {
    Event::reconstruct_from_strings(
        Uuid::new_v4(),
        event_type.to_string(),
        ID.to_string(),
        "default".to_string(),
        payload,
        chrono::Utc::now(),
        None,
        1,
    )
}

fn at(sec: u32) -> String {
    format!("2026-12-17T10:00:{sec:02}.000Z")
}

fn nonce(n: u128) -> String {
    format!("{n:032x}")
}

/// Adds `at` and `nonce` for writer second `sec`.
fn stamped(sec: u32, mut payload: Value) -> Value {
    payload["at"] = json!(at(sec));
    payload["nonce"] = json!(nonce(u128::from(sec)));
    payload
}

fn created(sec: u32) -> Event {
    event(
        "task.created",
        stamped(
            sec,
            json!({"title": "Original", "priority": "p2", "task_type": "task",
                   "description": "first"}),
        ),
    )
}

fn fold(events: &[Event]) -> TaskProjection {
    let proj = TaskProjection::new();
    for e in events {
        proj.process(e).expect("process");
    }
    proj
}

fn row(proj: &TaskProjection) -> Value {
    proj.get_state(ID).expect("row exists")
}

#[test]
fn updates_resolve_by_order_key_whatever_the_arrival_order() {
    let newer = event(
        "task.updated",
        stamped(
            3,
            json!({"title": "Newer", "priority": "p0", "level": "bet"}),
        ),
    );
    let older = event(
        "task.updated",
        stamped(
            2,
            json!({"title": "Older", "priority": "p3", "level": "goal",
                   "confidence": "sand"}),
        ),
    );

    for order in [
        vec![created(1), older.clone(), newer.clone()],
        vec![created(1), newer.clone(), older.clone()],
        vec![newer.clone(), created(1), older.clone()],
    ] {
        let r = row(&fold(&order));
        assert_eq!(r["title"], json!("Newer"));
        assert_eq!(r["priority"], json!("p0"));
        assert_eq!(r["level"], json!("bet"));
        assert_eq!(
            r["confidence"],
            json!("sand"),
            "the older update still wins a field the newer one did not carry"
        );
        assert_eq!(r["description"], json!("first"));
    }
}

#[test]
fn late_created_never_overwrites_a_newer_update() {
    let update = event("task.updated", stamped(5, json!({"title": "Edited"})));
    let r = row(&fold(&[created(1), update.clone(), created(1)]));
    assert_eq!(r["title"], json!("Edited"));
}

#[test]
fn present_and_null_clears_and_a_stale_value_does_not_return() {
    let set = event(
        "task.updated",
        stamped(2, json!({"level": "bet", "confidence": "rock"})),
    );
    let clear = event(
        "task.updated",
        stamped(
            4,
            json!({"description": null, "level": null, "confidence": null, "parent": null}),
        ),
    );
    let stale = event(
        "task.updated",
        stamped(
            3,
            json!({"description": "stale", "level": "goal", "parent": "t-x"}),
        ),
    );

    for order in [
        vec![created(1), set.clone(), stale.clone(), clear.clone()],
        vec![created(1), clear.clone(), stale.clone(), set.clone()],
    ] {
        let r = row(&fold(&order));
        assert_eq!(r["description"], Value::Null);
        assert_eq!(r["level"], Value::Null);
        assert_eq!(r["confidence"], Value::Null);
        assert_eq!(r["parent"], Value::Null);
        let (task, _) = read_task(&r).expect("reads");
        assert_eq!(task.level, None);
        assert_eq!(task.description, None);
    }
}

#[test]
fn created_fields_level_and_confidence_fold() {
    let e = event(
        "task.created",
        stamped(
            1,
            json!({"title": "Goal", "priority": "p1", "task_type": "epic",
                   "level": "goal", "confidence": "water"}),
        ),
    );
    let (task, warnings) = read_task(&row(&fold(&[e]))).expect("reads");
    assert_eq!(task.level, Some(Level::Goal));
    assert_eq!(task.confidence, Some(Confidence::Water));
    assert!(warnings.is_empty());
}

#[test]
fn created_at_uses_writer_time_when_present() {
    let r = row(&fold(&[created(7)]));
    let (task, _) = read_task(&r).expect("reads");
    assert_eq!(
        task.created_at
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        Some(at(7))
    );
}

fn link_added(sec: u32, target: &str, kind: &str) -> Event {
    event(
        "task.link.added",
        stamped(
            sec,
            json!({"target": target, "kind": kind, "agent_id": "a"}),
        ),
    )
}

fn link_removed(sec: u32, target: &str) -> Event {
    event(
        "task.link.removed",
        stamped(sec, json!({"target": target, "agent_id": "a"})),
    )
}

fn link_targets(proj: &TaskProjection) -> Vec<(String, LinkKind)> {
    let (task, _) = read_task(&row(proj)).expect("reads");
    task.links.into_iter().map(|l| (l.target, l.kind)).collect()
}

#[test]
fn link_removed_after_added_wins_in_both_arrival_orders() {
    let add = link_added(2, "docs/adr/024.md", "adr");
    let remove = link_removed(3, "docs/adr/024.md");
    for order in [
        vec![created(1), add.clone(), remove.clone()],
        vec![created(1), remove.clone(), add.clone()],
    ] {
        assert!(link_targets(&fold(&order)).is_empty());
    }
}

#[test]
fn link_added_after_removed_wins_in_both_arrival_orders() {
    let remove = link_removed(2, "docs/adr/024.md");
    let add = link_added(3, "docs/adr/024.md", "adr");
    for order in [
        vec![created(1), remove.clone(), add.clone()],
        vec![created(1), add.clone(), remove.clone()],
        vec![add.clone(), remove.clone(), created(1)],
    ] {
        assert_eq!(
            link_targets(&fold(&order)),
            vec![("docs/adr/024.md".to_string(), LinkKind::Adr)]
        );
    }
}

#[test]
fn link_kind_comes_from_the_greatest_add_per_target() {
    let doc = link_added(2, "docs/x.md", "doc");
    let report = link_added(4, "docs/x.md", "report");
    let other = link_added(3, "https://example.com", "url");
    for order in [
        vec![created(1), doc.clone(), report.clone(), other.clone()],
        vec![created(1), other.clone(), report.clone(), doc.clone()],
    ] {
        assert_eq!(
            link_targets(&fold(&order)),
            vec![
                ("docs/x.md".to_string(), LinkKind::Report),
                ("https://example.com".to_string(), LinkKind::Url),
            ]
        );
    }
}

#[test]
fn ill_typed_link_target_is_dropped_with_one_warning() {
    let bad = event(
        "task.link.added",
        stamped(2, json!({"target": 5, "kind": "adr"})),
    );
    let good = link_added(3, "docs/a.md", "doc");
    let proj = fold(&[created(1), bad, good]);
    assert_eq!(
        link_targets(&proj),
        vec![("docs/a.md".to_string(), LinkKind::Doc)]
    );
    let warnings = proj.fold_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].field, "target");
}

#[test]
fn ill_typed_link_kind_is_dropped_with_one_warning() {
    let bad = event(
        "task.link.added",
        stamped(2, json!({"target": "docs/a.md", "kind": 9})),
    );
    let proj = fold(&[created(1), bad]);
    assert!(link_targets(&proj).is_empty());
    assert_eq!(proj.fold_warnings().len(), 1);
}

#[test]
fn ill_typed_level_and_confidence_are_dropped_and_the_row_still_reads() {
    let bad = event(
        "task.updated",
        stamped(2, json!({"level": 5, "confidence": [1], "title": "Kept"})),
    );
    let proj = fold(&[created(1), bad]);
    let r = row(&proj);
    let (task, read_warnings) = read_task(&r).expect("one foreign event never wedges the row");
    assert_eq!(task.title, "Kept");
    assert_eq!(task.level, None);
    assert_eq!(task.confidence, None);
    assert!(read_warnings.is_empty());

    let mut fields: Vec<&str> = proj.fold_warnings().iter().map(|w| w.field).collect();
    fields.sort_unstable();
    assert_eq!(fields, vec!["confidence", "level"]);

    let all = proj.get_state("__all").expect("all");
    assert_eq!(all["tasks"].as_array().map(Vec::len), Some(1));
}

#[test]
fn ill_typed_level_on_created_is_dropped_with_a_warning() {
    let e = event(
        "task.created",
        stamped(1, json!({"title": "T", "priority": "p2", "level": 5})),
    );
    let proj = fold(&[e]);
    let (task, _) = read_task(&row(&proj)).expect("reads");
    assert_eq!(task.level, None);
    assert_eq!(
        proj.fold_warnings(),
        vec![FoldWarning {
            entity_id: ID.to_string(),
            event_type: "task.created".to_string(),
            field: "level",
        }]
    );
}

#[test]
fn order_keys_and_link_history_stay_off_the_row() {
    let proj = fold(&[
        created(1),
        event("task.updated", stamped(2, json!({"level": "bet"}))),
        link_added(3, "docs/a.md", "doc"),
        link_removed(4, "docs/b.md"),
    ]);
    let r = row(&proj);
    let mut keys: Vec<&str> = r
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "blocked_by",
            "claimed_by",
            "created_at",
            "description",
            "id",
            "level",
            "links",
            "priority",
            "status",
            "task_type",
            "title",
        ]
    );
    assert_eq!(r["links"], json!([{"target": "docs/a.md", "kind": "doc"}]));
}

#[test]
fn clear_resets_the_side_state() {
    let proj = fold(&[
        created(1),
        event("task.updated", stamped(5, json!({"title": "Late"}))),
    ]);
    proj.clear();
    for e in [
        created(1),
        event("task.updated", stamped(2, json!({"title": "Early"}))),
    ] {
        proj.process(&e).expect("process");
    }
    assert_eq!(row(&proj)["title"], json!("Early"));
}

fn claimed(sec: u32, agent: &str, extra: Value) -> Event {
    let mut payload = json!({"agent_id": agent});
    if let (Some(p), Some(e)) = (payload.as_object_mut(), extra.as_object()) {
        p.extend(e.clone());
    }
    event("workflow.claimed", stamped(sec, payload))
}

#[test]
fn lifecycle_claim_writes_claim_id_lease_and_renewal_on_the_row() {
    let proj = fold(&[created(1), claimed(2, "a", json!({"lease_secs": 3600}))]);
    let r = row(&proj);
    assert_eq!(r["status"], json!("in-progress"));
    assert_eq!(r["claimed_by"], json!("a"));
    assert_eq!(r["claim_id"], json!(nonce(2)));
    assert_eq!(r["lease_secs"], json!(3600));
    assert_eq!(r["lease_renewed_at"], json!(at(2)));
    let (task, _) = read_task(&r).expect("reads");
    assert_eq!(task.claim_id.as_deref(), Some(nonce(2).as_str()));
    assert_eq!(task.lease_secs, Some(3600));
    assert_eq!(
        task.lease_renewed_at
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        Some(at(2))
    );
}

#[test]
fn lifecycle_release_clears_claim_fields_off_the_row() {
    let release = event(
        "workflow.released",
        stamped(3, json!({"agent_id": "a", "claim_id": nonce(2)})),
    );
    let r = row(&fold(&[
        created(1),
        claimed(2, "a", json!({"lease_secs": 60})),
        release,
    ]));
    assert_eq!(r["status"], json!("open"));
    assert_eq!(r["claimed_by"], Value::Null);
    for field in ["claim_id", "lease_secs", "lease_renewed_at"] {
        assert!(r.get(field).is_none(), "{field} left on the row: {r}");
    }
}

#[test]
fn lifecycle_lease_is_clamped_in_the_fold() {
    for (raw, want) in [
        (json!(0), json!(0)),
        (json!(5), json!(60)),
        (json!(999_999_999), json!(604_800)),
        (json!(-5), json!(0)),
    ] {
        let proj = fold(&[created(1), claimed(2, "a", json!({"lease_secs": raw}))]);
        assert_eq!(row(&proj)["lease_secs"], want, "raw {raw}");
        assert!(proj.fold_warnings().is_empty());
    }
}

#[test]
fn lifecycle_non_integer_lease_is_dropped_with_a_warning() {
    for raw in [json!("3600"), json!(3600.5), json!(null)] {
        let proj = fold(&[created(1), claimed(2, "a", json!({"lease_secs": raw}))]);
        let r = row(&proj);
        assert_eq!(r["status"], json!("in-progress"));
        assert!(r.get("lease_secs").is_none(), "raw {raw}: {r}");
        assert_eq!(
            proj.fold_warnings(),
            vec![FoldWarning {
                entity_id: ID.to_string(),
                event_type: "workflow.claimed".to_string(),
                field: "lease_secs",
            }]
        );
        read_task(&r).expect("row still reads");
    }
}

#[test]
fn lifecycle_events_before_created_apply_once_the_row_exists() {
    let r = row(&fold(&[claimed(2, "a", json!({})), created(1)]));
    assert_eq!(r["status"], json!("in-progress"));
    assert_eq!(r["claimed_by"], json!("a"));
}

#[test]
fn lifecycle_renewal_moves_lease_renewed_at() {
    let renew = event(
        "workflow.lease.renewed",
        stamped(9, json!({"agent_id": "a", "claim_id": nonce(2)})),
    );
    let r = row(&fold(&[
        created(1),
        renew,
        claimed(2, "a", json!({"lease_secs": 60})),
    ]));
    assert_eq!(r["lease_renewed_at"], json!(at(9)));
}

#[test]
fn lifecycle_completion_uses_writer_time_for_done_at_and_keeps_reason() {
    let complete = event(
        "workflow.step.completed",
        stamped(4, json!({"reason": "shipped"})),
    );
    let r = row(&fold(&[
        created(1),
        claimed(2, "a", json!({"lease_secs": 60})),
        complete,
    ]));
    assert_eq!(r["status"], json!("done"));
    assert_eq!(r["claimed_by"], json!("a"));
    assert!(r.get("lease_secs").is_none());
    assert_eq!(r["done_reason"], json!("shipped"));
    let (task, _) = read_task(&r).expect("reads");
    assert_eq!(
        task.done_at
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        Some(at(4))
    );
    assert_eq!(task.claim_id, None);
}

#[test]
fn lifecycle_ill_typed_claim_id_matches_nothing_and_warns() {
    let release = event(
        "workflow.released",
        stamped(3, json!({"agent_id": "a", "claim_id": 7})),
    );
    let proj = fold(&[created(1), claimed(2, "a", json!({})), release]);
    assert_eq!(row(&proj)["status"], json!("in-progress"));
    assert_eq!(proj.fold_warnings().len(), 1);
    assert_eq!(proj.fold_warnings()[0].field, "claim_id");
}

#[test]
fn fold_warnings_dedupe_by_entity_event_and_field_and_clear_resets() {
    let bad = || event("task.link.added", stamped(2, json!({"target": 5})));
    let proj = fold(&[created(1), bad(), bad(), bad()]);
    assert_eq!(
        proj.fold_warnings(),
        vec![FoldWarning {
            entity_id: ID.to_string(),
            event_type: "task.link.added".to_string(),
            field: "target",
        }]
    );
    proj.process(&event("task.link.removed", json!({"target": 5})))
        .expect("process");
    assert_eq!(proj.fold_warnings().len(), 2);
    assert!(
        proj.fold_warnings()[0]
            .to_string()
            .contains("t-fold: task.link.added")
    );

    proj.clear();
    assert!(proj.fold_warnings().is_empty());
    proj.process(&bad()).expect("process");
    assert_eq!(proj.fold_warnings().len(), 1);
}
