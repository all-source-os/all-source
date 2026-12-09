//! Offline, exact-stream erasure of local durable event files. Core writers,
//! replicas and backup jobs must be stopped before calling these operations.
//! Each replacement is atomic; interrupted multi-file work must be retried and
//! verified across every retained copy before restarting consumers.
//!
//! One caller runs online: the read-model trim calls `rewrite_locked` on a
//! running Core. That is safe because it holds the archive mutation guard
//! (serializing it with compaction and repack) and the directory's
//! cross-process lock (serializing it with offline tools), flush only ever
//! creates new files, the expected fingerprint plus the unchanged-and-digest
//! check catches any other writer, and readers open a file once, so a rename
//! lands between their reads, never inside one. Erasure itself stays offline.

use super::{
    archive_budget::declared_bytes,
    archive_repack::{archive_directory_guard, archive_mutation_guard},
    erasure_redaction::{EventRedaction, redact_batch},
    storage_model_journal::Fingerprint,
    wal::{WALConfig, WALEntry},
};
use crate::error::{AllSourceError, Result};
use arrow::{
    array::{Array, BooleanArray, StringArray},
    compute::filter_record_batch,
};
use parquet::{
    arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder},
    basic::Compression,
    file::properties::WriterProperties,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Component, Path},
    time::Instant,
};

pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Default location of the system store under the storage directory; its
/// audit records are outside tenant erasure scope and are reported, not read.
pub(super) const SYSTEM_DIR: &str = "__system";
const MAX_WAL_LINE_BYTES: u64 = 16 * 1024 * 1024;

/// Rotation runs after the append that reaches `max_file_size`, so a sealed
/// segment exceeds it by at most one line.
pub(super) fn wal_file_limit() -> u64 {
    WALConfig::default().max_file_size as u64 + MAX_WAL_LINE_BYTES
}

pub struct ErasureScope {
    pub(super) tenant: String,
    pub(super) entities: HashSet<String>,
    pub(super) redactions: HashMap<uuid::Uuid, EventRedaction>,
    pub(super) seen_redactions: std::sync::Mutex<HashSet<uuid::Uuid>>,
}

impl ErasureScope {
    pub fn new(tenant: String, entities: Vec<String>) -> Result<Self> {
        Self::with_redactions(tenant, entities, Vec::new())
    }

    pub fn with_redactions(
        tenant: String,
        entities: Vec<String>,
        redactions: Vec<EventRedaction>,
    ) -> Result<Self> {
        if tenant.is_empty()
            || tenant.len() > 256
            || tenant == SYSTEM_DIR
            || !tenant
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            || (entities.is_empty() && redactions.is_empty())
            || entities.len() > 10_000
            || redactions.len() > 10_000
            || entities.iter().any(|id| id.is_empty() || id.len() > 1024)
        {
            return Err(failure(
                "an exact tenant and nonempty, bounded entity list are required",
            ));
        }
        let mut by_event = HashMap::new();
        for redaction in redactions {
            redaction.validate()?;
            if entities.contains(&redaction.entity_id)
                || by_event.insert(redaction.event_id, redaction).is_some()
            {
                return Err(failure("duplicate redaction or overlap with erased entity"));
            }
        }
        Ok(Self {
            tenant,
            entities: entities.into_iter().collect(),
            redactions: by_event,
            seen_redactions: std::sync::Mutex::new(HashSet::new()),
        })
    }

    pub(super) fn matches(&self, tenant: &str, entity: &str) -> bool {
        tenant == self.tenant && self.entities.contains(entity)
    }

    pub(super) fn redact(&self, event: &mut crate::domain::entities::Event) -> Result<bool> {
        if event.tenant_id_str() != self.tenant {
            return Ok(false);
        }
        let entity = event.entity_id_str().to_owned();
        self.redactions
            .get(&event.id)
            .map_or(Ok(false), |redaction| {
                self.seen_redactions
                    .lock()
                    .map_err(|_| failure("redaction inventory lock failed"))?
                    .insert(event.id);
                redaction.replace(&entity, &mut event.payload, &mut event.metadata)
            })
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ErasureReport {
    pub examined: u64,
    pub removed: u64,
    pub redacted: u64,
}

pub(super) fn failure(message: &str) -> AllSourceError {
    AllSourceError::StorageError(format!("Local event erasure: {message}"))
}

pub(super) fn io_error(error: impl std::fmt::Display) -> AllSourceError {
    failure(&error.to_string())
}

pub(super) fn check_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(failure("deadline exceeded"));
    }
    Ok(())
}

pub(super) fn regular_file(path: &Path) -> Result<Metadata> {
    regular_file_within(path, MAX_FILE_BYTES)
}

pub(super) fn regular_file_within(path: &Path, limit: u64) -> Result<Metadata> {
    let meta = fs::symlink_metadata(path).map_err(io_error)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(failure(
            "source must be a regular file within the byte limit",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(failure(
                "hard-linked sources require separate copy inventory",
            ));
        }
    }
    Ok(meta)
}

