//! The bet guard and read-time placement (ADR-024 §4, §10).

use std::fmt;

use super::{
    order_key::OrderKey,
    task::{Confidence, Level, Task, TaskStatus},
};

/// Environment variables an agent runtime sets; any one present refuses check 4.
/// Only names a human terminal would not carry. `CODEX_SANDBOX` is absent when
/// Codex runs unsandboxed, so its session and thread ids are listed too.
pub const AGENT_MARKERS: [&str; 9] = [
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_CHILD_SESSION",
    "CN_AGENT_ID",
    "CODEX_SANDBOX",
    "CODEX_SESSION_ID",
    "CODEX_THREAD_ID",
    "AI_AGENT",
];

/// What the guard reads from the process: terminals, environment, one typed line.
pub trait HumanPresence {
    fn stdin_is_terminal(&self) -> bool;
    fn stdout_is_terminal(&self) -> bool;
    fn env(&self, name: &str) -> Option<String>;
    /// Shows the confirmation prompt; the adapter sanitizes every field.
    fn show(&mut self, prompt: &BetPrompt);
    /// One line without its line ending; `None` at end of input.
    fn read_line(&mut self) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BetAction {
    Place,
    Withdraw,
}

impl fmt::Display for BetAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Place => "place",
            Self::Withdraw => "withdraw",
        })
    }
}

/// The text check 5 shows before reading the confirmation line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BetPrompt {
    pub action: BetAction,
    pub id: String,
    pub title: String,
    pub goal_id: String,
    pub goal_title: String,
    pub links: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BetCheck {
    Record,
    State,
    Terminal,
    AgentMarker,
    Confirmation,
}

impl BetCheck {
    pub fn number(self) -> u8 {
        match self {
            Self::Record => 1,
            Self::State => 2,
            Self::Terminal => 3,
            Self::AgentMarker => 4,
            Self::Confirmation => 5,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::State => "state",
            Self::Terminal => "terminal",
            Self::AgentMarker => "agent marker",
            Self::Confirmation => "confirmation",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BetRefusal {
    pub action: BetAction,
    pub id: String,
    pub check: BetCheck,
    pub detail: String,
}

impl fmt::Display for BetRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "refusing `cn bet {} {}`: check {} ({}) failed: {}",
            self.action,
            self.id,
            self.check.number(),
            self.check.name(),
            self.detail
        )
    }
}

/// What the guard proved, for the event it lets through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardPassed {
    pub parent: String,
}

pub fn is_placed(task: &Task) -> bool {
    task.bet_placed_by.is_some()
}

/// Runs checks 1 to 5 of ADR-024 §10 in order; the first failure is returned.
pub fn guard(
    action: BetAction,
    id: &str,
    task: Option<&Task>,
    goal: Option<&Task>,
    presence: &mut dyn HumanPresence,
) -> Result<GuardPassed, BetRefusal> {
    let refuse = |check: BetCheck, detail: String| BetRefusal {
        action,
        id: id.to_string(),
        check,
        detail,
    };

    let (task, goal) = check_record(id, task, goal).map_err(|d| refuse(BetCheck::Record, d))?;
    check_state(action, task).map_err(|d| refuse(BetCheck::State, d))?;

    if !presence.stdin_is_terminal() {
        return Err(refuse(
            BetCheck::Terminal,
            "standard input is not a terminal; a person runs this in an interactive shell"
                .to_string(),
        ));
    }
    if !presence.stdout_is_terminal() {
        return Err(refuse(
            BetCheck::Terminal,
            "standard output is not a terminal; a person runs this in an interactive shell"
                .to_string(),
        ));
    }

    if let Some(marker) = AGENT_MARKERS.iter().find(|m| presence.env(m).is_some()) {
        return Err(refuse(
            BetCheck::AgentMarker,
            format!(
                "agent marker {marker} is set; run this from a shell where it is unset (`unset {marker}`)"
            ),
        ));
    }

    presence.show(&BetPrompt {
        action,
        id: task.id.clone(),
        title: task.title.clone(),
        goal_id: goal.id.clone(),
        goal_title: goal.title.clone(),
        links: task.links.iter().map(|l| l.target.clone()).collect(),
    });
    match presence.read_line() {
        Some(line) if line == task.id => Ok(GuardPassed {
            parent: goal.id.clone(),
        }),
        Some(_) => Err(refuse(
            BetCheck::Confirmation,
            format!("the typed line is not the bet id {}", task.id),
        )),
        None => Err(refuse(
            BetCheck::Confirmation,
            "no confirmation line was read".to_string(),
        )),
    }
}

