//! Read side of off-site backups: list, verify, restore, and erasure records.
//!
//! Everything here reads the bucket, which anyone holding a token can write, so
//! every manifest and record is admitted by its HMAC first and every path by the
//! restore path rule before a byte reaches the target directory.

use super::{
    manifest::{self, BackupId, ErasureRecord, FORMAT, Manifest, Signed},
    schedule,
    target::BackupTarget,
};
use crate::{
    error::{AllSourceError, Result},
    infrastructure::persistence::{
        erasure_maintenance::{self, ErasureManifest, LocalCopy},
        restore_marker::RESTORE_MARKER,
    },
};
use chrono::{DateTime, Utc};
use futures::{StreamExt, TryStreamExt};
use object_store::{ObjectStoreExt, PutMode, PutOptions, PutPayload};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const ERASURES: &str = "erasures";
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;
const ERASURE_DEADLINE: Duration = Duration::from_secs(240);

/// Verified backups, newest first. Manifests that do not verify are counted,
/// not listed.
pub async fn list(target: &BackupTarget, now: DateTime<Utc>) -> Result<(Vec<Manifest>, usize)> {
    let mut verified = Vec::new();
    let mut rejected = 0;
    for id in schedule::list_ids(target).await.map_err(failure)? {
        match schedule::read_manifest(target, id, now).await {
            Ok(Some(m)) => verified.push(m),
            Ok(None) => {}
            Err(_) => rejected += 1,
        }
    }
    Ok((verified, rejected))
}

async fn admitted(target: &BackupTarget, id: &str, now: DateTime<Utc>) -> Result<Manifest> {
    let id = BackupId::parse(id)?;
    let manifest = schedule::read_manifest(target, id, now)
        .await
        .map_err(failure)?
        .ok_or_else(|| refused(format!("backup {id} has no manifest")))?;
    manifest::check_files(&manifest)?;
    Ok(manifest)
}

/// Download every file of a backup and check its length and digest. Writes
/// nothing.
pub async fn verify(target: &BackupTarget, id: &str, now: DateTime<Utc>) -> Result<Manifest> {
    let manifest = admitted(target, id, now).await?;
    for entry in &manifest.files {
        let digest = download(target, &manifest, entry.n, None).await?;
        if digest != entry.sha256 {
            return Err(refused(format!("file {} digest does not match", entry.n)));
        }
    }
    Ok(manifest)
}

#[derive(Debug, Default)]
pub struct RestoreOptions {
    /// Erasure manifests applied after the backup, to apply again.
    pub reapply: Vec<PathBuf>,
    /// Keys of erasure records that fail their HMAC and that the operator has
    /// checked against the custodian's list of applied erasures.
    pub accept_unverified: Vec<String>,
}

#[derive(Debug)]
pub struct RestoreReport {
    pub backup_id: String,
    pub files: usize,
    pub bytes: u64,
    pub reapplied: usize,
    pub accepted_unverified: Vec<String>,
}

/// Rebuild `data_dir` from backup `id`. The directory must be empty apart from
/// `lost+found`. The restore barrier is written first and removed last, so no
/// Core process opens a half-written tree.
pub async fn restore(
    target: &BackupTarget,
    id: &str,
    data_dir: &Path,
    options: &RestoreOptions,
    now: DateTime<Utc>,
) -> Result<RestoreReport> {
    let manifest = admitted(target, id, now).await?;
    let backup_time = BackupId::parse(id)?.time();
    let reapply = erasures_to_reapply(target, backup_time, options).await?;
    require_empty(data_dir)?;
    let available = fs4::available_space(data_dir).map_err(io)?;
    if available < manifest.total_bytes {
        return Err(refused(format!(
            "{available} bytes free, the backup needs {}",
            manifest.total_bytes
        )));
    }

    let marker = data_dir.join(RESTORE_MARKER);
    File::create(&marker)
        .and_then(|f| f.sync_all())
        .map_err(io)?;
    sync_dir(data_dir)?;

    for entry in &manifest.files {
        let destination = data_dir.join(&entry.path);
        let parent = destination
            .parent()
            .ok_or_else(|| refused("path has no parent".into()))?;
        fs::create_dir_all(parent).map_err(io)?;
        let mut temporary = destination.clone().into_os_string();
        temporary.push(".restore-tmp");
        let temporary = PathBuf::from(temporary);
        let digest = download(target, &manifest, entry.n, Some(&temporary)).await?;
        let written = fs::metadata(&temporary).map_err(io)?.len();
        if digest != entry.sha256 || written != entry.len {
            return Err(refused(format!(
                "file {} does not match its manifest",
                entry.n
            )));
        }
        fs::rename(&temporary, &destination).map_err(io)?;
        sync_dir(parent)?;
    }

    for (path, label) in &reapply {
        reapply_erasure(path, data_dir, label)?;
    }

    fs::remove_file(&marker).map_err(io)?;
    sync_dir(data_dir)?;
    Ok(RestoreReport {
        backup_id: manifest.backup_id,
        files: manifest.files.len(),
        bytes: manifest.total_bytes,
        reapplied: reapply.len(),
        accepted_unverified: options.accept_unverified.clone(),
    })
}

