//! The roadmap view (ADR-024 §9): goals → bets → epics → tasks, plus every
//! record that breaks the level rules at read time (§4). Pure over the rows.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
};

use crate::domain::{
    bet::is_placed,
    error::ChronError,
    hierarchy::descendants,
    levels::{LevelRule, level_violations},
    lifecycle::claim_staleness,
    order_key::WriterTime,
    repository::TaskRepository,
    task::{Level, Task, TaskStatus, TaskType},
};

#[derive(Debug, Clone)]
pub struct RoadmapNode {
    pub task: Task,
    /// `None` for an unclaimed or unleased record.
    pub stale: Option<bool>,
    pub done: usize,
    pub total: usize,
    pub children: Vec<RoadmapNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnanchoredReason {
    Rule(LevelRule),
    NoGoalAncestor,
}

impl fmt::Display for UnanchoredReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rule(rule) => rule.fmt(f),
            Self::NoGoalAncestor => f.write_str("no goal ancestor"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Unanchored {
    pub node: RoadmapNode,
    pub reasons: Vec<UnanchoredReason>,
}

#[derive(Debug, Clone, Default)]
pub struct RoadmapTree {
    pub goals: Vec<RoadmapNode>,
    pub unanchored: Vec<Unanchored>,
}

/// The roadmap over the repo's non-archived records at the repo's clock.
pub fn roadmap(repo: &impl TaskRepository, goal: Option<&str>) -> Result<RoadmapTree, ChronError> {
    let tasks = repo.list_tasks(None)?;
    let now = repo.now();
    match goal {
        Some(id) => build_for_goal(&tasks, now, id),
        None => Ok(build(&tasks, now)),
    }
}

/// Archived rows are ignored.
pub fn build(tasks: &[Task], now: WriterTime) -> RoadmapTree {
    let index = Index::new(tasks, now);
    let goals = index
        .active
        .iter()
        .filter(|t| t.level == Some(Level::Goal) && t.parent.is_none())
        .filter(|t| !index.unanchored.contains_key(t.id.as_str()))
        .map(|t| index.node(t, &mut HashSet::new()))
        .collect();
    RoadmapTree {
        goals,
        unanchored: index.unanchored_rows(|_| true),
    }
}

/// The subtree of one goal; refuses a record that is not a goal.
pub fn build_for_goal(
    tasks: &[Task],
    now: WriterTime,
    goal: &str,
) -> Result<RoadmapTree, ChronError> {
    let index = Index::new(tasks, now);
    let root = index
        .by_id
        .get(goal)
        .copied()
        .ok_or_else(|| ChronError::TaskNotFound(goal.to_string()))?;
    if root.level != Some(Level::Goal) {
        return Err(ChronError::NotAGoal(goal.to_string()));
    }
    let mut scope = descendants(&index.active, goal);
    scope.insert(goal.to_string());
    Ok(RoadmapTree {
        goals: vec![index.node(root, &mut HashSet::new())],
        unanchored: index.unanchored_rows(|id| scope.contains(id)),
    })
}

struct Index<'a> {
    active: Vec<Task>,
    by_id: HashMap<&'a str, &'a Task>,
    children: HashMap<&'a str, Vec<&'a Task>>,
    unanchored: BTreeMap<&'a str, Vec<UnanchoredReason>>,
    order: Vec<&'a Task>,
    now: WriterTime,
}

impl<'a> Index<'a> {
    fn new(tasks: &'a [Task], now: WriterTime) -> Self {
        let mut order: Vec<&Task> = tasks.iter().filter(|t| !t.archived).collect();
        order.sort_by(|a, b| {
            (a.created_at.is_none(), a.created_at, &a.id).cmp(&(
                b.created_at.is_none(),
                b.created_at,
                &b.id,
            ))
        });
        let active: Vec<Task> = order.iter().map(|t| (*t).clone()).collect();
        let by_id: HashMap<&str, &Task> = order.iter().map(|t| (t.id.as_str(), *t)).collect();
        let mut children: HashMap<&str, Vec<&Task>> = HashMap::new();
        for t in &order {
            if let Some(p) = t.parent.as_deref() {
                children.entry(p).or_default().push(t);
            }
        }

        let mut unanchored: BTreeMap<&str, Vec<UnanchoredReason>> = BTreeMap::new();
        for (id, rule) in level_violations(&active) {
            if let Some((key, _)) = by_id.get_key_value(id.as_str()) {
                unanchored
                    .entry(key)
                    .or_default()
                    .push(UnanchoredReason::Rule(rule));
            }
        }
        for t in &order {
            let anchored_kind =
                t.level == Some(Level::Bet) || (t.level.is_none() && t.task_type == TaskType::Epic);
            if anchored_kind && !has_goal_ancestor(t, &by_id) {
                unanchored
                    .entry(t.id.as_str())
                    .or_default()
                    .push(UnanchoredReason::NoGoalAncestor);
            }
        }
        for reasons in unanchored.values_mut() {
            reasons.sort();
            reasons.dedup();
        }

        Self {
            active,
            by_id,
            children,
            unanchored,
            order,
            now,
        }
    }

    fn leaf(&self, t: &Task) -> RoadmapNode {
        let below = descendants(&self.active, &t.id);
        let done = self
            .active
            .iter()
            .filter(|d| below.contains(&d.id) && d.status == TaskStatus::Done)
            .count();
        RoadmapNode {
            task: t.clone(),
            stale: claim_staleness(t, self.now),
            done,
            total: below.len(),
            children: Vec::new(),
        }
    }

    /// `t` with its rule-abiding children; `seen` stops a parent cycle.
    fn node(&self, t: &'a Task, seen: &mut HashSet<&'a str>) -> RoadmapNode {
        let mut node = self.leaf(t);
        if !seen.insert(t.id.as_str()) {
            return node;
        }
        let mut kids: Vec<&Task> = self
            .children
            .get(t.id.as_str())
            .map(|k| {
                k.iter()
                    .copied()
                    .filter(|c| !self.unanchored.contains_key(c.id.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let rank = |c: &Task| match (t.level, c.level) {
            (Some(Level::Goal), Some(Level::Bet)) if is_placed(c) => 0,
            (Some(Level::Goal), Some(Level::Bet)) => 1,
            _ => 2,
        };
        kids.sort_by_key(|c| rank(c));
        node.children = kids.into_iter().map(|c| self.node(c, seen)).collect();
        node
    }

    /// Each entry carries its rule-abiding subtree; an unanchored descendant
    /// gets its own entry instead, so every record shows once.
    fn unanchored_rows(&self, keep: impl Fn(&str) -> bool) -> Vec<Unanchored> {
        let mut seen = HashSet::new();
        self.order
            .iter()
            .filter(|t| keep(&t.id))
            .filter_map(|t| {
                let reasons = self.unanchored.get(t.id.as_str())?;
                Some(Unanchored {
                    node: self.node(t, &mut seen),
                    reasons: reasons.clone(),
                })
            })
            .collect()
    }
}

fn has_goal_ancestor(t: &Task, by_id: &HashMap<&str, &Task>) -> bool {
    let mut seen = HashSet::new();
    let mut cur = t.parent.as_deref();
    while let Some(id) = cur {
        if !seen.insert(id) {
            return false;
        }
        let Some(p) = by_id.get(id) else {
            return false;
        };
        if p.level == Some(Level::Goal) {
            return true;
        }
        cur = p.parent.as_deref();
    }
    false
}
