use serde::{Deserialize, Serialize};

use super::{
    error::ChronError,
    order_key::WriterTime,
    task::{Confidence, Level, LinkKind, Priority, Task, TaskType},
};

/// The fields of one `task.created`.
#[derive(Debug, Clone, Copy)]
pub struct NewTask<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub priority: &'a str,
    pub blocked_by: &'a [String],
    pub task_type: TaskType,
    pub parent: Option<&'a str>,
    pub description: Option<&'a str>,
    pub level: Option<Level>,
    pub confidence: Option<Confidence>,
}

impl<'a> NewTask<'a> {
    /// A `p2` task with no blockers, parent, description, level or confidence.
    pub fn new(id: &'a str, title: &'a str) -> Self {
        Self {
            id,
            title,
            priority: "p2",
            blocked_by: &[],
            task_type: TaskType::Task,
            parent: None,
            description: None,
            level: None,
            confidence: None,
        }
    }
}

/// Fields to overwrite on an existing task via `cn task edit`. A `None` field
/// is left unchanged; `Some(None)` clears a clearable field. Emitted as a
/// single `task.updated` event carrying only the present fields; the
/// projection applies last-write-wins per field.
#[derive(Debug, Default, Clone)]
pub struct TaskEdit {
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<Priority>,
    pub task_type: Option<TaskType>,
    pub level: Option<Option<Level>>,
    pub confidence: Option<Option<Confidence>>,
}

impl TaskEdit {
    /// True when no field is set — editing with nothing to change is rejected
    /// (`ChronError::NothingToEdit`) so we never emit an empty event.
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.priority.is_none()
            && self.task_type.is_none()
            && self.level.is_none()
            && self.confidence.is_none()
    }

    /// True when the edit can change what the level rules read.
    pub fn touches_levels(&self) -> bool {
        self.task_type.is_some() || self.level.is_some()
    }
}

/// The guarded fields of `task.bet.placed`; the snapshot level and confidence are fixed.
pub struct BetPlacement<'a> {
    pub placed_by: &'a str,
    pub agent_id: &'a str,
    pub parent: &'a str,
}

pub struct BetWithdrawal<'a> {
    pub withdrawn_by: &'a str,
    pub reason: &'a str,
    pub agent_id: &'a str,
}

pub struct StealRequest<'a> {
    pub agent_id: &'a str,
    pub lease_secs: u64,
    pub holder: &'a str,
    pub claim_id: &'a str,
    pub expiry: WriterTime,
}

/// Timeline entry for a task event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineEntry {
    pub timestamp: String,
    pub event_type: String,
}

/// Task with its event timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDetail {
    pub task: Task,
    pub timeline: Vec<TimelineEntry>,
}

pub trait TaskRepository: Send + Sync {
    fn get_task(&self, id: &str) -> Result<Task, ChronError>;
    fn list_tasks(&self, status: Option<&str>) -> Result<Vec<Task>, ChronError>;
    fn ready_tasks(&self) -> Result<Vec<Task>, ChronError>;

    fn create_task(
        &self,
        task: &NewTask<'_>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn children_of(&self, parent_id: &str) -> Result<Vec<Task>, ChronError>;

    /// `lease_secs` `None` or `Some(0)` records an unleased claim; any other
    /// value outside 60..=604800 is refused with `LeaseOutOfRange`.
    fn claim_task(
        &self,
        id: &str,
        agent_id: &str,
        lease_secs: Option<u64>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Hand a claimed task back to the pool. `agent_id` is the releasing
    /// actor, recorded for provenance; it need not match the claim holder,
    /// because the holder is usually a session that no longer exists.
    fn release_task(
        &self,
        id: &str,
        agent_id: &str,
        reason: Option<&str>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// The writer clock staleness and stamping read.
    fn now(&self) -> WriterTime;

    /// Writes `workflow.lease.renewed` naming `claim_id`. The caller has
    /// checked that `agent_id` holds that claim.
    fn renew_task(
        &self,
        id: &str,
        agent_id: &str,
        claim_id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Writes the steal pair (ADR-024 §5) and returns the new claim's nonce.
    /// The caller has checked that the claim `claim_id` of `holder` is stale.
    fn steal_task(
        &self,
        id: &str,
        steal: &StealRequest<'_>,
    ) -> impl std::future::Future<Output = Result<String, ChronError>> + Send;

    fn complete_task(
        &self,
        id: &str,
        reason: Option<&str>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn edit_task(
        &self,
        id: &str,
        edit: &TaskEdit,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Move `id` under `new_parent`, or to the root when `new_parent` is
    /// `None`. Assumes the caller has already cleared
    /// [`crate::domain::hierarchy::check_reparent`].
    fn reparent_task(
        &self,
        id: &str,
        new_parent: Option<&str>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn approve_task(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn add_dependency(
        &self,
        task_id: &str,
        blocker_id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn remove_dependency(
        &self,
        task_id: &str,
        blocker_id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Writes `task.link.added`. The caller has validated `target` (ADR-024 §8).
    fn add_link(
        &self,
        id: &str,
        target: &str,
        kind: &LinkKind,
        agent_id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Writes `task.link.removed`. The caller has checked the record holds `target`.
    fn remove_link(
        &self,
        id: &str,
        target: &str,
        agent_id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Writes `task.bet.placed`. The caller has passed the bet guard.
    fn place_bet(
        &self,
        id: &str,
        placement: &BetPlacement<'_>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Writes `task.bet.withdrawn`. The caller has passed the bet guard.
    fn withdraw_bet(
        &self,
        id: &str,
        withdrawal: &BetWithdrawal<'_>,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn get_task_detail(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = Result<TaskDetail, ChronError>> + Send;

    fn archive_task(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    fn unarchive_task(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = Result<(), ChronError>> + Send;

    /// Distinct read and fold warnings so far, rendered, left in place for a
    /// long-running view (ADR-024 §3).
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
}
