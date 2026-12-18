//! `cn roadmap` renderers (ADR-024 §9): TOON with a depth column, nested JSON,
//! and an indented tree whose lines the caller writes through `outln!`.

use serde_json::{Map, Value, json};

use super::toon::escape;
use crate::{
    application::roadmap::{RoadmapNode, RoadmapTree, Unanchored},
    domain::{
        bet::is_placed,
        order_key::WriterTime,
        task::{Level, Task},
    },
};

pub(crate) fn kind(t: &Task) -> String {
    t.level
        .map_or_else(|| t.task_type.to_string(), |l| l.to_string())
}

fn confidence(t: &Task) -> String {
    t.confidence.map(|c| c.to_string()).unwrap_or_default()
}

fn stale(node: &RoadmapNode) -> &'static str {
    match node.stale {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    }
}

pub(crate) fn placement(t: &Task) -> Option<&'static str> {
    (t.level == Some(Level::Bet)).then(|| if is_placed(t) { "placed" } else { "candidate" })
}

fn toon_cells(node: &RoadmapNode) -> String {
    let t = &node.task;
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        escape(&t.id),
        escape(&kind(t)),
        escape(&t.title),
        confidence(t),
        t.status,
        escape(t.claimed_by.as_deref().unwrap_or("")),
        stale(node),
        t.links.len(),
        node.done,
        node.total,
    )
}

/// `reason` is `None` in the goals table; in the unanchored table it is the
/// entry's reasons on its own row and empty on its descendants.
fn toon_rows(node: &RoadmapNode, depth: usize, reason: Option<&str>, out: &mut String) {
    out.push_str(&format!(
        "{depth}|{}|{}",
        toon_cells(node),
        placement(&node.task).unwrap_or("")
    ));
    if let Some(r) = reason {
        out.push('|');
        out.push_str(&escape(r));
    }
    out.push('\n');
    for c in &node.children {
        toon_rows(c, depth + 1, reason.map(|_| ""), out);
    }
}

pub(crate) fn reasons(u: &Unanchored) -> String {
    u.reasons
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn toon(tree: &RoadmapTree) -> String {
    let mut out = String::from(
        "[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement]\n",
    );
    for g in &tree.goals {
        toon_rows(g, 0, None, &mut out);
    }
    out.push_str(&format!("unanchored:{}\n", tree.unanchored.len()));
    if !tree.unanchored.is_empty() {
        out.push_str(
            "[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement|reason]\n",
        );
        for u in &tree.unanchored {
            toon_rows(&u.node, 0, Some(&reasons(u)), &mut out);
        }
    }
    out
}

fn json_row(node: &RoadmapNode) -> Map<String, Value> {
    let t = &node.task;
    let mut m = Map::new();
    m.insert("id".into(), json!(t.id));
    m.insert("type".into(), json!(t.task_type.to_string()));
    if let Some(level) = t.level {
        m.insert("level".into(), json!(level.to_string()));
    }
    m.insert("title".into(), json!(t.title));
    m.insert(
        "confidence".into(),
        t.confidence.map_or(Value::Null, |c| json!(c.to_string())),
    );
    m.insert("status".into(), json!(t.status.to_string()));
    m.insert("claimed_by".into(), json!(t.claimed_by));
    m.insert("stale".into(), json!(node.stale));
    m.insert("links".into(), json!(t.links.len()));
    m.insert("done".into(), json!(node.done));
    m.insert("total".into(), json!(node.total));
    if let Some(p) = placement(t) {
        m.insert("placement".into(), json!(p));
        if let Some(ref by) = t.bet_placed_by {
            m.insert("bet_placed_by".into(), json!(by));
        }
        if let Some(at) = t.bet_placed_at {
            m.insert(
                "bet_placed_at".into(),
                json!(WriterTime::from_datetime(at).to_string()),
            );
        }
        if let Some(ref reason) = t.bet_unplaced_reason {
            m.insert("bet_unplaced_reason".into(), json!(reason));
        }
    }
    for (key, raw) in [
        ("task_type_raw", &t.task_type_raw),
        ("level_raw", &t.level_raw),
        ("confidence_raw", &t.confidence_raw),
    ] {
        if let Some(raw) = raw {
            m.insert(key.into(), json!(raw));
        }
    }
    m
}

fn json_node(node: &RoadmapNode) -> Value {
    let mut m = json_row(node);
    m.insert(
        "children".into(),
        Value::Array(node.children.iter().map(json_node).collect()),
    );
    Value::Object(m)
}

/// `warnings` are the read and fold warnings the command saw.
pub fn json(tree: &RoadmapTree, warnings: &[String]) -> Value {
    let unanchored: Vec<Value> = tree
        .unanchored
        .iter()
        .map(|u| {
            let mut v = json_node(&u.node);
            v["reasons"] = json!(
                u.reasons
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
            v
        })
        .collect();
    json!({
        "goals": tree.goals.iter().map(json_node).collect::<Vec<_>>(),
        "unanchored": unanchored,
        "warnings": warnings,
    })
}

fn human_line(node: &RoadmapNode) -> String {
    let t = &node.task;
    let mut line = format!(
        "{} [{}] {} ({}, {}/{} done",
        t.id,
        kind(t),
        t.title,
        t.status,
        node.done,
        node.total
    );
    if let Some(c) = t.confidence {
        line.push_str(&format!(", {c}"));
    }
    if let Some(p) = placement(t) {
        line.push_str(&format!(", {p}"));
    }
    if let Some(ref by) = t.claimed_by {
        line.push_str(&format!(", held by {by}"));
    }
    if node.stale == Some(true) {
        line.push_str(", stale");
    }
    if !t.links.is_empty() {
        line.push_str(&format!(", {} links", t.links.len()));
    }
    line.push(')');
    line
}

fn human_rows(node: &RoadmapNode, depth: usize, out: &mut Vec<String>) {
    out.push(format!("{}{}", "  ".repeat(depth), human_line(node)));
    for c in &node.children {
        human_rows(c, depth + 1, out);
    }
}

/// Unsanitized lines; the caller writes each through `outln!`.
pub fn human(tree: &RoadmapTree) -> Vec<String> {
    let mut out = Vec::new();
    if tree.goals.is_empty() {
        out.push("No goals.".to_string());
    }
    for g in &tree.goals {
        human_rows(g, 0, &mut out);
    }
    if !tree.unanchored.is_empty() {
        out.push(String::new());
        out.push("Unanchored:".to_string());
        for u in &tree.unanchored {
            out.push(format!("  {} [{}]", human_line(&u.node), reasons(u)));
            for c in &u.node.children {
                human_rows(c, 2, &mut out);
            }
        }
    }
    out
}
