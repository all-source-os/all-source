//! Offline copy-set erasure with preview fingerprints and an interrupted-operation barrier.

use super::{
    archive_budget::MAX_DECODED_BYTES_PER_FILE,
    erasure::{
        ErasureScope, check_deadline, erase_parquet_file, erase_wal_segment, failure, io_error,
        open_lock_file, regular_file, regular_file_within,
    },
    erasure_backup,
    erasure_inventory::{self, Item, Kind},
    erasure_redaction::EventRedaction,
};
use crate::error::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::Instant,
};

const MARKER: &str = ".erasure-in-progress.json";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalCopy {
    pub wal_dir: PathBuf,
    pub storage_dir: PathBuf,
    #[serde(deserialize_with = "explicit_backup_dir")]
    pub backup_dir: Option<PathBuf>,
}

fn explicit_backup_dir<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<PathBuf>, D::Error> {
    Option::<PathBuf>::deserialize(deserializer)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ErasureManifest {
    pub version: u32,
    pub tenant_id: String,
    pub entity_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redactions: Vec<EventRedaction>,
    pub copies: Vec<LocalCopy>,
    pub external_copies: Vec<String>,
    /// Off-site backups (ADR-025) that hold pre-erasure copies until their
    /// retention ends. Absent from the JSON when unset, so manifests without
    /// it keep their fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offsite_retention: Option<OffsiteRetention>,
}

/// Retained off-site copies an erasure cannot rewrite. The erasure verifies
/// locally and is complete off-site once `retained_until` has passed.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OffsiteRetention {
    pub target: String,
    pub retained_until: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
pub struct MaintenanceReport {
    pub phase: &'static str,
    pub manifest_sha256: String,
    pub inventory_sha256: String,
    pub files: usize,
    pub records: u64,
    pub matches: u64,
    pub redactions: u64,
    pub local_copies_verified: bool,
    /// System store directories under a storage root. Not inventoried: their
    /// audit records are outside tenant erasure scope.
    pub excluded_system_dirs: Vec<String>,
    /// When the manifest declares off-site retention: the erasure is complete
    /// off-site only after this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offsite_pending_until: Option<chrono::DateTime<chrono::Utc>>,
}

impl ErasureManifest {
    pub fn read(path: &Path) -> Result<Self> {
        if regular_file(path)?.len() > 1024 * 1024 {
            return Err(failure("manifest exceeds byte limit"));
        }
        Ok(serde_json::from_reader(
            File::open(path).map_err(io_error)?,
        )?)
    }

    fn scope(&self) -> Result<ErasureScope> {
        if !matches!(self.version, 1 | 2)
            || self.copies.is_empty()
            || self.copies.len() > 32
            || (self.version == 1 && !self.redactions.is_empty())
        {
            return Err(failure(
                "manifest version 1 or 2 and 1..32 explicit copy sets required; redactions require version 2",
            ));
        }
        if !self.external_copies.is_empty() {
            return Err(failure(
                "external copies remain: restore or retire them before erasure",
            ));
        }
        ErasureScope::with_redactions(
            self.tenant_id.clone(),
            self.entity_ids.clone(),
            self.redactions.clone(),
        )
    }

    fn fingerprint(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }
}

fn pending_matches(roots: &[PathBuf], expected: &str) -> Result<()> {
    for root in roots {
        let path = root.join(MARKER);
        if path.exists() {
            if regular_file(&path)?.len() > 1024 {
                return Err(failure("invalid maintenance barrier"));
            }
            let value: String = serde_json::from_reader(File::open(path).map_err(io_error)?)?;
            if value != expected {
                return Err(failure("a different erasure is unfinished"));
            }
        }
    }
    Ok(())
}

fn plan(
    manifest: &ErasureManifest,
    deadline: Instant,
) -> Result<(MaintenanceReport, Vec<Item>, Vec<PathBuf>)> {
    check_deadline(deadline)?;
    let scope = manifest.scope()?;
    let roots = erasure_inventory::roots(&manifest.copies)?;
    let manifest_sha256 = manifest.fingerprint()?;
    pending_matches(&roots, &manifest_sha256)?;
    let mut excluded_system_dirs = Vec::new();
    let items = erasure_inventory::inventory(
        &manifest.copies,
        &scope,
        deadline,
        &mut excluded_system_dirs,
    )?;
    if items.is_empty() {
        return Err(failure("empty copy inventory cannot prove erasure"));
    }
    let mut hash = Sha256::new();
    hash.update(manifest_sha256.as_bytes());
    let mut records = 0;
    let mut matches = 0;
    let mut redactions = 0;
    for item in &items {
        let (report, digest) =
            erasure_inventory::inspect(item, &scope, &manifest_sha256, deadline)?;
        hash.update(serde_json::to_vec(&(&item.path, digest))?);
        records += report.examined;
        matches += report.removed + report.redacted;
        redactions += report.redacted;
    }
    if scope
        .seen_redactions
        .lock()
        .map_err(|_| failure("redaction inventory lock failed"))?
        .len()
        != scope.redactions.len()
    {
        return Err(failure("redaction target missing from declared copies"));
    }
    Ok((
        MaintenanceReport {
            phase: "preview",
            manifest_sha256,
            inventory_sha256: hex::encode(hash.finalize()),
            files: items.len(),
            records,
            matches,
            redactions,
            local_copies_verified: false,
            excluded_system_dirs,
            offsite_pending_until: manifest
                .offsite_retention
                .as_ref()
                .map(|r| r.retained_until),
        },
        items,
        roots,
    ))
}

pub fn preview(manifest: &ErasureManifest, deadline: Instant) -> Result<MaintenanceReport> {
    Ok(plan(manifest, deadline)?.0)
}

fn lock_roots(roots: &[PathBuf]) -> Result<Vec<File>> {
    roots
        .iter()
        .map(|root| {
            let file = open_lock_file(&root.join(".erasure-maintenance.lock"))?;
            file.try_lock()
                .map_err(|_| failure("another maintenance command owns this copy"))?;
            Ok(file)
        })
        .collect()
}

fn remove_synced(path: &Path) -> Result<()> {
    // Removal reads no content, so the read cap does not apply.
    regular_file_within(path, u64::MAX)?;
    fs::remove_file(path).map_err(io_error)?;
    File::open(path.parent().ok_or_else(|| failure("parent missing"))?)
        .and_then(|f| f.sync_all())
        .map_err(io_error)
}

pub fn apply(
    manifest: &ErasureManifest,
    expected_inventory: &str,
    writers_stopped: bool,
    deadline: Instant,
) -> Result<MaintenanceReport> {
    if !writers_stopped {
        return Err(failure("explicit stopped-writer confirmation required"));
    }
    manifest.scope()?;
    let roots = erasure_inventory::roots(&manifest.copies)?;
    let _locks = lock_roots(&roots)?;
    let (before, items, roots) = plan(manifest, deadline)?;
    if before.inventory_sha256 != expected_inventory {
        return Err(failure("preview is stale; inspect again before confirming"));
    }
    let scope = manifest.scope()?;
    for root in &roots {
        erasure_backup::publish_json(&root.join(MARKER), &before.manifest_sha256)?;
    }
    let mut removed = 0;
    let mut redacted = 0;
    for item in items {
        check_deadline(deadline)?;
        let report = match item.kind {
            Kind::Wal => erase_wal_segment(&item.path, &scope, deadline)?,
            Kind::Archive(root) => erase_parquet_file(
                &root,
                &item.path,
                &scope,
                MAX_DECODED_BYTES_PER_FILE,
                deadline,
            )?,
            Kind::Backup => {
                erasure_backup::erase(&item.path, &scope, &before.manifest_sha256, deadline)?
            }
            Kind::Derived => {
                remove_synced(&item.path)?;
                Default::default()
            }
            Kind::Sidecar => Default::default(),
        };
        removed += report.removed;
        redacted += report.redacted;
    }
    if removed + redacted != before.matches || redacted != before.redactions {
        return Err(failure(
            "rewrites removed a different count than the preview; keep writers stopped",
        ));
    }
    let (mut after, _, _) = plan(manifest, deadline)?;
    if after.matches != 0 || after.records + removed != before.records {
        return Err(failure(
            "verification found retained matches; keep writers stopped",
        ));
    }
    for root in &roots {
        remove_synced(&root.join(MARKER))?;
    }
    after.phase = "verified";
    after.local_copies_verified = true;
    Ok(after)
}

pub(crate) fn require_no_pending(storage: Option<&Path>, wal: Option<&Path>) -> Result<()> {
    for root in storage.into_iter().chain(wal) {
        require_no_marker(root)?;
    }
    if let Some(wal) = wal {
        super::wal_sequence::read_floor(wal)?;
    }
    Ok(())
}

pub(crate) fn require_no_marker(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root.join(MARKER)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(failure(
            "unfinished erasure; finish maintenance before starting Core or restoring a backup",
        )),
    }
}
