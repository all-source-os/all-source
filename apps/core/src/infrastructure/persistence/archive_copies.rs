//! Removing archive files that repeat an earlier file byte for byte.
//!
//! Embedded stores up to 0.31.2 never retired their WAL during a session, so
//! every boot replayed the previous session's WAL into Parquet again and wrote
//! the same batches under new names. A copy holds exactly the rows of the file
//! it repeats, so hydration read it only to discard every event as already
//! loaded: on a 468 MB desktop store, 114 of 263 files were copies and half of
//! the events read at boot were thrown away.
//!
//! Only `events-*` files are compared, and only within groups of one tenant
//! and equal size, so a store with no copies pays one `stat` per file.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

use super::{storage::manifest_key, version_manifest::VersionManifest};
use crate::error::{AllSourceError, Result};

/// Delete every `events-*.parquet` file under `root` that is byte-identical to
/// an earlier one of the same tenant, keeping the earliest by path. Archive
/// names start with their write time, so the original stays and the later
/// copies go.
///
/// Files are compared only within a tenant directory: the tenant is not a
/// column, so two tenants' files can match byte for byte and still hold
/// different tenants' events.
///
/// A tenant's version manifest that lists a removed copy as covered lists the
/// file kept instead; a covered key with no file behind it makes certified
/// history reads refuse the tenant.
///
/// Returns how many files were removed.
pub fn remove_identical_archive_copies(root: &Path) -> Result<usize> {
    let mut groups: HashMap<(PathBuf, u64), Vec<PathBuf>> = HashMap::new();
    for file in archive_files(root)? {
        let size = fs::metadata(&file).map_err(|e| io_error(&e))?.len();
        groups
            .entry((tenant_dir(root, &file), size))
            .or_default()
            .push(file);
    }

    let mut removed = 0;
    let mut touched_dirs = Vec::new();
    let mut copies: HashMap<PathBuf, Vec<(PathBuf, PathBuf)>> = HashMap::new();
    for ((tenant, _), mut group) in groups.into_iter().filter(|(_, group)| group.len() > 1) {
        group.sort();
        let mut kept: Vec<PathBuf> = Vec::new();
        for file in group {
            let mut copy_of = None;
            for original in &kept {
                if same_bytes(original, &file)? {
                    copy_of = Some(original.clone());
                    break;
                }
            }
            match copy_of {
                Some(original) => copies
                    .entry(tenant.clone())
                    .or_default()
                    .push((file, original)),
                None => kept.push(file),
            }
        }
    }

    // The manifest moves first: a crash before the delete leaves a copy the
    // manifest no longer covers, which the next fold reads again.
    for (tenant, pairs) in copies {
        repoint_manifest(&tenant, &pairs)?;
        for (copy, original) in pairs {
            fs::remove_file(&copy).map_err(|e| io_error(&e))?;
            tracing::info!(
                copy = %copy.display(),
                original = %original.display(),
                "removed an archive file that repeats an earlier one"
            );
            if let Some(dir) = copy.parent() {
                touched_dirs.push(dir.to_path_buf());
            }
            removed += 1;
        }
    }

    touched_dirs.sort();
    touched_dirs.dedup();
    for dir in touched_dirs {
        File::open(&dir)
            .and_then(|handle| handle.sync_all())
            .map_err(|e| io_error(&e))?;
    }
    Ok(removed)
}

/// The tenant directory that holds `file`: the first directory below `root`,
/// or `root` itself for a file directly under it.
fn tenant_dir(root: &Path, file: &Path) -> PathBuf {
    let mut components = file.strip_prefix(root).unwrap_or(file).components();
    match (components.next(), components.next()) {
        (Some(first), Some(_)) => root.join(first),
        _ => root.to_path_buf(),
    }
}

/// Replace each removed copy's covered key with its original's. The original
/// holds the same rows, so the versions folded from the copy are its versions.
fn repoint_manifest(tenant: &Path, pairs: &[(PathBuf, PathBuf)]) -> Result<()> {
    let Some(mut manifest) = VersionManifest::load(tenant) else {
        return Ok(());
    };
    let mut changed = false;
    for (copy, original) in pairs {
        let (Some(copy), Some(original)) =
            (manifest_key(tenant, copy), manifest_key(tenant, original))
        else {
            continue;
        };
        if manifest.covered.remove(&copy) {
            manifest.covered.insert(original);
            changed = true;
        }
    }
    if changed {
        manifest.store(tenant)?;
    }
    Ok(())
}

fn archive_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir == root => {
                return Ok(out);
            }
            Err(e) => return Err(io_error(&e)),
        };
        for entry in entries {
            let path = entry.map_err(|e| io_error(&e))?.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_events_archive(&path) {
                out.push(path);
            }
        }
    }
    Ok(out)
}

fn is_events_archive(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "parquet")
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("events-"))
}

fn same_bytes(a: &Path, b: &Path) -> Result<bool> {
    const CHUNK: usize = 64 * 1024;
    let mut left = BufReader::new(File::open(a).map_err(|e| io_error(&e))?);
    let mut right = BufReader::new(File::open(b).map_err(|e| io_error(&e))?);
    let mut left_buf = vec![0u8; CHUNK];
    let mut right_buf = vec![0u8; CHUNK];
    loop {
        let n = read_full(&mut left, &mut left_buf)?;
        let m = read_full(&mut right, &mut right_buf)?;
        if n != m || left_buf[..n] != right_buf[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// Fill `buf` unless the reader ends first; the count read.
fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]).map_err(|e| io_error(&e))? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn io_error(e: &std::io::Error) -> AllSourceError {
    AllSourceError::StorageError(format!("archive copy removal: {e}"))
}

#[cfg(test)]
#[path = "archive_copies_tests.rs"]
mod tests;
