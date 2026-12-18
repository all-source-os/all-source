//! The manifest that publishes a backup, its authentication, and the rules a
//! restore applies to it before writing anything.
//!
//! Everything read back from the bucket is untrusted: anyone holding a token can
//! put objects there. A manifest counts only when its HMAC verifies under the
//! signing key, it names the id its key names, and that id is not in the future.

use crate::error::{AllSourceError, Result};
use chrono::{DateTime, NaiveDateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashSet;

pub const FORMAT: u32 = 1;
/// A manifest larger than this is refused before it is parsed.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;
/// Clock skew tolerated before an id counts as "in the future".
pub const FUTURE_SKEW_SECONDS: i64 = 300;
const ID_FORMAT: &str = "%Y%m%dT%H%M%SZ";

/// A backup's id: its freeze time in UTC, which sorts by age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BackupId(DateTime<Utc>);

impl BackupId {
    pub fn at(time: DateTime<Utc>) -> Self {
        let whole = time.timestamp();
        Self(DateTime::from_timestamp(whole, 0).unwrap_or(time))
    }

    /// Exactly `YYYYMMDDTHHMMSSZ`, nothing else.
    pub fn parse(text: &str) -> Result<Self> {
        let well_formed = text.len() == 16
            && text.as_bytes()[8] == b'T'
            && text.as_bytes()[15] == b'Z'
            && text
                .bytes()
                .enumerate()
                .all(|(i, b)| matches!(i, 8 | 15) || b.is_ascii_digit());
        if !well_formed {
            return Err(invalid("backup id must be YYYYMMDDTHHMMSSZ"));
        }
        NaiveDateTime::parse_from_str(text, ID_FORMAT)
            .map(|t| Self(t.and_utc()))
            .map_err(|_| invalid("backup id is not a valid time"))
    }

    pub fn time(&self) -> DateTime<Utc> {
        self.0
    }
}

impl std::fmt::Display for BackupId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.format(ID_FORMAT))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    /// Index of the object holding this file: `<id>/files/<n>`.
    pub n: u64,
    /// Path relative to the data directory, `/`-separated.
    pub path: String,
    pub len: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: u32,
    pub backup_id: String,
    pub core_version: String,
    pub freeze_ms: u64,
    pub files: Vec<FileEntry>,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hmac_sha256: Option<String>,
}

/// An erasure applied after some backups were taken, kept off the host so a
/// restore of an older backup can apply it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErasureRecord {
    pub format: u32,
    pub applied_at: DateTime<Utc>,
    /// The erasure manifest as applied, verbatim.
    pub manifest: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hmac_sha256: Option<String>,
}

/// Both signed documents: canonical bytes are the JSON with the HMAC unset.
pub trait Signed: Serialize + Clone {
    fn hmac(&self) -> Option<&str>;
    fn set_hmac(&mut self, value: Option<String>);

    fn canonical(&self) -> Result<Vec<u8>> {
        let mut unsigned = self.clone();
        unsigned.set_hmac(None);
        Ok(serde_json::to_vec(&unsigned)?)
    }

    fn sign(&mut self, key: &[u8]) -> Result<()> {
        let tag = mac(key, &self.canonical()?)?.finalize().into_bytes();
        self.set_hmac(Some(hex::encode(tag)));
        Ok(())
    }

    /// Constant-time check of the HMAC against `key`.
    fn verify(&self, key: &[u8]) -> Result<()> {
        let claimed = self
            .hmac()
            .and_then(|h| hex::decode(h).ok())
            .ok_or_else(|| invalid("unsigned"))?;
        mac(key, &self.canonical()?)?
            .verify_slice(&claimed)
            .map_err(|_| invalid("HMAC does not verify"))
    }
}

impl Signed for Manifest {
    fn hmac(&self) -> Option<&str> {
        self.hmac_sha256.as_deref()
    }
    fn set_hmac(&mut self, value: Option<String>) {
        self.hmac_sha256 = value;
    }
}

impl Signed for ErasureRecord {
    fn hmac(&self) -> Option<&str> {
        self.hmac_sha256.as_deref()
    }
    fn set_hmac(&mut self, value: Option<String>) {
        self.hmac_sha256 = value;
    }
}

fn mac(key: &[u8], bytes: &[u8]) -> Result<Hmac<Sha256>> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key).map_err(|_| invalid("signing key rejected"))?;
    mac.update(bytes);
    Ok(mac)
}

/// Parse and admit the manifest found at `<key_id>/manifest.json`. The size is
/// checked before parsing; the HMAC, the id and the clock after.
pub fn admit(bytes: &[u8], key_id: &str, key: &[u8], now: DateTime<Utc>) -> Result<Manifest> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(invalid("manifest exceeds byte limit"));
    }
    let manifest: Manifest = serde_json::from_slice(bytes)?;
    manifest.verify(key)?;
    if manifest.format != FORMAT {
        return Err(invalid("unknown manifest format"));
    }
    if manifest.backup_id != key_id {
        return Err(invalid("manifest names a different backup id than its key"));
    }
    let id = BackupId::parse(key_id)?;
    if id.time() > now + chrono::Duration::seconds(FUTURE_SKEW_SECONDS) {
        return Err(invalid("backup id is in the future"));
    }
    Ok(manifest)
}

/// Every check a restore needs on the manifest's file list before it writes:
/// the path rule, unique paths, no file that is also a directory of another,
/// indexes that match positions, and a total that matches the lengths.
pub fn check_files(manifest: &Manifest) -> Result<()> {
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for (position, entry) in manifest.files.iter().enumerate() {
        if entry.n != position as u64 {
            return Err(invalid("file indexes out of order"));
        }
        check_path(&entry.path)?;
        if !seen.insert(entry.path.as_str()) {
            return Err(invalid("duplicate path"));
        }
        if entry.sha256.len() != 64 || hex::decode(&entry.sha256).is_err() {
            return Err(invalid("malformed digest"));
        }
        total = total
            .checked_add(entry.len)
            .ok_or_else(|| invalid("total overflows"))?;
    }
    if total != manifest.total_bytes {
        return Err(invalid("total_bytes does not match the file lengths"));
    }
    for entry in &manifest.files {
        let mut prefix = String::new();
        for component in entry.path.split('/') {
            if !prefix.is_empty() && seen.contains(prefix.as_str()) {
                return Err(invalid("a path is also a directory of another path"));
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
        }
    }
    Ok(())
}

/// A restorable path: relative, normal components only, nothing the restore
/// itself writes or a backup excludes.
// Core writes these suffixes in lower case only.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn check_path(path: &str) -> Result<()> {
    let refused = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.ends_with(".tmp")
        || path.ends_with(".restore-tmp")
        || path == super::super::restore_marker::RESTORE_MARKER
        || path == super::STAGING_DIR
        || path.starts_with(&format!("{}/", super::STAGING_DIR))
        || path == super::FEED_LOG_DIR
        || path.starts_with(&format!("{}/", super::FEED_LOG_DIR))
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..");
    if refused {
        return Err(invalid("path refused by the restore path rule"));
    }
    Ok(())
}

fn invalid(message: &str) -> AllSourceError {
    AllSourceError::ValidationError(format!("backup manifest: {message}"))
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
