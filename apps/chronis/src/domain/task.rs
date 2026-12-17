use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::error::ChronError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Open,
    #[serde(rename = "in-progress")]
    InProgress,
    Done,
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open => write!(f, "open"),
            Self::InProgress => write!(f, "in-progress"),
            Self::Done => write!(f, "done"),
        }
    }
}

impl FromStr for TaskStatus {
    type Err = ChronError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "in-progress" | "in_progress" | "inprogress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            other => Err(ChronError::InvalidStatus(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::P0 => write!(f, "p0"),
            Self::P1 => write!(f, "p1"),
            Self::P2 => write!(f, "p2"),
            Self::P3 => write!(f, "p3"),
        }
    }
}

impl FromStr for Priority {
    type Err = ChronError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "p0" => Ok(Self::P0),
            "p1" => Ok(Self::P1),
            "p2" => Ok(Self::P2),
            "p3" => Ok(Self::P3),
            other => Err(ChronError::InvalidPriority(other.to_string())),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskType {
    #[default]
    Task,
    Epic,
    Bug,
    Feature,
}

impl fmt::Display for TaskType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Task => write!(f, "task"),
            Self::Epic => write!(f, "epic"),
            Self::Bug => write!(f, "bug"),
            Self::Feature => write!(f, "feature"),
        }
    }
}

impl FromStr for TaskType {
    type Err = ChronError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "task" => Ok(Self::Task),
            "epic" => Ok(Self::Epic),
            "bug" => Ok(Self::Bug),
            "feature" => Ok(Self::Feature),
            other => Err(ChronError::InvalidTaskType(other.to_string())),
        }
    }
}

/// Roadmap level of a record that stays `task_type: epic` on the wire (ADR-024 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Goal,
    Bet,
}

impl Level {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "goal" => Some(Self::Goal),
            "bet" => Some(Self::Bet),
            _ => None,
        }
    }
}

impl FromStr for Level {
    type Err = ChronError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(&s.to_lowercase()).ok_or_else(|| ChronError::InvalidLevel(s.to_string()))
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Goal => write!(f, "goal"),
            Self::Bet => write!(f, "bet"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Rock,
    Sand,
    Water,
}

impl Confidence {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rock" => Some(Self::Rock),
            "sand" => Some(Self::Sand),
            "water" => Some(Self::Water),
            _ => None,
        }
    }
}

impl FromStr for Confidence {
    type Err = ChronError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(&s.to_lowercase()).ok_or_else(|| ChronError::InvalidConfidence(s.to_string()))
    }
}

impl fmt::Display for Confidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rock => write!(f, "rock"),
            Self::Sand => write!(f, "sand"),
            Self::Water => write!(f, "water"),
        }
    }
}

/// Closed set on write; `Other` carries a kind this build does not know (ADR-024 §3, §8).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LinkKind {
    Adr,
    Doc,
    Report,
    Pr,
    Url,
    Other(String),
}

impl LinkKind {
    /// Never fails: an unknown kind reads as `Other` with the raw value.
    pub fn parse(s: &str) -> Self {
        match s {
            "adr" => Self::Adr,
            "doc" => Self::Doc,
            "report" => Self::Report,
            "pr" => Self::Pr,
            "url" => Self::Url,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

impl fmt::Display for LinkKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Adr => write!(f, "adr"),
            Self::Doc => write!(f, "doc"),
            Self::Report => write!(f, "report"),
            Self::Pr => write!(f, "pr"),
            Self::Url => write!(f, "url"),
            Self::Other(raw) => f.write_str(raw),
        }
    }
}

impl Serialize for LinkKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for LinkKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|s| Self::parse(&s))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub target: String,
    pub kind: LinkKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub priority: Priority,
    pub status: TaskStatus,
    #[serde(default)]
    pub task_type: TaskType,
    pub parent: Option<String>,
    pub claimed_by: Option<String>,
    pub blocked_by: Vec<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub done_reason: Option<String>,
    pub done_at: Option<DateTime<Utc>>,
    pub awaiting_approval: Option<bool>,
    pub approved: Option<bool>,
    pub approved_at: Option<DateTime<Utc>>,
    pub description: Option<String>,
    #[serde(default)]
    pub archived: bool,
    /// The stored `task_type` when this build does not know it; `task_type` then reads `Epic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type_raw: Option<String>,
    #[serde(default)]
    pub level: Option<Level>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_raw: Option<String>,
    #[serde(default)]
    pub confidence: Option<Confidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_raw: Option<String>,
    #[serde(default)]
    pub links: Vec<Link>,
    /// Nonce of the `workflow.claimed` that started the current claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_renewed_at: Option<DateTime<Utc>>,
    /// Derived at read time (ADR-024 §4); set only while the bet is placed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bet_placed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bet_placed_at: Option<DateTime<Utc>>,
    /// The withdrawal reason, or the snapshot field that no longer matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bet_unplaced_reason: Option<String>,
}
