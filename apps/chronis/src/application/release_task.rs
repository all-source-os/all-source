use crate::domain::{
    error::ChronError,
    lifecycle::{claim_staleness, lease_expiry},
    repository::TaskRepository,
    task::TaskStatus,
};

/// Releasing another actor's live leased claim needs `force` and a non-empty
/// `reason` (ADR-024 §5); one's own, a stale or an unleased claim does not.
pub async fn release_task(
    repo: &impl TaskRepository,
    id: &str,
    agent_id: &str,
    reason: Option<&str>,
    force: bool,
) -> Result<(), ChronError> {
    if force && reason.is_none_or(|r| r.trim().is_empty()) {
        return Err(ChronError::ForceNeedsReason(id.to_string()));
    }
    let task = repo.get_task(id)?;
    let now = repo.now();
    let others = task.claimed_by.as_deref() != Some(agent_id);
    if task.status == TaskStatus::InProgress
        && others
        && !force
        && claim_staleness(&task, now) == Some(false)
    {
        return Err(ChronError::NotStale {
            id: id.to_string(),
            expiry: lease_expiry(&task)
                .map(|e| e.to_string())
                .unwrap_or_default(),
            holder: task.claimed_by.unwrap_or_default(),
            now: now.to_string(),
        });
    }
    repo.release_task(id, agent_id, reason).await
}
