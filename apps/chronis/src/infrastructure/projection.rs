use allsource_core::{
    application::services::projection::Projection, domain::entities::Event, error::Result,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::{Mutex, MutexGuard},
};

use dashmap::DashMap;
use serde_json::{Value, json};

use crate::domain::{
    bet::{CurrentFields, FieldWrite, PlacementEvent, Snapshot, SnapshotField, derive_placement},
    lifecycle::{
        ClaimRef, LifecycleEvent, LifecycleKind, clamp_lease_secs, replay_with_lost_steals,
    },
    order_key::{ArrivalOrder, Nonce, OrderKey, WriterTime},
    task::TaskStatus,
};

/// Projection that aggregates task lifecycle events into queryable task state.
///
/// Handles: task.created, task.updated, task.link.added, task.link.removed,
/// task.dependency.added, task.dependency.removed, workflow.claimed,
/// workflow.released, workflow.lease.renewed, workflow.step.completed (replayed
/// per record in order-key order, ADR-024 §5), workflow.approval.requested,
/// workflow.approval.granted
pub struct TaskProjection {
    states: DashMap<String, Value>,
    side: Mutex<FoldSide>,
}

impl Default for TaskProjection {
    fn default() -> Self {
        Self::new()
    }
}

/// A payload field the fold dropped because it was missing or ill-typed (ADR-024 §2).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FoldWarning {
    pub entity_id: String,
    pub event_type: String,
    pub field: &'static str,
}

impl fmt::Display for FoldWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} field {} missing or ill-typed; the fold dropped it",
            self.entity_id, self.event_type, self.field
        )
    }
}

#[derive(Clone, Copy)]
enum Shape {
    /// A string; null or any other type is dropped.
    Text,
    /// A string, or null to clear.
    Clearable,
}

const ORDERED_FIELDS: [(&str, Shape); 7] = [
    ("title", Shape::Text),
    ("priority", Shape::Text),
    ("task_type", Shape::Text),
    ("description", Shape::Clearable),
    ("parent", Shape::Clearable),
    ("level", Shape::Clearable),
    ("confidence", Shape::Clearable),
];

/// Fold state kept off the row, so `read_task` never sees it.
#[derive(Default)]
struct FoldSide {
    arrival: ArrivalOrder,
    /// Per entity, per field: the greatest order key that carried it and its value.
    fields: HashMap<String, HashMap<&'static str, (OrderKey, Value)>>,
    /// Per entity, per target: the greatest order key and the kind it set; `None` = removed.
    links: HashMap<String, BTreeMap<String, (OrderKey, Option<String>)>>,
    /// Per entity: every claim lifecycle event, replayed whole on each arrival.
    lifecycle: HashMap<String, Vec<Lifecycle>>,
    /// Per entity: every `task.bet.placed` / `task.bet.withdrawn`, read at `get_state`.
    placements: HashMap<String, Vec<(OrderKey, PlacementEvent)>>,
    /// Per entity: every write of parent, level or confidence, for placement drift.
    snapshot_writes: HashMap<String, Vec<FieldWrite>>,
    /// A set, so a long-running reader replaying the same bad event stays bounded.
    warnings: BTreeSet<FoldWarning>,
}

struct Lifecycle {
    event: LifecycleEvent,
    /// `workflow.step.completed` only: its `reason` and `done_at`.
    completion: Option<(Option<Value>, String)>,
}

impl FoldSide {
    fn warn(&mut self, entity_id: &str, event_type: &str, field: &'static str) {
        self.warnings.insert(FoldWarning {
            entity_id: entity_id.to_string(),
            event_type: event_type.to_string(),
            field,
        });
    }

    fn fold_fields(&mut self, entity_id: &str, event_type: &str, payload: &Value, key: OrderKey) {
        for (field, shape) in ORDERED_FIELDS {
            let Some(value) = payload.get(field) else {
                continue;
            };
            let well_typed = match shape {
                Shape::Text => value.is_string(),
                Shape::Clearable => value.is_string() || value.is_null(),
            };
            if !well_typed {
                self.warn(entity_id, event_type, field);
                continue;
            }
            if let Some(snapshot_field) = SnapshotField::from_name(field) {
                self.snapshot_writes
                    .entry(entity_id.to_string())
                    .or_default()
                    .push(FieldWrite {
                        key,
                        field: snapshot_field,
                        value: value.as_str().map(String::from),
                    });
            }
            let slots = self.fields.entry(entity_id.to_string()).or_default();
            if slots.get(field).is_none_or(|(held, _)| key > *held) {
                slots.insert(field, (key, value.clone()));
            }
        }
    }