fn check_record<'a>(
    id: &str,
    task: Option<&'a Task>,
    goal: Option<&'a Task>,
) -> Result<(&'a Task, &'a Task), String> {
    let task = task.ok_or_else(|| format!("no record {id}"))?;
    if task.status == TaskStatus::Done {
        return Err("the record is done".to_string());
    }
    if task.archived {
        return Err("the record is archived".to_string());
    }
    if task.level != Some(Level::Bet) {
        let level = task.level.map_or("none".to_string(), |l| l.to_string());
        return Err(format!("the record is not a bet (level: {level})"));
    }
    let parent = task
        .parent
        .as_deref()
        .ok_or_else(|| "the bet has no parent goal".to_string())?;
    let goal = goal.ok_or_else(|| format!("the parent {parent} does not exist"))?;
    if goal.level != Some(Level::Goal) {
        return Err(format!("the parent {parent} is not a goal"));
    }
    Ok((task, goal))
}

fn check_state(action: BetAction, task: &Task) -> Result<(), String> {
    match action {
        BetAction::Place => {
            if task.confidence != Some(Confidence::Rock) {
                let c = task
                    .confidence
                    .map_or("none".to_string(), |c| c.to_string());
                return Err(format!(
                    "confidence is {c}, not rock; shape it first (`cn task edit {} --confidence rock`)",
                    task.id
                ));
            }
            if let Some(by) = &task.bet_placed_by {
                return Err(format!("the bet is already placed by {by}"));
            }
            Ok(())
        }
        BetAction::Withdraw => {
            if is_placed(task) {
                Ok(())
            } else {
                Err("the bet is not placed".to_string())
            }
        }
    }
}

/// A field a placement records and placement compares at read time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotField {
    Parent,
    Level,
    Confidence,
}

impl SnapshotField {
    pub const ALL: [SnapshotField; 3] = [Self::Parent, Self::Level, Self::Confidence];

    pub fn name(self) -> &'static str {
        match self {
            Self::Parent => "parent",
            Self::Level => "level",
            Self::Confidence => "confidence",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// `parent`, `level` and `confidence` as `task.bet.placed` recorded them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub parent: String,
    pub level: String,
    pub confidence: String,
}

impl Snapshot {
    fn get(&self, field: SnapshotField) -> &str {
        match field {
            SnapshotField::Parent => &self.parent,
            SnapshotField::Level => &self.level,
            SnapshotField::Confidence => &self.confidence,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementEvent {
    Placed {
        placed_by: String,
        snapshot: Snapshot,
    },
    Withdrawn {
        reason: String,
    },
}

/// One write of a snapshot field by any event; `None` clears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldWrite {
    pub key: OrderKey,
    pub field: SnapshotField,
    pub value: Option<String>,
}

/// The record's current snapshot fields, as the fold rendered them.
#[derive(Debug, Clone, Copy, Default)]
pub struct CurrentFields<'a> {
    pub parent: Option<&'a str>,
    pub level: Option<&'a str>,
    pub confidence: Option<&'a str>,
}

impl CurrentFields<'_> {
    fn get(&self, field: SnapshotField) -> Option<&str> {
        match field {
            SnapshotField::Parent => self.parent,
            SnapshotField::Level => self.level,
            SnapshotField::Confidence => self.confidence,
        }
    }
}

/// Placement as read: placed when `placed_by` is set, else a candidate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placement {
    pub placed_by: Option<String>,
    pub placed_at: Option<String>,
    pub unplaced_reason: Option<String>,
}

/// ADR-024 §4. `None` when the record has no placement events.
pub fn derive_placement(
    events: &[(OrderKey, PlacementEvent)],
    current: CurrentFields<'_>,
    writes: &[FieldWrite],
) -> Option<Placement> {
    let (key, latest) = events.iter().max_by_key(|(key, _)| *key)?;
    let (placed_by, snapshot) = match latest {
        PlacementEvent::Withdrawn { reason } => {
            return Some(Placement {
                unplaced_reason: Some(reason.clone()),
                ..Placement::default()
            });
        }
        PlacementEvent::Placed {
            placed_by,
            snapshot,
        } => (placed_by, snapshot),
    };
    let unplaced = |reason: String| {
        Some(Placement {
            unplaced_reason: Some(reason),
            ..Placement::default()
        })
    };
    if snapshot.level != "bet" || snapshot.confidence != "rock" {
        return unplaced("the placement did not record a rock bet".to_string());
    }
    for field in SnapshotField::ALL {
        let want = snapshot.get(field);
        let drifted = current.get(field) != Some(want)
            || writes
                .iter()
                .any(|w| w.field == field && w.key > *key && w.value.as_deref() != Some(want));
        if drifted {
            return unplaced(format!("{} changed after placement", field.name()));
        }
    }
    Some(Placement {
        placed_by: Some(placed_by.clone()),
        placed_at: key.at().map(|at| at.to_string()),
        unplaced_reason: None,
    })
}

#[cfg(test)]
#[path = "bet_tests.rs"]
mod tests;
