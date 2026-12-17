use crate::domain::{
    error::ChronError,
    levels::{LevelNode, check_level_write},
    repository::{TaskEdit, TaskRepository},
};

/// Edit an existing task. Rejects an empty edit (`ChronError::NothingToEdit`)
/// so we never emit a no-op `task.updated` event, and an edit to `--level` or
/// `--type` that breaks a level rule unless `force`, then delegates to the
/// repository which verifies the task exists before ingesting.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub async fn edit_task(
    repo: &impl TaskRepository,
    id: &str,
    edit: TaskEdit,
    force: bool,
) -> Result<(), ChronError> {
    if edit.is_empty() {
        return Err(ChronError::NothingToEdit);
    }
    if edit.touches_levels() && !force {
        let current = repo.get_task(id)?;
        let mut universe = repo.children_of(id)?;
        if let Some(parent) = current
            .parent
            .as_deref()
            .and_then(|p| repo.get_task(p).ok())
        {
            universe.push(parent);
        }
        let proposed = LevelNode {
            task_type: edit.task_type.unwrap_or(current.task_type),
            level: edit.level.unwrap_or(current.level),
            ..LevelNode::from(&current)
        };
        universe.push(current.clone());
        let violations = check_level_write(&universe, proposed);
        if !violations.is_empty() {
            return Err(ChronError::LevelRule {
                id: id.to_string(),
                violations,
            });
        }
    }
    repo.edit_task(id, &edit).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_edit_is_rejected() {
        let edit = TaskEdit::default();
        assert!(edit.is_empty());
    }

    #[test]
    fn any_field_makes_it_non_empty() {
        let edit = TaskEdit {
            title: Some("new".into()),
            ..Default::default()
        };
        assert!(!edit.is_empty());
    }
}
