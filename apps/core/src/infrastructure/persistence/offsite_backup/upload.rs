//! Upload a staged backup and publish it with its manifest.
//!
//! Objects are keyed `<id>/files/<n>`, so no tenant name reaches a key or a log
//! line. The manifest goes last and is put-if-absent; until it exists the
//! objects are not a backup.

use super::{
    Failure, Stage,
    manifest::{FORMAT, FileEntry, Manifest, Signed},
    stage::{Class, Staged, StagedFile},
    target::BackupTarget,
};
use bytes::Bytes;
use futures::TryStreamExt;
use object_store::{ObjectStoreExt, PutMode, PutOptions, PutPayload};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, os::unix::fs::MetadataExt, path::Path, time::Instant};

/// Files up to this size go up in one put; larger ones as multipart parts of
/// this size, above S3's 5 MiB part minimum.
pub const PART_BYTES: usize = 16 * 1024 * 1024;
/// The upload aborts when the volume's free space falls below this: staged
/// links keep deleted files allocated until the staging directory goes.
pub const MIN_UPLOAD_FREE_BYTES: u64 = 512 * 1024 * 1024;

pub struct Limits {
    pub deadline: Instant,
    pub min_free_bytes: u64,
}

/// Upload every staged file, then the signed manifest. Returns the manifest.
pub async fn upload(
    target: &BackupTarget,
    data_dir: &Path,
    staged: &Staged,
    freeze_ms: u64,
    limits: &Limits,
) -> Result<Manifest, Failure> {
    let id = staged.id.to_string();
    let prefix = target.key(&id);
    let existing = target
        .store
        .list(Some(&prefix))
        .try_next()
        .await
        .map_err(|e| Failure::new(Stage::List, e))?;
    if existing.is_some() {
        return Err(Failure::new(Stage::Upload, "backup prefix is not empty"));
    }

    let mut files = Vec::with_capacity(staged.files.len());
    for (n, file) in staged.files.iter().enumerate() {
        let sha256 = upload_file(target, data_dir, &id, n, file, limits).await?;
        files.push(FileEntry {
            n: n as u64,
            path: file.path.clone(),
            len: file.len,
            sha256,
        });
    }

    let total_bytes = files.iter().map(|f| f.len).sum();
    let mut manifest = Manifest {
        format: FORMAT,
        backup_id: id.clone(),
        core_version: env!("CARGO_PKG_VERSION").to_string(),
        freeze_ms,
        files,
        total_bytes,
        hmac_sha256: None,
    };
    manifest
        .sign(&target.signing_key)
        .map_err(|e| Failure::new(Stage::Manifest, e))?;
    let body = serde_json::to_vec(&manifest).map_err(|e| Failure::new(Stage::Manifest, e))?;
    target
        .store
        .put_opts(
            &target.key(&format!("{id}/manifest.json")),
            PutPayload::from(body),
            PutOptions::from(PutMode::Create),
        )
        .await
        .map_err(|e| Failure::new(Stage::Manifest, e))?;
    Ok(manifest)
}

async fn upload_file(
    target: &BackupTarget,
    data_dir: &Path,
    id: &str,
    n: usize,
    file: &StagedFile,
    limits: &Limits,
) -> Result<String, Failure> {
    check_limits(data_dir, limits)?;
    check_identity(file, n)?;
    let key = target.key(&format!("{id}/files/{n}"));
    let mut reader = File::open(&file.staged).map_err(|e| Failure::new(Stage::Upload, e))?;
    let mut hash = Sha256::new();
    let mut remaining = file.len;

    if file.len <= PART_BYTES as u64 {
        let chunk = read_chunk(&mut reader, &mut remaining, n)?;
        hash.update(&chunk);
        check_identity(file, n)?;
        target
            .store
            .put(&key, PutPayload::from(chunk))
            .await
            .map_err(|e| Failure::new(Stage::Upload, e))?;
        return Ok(hex::encode(hash.finalize()));
    }

    let mut multipart = target
        .store
        .put_multipart(&key)
        .await
        .map_err(|e| Failure::new(Stage::Upload, e))?;
    let result: Result<(), Failure> = async {
        while remaining > 0 {
            check_limits(data_dir, limits)?;
            let chunk = read_chunk(&mut reader, &mut remaining, n)?;
            hash.update(&chunk);
            multipart
                .put_part(PutPayload::from(chunk))
                .await
                .map_err(|e| Failure::new(Stage::Upload, e))?;
        }
        check_identity(file, n)?;
        multipart
            .complete()
            .await
            .map(|_| ())
            .map_err(|e| Failure::new(Stage::Upload, e))
    }
    .await;
    if let Err(failure) = result {
        if let Err(e) = multipart.abort().await {
            tracing::warn!(file = n, "multipart abort failed after a backup error: {e}");
        }
        return Err(failure);
    }
    Ok(hex::encode(hash.finalize()))
}

fn read_chunk(reader: &mut File, remaining: &mut u64, n: usize) -> Result<Bytes, Failure> {
    let size = (*remaining).min(PART_BYTES as u64) as usize;
    let mut buf = vec![0u8; size];
    reader
        .read_exact(&mut buf)
        .map_err(|_| Failure::new(Stage::Changed, format!("file {n} shorter than recorded")))?;
    *remaining -= size as u64;
    Ok(Bytes::from(buf))
}

/// The staged inode is still the one the freeze linked, at least as long as
/// recorded, and, unless append-only, unmodified since.
fn check_identity(file: &StagedFile, n: usize) -> Result<(), Failure> {
    let changed = |why: &str| Failure::new(Stage::Changed, format!("file {n}: {why}"));
    let meta = std::fs::symlink_metadata(&file.staged).map_err(|_| changed("staged file gone"))?;
    if meta.ino() != file.ino {
        return Err(changed("inode differs"));
    }
    match file.class {
        Class::AppendOnly => {
            if meta.len() < file.len {
                return Err(changed("shorter than recorded"));
            }
        }
        Class::Linked | Class::InPlace => {
            if meta.len() != file.len {
                return Err(changed("size differs"));
            }
            if meta.modified().ok() != Some(file.mtime) {
                return Err(changed("modified after the freeze"));
            }
        }
    }
    Ok(())
}

fn check_limits(data_dir: &Path, limits: &Limits) -> Result<(), Failure> {
    if Instant::now() >= limits.deadline {
        return Err(Failure::new(Stage::Upload, "deadline passed"));
    }
    let available = fs4::available_space(data_dir).map_err(|e| Failure::new(Stage::Space, e))?;
    if available < limits.min_free_bytes {
        return Err(Failure::new(
            Stage::Space,
            format!("{available} bytes free during upload"),
        ));
    }
    Ok(())
}
