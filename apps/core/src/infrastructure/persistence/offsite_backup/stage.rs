//! The staging pass a freeze runs: link or copy every file under the data
//! directory into `backup-staging/<id>/`, recording what the upload must find.
//!
//! Every file Core writes while running is append-only (WAL segments) or written
//! once and then only renamed over or deleted, except the one listed in
//! [`IN_PLACE_FILES`]. A hard link therefore keeps a file's freeze-time bytes
//! after Core moves on; the in-place file is copied. A writer that rewrites a
//! linked file in place changes its inode's mtime or size, which the upload
//! checks, so a missed writer fails the backup rather than corrupting it.

use super::{FEED_LOG_DIR, Failure, STAGING_DIR, Stage, manifest::BackupId};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Files Core rewrites in place while running: copied, never linked.
pub const IN_PLACE_FILES: &[&str] = &["storage/_compaction_state.json"];
pub const MAX_IN_PLACE_BYTES: u64 = 16 * 1024 * 1024;
/// A freeze is skipped when the volume has less free than the larger of these.
pub const MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MIN_FREE_PERCENT: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Appended to after the freeze; only the recorded length is uploaded.
    AppendOnly,
    /// Rewritten in place; staged as a private copy.
    InPlace,
    /// Never changed in place; staged as a hard link.
    Linked,
}

#[derive(Debug, Clone)]
pub struct StagedFile {
    /// Relative to the data directory, `/`-separated.
    pub path: String,
    pub class: Class,
    pub len: u64,
    pub ino: u64,
    pub mtime: SystemTime,
    pub staged: PathBuf,
}

#[derive(Debug)]
pub struct Staged {
    pub id: BackupId,
    pub dir: PathBuf,
    pub files: Vec<StagedFile>,
}

/// How a path is staged, or `None` when it is left out of every backup.
// Core writes these suffixes in lower case only.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn classify(path: &str) -> Option<Class> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let excluded = path == STAGING_DIR
        || path.starts_with(&format!("{STAGING_DIR}/"))
        || path == "lost+found"
        || path.starts_with("lost+found/")
        || path.starts_with(&format!("{FEED_LOG_DIR}/"))
        || name.ends_with(".tmp")
        || name.ends_with(".lock");
    if excluded {
        return None;
    }
    if IN_PLACE_FILES.contains(&path) {
        return Some(Class::InPlace);
    }
    let in_wal_dir = path
        .rsplit_once('/')
        .is_some_and(|(dir, _)| dir == "wal" || dir.ends_with("/wal"));
    if in_wal_dir && name.starts_with("wal-") && name.ends_with(".log") {
        return Some(Class::AppendOnly);
    }
    Some(Class::Linked)
}

/// Refuse a freeze when the volume is too full to hold what the staged links
/// pin while the upload runs.
pub fn check_space(data_dir: &Path, min_free_percent: u64) -> Result<(), Failure> {
    let available = fs4::available_space(data_dir).map_err(|e| Failure::new(Stage::Space, e))?;
    let total = fs4::total_space(data_dir).map_err(|e| Failure::new(Stage::Space, e))?;
    let floor = MIN_FREE_BYTES.max(total / 100 * min_free_percent);
    if available < floor {
        return Err(Failure::new(
            Stage::Space,
            format!("{available} bytes free, {floor} needed"),
        ));
    }
    Ok(())
}

/// Link or copy every file under `data_dir` into `backup-staging/<id>/`.
/// Called with every writer frozen.
pub fn stage_files(data_dir: &Path, id: BackupId) -> Result<Staged, Failure> {
    let dir = data_dir.join(STAGING_DIR).join(id.to_string());
    if dir.exists() {
        return Err(Failure::new(
            Stage::Freeze,
            "staging directory already exists",
        ));
    }
    fs::create_dir_all(&dir).map_err(|e| Failure::new(Stage::Freeze, e))?;
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let entries =
            fs::read_dir(data_dir.join(&relative)).map_err(|e| Failure::new(Stage::Freeze, e))?;
        let mut names = Vec::new();
        for entry in entries {
            names.push(
                entry
                    .map_err(|e| Failure::new(Stage::Freeze, e))?
                    .file_name(),
            );
        }
        names.sort();
        for name in names {
            let child = relative.join(&name);
            let Some(path) = child.to_str().map(|p| p.replace('\\', "/")) else {
                return Err(Failure::new(Stage::Freeze, "non-UTF-8 file name"));
            };
            let source = data_dir.join(&child);
            let meta = match fs::symlink_metadata(&source) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(Failure::new(Stage::Vanished, files.len()));
                }
                Err(e) => return Err(Failure::new(Stage::Freeze, e)),
            };
            if meta.is_dir() {
                if classify(&path).is_some() {
                    pending.push(child);
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Some(class) = classify(&path) else {
                continue;
            };
            let staged = dir.join(&child);
            if let Some(parent) = staged.parent() {
                fs::create_dir_all(parent).map_err(|e| Failure::new(Stage::Freeze, e))?;
            }
            let staged_meta = match class {
                Class::InPlace => {
                    if meta.len() > MAX_IN_PLACE_BYTES {
                        return Err(Failure::new(Stage::Freeze, "in-place file over its cap"));
                    }
                    fs::copy(&source, &staged).map_err(|e| Failure::new(Stage::Freeze, e))?;
                    fs::symlink_metadata(&staged).map_err(|e| Failure::new(Stage::Freeze, e))?
                }
                Class::AppendOnly | Class::Linked => match fs::hard_link(&source, &staged) {
                    Ok(()) => meta,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(Failure::new(Stage::Vanished, files.len()));
                    }
                    Err(e) => return Err(Failure::new(Stage::Freeze, e)),
                },
            };
            files.push(StagedFile {
                path,
                class,
                len: staged_meta.len(),
                ino: staged_meta.ino(),
                mtime: staged_meta
                    .modified()
                    .map_err(|e| Failure::new(Stage::Freeze, e))?,
                staged,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Staged { id, dir, files })
}

/// Delete `<data_dir>/backup-staging` and everything under it. Refuses any
/// other path, so a wrong argument cannot remove live data.
pub fn remove_staging(data_dir: &Path) -> std::io::Result<()> {
    let root = data_dir.join(STAGING_DIR);
    let Ok(resolved) = root.canonicalize() else {
        return Ok(());
    };
    let expected = data_dir.canonicalize()?.join(STAGING_DIR);
    if resolved != expected {
        return Err(std::io::Error::other(
            "staging path resolves outside the data directory",
        ));
    }
    fs::remove_dir_all(resolved)
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;
