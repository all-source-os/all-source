use crate::domain::{
    error::ChronError,
    lifecycle::{check_lease_secs, claim_staleness, lease_expiry},
    repository::{StealRequest, TaskRepository},
    task::{Task, TaskStatus},
};

pub const DEFAULT_LEASE_SECS: u64 = 7200;

/// `--lease`, else `[claims] lease_secs`, else 7200; the chosen value must sit in
/// the ADR-024 §6 bounds. 0 is an unleased claim.
pub fn resolve_lease_secs(flag: Option<u64>, configured: Option<u64>) -> Result<u64, ChronError> {
    check_lease_secs(flag.or(configured).unwrap_or(DEFAULT_LEASE_SECS))
}

pub async fn claim_task(
    repo: &impl TaskRepository,
    id: &str,
    agent_id: &str,
    lease_secs: u64,
) -> Result<(), ChronError> {
    repo.claim_task(id, agent_id, Some(lease_secs)).await
}

/// Takes over a stale leased claim (ADR-024 §5). Returns the holder it was
/// taken from; fails with `StealLost` when the fold then names someone else.
pub async fn steal_task(
    repo: &impl TaskRepository,
    id: &str,
    agent_id: &str,
    lease_secs: u64,
) -> Result<String, ChronError> {
    let task = repo.get_task(id)?;
    if task.status != TaskStatus::InProgress {
        return Err(ChronError::StealNotClaimed {
            id: id.to_string(),
            status: task.status.to_string(),
        });
    }
    let now = repo.now();
    let holder = task.claimed_by.clone().unwrap_or_default();
    let expiry = lease_expiry(&task);
    let (Some(claim_id), Some(expiry), Some(true)) = (
        task.claim_id.as_deref(),
        expiry,
        claim_staleness(&task, now),
    ) else {
        return Err(ChronError::NotStale {
            id: id.to_string(),
            holder,
            expiry: expiry.map_or_else(|| "never (unleased)".into(), |e| e.to_string()),
            now: now.to_string(),
        });
    };

    let claim_nonce = repo
        .steal_task(
            id,
            &StealRequest {
                agent_id,
                lease_secs,
                holder: &holder,
                claim_id,
                expiry,
            },
        )
        .await?;

    let after = repo.get_task(id)?;
    if after.claim_id.as_deref() != Some(claim_nonce.as_str()) {
        return Err(ChronError::StealLost {
            id: id.to_string(),
            holder: after.claimed_by.unwrap_or_else(|| "nobody".into()),
        });
    }
    Ok(holder)
}

/// A cascade member that will not be claimed, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedClaim {
    pub id: String,
    pub status: TaskStatus,
    pub held_by: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimPlan {
    pub to_claim: Vec<String>,
    pub skipped: Vec<SkippedClaim>,
}

/// Decide what a claim touches.
///
/// `target` is the id the caller named; the rest of `tasks` are its cascade
/// descendants. A descendant that is already in progress or done is skipped,
/// because claiming an epic must not fail on one busy child. The TARGET is
/// different: passing over the task the caller named, and saying nothing,
/// reports success for work that was never claimed — a stale claim then looks
/// like a live one.
pub fn plan_claim(target: &str, tasks: &[Task]) -> Result<ClaimPlan, ChronError> {
    let mut plan = ClaimPlan::default();

    for task in tasks {
        if task.status == TaskStatus::Open {
            plan.to_claim.push(task.id.clone());
            continue;
        }

        if task.id != target {
            plan.skipped.push(SkippedClaim {
                id: task.id.clone(),
                status: task.status,
                held_by: task.claimed_by.clone(),
            });
            continue;
        }

        return Err(match task.status {
            TaskStatus::InProgress => ChronError::AlreadyClaimed {
                id: task.id.clone(),
                holder: task
                    .claimed_by
                    .clone()
                    .unwrap_or_else(|| "another session".to_string()),
            },
            status => ChronError::InvalidTransition {
                id: task.id.clone(),
                current: status.to_string(),
                action: "claim".to_string(),
            },
        });
    }

    Ok(plan)
}