    fn fold_placement(
        &mut self,
        entity_id: &str,
        event_type: &str,
        payload: &Value,
        key: OrderKey,
    ) {
        let event = if event_type == "task.bet.placed" {
            let mut text = |field: &'static str| {
                let value = payload.get(field).and_then(Value::as_str).map(String::from);
                if value.is_none() {
                    self.warn(entity_id, event_type, field);
                }
                value
            };
            let (Some(placed_by), Some(parent), Some(level), Some(confidence)) = (
                text("placed_by"),
                text("parent"),
                text("level"),
                text("confidence"),
            ) else {
                return;
            };
            PlacementEvent::Placed {
                placed_by,
                snapshot: Snapshot {
                    parent,
                    level,
                    confidence,
                },
            }
        } else {
            let reason = match payload.get("reason").and_then(Value::as_str) {
                Some(reason) => reason.to_string(),
                None => {
                    self.warn(entity_id, event_type, "reason");
                    "withdrawn".to_string()
                }
            };
            PlacementEvent::Withdrawn { reason }
        };
        self.placements
            .entry(entity_id.to_string())
            .or_default()
            .push((key, event));
    }

    /// Writes the read-time placement (ADR-024 §4) onto a copy of the row.
    fn render_placement(&self, entity_id: &str, row: &mut Value) {
        let Some(events) = self.placements.get(entity_id) else {
            return;
        };
        let current = CurrentFields {
            parent: row.get("parent").and_then(Value::as_str),
            level: row.get("level").and_then(Value::as_str),
            confidence: row.get("confidence").and_then(Value::as_str),
        };
        let writes = self
            .snapshot_writes
            .get(entity_id)
            .map_or(&[][..], Vec::as_slice);
        let Some(placement) = derive_placement(events, current, writes) else {
            return;
        };
        if let Some(obj) = row.as_object_mut() {
            for (field, value) in [
                ("bet_placed_by", placement.placed_by),
                ("bet_placed_at", placement.placed_at),
                ("bet_unplaced_reason", placement.unplaced_reason),
            ] {
                match value {
                    Some(value) => obj.insert(field.to_string(), Value::String(value)),
                    None => obj.remove(field),
                };
            }
        }
    }

    fn fold_link(&mut self, entity_id: &str, event_type: &str, payload: &Value, key: OrderKey) {
        let Some(target) = payload.get("target").and_then(Value::as_str) else {
            self.warn(entity_id, event_type, "target");
            return;
        };
        let kind = if event_type == "task.link.added" {
            let Some(kind) = payload.get("kind").and_then(Value::as_str) else {
                self.warn(entity_id, event_type, "kind");
                return;
            };
            Some(kind.to_string())
        } else {
            None
        };
        let targets = self.links.entry(entity_id.to_string()).or_default();
        if targets.get(target).is_none_or(|(held, _)| key > *held) {
            targets.insert(target.to_string(), (key, kind));
        }
    }

    fn fold_lifecycle(
        &mut self,
        entity_id: &str,
        event_type: &str,
        payload: &Value,
        key: OrderKey,
        record_time: &str,
    ) {
        let kind = match event_type {
            "workflow.claimed" => {
                let holder = match payload.get("agent_id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(agent)) => Some(agent.clone()),
                    Some(_) => {
                        self.warn(entity_id, event_type, "agent_id");
                        None
                    }
                };
                LifecycleKind::Claimed {
                    holder,
                    lease_secs: self.lease_secs(entity_id, event_type, payload),
                    pair: self.claim_ref(entity_id, event_type, payload, "pair"),
                }
            }
            "workflow.released" => {
                let steal = match payload.get("steal") {
                    None => false,
                    Some(Value::Bool(steal)) => *steal,
                    // Read as a steal so it still needs the claim to be stale.
                    Some(_) => {
                        self.warn(entity_id, event_type, "steal");
                        true
                    }
                };
                LifecycleKind::Released {
                    claim_id: self.claim_ref(entity_id, event_type, payload, "claim_id"),
                    steal,
                }
            }
            "workflow.lease.renewed" => LifecycleKind::Renewed {
                claim_id: self.claim_ref(entity_id, event_type, payload, "claim_id"),
            },
            _ => LifecycleKind::Completed,
        };
        let completion = matches!(kind, LifecycleKind::Completed).then(|| {
            let done_at = key
                .at()
                .map_or_else(|| record_time.to_string(), |at| at.to_string());
            (payload.get("reason").cloned(), done_at)
        });
        let nonce = if key.is_inferred() {
            None
        } else {
            payload
                .get("nonce")
                .and_then(Value::as_str)
                .and_then(|n| Nonce::parse(n).ok())
        };
        self.lifecycle
            .entry(entity_id.to_string())
            .or_default()
            .push(Lifecycle {
                event: LifecycleEvent { key, nonce, kind },
                completion,
            });
    }

    /// Absent reads as unleased; a non-integer is dropped with a warning.
    fn lease_secs(&mut self, entity_id: &str, event_type: &str, payload: &Value) -> Option<u64> {
        let raw = payload.get("lease_secs")?;
        if let Some(secs) = raw.as_u64() {
            Some(clamp_lease_secs(secs))
        } else if raw.as_i64().is_some() {
            Some(0)
        } else {
            self.warn(entity_id, event_type, "lease_secs");
            None
        }
    }

    fn claim_ref(
        &mut self,
        entity_id: &str,
        event_type: &str,
        payload: &Value,
        field: &'static str,
    ) -> ClaimRef {
        match payload.get(field) {
            None => ClaimRef::Absent,
            Some(raw) => match raw.as_str().and_then(|s| Nonce::parse(s).ok()) {
                Some(nonce) => ClaimRef::Id(nonce),
                None => {
                    self.warn(entity_id, event_type, field);
                    ClaimRef::Invalid
                }
            },
        }
    }

    /// Writes the replayed claim state and the latest completion onto the row.
    fn render_lifecycle(&self, entity_id: &str, state: &mut Value) {
        let Some(entries) = self.lifecycle.get(entity_id) else {
            return;
        };
        let (claim, lost) = replay_with_lost_steals(entries.iter().map(|l| &l.event));
        let mut lost: Vec<String> = lost
            .into_iter()
            .filter(|thief| {
                claim.status == TaskStatus::InProgress && claim.holder.as_ref() != Some(thief)
            })
            .collect();
        lost.sort();
        lost.dedup();
        state["status"] = json!(claim.status.to_string());
        state["claimed_by"] = claim.holder.map_or(Value::Null, Value::String);
        if let Some(row) = state.as_object_mut() {
            let optional = [
                ("steals_lost", (!lost.is_empty()).then(|| json!(lost))),
                ("claim_id", claim.claim_id.map(|n| json!(n.to_string()))),
                ("lease_secs", claim.lease_secs.map(|s| json!(s))),
                (
                    "lease_renewed_at",
                    claim.lease_renewed_at.map(|at| json!(at.to_string())),
                ),
            ];
            for (field, value) in optional {
                match value {
                    Some(value) => row.insert(field.to_string(), value),
                    None => row.remove(field),
                };
            }
        }

        let mut completions: Vec<&Lifecycle> =
            entries.iter().filter(|l| l.completion.is_some()).collect();
        completions.sort_by_key(|l| l.event.key);
        for (reason, done_at) in completions.iter().filter_map(|l| l.completion.as_ref()) {
            if let Some(reason) = reason {
                state["done_reason"] = reason.clone();
            }
            state["done_at"] = json!(done_at);
        }
    }

    /// Writes the winning field values and the live links onto the row.
    fn render(&self, entity_id: &str, state: &mut Value) {
        if let Some(slots) = self.fields.get(entity_id) {
            for (field, (_, value)) in slots {
                state[*field] = value.clone();
            }
        }
        if let Some(targets) = self.links.get(entity_id) {
            let live: Vec<Value> = targets
                .iter()
                .filter_map(|(target, (_, kind))| {
                    kind.as_ref()
                        .map(|kind| json!({"target": target, "kind": kind}))
                })
                .collect();
            state["links"] = Value::Array(live);
        }
    }
}

