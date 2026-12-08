use super::*;
use chrono::{TimeZone, Utc};
use serde_json::json;
use std::fmt::Write as _;
use uuid::Uuid;

fn event(event_type: &str, entity_id: &str, day: u32, payload: &Value) -> EventView {
    serde_json::from_value(json!({
        "id": Uuid::new_v4(),
        "event_type": event_type,
        "entity_id": entity_id,
        "tenant_id": "default",
        "payload": payload,
        "metadata": null,
        "timestamp": Utc.with_ymd_and_hms(2026, 12, day, 0, 0, 0).unwrap(),
        "version": 1,
    }))
    .unwrap()
}

fn options() -> Options<'static> {
    Options {
        text_prefix: "skill.",
        min_field_bytes: 64,
        small_file_bytes: 32_768,
        dict_bytes: 4_096,
    }
}

#[test]
fn namespace_is_the_segment_before_the_first_dot() {
    assert_eq!(namespace_of("skill.published"), "skill");
    assert_eq!(namespace_of("team_queue.work_item.added"), "team_queue");
    assert_eq!(namespace_of("plain"), "plain");
}

#[test]
fn text_fields_keep_long_strings_and_share_a_path_across_array_elements() {
    let long = "x".repeat(100);
    let payload = json!({ "name": "short", "files": [{ "body": long }, { "body": long }] });
    let mut found = Vec::new();
    text_fields(&payload, 64, "", &mut found);
    let paths: Vec<&str> = found.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["files[].body", "files[].body"]);
}

#[test]
fn identical_versions_are_stored_once() {
    let body = "# Skill\n".repeat(50);
    let events = vec![
        event("skill.published", "skill:a", 1, &json!({ "body": body })),
        event("skill.published", "skill:a", 2, &json!({ "body": body })),
        event("audit.logged", "audit:1", 2, &json!({ "note": "ignored" })),
    ];
    let report = measure(&events, &options()).unwrap();
    assert_eq!(report.corpus.events, 2);
    assert_eq!(report.corpus.text_fields, 2);
    assert_eq!(report.corpus.unique_fields, 1);
    assert_eq!(report.corpus.raw_bytes, 2 * body.len() as u64);
    assert_eq!(report.corpus.unique_bytes, body.len() as u64);
    assert_eq!(report.corpus.entities, 1);
    assert_eq!(report.namespaces["audit"].events, 1);
    assert_eq!(report.top_event_types[0].0, "skill.published");
    assert_eq!(report.top_event_types[0].1.events, 2);
    assert_eq!(report.memory.events, 3);
}

#[test]
fn a_small_edit_costs_less_as_a_delta_than_as_a_second_full_copy() {
    let first = (0..400).fold(String::new(), |mut body, i| {
        writeln!(body, "line {i} of the skill body").unwrap();
        body
    });
    let second = format!("{first}one more line\n");
    let events = vec![
        event("skill.published", "skill:a", 1, &json!({ "body": first })),
        event("skill.published", "skill:a", 2, &json!({ "body": second })),
    ];
    let corpus = measure(&events, &options()).unwrap().corpus;
    assert!(corpus.chain_delta_zstd19_bytes < corpus.chain_full_zstd19_bytes);
    assert_eq!(corpus.new_unique_zstd9_bytes_by_day.len(), 2);
}

#[test]
fn a_payload_tree_holds_more_than_its_json_text() {
    let payload = json!({ "a": [1, 2, 3], "b": { "c": "text" } });
    assert!(tree_bytes(&payload) > payload.to_string().len() as u64);
}
