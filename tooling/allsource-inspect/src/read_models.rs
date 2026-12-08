//! `read-models`: replays each read model's commit journal the way
//! `restore_read_model` does, and reports how much of it is still live.
//! Gates `docs/proposals/READ_MODEL_COMMIT_RETENTION.md`.

use allsource_core::{
    embedded::EventView,
    store::{feed::MODEL_EVENT, read_model::ModelCommit},
};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Serialize, Default, Clone)]
pub struct ModelJournal {
    pub entity_id: String,
    pub commits: u64,
    pub resets: u64,
    pub journal_bytes: u64,
    /// Commits strictly before the newest reset; nothing reads them.
    pub bytes_before_last_reset: u64,
    pub commits_before_last_reset: u64,
    pub changes: u64,
    /// Changes that set a row to the value it already held, or delete an absent row.
    pub noop_changes: u64,
    pub noop_change_bytes: u64,
    pub rows: u64,
    pub state_bytes: u64,
    pub first: String,
    pub last: String,
}

#[derive(Serialize)]
pub struct Report {
    pub models: u64,
    pub commits: u64,
    pub resets: u64,
    pub journal_bytes: u64,
    pub bytes_before_last_reset: u64,
    pub changes: u64,
    pub noop_changes: u64,
    pub noop_change_bytes: u64,
    pub state_bytes: u64,
    pub undecodable_commits: u64,
    pub commits_by_day: BTreeMap<String, u64>,
    pub resets_by_day: BTreeMap<String, u64>,
    pub per_model: Vec<ModelJournal>,
}

fn json_len(value: &Value) -> u64 {
    value.to_string().len() as u64
}

fn change_bytes(key: &str, value: Option<&Value>) -> u64 {
    key.len() as u64 + value.map_or(4, json_len)
}

pub fn measure(events: &[EventView]) -> Report {
    let mut journals: BTreeMap<&str, Vec<&EventView>> = BTreeMap::new();
    for event in events.iter().filter(|e| e.event_type == MODEL_EVENT) {
        journals.entry(&event.entity_id).or_default().push(event);
    }
    let mut report = Report {
        models: journals.len() as u64,
        commits: 0,
        resets: 0,
        journal_bytes: 0,
        bytes_before_last_reset: 0,
        changes: 0,
        noop_changes: 0,
        noop_change_bytes: 0,
        state_bytes: 0,
        undecodable_commits: 0,
        commits_by_day: BTreeMap::new(),
        resets_by_day: BTreeMap::new(),
        per_model: Vec::new(),
    };
    for (entity, mut commits) in journals {
        commits.sort_by_key(|event| (event.version, event.id));
        let mut model = ModelJournal {
            entity_id: entity.to_string(),
            ..ModelJournal::default()
        };
        let mut rows: BTreeMap<String, Value> = BTreeMap::new();
        let mut sizes = Vec::with_capacity(commits.len());
        let mut last_reset = None;
        for (index, event) in commits.iter().enumerate() {
            let size = json_len(&event.payload);
            sizes.push(size);
            let day = event.timestamp.format("%Y-%m-%d").to_string();
            *report.commits_by_day.entry(day.clone()).or_insert(0) += 1;
            let Ok(commit) = serde_json::from_value::<ModelCommit>(event.payload.clone()) else {
                report.undecodable_commits += 1;
                continue;
            };
            if commit.reset {
                model.resets += 1;
                last_reset = Some(index);
                *report.resets_by_day.entry(day).or_insert(0) += 1;
                rows.clear();
            }
            for (key, value) in &commit.changes {
                model.changes += 1;
                if rows.get(key) == value.as_ref() {
                    model.noop_changes += 1;
                    model.noop_change_bytes += change_bytes(key, value.as_ref());
                }
                match value {
                    Some(value) => rows.insert(key.clone(), value.clone()),
                    None => rows.remove(key),
                };
            }
        }
        model.commits = commits.len() as u64;
        model.journal_bytes = sizes.iter().sum();
        if let Some(reset) = last_reset {
            model.commits_before_last_reset = reset as u64;
            model.bytes_before_last_reset = sizes[..reset].iter().sum();
        }
        model.rows = rows.len() as u64;
        model.state_bytes = rows
            .iter()
            .map(|(key, value)| change_bytes(key, Some(value)))
            .sum();
        model.first = commits
            .first()
            .map(|e| e.timestamp.to_rfc3339())
            .unwrap_or_default();
        model.last = commits
            .last()
            .map(|e| e.timestamp.to_rfc3339())
            .unwrap_or_default();

        report.commits += model.commits;
        report.resets += model.resets;
        report.journal_bytes += model.journal_bytes;
        report.bytes_before_last_reset += model.bytes_before_last_reset;
        report.changes += model.changes;
        report.noop_changes += model.noop_changes;
        report.noop_change_bytes += model.noop_change_bytes;
        report.state_bytes += model.state_bytes;
        report.per_model.push(model);
    }
    report
        .per_model
        .sort_by_key(|model| std::cmp::Reverse(model.journal_bytes));
    report
}

#[cfg(test)]
#[path = "read_models_tests.rs"]
mod tests;