impl TaskProjection {
    pub fn new() -> Self {
        Self {
            states: DashMap::new(),
            side: Mutex::new(FoldSide::default()),
        }
    }

    /// Each distinct field the fold dropped since the last `clear`, sorted.
    pub fn fold_warnings(&self) -> Vec<FoldWarning> {
        self.lock_side().warnings.iter().cloned().collect()
    }

    fn lock_side(&self) -> MutexGuard<'_, FoldSide> {
        self.side
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "projection_fold_tests.rs"]
mod fold_tests;

impl Projection for TaskProjection {
    fn name(&self) -> &str {
        "chronis_tasks"
    }

    fn process(&self, event: &Event) -> Result<()> {
        let entity_id = event.entity_id_str().to_string();
        let event_type = event.event_type_str();
        let payload = &event.payload;
        let mut side = self.lock_side();
        let key = side.arrival.key_for_payload(payload);

        match event_type {
            "task.created" => {
                // A re-ingested 0.9.3 `task.created` has no writer key and would sort
                // after every later update, so it keeps today's skip (issue #125).
                let exists = self.states.contains_key(&entity_id);
                if exists && key.is_inferred() {
                    return Ok(());
                }
                side.fold_fields(&entity_id, event_type, payload, key);

                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    side.render(&entity_id, &mut state);
                    return Ok(());
                }
                let created_at = payload
                    .get("at")
                    .and_then(Value::as_str)
                    .and_then(|at| WriterTime::parse(at).ok())
                    .map_or_else(|| event.timestamp().to_rfc3339(), |at| at.to_string());
                let mut state = json!({
                    "id": entity_id,
                    "title": "untitled",
                    "priority": "p2",
                    "status": "open",
                    "task_type": "task",
                    "claimed_by": null,
                    "blocked_by": [],
                    "created_at": created_at,
                });
                side.render(&entity_id, &mut state);
                side.render_lifecycle(&entity_id, &mut state);
                self.states.insert(entity_id, state);
            }
            "task.updated" => {
                side.fold_fields(&entity_id, event_type, payload, key);
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    side.render(&entity_id, &mut state);
                }
            }
            "task.link.added" | "task.link.removed" => {
                side.fold_link(&entity_id, event_type, payload, key);
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    side.render(&entity_id, &mut state);
                }
            }
            "task.bet.placed" | "task.bet.withdrawn" => {
                side.fold_placement(&entity_id, event_type, payload, key);
            }
            "task.dependency.added" => {
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    let dep_id = payload.get("depends_on").cloned().unwrap_or(json!(null));
                    if let Some(arr) = state["blocked_by"].as_array_mut()
                        && !arr.contains(&dep_id)
                    {
                        arr.push(dep_id);
                    }
                }
            }
            "task.dependency.removed" => {
                if let Some(mut state) = self.states.get_mut(&entity_id)
                    && let Some(dep_id) = payload.get("depends_on")
                    && let Some(arr) = state["blocked_by"].as_array_mut()
                {
                    arr.retain(|v| v != dep_id);
                }
            }
            "workflow.claimed"
            | "workflow.released"
            | "workflow.lease.renewed"
            | "workflow.step.completed" => {
                let record_time = event.timestamp().to_rfc3339();
                side.fold_lifecycle(&entity_id, event_type, payload, key, &record_time);
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    side.render_lifecycle(&entity_id, &mut state);
                }
            }
            "workflow.approval.requested" => {
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    state["awaiting_approval"] = json!(true);
                }
            }
            "workflow.approval.granted" => {
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    state["awaiting_approval"] = json!(false);
                    state["approved"] = json!(true);
                    state["approved_at"] = json!(event.timestamp().to_rfc3339());
                }
            }
            "task.archived" => {
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    state["archived"] = json!(true);
                }
            }
            "task.unarchived" => {
                if let Some(mut state) = self.states.get_mut(&entity_id) {
                    state["archived"] = json!(false);
                }
            }
            _ => {}
        }

        Ok(())
    }

    // Rows are copied out of the map before the side lock is taken; `process`
    // takes the locks in the other order.
    fn get_state(&self, entity_id: &str) -> Option<Value> {
        if entity_id == "__all" {
            let mut tasks: Vec<(String, Value)> = self
                .states
                .iter()
                .map(|entry| (entry.key().clone(), entry.value().clone()))
                .collect();
            let side = self.lock_side();
            let tasks: Vec<Value> = tasks
                .iter_mut()
                .map(|(id, task)| {
                    task["id"] = json!(id);
                    side.render_placement(id, task);
                    task.take()
                })
                .collect();
            Some(json!({ "tasks": tasks }))
        } else {
            let mut task = self.states.get(entity_id).map(|v| v.clone())?;
            task["id"] = json!(entity_id);
            self.lock_side().render_placement(entity_id, &mut task);
            Some(task)
        }
    }

    fn clear(&self) {
        let mut side = self.lock_side();
        *side = FoldSide::default();
        self.states.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use allsource_core::domain::entities::Event;
    use uuid::Uuid;

    fn make_event(entity_id: &str, event_type: &str, payload: Value) -> Event {
        Event::reconstruct_from_strings(
            Uuid::new_v4(),
            event_type.to_string(),
            entity_id.to_string(),
            "default".to_string(),
            payload,
            chrono::Utc::now(),
            None,
            1,
        )
    }

    #[test]
    fn test_archive_survives_duplicate_created_event() {
        // Regression test for #125: cn sync pulls task.created events from remote
        // that overwrite the local archived state.
        let proj = TaskProjection::new();

        // 1. Task is created locally
        proj.process(&make_event(
            "t-abc",
            "task.created",
            json!({"title": "Test Task", "priority": "p1", "task_type": "task"}),
        ))
        .unwrap();

        // 2. Task is archived locally
        proj.process(&make_event("t-abc", "task.archived", json!({})))
            .unwrap();

        // Verify archived
        let state = proj.get_state("t-abc").unwrap();
        assert_eq!(state["archived"], json!(true));

        // 3. Sync pulls the SAME task.created event from remote (duplicate)
        proj.process(&make_event(
            "t-abc",
            "task.created",
            json!({"title": "Test Task", "priority": "p1", "task_type": "task"}),
        ))
        .unwrap();

        // MUST still be archived — the duplicate task.created must not wipe archive state
        let state = proj.get_state("t-abc").unwrap();
        assert_eq!(
            state["archived"],
            json!(true),
            "task.created must not overwrite archived state (issue #125)"
        );
    }

    #[test]
    fn test_archive_survives_out_of_order_events() {
        // Simulate sync pulling events in non-chronological order:
        // local: created → claimed → done → archived
        // sync pulls: created (again), claimed (again)
        let proj = TaskProjection::new();

        proj.process(&make_event(
            "t-xyz",
            "task.created",
            json!({"title": "Build Feature", "priority": "p0", "task_type": "task"}),
        ))
        .unwrap();
        proj.process(&make_event(
            "t-xyz",
            "workflow.claimed",
            json!({"agent_id": "agent-1"}),
        ))
        .unwrap();
        proj.process(&make_event(
            "t-xyz",
            "workflow.step.completed",
            json!({"reason": "done"}),
        ))
        .unwrap();
        proj.process(&make_event("t-xyz", "task.archived", json!({})))
            .unwrap();

        // Verify: done + archived
        let state = proj.get_state("t-xyz").unwrap();
        assert_eq!(state["status"], json!("done"));
        assert_eq!(state["archived"], json!(true));

        // Sync pulls duplicate created + claimed events
        proj.process(&make_event(
            "t-xyz",
            "task.created",
            json!({"title": "Build Feature", "priority": "p0", "task_type": "task"}),
        ))
        .unwrap();
        proj.process(&make_event(
            "t-xyz",
            "workflow.claimed",
            json!({"agent_id": "agent-1"}),
        ))
        .unwrap();

        // MUST preserve done + archived status
        let state = proj.get_state("t-xyz").unwrap();
        assert_eq!(
            state["archived"],
            json!(true),
            "sync replay must not un-archive"
        );
        assert_eq!(
            state["status"],
            json!("done"),
            "sync replay must not revert done status"
        );
    }

    #[test]
    fn test_first_created_event_works_normally() {
        // Ensure the fix doesn't break normal task creation
        let proj = TaskProjection::new();

        proj.process(&make_event(
            "t-new",
            "task.created",
            json!({"title": "New Task", "priority": "p2", "task_type": "epic"}),
        ))
        .unwrap();

        let state = proj.get_state("t-new").unwrap();
        assert_eq!(state["title"], json!("New Task"));
        assert_eq!(state["priority"], json!("p2"));
        assert_eq!(state["task_type"], json!("epic"));
        assert_eq!(state["status"], json!("open"));
        assert_eq!(state["archived"], json!(null)); // not archived
    }
}
