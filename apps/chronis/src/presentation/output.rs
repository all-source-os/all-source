use tabled::{Table, Tabled, settings::Style};

use super::{
    term::{out_line, sanitize},
    toon::{push_unicode_escape, stale_cell},
};
use crate::domain::{order_key::WriterTime, task::Task};

#[derive(Tabled)]
pub struct TaskRow {
    #[tabled(rename = "ID")]
    pub id: String,
    #[tabled(rename = "Type")]
    pub task_type: String,
    #[tabled(rename = "Title")]
    pub title: String,
    #[tabled(rename = "Pri")]
    pub priority: String,
    #[tabled(rename = "Status")]
    pub status: String,
    #[tabled(rename = "Claimed")]
    pub claimed: String,
    #[tabled(rename = "Blocked")]
    pub blocked: String,
    #[tabled(rename = "Stale")]
    pub stale: String,
}

impl TaskRow {
    // Cells are sanitized before layout so a `\n` cannot split a row and
    // column widths match what reaches the terminal.
    fn new(task: &Task, now: WriterTime) -> Self {
        let title = sanitize(&task.title);
        let title = if title.len() > 40 {
            format!("{}...", &title[..title.floor_char_boundary(37)])
        } else {
            title.into_owned()
        };

        let blocked = if task.blocked_by.is_empty() {
            "-".to_string()
        } else {
            task.blocked_by.len().to_string()
        };

        Self {
            id: sanitize(&task.id).into_owned(),
            task_type: task.task_type.to_string(),
            title,
            priority: task.priority.to_string(),
            status: task.status.to_string(),
            claimed: task
                .claimed_by
                .as_deref()
                .map_or_else(|| "-".to_string(), |c| sanitize(c).into_owned()),
            blocked,
            stale: stale_cell(task, now).to_string(),
        }
    }
}

pub fn print_task_table(tasks: &[Task], now: WriterTime) {
    if tasks.is_empty() {
        out_line("No tasks found.");
        return;
    }
    let rows: Vec<TaskRow> = tasks.iter().map(|t| TaskRow::new(t, now)).collect();
    let mut table = Table::new(rows);
    table.with(Style::rounded());
    for line in table.to_string().lines() {
        out_line(line);
    }
}

/// Render tasks as a JSON array (`--format json`) for downstream `jq`/tooling.
pub fn print_task_json(tasks: &[Task]) {
    // Tasks derive Serialize; pretty-print so the output is diff/readable.
    match serde_json::to_string_pretty(tasks) {
        Ok(s) => println!("{s}"),
        Err(e) => eprintln!("error: failed to serialize tasks to JSON: {e}"),
    }
}

/// A TSV cell: tab and line feed become a space so the row holds; every
/// other control character becomes `\u{XX}`. Lossy, since `\` is not escaped.
fn tsv_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' | '\n' => out.push(' '),
            c if c.is_control() => push_unicode_escape(&mut out, c),
            c => out.push(c),
        }
    }
    out
}

/// Render tasks as tab-separated values with a header row (`--format tsv`).
pub fn print_task_tsv(tasks: &[Task]) {
    println!("id\ttype\ttitle\tpriority\tstatus\tclaimed_by\tblocked_by\tparent\tarchived");
    for t in tasks {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            tsv_cell(&t.id),
            t.task_type,
            tsv_cell(&t.title),
            t.priority,
            t.status,
            tsv_cell(t.claimed_by.as_deref().unwrap_or("")),
            tsv_cell(&t.blocked_by.join(",")),
            tsv_cell(t.parent.as_deref().unwrap_or("")),
            t.archived,
        );
    }
}
