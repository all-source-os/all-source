use std::{
    collections::{BTreeSet, HashSet},
    sync::{Arc, Mutex},
};

use allsource_core::embedded::{IngestEvent, Query};
use serde_json::json;

use super::{backend::CoreBackend, id::new_nonce, projection::FoldWarning};
use crate::domain::{
    clock::{Clock, SystemClock},
    error::ChronError,
    lifecycle::check_lease_secs,
    order_key::WriterTime,
    repository::{
        BetPlacement, BetWithdrawal, NewTask, StealRequest, TaskDetail, TaskEdit, TaskRepository,
        TimelineEntry,
    },
    task::{LinkKind, Task, TaskStatus},
    tolerant::{ReadWarning, read_task},
};

pub struct CoreTaskRepository {
    backend: Arc<CoreBackend>,
    warnings: Mutex<BTreeSet<ReadWarning>>,
    clock: Arc<dyn Clock>,
}

impl CoreTaskRepository {
    pub fn new(backend: Arc<CoreBackend>) -> Self {
        Self::with_clock(backend, Arc::new(SystemClock))
    }

    pub fn with_clock(backend: Arc<CoreBackend>, clock: Arc<dyn Clock>) -> Self {
        Self {
            backend,
            warnings: Mutex::default(),
            clock,
        }
    }

    /// `(task id, holder)` for every in-progress record where a steal by
    /// `agent` did not apply and someone else holds the claim (ADR-024 §5).
    pub fn lost_steals(&self, agent: &str) -> Vec<(String, String)> {
        self.all_tasks_raw()
            .iter()
            .filter(|row| {
                row["steals_lost"]
                    .as_array()
                    .is_some_and(|lost| lost.iter().any(|h| h.as_str() == Some(agent)))
            })
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                let holder = row["claimed_by"].as_str()?;
                Some((id.to_string(), holder.to_string()))
            })
            .collect()
    }

    pub fn backend(&self) -> &CoreBackend {
        &self.backend
    }

    pub fn backend_arc(&self) -> &Arc<CoreBackend> {
        &self.backend
    }

    /// Distinct read warnings since the last take; the CLI drains once per command.
    pub fn take_warnings(&self) -> Vec<ReadWarning> {
        std::mem::take(&mut *self.lock_warnings())
            .into_iter()
            .collect()
    }

    /// Each distinct field the task fold dropped; not drained, the fold keeps them.
    pub fn fold_warnings(&self) -> Vec<FoldWarning> {
        self.backend.fold_warnings()
    }

    fn lock_warnings(&self) -> std::sync::MutexGuard<'_, BTreeSet<ReadWarning>> {
        self.warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn value_to_task(&self, value: &serde_json::Value) -> Result<Task, ChronError> {
        let (task, warnings) = read_task(value)?;
        if !warnings.is_empty() {
            self.lock_warnings().extend(warnings);
        }
        Ok(task)
    }

    fn all_tasks_raw(&self) -> Vec<serde_json::Value> {
        let all = self
            .backend
            .projection("chronis_tasks", "__all")
            .unwrap_or_else(|| json!({ "tasks": [] }));
        all["tasks"].as_array().cloned().unwrap_or_default()
    }

    pub fn list_tasks_archived(&self) -> Result<Vec<Task>, ChronError> {
        let raw = self.all_tasks_raw();
        let filtered: Vec<_> = raw
            .into_iter()
            .filter(|t| t["archived"].as_bool().unwrap_or(false))
            .collect();
        filtered.iter().map(|v| self.value_to_task(v)).collect()
    }

    /// Ingests `payload` stamped with `at` and `nonce` (ADR-024 §1). `at` is the
    /// HLC over the greatest `at` among this record's events in the local store,
    /// which covers every event type, unlike the projection row.
    async fn ingest_stamped(
        &self,
        entity_id: &str,
        event_type: &str,
        payload: serde_json::Value,
    ) -> Result<(), ChronError> {
        let at = self.next_at(entity_id).await?;
        self.ingest_at(entity_id, event_type, payload, at, &new_nonce().to_string())
            .await
    }

    async fn next_at(&self, entity_id: &str) -> Result<WriterTime, ChronError> {
        let greatest_seen = self
            .backend
            .query(Query::new().entity_id(entity_id))
            .await?
            .iter()
            .filter_map(|ev| ev.payload.get("at")?.as_str())
            .filter_map(|at| WriterTime::parse(at).ok())
            .max();
        Ok(WriterTime::next(self.clock.now(), greatest_seen))
    }

    async fn ingest_at(
        &self,
        entity_id: &str,
        event_type: &str,
        mut payload: serde_json::Value,
        at: WriterTime,
        nonce: &str,
    ) -> Result<(), ChronError> {
        payload["at"] = json!(at.to_string());
        payload["nonce"] = json!(nonce);

        self.backend
            .ingest(IngestEvent {
                entity_id,
                event_type,
                payload,
                metadata: None,
                tenant_id: None,
            })
            .await
    }

    pub fn list_tasks_all(&self, status: Option<&str>) -> Result<Vec<Task>, ChronError> {
        let raw = self.all_tasks_raw();
        let filtered: Vec<_> = if let Some(status) = status {
            raw.into_iter()
                .filter(|t| t["status"].as_str().unwrap_or("") == status)
                .collect()
        } else {
            raw
        };
        filtered.iter().map(|v| self.value_to_task(v)).collect()
    }
}

