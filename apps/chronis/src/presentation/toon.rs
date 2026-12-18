//! TOON (Token-Oriented Object Notation) encoder for agent-optimized CLI output.
//!
//! Pipe-delimited, no braces/quotes. ~50% fewer tokens than JSON.
//! Format: `[col|col]\nval|val\nval|val`
//! String values escape backslash, pipe, newline, and carriage return as
//! `\\`, `\|`, `\n`, and `\r`; every other Unicode `Cc` character becomes
//! `\u{XX}` (lowercase hex, minimal digits). Decode escapes once, from left
//! to right.
//! Non-final action fields also escape the colon separator as `\:`.
//! Dependency IDs retain their comma-separated subformat.

use crate::domain::{
    clock::{Clock, SystemClock},
    lifecycle::{claim_staleness, lease_expiry},
    order_key::WriterTime,
    repository::{TaskDetail, TimelineEntry},
    task::{Level, Link, Task},
};

pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => push_unicode_escape(&mut out, c),
            c => out.push(c),
        }
    }
    out
}

/// `\u{XX}`: lowercase hex, minimal digits.
pub(crate) fn push_unicode_escape(out: &mut String, c: char) {
    out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
}

fn escape_action_field(s: &str) -> String {
    escape(s).replace(':', "\\:")
}

/// `yes`/`no` for a leased claim, `-` for an unclaimed or unleased record.
pub fn stale_cell(task: &Task, now: WriterTime) -> &'static str {
    match claim_staleness(task, now) {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    }
}

/// Encode a list of tasks as TOON, judging staleness at the system clock.
pub fn tasks(tasks: &[Task]) -> String {
    tasks_at(tasks, SystemClock.now())
}

/// Encode a list of tasks as TOON.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn tasks_at(tasks: &[Task], now: WriterTime) -> String {
    let mut out =
        String::from("[id|type|title|pri|status|claimed|blocked_by|parent|archived|stale]\n");
    for t in tasks {
        let claimed = t.claimed_by.as_deref().unwrap_or("");
        let blocked = if t.blocked_by.is_empty() {
            String::new()
        } else {
            t.blocked_by
                .iter()
                .map(|id| escape(id))
                .collect::<Vec<_>>()
                .join(",")
        };
        let parent = t.parent.as_deref().unwrap_or("");
        out.push_str(&format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            escape(&t.id),
            t.task_type,
            escape(&t.title),
            t.priority,
            t.status,
            escape(claimed),
            blocked,
            escape(parent),
            t.archived,
            stale_cell(t, now),
        ));
    }
    out
}

/// Encode a task detail (show) as TOON.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn task_detail(detail: &TaskDetail) -> String {
    let t = &detail.task;
    let mut out = String::new();

    // Task fields as key:value lines
    out.push_str(&format!("id:{}\n", escape(&t.id)));
    out.push_str(&format!("type:{}\n", t.task_type));
    if let Some(ref raw) = t.task_type_raw {
        out.push_str(&format!("task_type_raw:{}\n", escape(raw)));
    }
    if let Some(level) = t.level {
        out.push_str(&format!("level:{level}\n"));
    }
    if let Some(ref raw) = t.level_raw {
        out.push_str(&format!("level_raw:{}\n", escape(raw)));
    }
    if let Some(confidence) = t.confidence {
        out.push_str(&format!("confidence:{confidence}\n"));
    }
    if let Some(ref raw) = t.confidence_raw {
        out.push_str(&format!("confidence_raw:{}\n", escape(raw)));
    }
    if t.level == Some(Level::Bet) {
        if let Some(ref by) = t.bet_placed_by {
            out.push_str("placement:placed\n");
            out.push_str(&format!("bet_placed_by:{}\n", escape(by)));
            if let Some(at) = t.bet_placed_at {
                out.push_str(&format!(
                    "bet_placed_at:{}\n",
                    WriterTime::from_datetime(at)
                ));
            }
        } else {
            out.push_str("placement:candidate\n");
            if let Some(ref reason) = t.bet_unplaced_reason {
                out.push_str(&format!("bet_unplaced_reason:{}\n", escape(reason)));
            }
        }
    }
    out.push_str(&format!("title:{}\n", escape(&t.title)));
    if let Some(ref desc) = t.description {
        out.push_str(&format!("description:{}\n", escape(desc)));
    }
    out.push_str(&format!("priority:{}\n", t.priority));
    out.push_str(&format!("status:{}\n", t.status));
    if let Some(ref parent) = t.parent {
        out.push_str(&format!("parent:{}\n", escape(parent)));
    }
    if let Some(ref claimed) = t.claimed_by {
        out.push_str(&format!("claimed_by:{}\n", escape(claimed)));
    }
    if let Some(ref claim_id) = t.claim_id {
        out.push_str(&format!("claim_id:{}\n", escape(claim_id)));
    }
    if let Some(secs) = t.lease_secs {
        out.push_str(&format!("lease_secs:{secs}\n"));
    }
    if let Some(renewed) = t.lease_renewed_at {
        out.push_str(&format!(
            "lease_renewed_at:{}\n",
            WriterTime::from_datetime(renewed)
        ));
    }
    if let Some(expiry) = lease_expiry(t) {
        out.push_str(&format!("lease_expires_at:{expiry}\n"));
    }
    if !t.blocked_by.is_empty() {
        let blocked = t
            .blocked_by
            .iter()
            .map(|id| escape(id))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!("blocked_by:{blocked}\n"));
    }
    if let Some(ref reason) = t.done_reason {
        out.push_str(&format!("done_reason:{}\n", escape(reason)));
    }
    out.push_str(&format!("archived:{}\n", t.archived));

    // Children as TOON table
    out.push_str("---\n");
    out
}

/// Encode children list as TOON (compact).
pub fn children(children: &[Task]) -> String {
    if children.is_empty() {
        return String::new();
    }
    let mut out = String::from("[id|status|title]\n");
    for c in children {
        out.push_str(&format!(
            "{}|{}|{}\n",
            escape(&c.id),
            c.status,
            escape(&c.title)
        ));
    }
    out
}

/// Encode a record's links as TOON.
pub fn links(links: &[Link]) -> String {
    if links.is_empty() {
        return String::new();
    }
    let mut out = String::from("[target|kind]\n");
    for l in links {
        out.push_str(&format!(
            "{}|{}\n",
            escape(&l.target),
            escape(&l.kind.to_string())
        ));
    }
    out
}

/// Encode timeline as TOON.
pub fn timeline(entries: &[TimelineEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from("[timestamp|event_type]\n");
    for e in entries {
        out.push_str(&format!(
            "{}|{}\n",
            escape(&e.timestamp),
            escape(&e.event_type)
        ));
    }
    out
}

/// Encode a single action result as TOON key:value.
pub fn action(verb: &str, id: &str) -> String {
    format!("ok:{}:{}\n", escape_action_field(verb), escape(id))
}

/// `ok:renewed:<id>:<expiry epoch secs>`.
pub fn renewed(id: &str, expiry: WriterTime) -> String {
    format!(
        "ok:renewed:{}:{}\n",
        escape_action_field(id),
        expiry.epoch_secs()
    )
}

/// `ok:stolen:<id>:<previous holder>`.
pub fn stolen(id: &str, holder: &str) -> String {
    format!("ok:stolen:{}:{}\n", escape_action_field(id), escape(holder))
}

/// Encode a create result.
pub fn created(task_type: &str, id: &str, title: &str) -> String {
    format!(
        "created:{}:{}:{}\n",
        escape_action_field(task_type),
        escape_action_field(id),
        escape(title)
    )
}
