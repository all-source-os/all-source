use crate::domain::{
    error::ChronError,
    lifecycle::lease_expiry,
    order_key::WriterTime,
    repository::TaskRepository,
    task::{Task, TaskStatus},
};

/// Renews `target`, refusing unless `agent_id` holds its leased claim, then
/// every other in-progress leased claim in `tasks` the caller holds. Returns
/// each renewed id with its new expiry.
pub async fn renew_tasks(
    repo: &impl TaskRepository,
    target: &str,
    tasks: &[Task],
    agent_id: &str,
) -> Result<Vec<(String, WriterTime)>, ChronError> {
    let root = repo.get_task(target)?;
    if root.status != TaskStatus::InProgress || root.claimed_by.is_none() {
        return Err(ChronError::RenewNotClaimed {
            id: target.to_string(),
            status: root.status.to_string(),
        });
    }
    let holds =
        |t: &Task| t.status == TaskStatus::InProgress && t.claimed_by.as_deref() == Some(agent_id);
    if !holds(&root) {
        return Err(ChronError::NotLeaseHolder {
            id: target.to_string(),
            holder: root.claimed_by.clone().unwrap_or_else(|| "nobody".into()),
            caller: agent_id.to_string(),
            expiry: lease_expiry(&root).map_or_else(|| "never".into(), |e| e.to_string()),
        });
    }
    let leased = |t: &Task| t.claim_id.is_some() && lease_expiry(t).is_some();
    if !leased(&root) {
        return Err(ChronError::NotLeased(target.to_string()));
    }

    let mut renewed = Vec::new();
    for task in tasks.iter().filter(|t| holds(t) && leased(t)) {
        let Some(claim_id) = task.claim_id.as_deref() else {
            continue;
        };
        repo.renew_task(&task.id, agent_id, claim_id).await?;
        let after = repo.get_task(&task.id)?;
        if let Some(expiry) = lease_expiry(&after) {
            renewed.push((task.id.clone(), expiry));
        }
    }
    Ok(renewed)
}