/// The `--reapply` files to apply: those matching an erasure recorded after
/// `backup_time`, oldest first, then every other supplied file in the order
/// given, so a manifest whose record does not verify is still applied. Refuses
/// when a recorded erasure has no file, when a record does not verify and the
/// operator has not named it, or when a named key is not unverifiable.
async fn erasures_to_reapply(
    target: &BackupTarget,
    backup_time: DateTime<Utc>,
    options: &RestoreOptions,
) -> Result<Vec<(PathBuf, String)>> {
    let mut supplied = Vec::new();
    for path in &options.reapply {
        let value: serde_json::Value = serde_json::from_slice(&fs::read(path).map_err(io)?)?;
        supplied.push((path.clone(), value));
    }
    let mut required = Vec::new();
    let mut accepted = Vec::new();
    for (key, record) in erasure_records(target).await? {
        match record {
            Ok(record) if record.applied_at > backup_time => required.push(record),
            Ok(_) => {}
            Err(e) => {
                if options.accept_unverified.contains(&key) {
                    accepted.push(key);
                } else {
                    return Err(refused(format!(
                        "erasure record {key} does not verify ({e}); check it against the custodian's list and pass --accept-unverified-erasure {key}"
                    )));
                }
            }
        }
    }
    if let Some(key) = options
        .accept_unverified
        .iter()
        .find(|key| !accepted.contains(key))
    {
        return Err(refused(format!(
            "--accept-unverified-erasure {key} names no unverifiable record"
        )));
    }
    required.sort_by_key(|r| r.applied_at);
    let mut plan = Vec::new();
    for record in required {
        let Some(at) = supplied.iter().position(|(_, v)| *v == record.manifest) else {
            return Err(refused(format!(
                "the backup predates an erasure applied at {}; pass that erasure manifest with --reapply",
                record.applied_at
            )));
        };
        let (path, _) = supplied.remove(at);
        plan.push((
            path,
            format!("the erasure applied at {}", record.applied_at),
        ));
    }
    for (path, _) in supplied {
        let label = format!("--reapply {}", path.display());
        plan.push((path, label));
    }
    Ok(plan)
}

/// Every record under `erasures/`, with its key, admitted or not.
async fn erasure_records(target: &BackupTarget) -> Result<Vec<(String, Result<ErasureRecord>)>> {
    let prefix = target.key(ERASURES);
    let objects: Vec<_> = target
        .store
        .list(Some(&prefix))
        .try_collect()
        .await
        .map_err(|e| refused(format!("listing erasure records failed: {e}")))?;
    let mut records = Vec::new();
    for object in objects {
        let key = object.location.to_string();
        let parsed = async {
            let bytes = schedule::get_bounded(target, &object.location, MAX_RECORD_BYTES)
                .await
                .map_err(|e| refused(e.to_string()))?;
            let record: ErasureRecord = serde_json::from_slice(&bytes)?;
            record.verify(&target.signing_key)?;
            if record.format != FORMAT {
                return Err(refused("unknown erasure record format".into()));
            }
            Ok(record)
        }
        .await;
        records.push((key, parsed));
    }
    Ok(records)
}

