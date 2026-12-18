//! Off-site storage backups of the whole data directory (ADR-025).
//!
//! A backup is a freeze-time copy of every file under the data directory,
//! uploaded to an S3-compatible bucket outside the host and published by a
//! manifest written last. `allsource-restore` rebuilds an empty data directory
//! from one, and Core boots on it through its normal recovery path.

pub mod manifest;
pub mod restore;
pub mod schedule;
pub mod stage;
pub mod target;
pub mod upload;

/// Directory under the data directory that holds one backup's links and copies
/// while it uploads.
pub const STAGING_DIR: &str = "backup-staging";

/// Durable feed logs live here; they are left out so a restored Core starts
/// every tenant on a new feed epoch.
pub const FEED_LOG_DIR: &str = "wal/feed-log";

/// Where a backup failed: the `stage` label of `allsource_backup_failures_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Space,
    Freeze,
    Vanished,
    Changed,
    Upload,
    Manifest,
    List,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Space => "space",
            Self::Freeze => "freeze",
            Self::Vanished => "vanished",
            Self::Changed => "changed",
            Self::Upload => "upload",
            Self::Manifest => "manifest",
            Self::List => "list",
        }
    }
}

/// A failed backup. `detail` never carries a path, a tenant name or a
/// credential: file paths under the data directory name tenants.
#[derive(Debug)]
pub struct Failure {
    pub stage: Stage,
    pub detail: String,
}

impl Failure {
    pub fn new(stage: Stage, detail: impl std::fmt::Display) -> Self {
        Self {
            stage,
            detail: detail.to_string(),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "backup failed at {}: {}",
            self.stage.as_str(),
            self.detail
        )
    }
}
