use serde_json::{Value, json};

use super::*;
use crate::domain::task::{Confidence, Level, Link, LinkKind, TaskType};

fn row(extra: Value) -> Value {
    let mut base = json!({
        "id": "t-row1",
        "title": "a record",
        "priority": "p2",
        "status": "open",
        "task_type": "task",
        "claimed_by": null,
        "blocked_by": [],
    });
    for (k, v) in extra.as_object().expect("object") {
        base[k] = v.clone();
    }
    base
}

fn warning(field: ReadField, raw: &str) -> ReadWarning {
    ReadWarning {
        field,
        raw: raw.to_string(),
    }
}

#[test]
fn tolerant_row_without_new_fields_reads_as_today() {
    let (task, warnings) = read_task(&row(json!({}))).expect("reads");
    assert_eq!(task.task_type, TaskType::Task);
    assert_eq!(task.task_type_raw, None);
    assert_eq!(task.level, None);
    assert_eq!(task.confidence, None);
    assert!(task.links.is_empty());
    assert!(warnings.is_empty());
}

#[test]
fn tolerant_missing_task_type_defaults_to_task() {
    let mut r = row(json!({}));
    r.as_object_mut().expect("object").remove("task_type");
    let (task, warnings) = read_task(&r).expect("reads");
    assert_eq!(task.task_type, TaskType::Task);
    assert!(warnings.is_empty());
}

#[test]
fn tolerant_unknown_task_type_reads_as_epic_and_keeps_raw() {
    let (task, warnings) = read_task(&row(json!({"task_type": "goal"}))).expect("reads");
    assert_eq!(task.task_type, TaskType::Epic);
    assert_eq!(task.task_type_raw.as_deref(), Some("goal"));
    assert_eq!(warnings, [warning(ReadField::TaskType, "goal")]);
}

#[test]
fn tolerant_known_task_type_keeps_no_raw() {
    let (task, warnings) = read_task(&row(json!({"task_type": "bug"}))).expect("reads");
    assert_eq!(task.task_type, TaskType::Bug);
    assert_eq!(task.task_type_raw, None);
    assert!(warnings.is_empty());
}

#[test]
fn tolerant_known_level_and_confidence_read() {
    let (task, warnings) =
        read_task(&row(json!({"level": "bet", "confidence": "rock"}))).expect("reads");
    assert_eq!(task.level, Some(Level::Bet));
    assert_eq!(task.confidence, Some(Confidence::Rock));
    assert_eq!(task.level_raw, None);
    assert_eq!(task.confidence_raw, None);
    assert!(warnings.is_empty());
}

#[test]
fn tolerant_null_level_and_confidence_read_as_absent() {
    let (task, warnings) =
        read_task(&row(json!({"level": null, "confidence": null}))).expect("reads");
    assert_eq!(task.level, None);
    assert_eq!(task.confidence, None);
    assert!(warnings.is_empty());
}

#[test]
fn tolerant_unknown_level_reads_as_absent_and_keeps_raw() {
    let (task, warnings) = read_task(&row(json!({"level": "initiative"}))).expect("reads");
    assert_eq!(task.level, None);
    assert_eq!(task.level_raw.as_deref(), Some("initiative"));
    assert_eq!(warnings, [warning(ReadField::Level, "initiative")]);
}

#[test]
fn tolerant_unknown_confidence_reads_as_absent_and_keeps_raw() {
    let (task, warnings) = read_task(&row(json!({"confidence": "gravel"}))).expect("reads");
    assert_eq!(task.confidence, None);
    assert_eq!(task.confidence_raw.as_deref(), Some("gravel"));
    assert_eq!(warnings, [warning(ReadField::Confidence, "gravel")]);
}

#[test]
fn tolerant_unknown_link_kind_reads_as_other() {
    let (task, warnings) = read_task(&row(json!({"links": [
        {"target": "docs/adr/024.md", "kind": "adr"},
        {"target": "https://example.com/deck", "kind": "slides"},
    ]})))
    .expect("reads");
    assert_eq!(
        task.links,
        [
            Link {
                target: "docs/adr/024.md".into(),
                kind: LinkKind::Adr,
            },
            Link {
                target: "https://example.com/deck".into(),
                kind: LinkKind::Other("slides".into()),
            },
        ]
    );
    assert_eq!(warnings, [warning(ReadField::LinkKind, "slides")]);
}

#[test]
fn tolerant_several_unknowns_each_warn() {
    let (_, warnings) = read_task(&row(
        json!({"task_type": "goal", "level": "x", "confidence": "y"}),
    ))
    .expect("reads");
    assert_eq!(warnings.len(), 3);
}

#[test]
fn tolerant_reader_still_fails_on_unknown_priority_naming_the_row() {
    let err = read_task(&row(json!({"priority": "p9"}))).expect_err("malformed");
    let msg = err.to_string();
    assert!(msg.contains("t-row1"), "{msg}");
}

#[test]
fn tolerant_reader_fails_on_ill_typed_level_naming_the_row() {
    let err = read_task(&row(json!({"level": 7}))).expect_err("malformed");
    assert!(err.to_string().contains("t-row1"), "{err}");
}

#[test]
fn tolerant_reader_fails_on_non_string_task_type_naming_the_row() {
    let err = read_task(&row(json!({"task_type": 3}))).expect_err("malformed");
    assert!(err.to_string().contains("t-row1"), "{err}");
}

#[test]
fn tolerant_reader_fails_on_link_without_target_naming_the_row() {
    let err = read_task(&row(json!({"links": [{"kind": "adr"}]}))).expect_err("malformed");
    assert!(err.to_string().contains("t-row1"), "{err}");
}

#[test]
fn tolerant_task_type_raw_serializes_only_when_set() {
    let (plain, _) = read_task(&row(json!({}))).expect("reads");
    let plain = serde_json::to_value(&plain).expect("json");
    assert!(plain.get("task_type_raw").is_none());

    let (unknown, _) = read_task(&row(json!({"task_type": "goal"}))).expect("reads");
    let unknown = serde_json::to_value(&unknown).expect("json");
    assert_eq!(unknown["task_type"], json!("epic"));
    assert_eq!(unknown["task_type_raw"], json!("goal"));
}

#[test]
fn tolerant_warning_names_field_raw_and_fallback() {
    let text = warning(ReadField::TaskType, "goal").to_string();
    assert!(text.contains("task_type"), "{text}");
    assert!(text.contains("\"goal\""), "{text}");
    assert!(text.contains("epic"), "{text}");
}
