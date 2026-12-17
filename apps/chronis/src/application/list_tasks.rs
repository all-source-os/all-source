use crate::domain::{
    error::ChronError, lifecycle::claim_staleness, repository::TaskRepository, task::Task,
};

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn list_tasks(
    repo: &impl TaskRepository,
    status: Option<&str>,
) -> Result<Vec<Task>, ChronError> {
    repo.list_tasks(status)
}

pub fn ready_tasks(repo: &impl TaskRepository) -> Result<Vec<Task>, ChronError> {
    repo.ready_tasks()
}

/// The ready rows, then every active claim stale at the repo's clock (`cn ready --stale`).
pub fn ready_with_stale(repo: &impl TaskRepository) -> Result<Vec<Task>, ChronError> {
    let now = repo.now();
    let mut tasks = repo.ready_tasks()?;
    tasks.extend(
        repo.list_tasks(Some("in-progress"))?
            .into_iter()
            .filter(|t| claim_staleness(t, now) == Some(true)),
    );
    Ok(tasks)
}