impl TaskRepository for CoreTaskRepository {
    fn get_task(&self, id: &str) -> Result<Task, ChronError> {
        let value = self
            .backend
            .projection("chronis_tasks", id)
            .ok_or_else(|| ChronError::TaskNotFound(id.to_string()))?;
        self.value_to_task(&value)
    }

    fn list_tasks(&self, status: Option<&str>) -> Result<Vec<Task>, ChronError> {
        let raw = self.all_tasks_raw();
        let filtered: Vec<_> = raw
            .into_iter()
            .filter(|t| {
                if let Some(status) = status {
                    t["status"].as_str().unwrap_or("") == status
                } else {
                    true
                }
            })
            .filter(|t| !t["archived"].as_bool().unwrap_or(false))
            .collect();
        filtered.iter().map(|v| self.value_to_task(v)).collect()
    }

    fn ready_tasks(&self) -> Result<Vec<Task>, ChronError> {
        let raw = self.all_tasks_raw();

        let done_ids: HashSet<String> = raw
            .iter()
            .filter(|t| t["status"].as_str() == Some("done"))
            .filter_map(|t| t["id"].as_str().map(String::from))
            .collect();

        let ready: Vec<_> = raw
            .into_iter()
            .filter(|t| !t["archived"].as_bool().unwrap_or(false))
            .filter(|t| t["status"].as_str() == Some("open"))
            .filter(|t| {
                let blocked_by = t["blocked_by"].as_array();
                match blocked_by {
                    None => true,
                    Some(deps) => deps
                        .iter()
                        .all(|d| d.as_str().is_some_and(|id| done_ids.contains(id))),
                }
            })
            .collect();

        ready.iter().map(|v| self.value_to_task(v)).collect()
    }

    fn children_of(&self, parent_id: &str) -> Result<Vec<Task>, ChronError> {
        let raw = self.all_tasks_raw();
        raw.into_iter()
            .filter(|t| t["parent"].as_str() == Some(parent_id))
            .map(|v| self.value_to_task(&v))
            .collect()
    }

    async fn create_task(&self, task: &NewTask<'_>) -> Result<(), ChronError> {
        let id = task.id;
        // INVARIANT (#194): a `task.created` event must never target an
        // already-projected entity_id. If it did, the projection would drop
        // the new task's title/description/type/parent (silent data loss) and
        // the follow-up `task.dependency.added` events would leak onto the
        // existing record as phantom blockers (silent corruption).
        //
        // We guard BEFORE any ingest, so a collision fails loudly and emits
        // ZERO events — the existing record is left completely untouched. We
        // do not mutate or rewrite past events; this is a read-check guard.
        if self.get_task(id).is_ok() {
            return Err(ChronError::IdAlreadyTaken(id.to_string()));
        }

        let mut payload = json!({
            "title": task.title,
            "priority": task.priority,
            "task_type": task.task_type.to_string(),
        });
        if let Some(parent) = task.parent {
            payload["parent"] = json!(parent);
        }
        if let Some(desc) = task.description {
            payload["description"] = json!(desc);
        }
        if let Some(level) = task.level {
            payload["level"] = json!(level.to_string());
        }
        if let Some(confidence) = task.confidence {
            payload["confidence"] = json!(confidence.to_string());
        }

        self.ingest_stamped(id, "task.created", payload).await?;

        for dep in task.blocked_by {
            self.ingest_stamped(id, "task.dependency.added", json!({ "depends_on": dep }))
                .await?;
        }

        Ok(())
    }

