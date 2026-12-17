//! Roadmap level rules (ADR-024 §4). Pure: callers pass the folded records.

use std::{collections::HashMap, fmt};

use super::task::{Level, Task, TaskType};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LevelRule {
    GoalParent,
    BetParent,
    GoalChildren,
    LevelledIsEpic,
}

impl LevelRule {
    pub fn number(self) -> u8 {
        match self {
            Self::GoalParent => 1,
            Self::BetParent => 2,
            Self::GoalChildren => 3,
            Self::LevelledIsEpic => 4,
        }
    }
}

impl fmt::Display for LevelRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::GoalParent => "a goal's parent is none or a goal",
            Self::BetParent => "a bet's parent is a goal",
            Self::GoalChildren => "a goal's children are goals or bets",
            Self::LevelledIsEpic => "a record with a level has type epic",
        };
        write!(f, "rule {}: {text}", self.number())
    }
}

/// The fields the level rules read.
#[derive(Debug, Clone, Copy)]
pub struct LevelNode<'a> {
    pub id: &'a str,
    pub task_type: TaskType,
    pub level: Option<Level>,
    pub parent: Option<&'a str>,
}

impl<'a> From<&'a Task> for LevelNode<'a> {
    fn from(t: &'a Task) -> Self {
        Self {
            id: &t.id,
            task_type: t.task_type,
            level: t.level,
            parent: t.parent.as_deref(),
        }
    }
}

/// `--type` absent: `epic` with a level, `task` without (ADR-024 §7).
pub fn resolve_create_type(explicit: Option<TaskType>, level: Option<Level>) -> TaskType {
    explicit.unwrap_or(if level.is_some() {
        TaskType::Epic
    } else {
        TaskType::Task
    })
}

/// True when `parent` is a levelled parent the rules accept for `child`:
/// goal under goal, bet under goal, an unlevelled record under a bet.
pub fn level_valid_parent(child: Option<Level>, parent: Option<Level>) -> bool {
    matches!(
        (child, parent),
        (Some(Level::Goal | Level::Bet), Some(Level::Goal)) | (None, Some(Level::Bet))
    )
}

fn violations(nodes: &[LevelNode<'_>]) -> Vec<(String, LevelRule)> {
    let levels: HashMap<&str, Option<Level>> = nodes.iter().map(|n| (n.id, n.level)).collect();
    let mut out = Vec::new();
    for n in nodes {
        let parent_level = n.parent.and_then(|p| levels.get(p).copied().flatten());
        if n.level.is_some() && n.task_type != TaskType::Epic {
            out.push((n.id.to_string(), LevelRule::LevelledIsEpic));
        }
        match n.level {
            Some(Level::Goal) if n.parent.is_some() && parent_level != Some(Level::Goal) => {
                out.push((n.id.to_string(), LevelRule::GoalParent));
            }
            Some(Level::Bet) if parent_level != Some(Level::Goal) => {
                out.push((n.id.to_string(), LevelRule::BetParent));
            }
            None if parent_level == Some(Level::Goal) => {
                out.push((n.id.to_string(), LevelRule::GoalChildren));
            }
            _ => {}
        }
    }
    out
}

/// Every `(id, rule)` the records break at read time, for the roadmap's
/// `unanchored` section. A parent outside `tasks` counts as unlevelled.
pub fn level_violations(tasks: &[Task]) -> Vec<(String, LevelRule)> {
    let nodes: Vec<LevelNode<'_>> = tasks.iter().map(LevelNode::from).collect();
    violations(&nodes)
}

/// The rules a write of `proposed` would break. `universe` holds the record's
/// current row (absent on create), its parent and its children. Every
/// violation on `proposed` counts; one on a child counts only when the write
/// introduces it.
pub fn check_level_write(universe: &[Task], proposed: LevelNode<'_>) -> Vec<(String, LevelRule)> {
    let before: Vec<LevelNode<'_>> = universe.iter().map(LevelNode::from).collect();
    let mut after: Vec<LevelNode<'_>> = before
        .iter()
        .copied()
        .filter(|n| n.id != proposed.id)
        .collect();
    after.push(proposed);

    let is_child = |id: &str| {
        after
            .iter()
            .any(|n| n.id == id && n.parent == Some(proposed.id))
    };
    let existing = violations(&before);
    violations(&after)
        .into_iter()
        .filter(|(id, rule)| {
            id == proposed.id || (is_child(id) && !existing.contains(&(id.clone(), *rule)))
        })
        .collect()
}

#[cfg(test)]
#[path = "levels_tests.rs"]
mod tests;
