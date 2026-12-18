use thiserror::Error;

#[derive(Debug, Error)]
pub enum ChronError {
    #[error("task {0} not found")]
    TaskNotFound(String),

    #[error(
        "could not allocate a free task ID after {0} attempts; the ID space is unexpectedly crowded"
    )]
    IdCollisionExhausted(usize),

    #[error("refusing to create task: ID {0} is already taken")]
    IdAlreadyTaken(String),

    #[error("task {id} is {current}, can only {action} open tasks")]
    InvalidTransition {
        id: String,
        current: String,
        action: String,
    },

    #[error("task {0} is already done")]
    AlreadyDone(String),

    #[error("task {0} is not claimed; nothing to release")]
    NotClaimed(String),

    #[error("task {id} is already claimed by {holder}; run `cn release {id}` first")]
    AlreadyClaimed { id: String, holder: String },

    #[error("task {id} is held by {holder}, not {caller}; its lease expires at {expiry}")]
    NotLeaseHolder {
        id: String,
        holder: String,
        caller: String,
        expiry: String,
    },

    #[error("task {0} has no leased claim to renew")]
    NotLeased(String),

    #[error("task {id} is {status}, not claimed: nothing to renew; use `cn claim {id}`")]
    RenewNotClaimed { id: String, status: String },

    #[error(
        "the claim on {id} by {holder} is live until {expiry} (caller clock {now}); wait until it is stale, or `cn release {id} --force --reason <text>`"
    )]
    NotStale {
        id: String,
        holder: String,
        expiry: String,
        now: String,
    },

    #[error("task {id} is {status}, not claimed: nothing to steal; use `cn claim {id}`")]
    StealNotClaimed { id: String, status: String },

    #[error("steal of {id} did not apply: the claim is held by {holder}")]
    StealLost { id: String, holder: String },

    #[error("releasing {0} with --force needs a non-empty --reason <text>")]
    ForceNeedsReason(String),

    #[error(
        "lease {0}s is out of range: use 0 (unleased) or 60 to 604800 seconds (--lease or [claims] lease_secs)"
    )]
    LeaseOutOfRange(u64),

    /// `target` is already quoted and escaped for a terminal.
    #[error("refusing link {target}: {rule}")]
    InvalidLink {
        target: String,
        rule: crate::domain::link::LinkRule,
    },

    #[error("task {id} has no link to {target}; see `cn show {id}`")]
    LinkNotFound { id: String, target: String },

    #[error("refusing to re-parent: {0}")]
    ReparentRefused(#[from] crate::domain::hierarchy::ReparentRefusal),

    #[error(
        "re-parenting {id} needs --force:\n{}",
        .warnings.iter().map(|w| format!("  - {w}")).collect::<Vec<_>>().join("\n")
    )]
    ReparentNeedsForce {
        id: String,
        warnings: Vec<crate::domain::hierarchy::ReparentWarning>,
    },

    #[error(
        "refusing {id}: it breaks the level rules; pass --force to record it anyway:\n{}",
        .violations.iter().map(|(id, rule)| format!("  - {id}: {rule}")).collect::<Vec<_>>().join("\n")
    )]
    LevelRule {
        id: String,
        violations: Vec<(String, crate::domain::levels::LevelRule)>,
    },

    #[error("task {0} is not a goal; `cn roadmap --goal` takes a record with level goal")]
    NotAGoal(String),

    #[error("{0}")]
    BetGuard(crate::domain::bet::BetRefusal),

    #[error(
        "nothing to edit: provide at least one of --title/--description/--append-description/--priority/--type/--level/--confidence/--clear-level/--clear-confidence"
    )]
    NothingToEdit,

    #[error("no .chronis/ found (searched from {0:?}). Run `cn init` first.")]
    NoWorkspace(std::path::PathBuf),

    #[error(".chronis/ already exists in {0}")]
    WorkspaceExists(String),

    #[error("unknown status: {0}")]
    InvalidStatus(String),

    #[error("unknown priority: {0} (expected p0-p3)")]
    InvalidPriority(String),

    #[error("unknown task type: {0} (expected task, epic, bug, feature)")]
    InvalidTaskType(String),

    #[error("unknown level: {0} (expected goal, bet)")]
    InvalidLevel(String),

    #[error("unknown confidence: {0} (expected rock, sand, water)")]
    InvalidConfidence(String),

    #[error("task row {id} is malformed: {reason}")]
    MalformedRow { id: String, reason: String },

    #[error("sync: {0}")]
    Sync(String),

    #[cfg(feature = "prime")]
    #[error("prime: {0}")]
    Prime(String),

    #[error(transparent)]
    Core(#[from] CoreError),

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Wrapper around allsource_core errors (which are not `std::error::Error`).
#[derive(Debug, Error)]
#[error("{0}")]
pub struct CoreError(pub String);
