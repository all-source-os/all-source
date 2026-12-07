//! The read-model trim's per-tenant bookkeeping, `_read_model_trim.json` in
//! the tenant's storage directory. Losing it costs one full index, never
//! safety: floors always come from the current index, never from the record.

use super::{
    storage_model_journal::{Fingerprint, Refusal, UnindexedReason},
    storage_trim::Unreachable,
};
use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const RECORD_FILE_NAME: &str = "_read_model_trim.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimRecord {
    /// Digest of the tenant's `.parquet` paths and fingerprints when the
    /// record was last written; see [`files_digest`].
    pub files: String,
    pub unindexed: Vec<UnindexedFile>,
    pub entities: BTreeMap<String, EntityRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnindexedFile {
    pub path: PathBuf,
    pub fingerprint: Option<Fingerprint>,
    pub reason: UnindexedReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityRecord {
    pub max_version: u64,
    pub floor: Option<Floor>,
    /// Every reachable file holding a candidate was rewritten, or there are
    /// none.
    pub complete: bool,
    pub unreachable: Vec<UnreachableFile>,
    pub refused: Option<Refusal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Floor {
    pub version: u64,
    pub id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreachableFile {
    pub path: PathBuf,
    pub fingerprint: Fingerprint,
    pub reason: Unreachable,
}

/// The filesystem steps of a durable record write, in the order they run.
pub(crate) trait RecordWrite {
    fn write_temporary(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn sync_temporary(&mut self, path: &Path) -> io::Result<()>;
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()>;
    fn sync_directory(&mut self, directory: &Path) -> io::Result<()>;
}

pub(crate) struct DiskWrite;

impl RecordWrite for DiskWrite {
    fn write_temporary(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        std::fs::write(path, bytes)
    }

    fn sync_temporary(&mut self, path: &Path) -> io::Result<()> {
        std::fs::File::open(path)?.sync_all()
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn sync_directory(&mut self, directory: &Path) -> io::Result<()> {
        std::fs::File::open(directory)?.sync_all()
    }
}

/// The record, or `None` when it is missing or cannot be parsed: it is
/// bookkeeping, and the next pass rebuilds it by indexing the tenant.
pub fn read_record(tenant_dir: &Path) -> Option<TrimRecord> {
    let bytes = std::fs::read(tenant_dir.join(RECORD_FILE_NAME)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_record(tenant_dir: &Path, record: &TrimRecord) -> Result<()> {
    write_record_with(&mut DiskWrite, tenant_dir, record)
}

/// Writes a temporary, fsyncs it, renames it over the record and fsyncs the
/// tenant directory, so the record is durable before any archive file the
/// pass then rewrites.
pub(crate) fn write_record_with(
    io: &mut dyn RecordWrite,
    tenant_dir: &Path,
    record: &TrimRecord,
) -> Result<()> {
    let bytes = serde_json::to_vec(record)?;
    let temporary = tenant_dir.join(format!("{RECORD_FILE_NAME}.{}.tmp", Uuid::new_v4()));
    let target = tenant_dir.join(RECORD_FILE_NAME);
    let failed = |error: io::Error| {
        crate::error::AllSourceError::StorageError(format!("Cannot write trim record: {error}"))
    };
    io.write_temporary(&temporary, &bytes).map_err(failed)?;
    io.sync_temporary(&temporary).map_err(failed)?;
    if let Err(error) = io.rename(&temporary, &target) {
        let _ = std::fs::remove_file(&temporary);
        return Err(failed(error));
    }
    io.sync_directory(tenant_dir).map_err(failed)
}

/// SHA-256 over the sorted `(path, len, mtime, inode, dev)` of `files`.
pub fn files_digest(files: &[(PathBuf, Fingerprint)]) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&(PathBuf, Fingerprint)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash = Sha256::new();
    for (path, print) in sorted {
        let mtime = print
            .mtime
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos());
        hash.update(path.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(print.len.to_le_bytes());
        hash.update(mtime.to_le_bytes());
        hash.update(print.inode.to_le_bytes());
        hash.update(print.dev.to_le_bytes());
    }
    format!("{:x}", hash.finalize())
}

/// Whether a pass can leave the tenant alone: nothing listed changed since the
/// record was written, every entity is settled, and no file recorded as
/// hard-linked has since lost its extra link. Removing a link changes only the
/// link count, which the fingerprint does not hold.
pub fn skip_tenant(record: &TrimRecord, current_files: &str) -> bool {
    record.files == current_files
        && record
            .entities
            .values()
            .all(|entity| entity.complete || entity.refused.is_some())
        && record
            .entities
            .values()
            .flat_map(|entity| &entity.unreachable)
            .filter(|file| file.reason == Unreachable::HardLink)
            .all(|file| still_hard_linked(&file.path))
}

#[cfg(unix)]
fn still_hard_linked(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.nlink() > 1)
}

#[cfg(not(unix))]
fn still_hard_linked(_: &Path) -> bool {
    true
}

/// Whether the tenant's version manifest proves it holds no read model. A
/// missing or unparseable manifest proves nothing. A wrong answer only trims
/// less, since floors come from the index.
pub fn holds_no_model(tenant_dir: &Path) -> bool {
    super::version_manifest::VersionManifest::load(tenant_dir)
        .is_some_and(|manifest| !manifest.holds_read_model)
}

pub struct Cleanup {
    pub removed: Vec<PathBuf>,
    /// A partition's directory guard was held elsewhere, so its temporaries
    /// were left in place.
    pub busy: bool,
}

/// Removes `.erasure-<uuid>.pending` from the tenant's partitions and
/// `_read_model_trim.json.<uuid>.tmp` from the tenant directory, matching the
/// whole name so offline erasure's `.erasure-meta-<uuid>.pending` is kept.
/// The caller proves it holds the archive mutation guard by passing it; each
/// partition is cleaned only under its own directory guard, taken in one
/// attempt, because an offline tool's rewrite names its live temporary the
/// same way. A partition whose guard is held elsewhere is left alone.
pub(crate) fn remove_stale_temporaries(
    _mutation: &super::archive_repack::MutationGuard,
    tenant_dir: &Path,
) -> Result<Cleanup> {
    let failed = |error: io::Error| {
        crate::error::AllSourceError::StorageError(format!(
            "Cannot clean trim temporaries: {error}"
        ))
    };
    let mut removed = Vec::new();
    let mut busy = false;
    // `file_type` does not follow symlinks, so a symlinked partition or
    // temporary is neither entered nor removed.
    for entry in std::fs::read_dir(tenant_dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let kind = entry.file_type().map_err(failed)?;
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if kind.is_dir() {
            let Some(_partition) = super::archive_repack::try_archive_directory_guard(&path)?
            else {
                busy = true;
                continue;
            };
            for inner in std::fs::read_dir(&path).map_err(failed)? {
                let inner = inner.map_err(failed)?;
                let inner_kind = inner.file_type().map_err(failed)?;
                let inner = inner.path();
                let inner_name = inner
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                if inner_kind.is_file() && uuid_between(inner_name, ".erasure-", ".pending") {
                    std::fs::remove_file(&inner).map_err(failed)?;
                    removed.push(inner);
                }
            }
        } else if kind.is_file() && uuid_between(name, &format!("{RECORD_FILE_NAME}."), ".tmp") {
            std::fs::remove_file(&path).map_err(failed)?;
            removed.push(path);
        }
    }
    Ok(Cleanup { removed, busy })
}

fn uuid_between(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

#[cfg(test)]
#[path = "storage_trim_record_tests.rs"]
mod tests;