/// A dangling symlink at the lock path must not create its target.
pub(super) fn open_lock_file(path: &Path) -> Result<File> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            regular_file(path)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(e)),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(io_error)
}

fn unchanged(before: &Metadata, after: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.ino() != after.ino() || before.dev() != after.dev() {
            return false;
        }
    }
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
}

pub(super) fn digest(file: &mut File, deadline: Instant) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0)).map_err(io_error)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        check_deadline(deadline)?;
        let count = file.read(&mut buffer).map_err(io_error)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    file.seek(SeekFrom::Start(0)).map_err(io_error)?;
    Ok(hash.finalize().to_vec())
}

/// How [`rewrite_locked`] treats the file it replaces.
#[derive(Default, Clone, Copy)]
pub(super) struct RewriteOptions<'a> {
    /// Refuse unless the file still has this fingerprint.
    pub(super) expected: Option<&'a Fingerprint>,
    /// Give the replacement the source's permission mode instead of 0600.
    pub(super) keep_mode: bool,
}

/// Replaces `path` with what `transform` writes, assuming the caller holds the
/// archive mutation guard and the directory guard of `path`'s parent. The
/// source must be unchanged from open to rename (inode, device, length, mtime
/// and digest); nothing is renamed when the report shows nothing removed or
/// redacted. `on_rename` runs just before the rename and its result is dropped
/// after the directory fsync, whatever the outcome.
pub(super) fn rewrite_locked<G>(
    path: &Path,
    limit: u64,
    deadline: Instant,
    options: RewriteOptions<'_>,
    on_rename: impl FnOnce() -> G,
    transform: impl FnOnce(&mut File, &mut File) -> Result<ErasureReport>,
) -> Result<ErasureReport> {
    check_deadline(deadline)?;
    let parent = canonical_parent(path)?;
    let before = regular_file_within(path, limit)?;
    if let Some(expected) = options.expected
        && !matches_fingerprint(&before, expected)
    {
        return Err(failure("source is not the file that was indexed"));
    }
    let mut source = File::open(path).map_err(io_error)?;
    if !unchanged(&before, &source.metadata().map_err(io_error)?) {
        return Err(failure("source changed before opening"));
    }
    let original_hash = digest(&mut source, deadline)?;
    let temporary = parent.join(format!(".erasure-{}.pending", uuid::Uuid::new_v4()));
    let mut open = OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut output = open.open(&temporary).map_err(io_error)?;
    let result = (|| {
        let report = transform(&mut source, &mut output)?;
        check_deadline(deadline)?;
        if report.removed == 0 && report.redacted == 0 {
            return Ok(report);
        }
        if options.keep_mode {
            fs::set_permissions(&temporary, before.permissions()).map_err(io_error)?;
        }
        output.sync_all().map_err(io_error)?;
        let current = regular_file_within(path, limit)?;
        if !unchanged(&before, &current) || digest(&mut source, deadline)? != original_hash {
            return Err(failure("source changed during maintenance"));
        }
        let _renaming = on_rename();
        fs::rename(&temporary, path).map_err(io_error)?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(io_error)?;
        Ok(report)
    })();
    drop(output);
    match fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(error)),
    }
    result
}

/// Offline erasure's entry: takes both guards, then rewrites with no expected
/// fingerprint and an owner-only replacement.
pub(super) fn rewrite(
    path: &Path,
    limit: u64,
    deadline: Instant,
    transform: impl FnOnce(&mut File, &mut File) -> Result<ErasureReport>,
) -> Result<ErasureReport> {
    check_deadline(deadline)?;
    let _mutation = archive_mutation_guard(Some(deadline))
        .ok_or_else(|| failure("maintenance lock deadline exceeded"))?;
    let _directory = archive_directory_guard(canonical_parent(path)?)?;
    rewrite_locked(
        path,
        limit,
        deadline,
        RewriteOptions::default(),
        || (),
        transform,
    )
}

fn canonical_parent(path: &Path) -> Result<&Path> {
    let parent = path
        .parent()
        .ok_or_else(|| failure("source parent missing"))?;
    if parent.canonicalize().map_err(io_error)? != parent {
        return Err(failure(
            "use canonical absolute paths without symlink ancestors",
        ));
    }
    Ok(parent)
}

fn matches_fingerprint(meta: &Metadata, expected: &Fingerprint) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.ino() != expected.inode || meta.dev() != expected.dev {
            return false;
        }
    }
    meta.len() == expected.len && meta.modified().ok() == expected.mtime
}

/// Erase exact tenant/entity matches; retain original sequence numbers and bytes
/// for all other WAL entries. Any unreadable or invalid entry rejects the rewrite.
pub fn erase_wal_segment(
    path: &Path,
    scope: &ErasureScope,
    deadline: Instant,
) -> Result<ErasureReport> {
    rewrite(path, wal_file_limit(), deadline, |source, output| {
        let (report, sequence) = scan_wal(source, output, scope, deadline)?;
        if report.removed > 0 {
            super::wal_sequence::preserve_floor(
                path.parent().ok_or_else(|| failure("WAL parent missing"))?,
                sequence,
            )?;
        }
        Ok(report)
    })
}

