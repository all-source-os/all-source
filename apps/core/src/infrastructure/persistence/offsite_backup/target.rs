//! Where backups go, read from the environment.

use super::super::cold_tier_s3::parse_cold_storage_url;
use crate::error::{AllSourceError, Result};
use object_store::{ObjectStore, aws::AmazonS3Builder, local::LocalFileSystem, path::Path as Key};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub const URL_VAR: &str = "ALLSOURCE_BACKUP_URL";
pub const ENDPOINT_VAR: &str = "ALLSOURCE_BACKUP_S3_ENDPOINT";
pub const KEY_ID_VAR: &str = "ALLSOURCE_BACKUP_S3_ACCESS_KEY_ID";
pub const SECRET_VAR: &str = "ALLSOURCE_BACKUP_S3_SECRET_ACCESS_KEY";
pub const REGION_VAR: &str = "ALLSOURCE_BACKUP_S3_REGION";
pub const SIGNING_KEY_VAR: &str = "ALLSOURCE_BACKUP_SIGNING_KEY";

/// A configured backup target: the store, the key prefix every object sits
/// under, and the key manifests are authenticated with.
#[derive(Clone)]
pub struct BackupTarget {
    pub store: Arc<dyn ObjectStore>,
    pub prefix: Key,
    pub signing_key: Vec<u8>,
}

impl std::fmt::Debug for BackupTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupTarget")
            .field("store", &self.store.to_string())
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl BackupTarget {
    /// From the process environment; `None` when `ALLSOURCE_BACKUP_URL` is unset.
    pub fn from_env() -> Result<Option<Self>> {
        Self::from_lookup(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
    }

    /// From any variable lookup, so tests need not touch the process
    /// environment. Errors name the variable, never its value.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let Some(url) = get(URL_VAR) else {
            return Ok(None);
        };
        let signing_key = signing_key(get(SIGNING_KEY_VAR))?;
        if let Some(path) = url.strip_prefix("file://") {
            let root = PathBuf::from(path);
            if !root.is_absolute() {
                return Err(invalid(format!("{URL_VAR} file:// path must be absolute")));
            }
            std::fs::create_dir_all(&root)
                .map_err(|e| invalid(format!("{URL_VAR} directory not usable: {e}")))?;
            let store = LocalFileSystem::new_with_prefix(&root)
                .map_err(|e| invalid(format!("{URL_VAR} directory not usable: {e}")))?;
            return Ok(Some(Self {
                store: Arc::new(store),
                prefix: Key::default(),
                signing_key,
            }));
        }
        if !(url.starts_with("s3://") || url.starts_with("r2://")) {
            return Err(invalid(format!(
                "{URL_VAR} must start with s3://, r2:// or file://"
            )));
        }
        let location = parse_cold_storage_url(&url)
            .map_err(|_| invalid(format!("{URL_VAR} names no bucket")))?;
        let require = |name: &str| get(name).ok_or_else(|| invalid(format!("{name} is required")));
        let endpoint = require(ENDPOINT_VAR)?;
        let allow_http = endpoint_allows_http(&endpoint)?;
        let store = AmazonS3Builder::new()
            .with_endpoint(endpoint)
            .with_allow_http(allow_http)
            .with_bucket_name(location.bucket)
            .with_access_key_id(require(KEY_ID_VAR)?)
            .with_secret_access_key(require(SECRET_VAR)?)
            .with_region(get(REGION_VAR).unwrap_or_else(|| "auto".to_string()))
            .build()
            .map_err(|_| invalid("invalid backup storage configuration".to_string()))?;
        Ok(Some(Self {
            store: Arc::new(store),
            prefix: Key::from(location.prefix),
            signing_key,
        }))
    }

    /// The key `rest` under this target's prefix.
    pub fn key(&self, rest: &str) -> Key {
        if self.prefix.as_ref().is_empty() {
            Key::from(rest)
        } else {
            Key::from(format!("{}/{rest}", self.prefix))
        }
    }
}

fn signing_key(value: Option<String>) -> Result<Vec<u8>> {
    let value = value.ok_or_else(|| invalid(format!("{SIGNING_KEY_VAR} is required")))?;
    let key =
        hex::decode(value.trim()).map_err(|_| invalid(format!("{SIGNING_KEY_VAR} must be hex")))?;
    if key.len() < 32 {
        return Err(invalid(format!(
            "{SIGNING_KEY_VAR} must be at least 32 bytes"
        )));
    }
    Ok(key)
}

/// `https://` always; `http://` only to a loopback host, for local MinIO.
fn endpoint_allows_http(endpoint: &str) -> Result<bool> {
    if endpoint.starts_with("https://") {
        return Ok(false);
    }
    let Some(rest) = endpoint.strip_prefix("http://") else {
        return Err(invalid(format!("{ENDPOINT_VAR} must be an https:// URL")));
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if matches!(host, "127.0.0.1" | "::1" | "localhost") {
        Ok(true)
    } else {
        Err(invalid(format!(
            "{ENDPOINT_VAR} must use https:// except to a loopback host"
        )))
    }
}

/// Backups copy one directory tree, so every store must live inside it, and
/// replication writes outside the freeze's guards.
pub fn check_layout(
    data_dir: &Path,
    stores: &[(&str, Option<&Path>)],
    replication: bool,
) -> Result<()> {
    if replication {
        return Err(invalid(
            "off-site backups are refused while replication is configured".to_string(),
        ));
    }
    let root = absolute(data_dir)?;
    for (name, dir) in stores {
        let Some(dir) = dir else { continue };
        if !absolute(dir)?.starts_with(&root) {
            return Err(invalid(format!(
                "off-site backups need {name} under ALLSOURCE_DATA_DIR"
            )));
        }
    }
    Ok(())
}

/// The path with symlinks resolved, so the same directory compares equal
/// however it is spelled. A path that does not exist yet resolves its longest
/// existing ancestor and keeps the rest; a missing `..` cannot be resolved.
fn absolute(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path).map_err(|e| invalid(format!("path not usable: {e}")))?;
    let mut missing = Vec::new();
    let mut existing = path.as_path();
    loop {
        if let Ok(resolved) = existing.canonicalize() {
            return Ok(missing.iter().rev().fold(resolved, |acc, c| acc.join(c)));
        }
        let Some(name) = existing.file_name() else {
            return Err(invalid(format!(
                "path {} cannot be resolved",
                path.display()
            )));
        };
        missing.push(name.to_os_string());
        existing = existing
            .parent()
            .ok_or_else(|| invalid(format!("path {} cannot be resolved", path.display())))?;
    }
}

fn invalid(message: String) -> AllSourceError {
    AllSourceError::InvalidInput(message)
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
