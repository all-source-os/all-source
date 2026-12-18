//! The barrier `allsource-restore` holds while it rebuilds a data directory.
//!
//! A restore writes `.restore-in-progress` before its first file and removes it
//! after its last, so every process that opens the tree refuses a half-written
//! one: Core's event store, the system store, the erase and repack tools, and the
//! container entrypoint before the storage migrator (ADR-025).

use crate::error::{AllSourceError, Result};
use std::path::Path;

/// File name of the barrier, at the root of the data directory.
pub const RESTORE_MARKER: &str = ".restore-in-progress";

/// Refuse when `path` or any directory above it holds the restore barrier.
///
/// Callers open a store directory (`wal`, `storage`, `__system`) or a file deep
/// in one, so the data directory the barrier sits in is an ancestor.
pub fn require_no_restore(path: &Path) -> Result<()> {
    for root in path.ancestors() {
        let marker = root.join(RESTORE_MARKER);
        if std::fs::symlink_metadata(&marker).is_ok() {
            return Err(AllSourceError::StorageError(format!(
                "unfinished restore: {} exists; finish `allsource-restore restore` before opening this data directory",
                marker.display()
            )));
        }
    }
    Ok(())
}