pub(super) fn scan_wal(
    source: &mut File,
    output: &mut dyn Write,
    scope: &ErasureScope,
    deadline: Instant,
) -> Result<(ErasureReport, u64)> {
    let mut report = ErasureReport::default();
    let mut sequence = 0;
    for line in BufReader::new(source).lines() {
        check_deadline(deadline)?;
        let line = line.map_err(io_error)?;
        if line.trim().is_empty() {
            continue;
        }
        let mut entry: WALEntry = serde_json::from_str(&line)?;
        if !entry.verify() {
            return Err(failure("invalid WAL checksum"));
        }
        sequence = sequence.max(entry.sequence);
        report.examined += 1;
        if scope.matches(entry.event.tenant_id_str(), entry.event.entity_id_str()) {
            report.removed += 1;
        } else if scope.redact(&mut entry.event)? {
            report.redacted += 1;
            serde_json::to_writer(&mut *output, &entry)?;
            writeln!(output).map_err(io_error)?;
        } else {
            writeln!(output, "{line}").map_err(io_error)?;
        }
    }
    Ok((report, sequence))
}

/// Rewrite one partitioned event archive or compaction snapshot. Tenant identity
/// comes from the storage layout; row filtering preserves every existing column.
pub fn erase_parquet_file(
    root: &Path,
    path: &Path,
    scope: &ErasureScope,
    max_decoded_bytes: u64,
    deadline: Instant,
) -> Result<ErasureReport> {
    if root.canonicalize().map_err(io_error)? != root {
        return Err(failure("storage root must be canonical"));
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| failure("archive outside storage root"))?;
    let parts = relative.components().collect::<Vec<_>>();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(failure("partitioned tenant/month/file layout required"));
    }
    let tenant = parts[0]
        .as_os_str()
        .to_str()
        .ok_or_else(|| failure("invalid tenant path"))?;
    if tenant != scope.tenant {
        return Err(failure("archive belongs to a different tenant"));
    }
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".parquet") || name.contains(".parquet."))
    {
        return Err(failure("expected a Parquet archive"));
    }
    rewrite(path, MAX_FILE_BYTES, deadline, |source, output| {
        scan_parquet(source, Some(output), scope, max_decoded_bytes, deadline)
    })
}

pub(super) fn scan_parquet(
    source: &mut File,
    output: Option<&mut File>,
    scope: &ErasureScope,
    max_decoded_bytes: u64,
    deadline: Instant,
) -> Result<ErasureReport> {
    let reader = ParquetRecordBatchReaderBuilder::try_new(source.try_clone().map_err(io_error)?)?;
    let declared = declared_bytes(reader.metadata().row_groups())
        .map_err(|_| failure("invalid row-group sizes"))?;
    if declared > max_decoded_bytes {
        return Err(failure("archive exceeds decoded byte limit"));
    }
    // The source codec is what the store wrote, so the rewrite keeps it.
    let codec = reader
        .metadata()
        .row_groups()
        .first()
        .and_then(|group| group.columns().first())
        .map_or(
            Compression::SNAPPY,
            parquet::file::metadata::ColumnChunkMetaData::compression,
        );
    let mut writer = output
        .map(|output| {
            let properties = WriterProperties::builder().set_compression(codec).build();
            ArrowWriter::try_new(output, reader.schema().clone(), Some(properties))
        })
        .transpose()?;
    let mut report = ErasureReport::default();
    for batch in reader.with_batch_size(64).build()? {
        check_deadline(deadline)?;
        let batch = batch?;
        let batch_bytes = u64::try_from(batch.get_array_memory_size())
            .map_err(|_| failure("invalid batch size"))?;
        if batch_bytes > max_decoded_bytes {
            return Err(failure("batch exceeds decoded byte limit"));
        }
        let ids = batch
            .column_by_name("entity_id")
            .and_then(|column| column.as_any().downcast_ref::<StringArray>())
            .ok_or_else(|| failure("invalid entity_id column"))?;
        if ids.null_count() > 0 {
            return Err(failure("null entity identity"));
        }
        let keep = BooleanArray::from(
            ids.iter()
                .map(|id| !scope.entities.contains(id.unwrap_or_default()))
                .collect::<Vec<_>>(),
        );
        let filtered = filter_record_batch(&batch, &keep)?;
        report.examined += batch.num_rows() as u64;
        report.removed += (batch.num_rows() - filtered.num_rows()) as u64;
        let (filtered, redacted) = redact_batch(filtered, scope)?;
        report.redacted += redacted;
        if let Some(writer) = writer.as_mut() {
            writer.write(&filtered)?;
        }
    }
    if let Some(writer) = writer {
        let metadata = writer.close()?;
        if (report.removed > 0 || report.redacted > 0)
            && declared_bytes(metadata.row_groups())
                .map_err(|_| failure("invalid row-group sizes"))?
                > max_decoded_bytes
        {
            return Err(failure("erased archive exceeds decoded byte limit"));
        }
    }
    Ok(report)
}

#[cfg(test)]
#[path = "erasure_rewrite_locked_tests.rs"]
mod rewrite_locked_tests;