    async fn claim_task(
        &self,
        id: &str,
        agent_id: &str,
        lease_secs: Option<u64>,
    ) -> Result<(), ChronError> {
        let lease_secs = check_lease_secs(lease_secs.unwrap_or(0))?;
        let task = self.get_task(id)?;
        if task.status != TaskStatus::Open {
            return Err(ChronError::InvalidTransition {
                id: id.to_string(),
                current: task.status.to_string(),
                action: "claim".to_string(),
            });
        }

        // An unleased claim carries no `lease_secs`, the same shape the fold reads
        // from a 0.9.3 claim.
        let mut payload = json!({ "agent_id": agent_id });
        if lease_secs != 0 {
            payload["lease_secs"] = json!(lease_secs);
        }
        self.ingest_stamped(id, "workflow.claimed", payload).await
    }

    async fn release_task(
        &self,
        id: &str,
        agent_id: &str,
        reason: Option<&str>,
    ) -> Result<(), ChronError> {
        let task = self.get_task(id)?;
        if task.status != TaskStatus::InProgress {
            return Err(ChronError::NotClaimed(id.to_string()));
        }

        let mut payload = json!({ "agent_id": agent_id });
        if let Some(holder) = task.claimed_by {
            payload["released_from"] = json!(holder);
        }
        // A 0.9.3 claim has no claim id; its release then takes the 0.9.3 rule.
        if let Some(claim_id) = task.claim_id {
            payload["claim_id"] = json!(claim_id);
        }
        if let Some(reason) = reason {
            payload["reason"] = json!(reason);
        }

        self.ingest_stamped(id, "workflow.released", payload).await
    }

    fn now(&self) -> WriterTime {
        self.clock.now()
    }

    async fn renew_task(&self, id: &str, agent_id: &str, claim_id: &str) -> Result<(), ChronError> {
        self.ingest_stamped(
            id,
            "workflow.lease.renewed",
            json!({ "agent_id": agent_id, "claim_id": claim_id }),
        )
        .await
    }

    async fn steal_task(&self, id: &str, steal: &StealRequest<'_>) -> Result<String, ChronError> {
        let release_at = self.next_at(id).await?;
        let release_nonce = new_nonce().to_string();
        self.ingest_at(
            id,
            "workflow.released",
            json!({
                "agent_id": steal.agent_id,
                "released_from": steal.holder,
                "claim_id": steal.claim_id,
                "steal": true,
                "reason": format!("lease expired at {}", steal.expiry),
            }),
            release_at,
            &release_nonce,
        )
        .await?;

        let mut claim = json!({ "agent_id": steal.agent_id, "pair": release_nonce });
        if steal.lease_secs != 0 {
            claim["lease_secs"] = json!(steal.lease_secs);
        }
        let claim_nonce = new_nonce().to_string();
        self.ingest_at(
            id,
            "workflow.claimed",
            claim,
            WriterTime::next(release_at, Some(release_at)),
            &claim_nonce,
        )
        .await?;
        Ok(claim_nonce)
    }

    async fn complete_task(&self, id: &str, reason: Option<&str>) -> Result<(), ChronError> {
        let task = self.get_task(id)?;
        if task.status == TaskStatus::Done {
            return Err(ChronError::AlreadyDone(id.to_string()));
        }

        let mut payload = json!({});
        if let Some(reason) = reason {
            payload["reason"] = json!(reason);
        }

        self.ingest_stamped(id, "workflow.step.completed", payload)
            .await
    }

    async fn edit_task(&self, id: &str, edit: &TaskEdit) -> Result<(), ChronError> {
        // Editing a non-existent task is an error, not a silent create: a
        // `task.updated` against an unknown entity_id would be a no-op in the
        // projection (the field-setters all guard on get_mut), so fail loudly
        // here rather than ingest an event that changes nothing.
        let _ = self.get_task(id)?;

        let mut payload = json!({});
        if let Some(ref title) = edit.title {
            payload["title"] = json!(title);
        }
        if let Some(ref description) = edit.description {
            payload["description"] = json!(description);
        }
        if let Some(priority) = edit.priority {
            payload["priority"] = json!(priority.to_string());
        }
        if let Some(task_type) = edit.task_type {
            payload["task_type"] = json!(task_type.to_string());
        }
        // `Some(None)` serializes to present-and-null, which the fold reads as "clear".
        if let Some(level) = edit.level {
            payload["level"] = json!(level.map(|l| l.to_string()));
        }
        if let Some(confidence) = edit.confidence {
            payload["confidence"] = json!(confidence.map(|c| c.to_string()));
        }

        self.ingest_stamped(id, "task.updated", payload).await
    }