/// Apply an erasure again on the restored tree: the manifest is rebound to
/// `<data_dir>/wal` and `<data_dir>/storage`, previewed, and applied with that
/// preview's inventory digest. It never touches the roots it originally named.
fn reapply_erasure(path: &Path, data_dir: &Path, label: &str) -> Result<()> {
    let mut erasure = ErasureManifest::read(path)?;
    let wal_dir = data_dir.join("wal").canonicalize().map_err(io)?;
    let storage_dir = data_dir.join("storage").canonicalize().map_err(io)?;
    let root = data_dir.canonicalize().map_err(io)?;
    if !wal_dir.starts_with(&root) || !storage_dir.starts_with(&root) {
        return Err(refused("rebound roots escape the restore directory".into()));
    }
    erasure.copies = vec![LocalCopy {
        wal_dir,
        storage_dir,
        backup_dir: None,
    }];
    erasure.external_copies = Vec::new();
    erasure.offsite_retention = None;
    // Each phase gets its own deadline, as each `allsource-erase` command does.
    let preview = erasure_maintenance::preview(&erasure, Instant::now() + ERASURE_DEADLINE)?;
    let applied = erasure_maintenance::apply(
        &erasure,
        &preview.inventory_sha256,
        true,
        Instant::now() + ERASURE_DEADLINE,
    )?;
    if applied.phase != "verified" || applied.matches != 0 {
        return Err(refused(format!("re-applying {label} did not verify")));
    }
    Ok(())
}

/// Store an applied erasure manifest under `erasures/`, signed, put-if-absent.
pub async fn record_erasure(
    target: &BackupTarget,
    manifest_path: &Path,
    applied_at: DateTime<Utc>,
) -> Result<String> {
    ErasureManifest::read(manifest_path)?;
    let value: serde_json::Value = serde_json::from_slice(&fs::read(manifest_path).map_err(io)?)?;
    let mut record = ErasureRecord {
        format: FORMAT,
        applied_at,
        manifest: value,
        hmac_sha256: None,
    };
    record.sign(&target.signing_key)?;
    let name = format!(
        "{ERASURES}/{}-{}.json",
        BackupId::at(applied_at),
        &hex::encode(Sha256::digest(record.canonical()?))[..12]
    );
    let key = target.key(&name);
    target
        .store
        .put_opts(
            &key,
            PutPayload::from(serde_json::to_vec(&record)?),
            PutOptions::from(PutMode::Create),
        )
        .await
        .map_err(|e| refused(format!("erasure record not stored: {e}")))?;
    Ok(key.to_string())
}

/// Download file `n`, hashing it; to `destination` when given. Refuses an
/// object larger than the manifest says before reading it.
async fn download(
    target: &BackupTarget,
    manifest: &Manifest,
    n: u64,
    destination: Option<&Path>,
) -> Result<String> {
    let entry = &manifest.files[usize::try_from(n).map_err(|_| refused("bad index".into()))?];
    let key = target.key(&format!("{}/files/{n}", manifest.backup_id));
    let head = target
        .store
        .head(&key)
        .await
        .map_err(|e| refused(format!("file {n} missing: {e}")))?;
    if head.size != entry.len {
        return Err(refused(format!("file {n} has the wrong size")));
    }
    let mut stream = target
        .store
        .get(&key)
        .await
        .map_err(|e| refused(format!("file {n} unreadable: {e}")))?
        .into_stream();
    let mut out = match destination {
        Some(path) => Some(File::create(path).map_err(io)?),
        None => None,
    };
    let mut hash = Sha256::new();
    let mut seen = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| refused(format!("file {n} read failed: {e}")))?;
        seen += chunk.len() as u64;
        if seen > entry.len {
            return Err(refused(format!("file {n} longer than its manifest")));
        }
        hash.update(&chunk);
        if let Some(out) = out.as_mut() {
            out.write_all(&chunk).map_err(io)?;
        }
    }
    if seen != entry.len {
        return Err(refused(format!("file {n} shorter than its manifest")));
    }
    if let Some(out) = out {
        out.sync_all().map_err(io)?;
    }
    Ok(hex::encode(hash.finalize()))
}

fn require_empty(data_dir: &Path) -> Result<()> {
    for entry in fs::read_dir(data_dir).map_err(io)? {
        if entry.map_err(io)?.file_name() != "lost+found" {
            return Err(refused(format!(
                "{} is not empty; restore only into an empty directory",
                data_dir.display()
            )));
        }
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir).and_then(|f| f.sync_all()).map_err(io)
}

// The next three are `map_err` adapters, which receive the error by value.
#[allow(clippy::needless_pass_by_value)]
fn io(e: std::io::Error) -> AllSourceError {
    AllSourceError::StorageError(e.to_string())
}

#[allow(clippy::needless_pass_by_value)]
fn refused(message: String) -> AllSourceError {
    AllSourceError::ValidationError(format!("restore refused: {message}"))
}

#[allow(clippy::needless_pass_by_value)]
fn failure(f: super::Failure) -> AllSourceError {
    AllSourceError::StorageError(f.to_string())
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
