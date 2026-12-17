use crate::domain::{
    bet::{BetAction, HumanPresence, guard},
    error::ChronError,
    repository::{BetPlacement, BetWithdrawal, TaskRepository},
    task::Task,
};

/// Who writes the bet event: `human` is `<user>@<host>`, `agent_id` the claim label.
pub struct BetActor<'a> {
    pub human: &'a str,
    pub agent_id: &'a str,
}

/// `cn bet place`: the §10 guard, then `task.bet.placed`.
pub async fn place_bet(
    repo: &impl TaskRepository,
    presence: &mut impl HumanPresence,
    id: &str,
    actor: &BetActor<'_>,
) -> Result<(), ChronError> {
    let (task, goal) = load(repo, id)?;
    let passed = guard(BetAction::Place, id, task.as_ref(), goal.as_ref(), presence)
        .map_err(ChronError::BetGuard)?;
    repo.place_bet(
        id,
        &BetPlacement {
            placed_by: actor.human,
            agent_id: actor.agent_id,
            parent: &passed.parent,
        },
    )
    .await
}

/// `cn bet withdraw`: the §10 guard, then `task.bet.withdrawn`.
pub async fn withdraw_bet(
    repo: &impl TaskRepository,
    presence: &mut impl HumanPresence,
    id: &str,
    reason: &str,
    actor: &BetActor<'_>,
) -> Result<(), ChronError> {
    let (task, goal) = load(repo, id)?;
    guard(
        BetAction::Withdraw,
        id,
        task.as_ref(),
        goal.as_ref(),
        presence,
    )
    .map_err(ChronError::BetGuard)?;
    repo.withdraw_bet(
        id,
        &BetWithdrawal {
            withdrawn_by: actor.human,
            reason,
            agent_id: actor.agent_id,
        },
    )
    .await
}

/// The record and its parent; a missing one is check 1's to refuse.
fn load(repo: &impl TaskRepository, id: &str) -> Result<(Option<Task>, Option<Task>), ChronError> {
    let task = match repo.get_task(id) {
        Ok(task) => Some(task),
        Err(ChronError::TaskNotFound(_)) => None,
        Err(e) => return Err(e),
    };
    let goal = match task.as_ref().and_then(|t| t.parent.as_deref()) {
        Some(parent) => match repo.get_task(parent) {
            Ok(goal) => Some(goal),
            Err(ChronError::TaskNotFound(_)) => None,
            Err(e) => return Err(e),
        },
        None => None,
    };
    Ok((task, goal))
}