    async fn reparent_task(&self, id: &str, new_parent: Option<&str>) -> Result<(), ChronError> {
        let _ = self.get_task(id)?;

        // `None` serializes to a present-and-null `parent`, which the
        // projection reads as "clear it" rather than "leave it alone".
        self.ingest_stamped(id, "task.updated", json!({ "parent": new_parent }))
            .await
    }

    async fn approve_task(&self, id: &str) -> Result<(), ChronError> {
        let task = self.get_task(id)?;
        if task.status == TaskStatus::Done {
            return Err(ChronError::AlreadyDone(id.to_string()));
        }

        self.ingest_stamped(id, "workflow.approval.granted", json!({}))
            .await
    }

    async fn add_dependency(&self, task_id: &str, blocker_id: &str) -> Result<(), ChronError> {
        self.get_task(task_id)?;
        self.get_task(blocker_id)?;

        self.ingest_stamped(
            task_id,
            "task.dependency.added",
            json!({ "depends_on": blocker_id }),
        )
        .await
    }

    async fn remove_dependency(&self, task_id: &str, blocker_id: &str) -> Result<(), ChronError> {
        self.get_task(task_id)?;

        self.ingest_stamped(
            task_id,
            "task.dependency.removed",
            json!({ "depends_on": blocker_id }),
        )
        .await
    }

    async fn archive_task(&self, id: &str) -> Result<(), ChronError> {
        self.get_task(id)?;

        self.ingest_stamped(id, "task.archived", json!({})).await
    }

    async fn unarchive_task(&self, id: &str) -> Result<(), ChronError> {
        self.get_task(id)?;

        self.ingest_stamped(id, "task.unarchived", json!({})).await
    }

    fn warnings(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .lock_warnings()
            .iter()
            .map(ToString::to_string)
            .collect();
        all.extend(self.fold_warnings().iter().map(ToString::to_string));
        all
    }

    async fn add_link(
        &self,
        id: &str,
        target: &str,
        kind: &LinkKind,
        agent_id: &str,
    ) -> Result<(), ChronError> {
        self.ingest_stamped(
            id,
            "task.link.added",
            json!({ "target": target, "kind": kind, "agent_id": agent_id }),
        )
        .await
    }

    async fn remove_link(&self, id: &str, target: &str, agent_id: &str) -> Result<(), ChronError> {
        self.ingest_stamped(
            id,
            "task.link.removed",
            json!({ "target": target, "agent_id": agent_id }),
        )
        .await
    }

    async fn place_bet(&self, id: &str, placement: &BetPlacement<'_>) -> Result<(), ChronError> {
        self.ingest_stamped(
            id,
            "task.bet.placed",
            json!({
                "placed_by": placement.placed_by,
                "agent_id": placement.agent_id,
                "confirmation": "tty",
                "parent": placement.parent,
                "level": "bet",
                "confidence": "rock",
            }),
        )
        .await
    }

    async fn withdraw_bet(
        &self,
        id: &str,
        withdrawal: &BetWithdrawal<'_>,
    ) -> Result<(), ChronError> {
        self.ingest_stamped(
            id,
            "task.bet.withdrawn",
            json!({
                "withdrawn_by": withdrawal.withdrawn_by,
                "reason": withdrawal.reason,
                "agent_id": withdrawal.agent_id,
                "confirmation": "tty",
            }),
        )
        .await
    }

    async fn get_task_detail(&self, id: &str) -> Result<TaskDetail, ChronError> {
        let task = self.get_task(id)?;

        let events = self.backend.query(Query::new().entity_id(id)).await?;

        let timeline = events
            .iter()
            .map(|ev| TimelineEntry {
                timestamp: ev.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
                event_type: ev.event_type.clone(),
            })
            .collect();

        Ok(TaskDetail { task, timeline })
    }
}
