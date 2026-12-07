//! Rewrites one tenant archive file without the read-model commits the trim
//! found below their model's newest archived reset. Every other row keeps its
//! values, order and row group; the file keeps its codec and permission mode.

use super::{
    archive_repack::{MutationGuard, try_archive_directory_guard},
    erasure::{ErasureReport, RewriteOptions, check_deadline, failure, io_error, rewrite_locked},
    storage_model_journal::{Fingerprint, fingerprint},
};
use crate::{error::Result, store::feed::MODEL_EVENT};
use arrow::{
    array::{Array, BooleanArray, StringArray, UInt64Array},
    compute::filter_record_batch,
};
use parquet::{
    arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder},
    basic::Compression,
    file::properties::WriterProperties,
};
use serde::Deserialize;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io,
    path::{Component, Path},
    time::Instant,
};
use uuid::Uuid;

/// Why a file holding candidates is not rewritten and will not be until it
/// changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unreachable {
    OnDisk,
    Decoded,
    HardLink,
    Layout,
    PendingRepack,
}

/// Why a file was left for the next pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skipped {
    Busy,
    Disk,
    ReceiptUnreadable,
    Changed,
    Transform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimOutcome {
    Rewritten { removed: u64 },
    Unreachable(Unreachable),
    Skipped(Skipped),
}

/// The rewrite's limits, `erasure`'s by default.
pub struct TrimLimits {
    pub max_file_bytes: u64,
    pub max_decoded_bytes: u64,
    pub free_space: fn(&Path) -> io::Result<u64>,
}

impl Default for TrimLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 128 * 1024 * 1024,
            free_space: |path| fs4::available_space(path),
        }
    }
}

/// What to drop from one file: the candidate ids indexed in it, how many rows
/// carry them (every copy counted), and each model's floor.
pub struct TrimRequest<'a> {
    pub ids: &'a HashSet<Uuid>,
    pub candidate_rows: u64,
    pub floors: &'a HashMap<String, u64>,
    pub expected: &'a Fingerprint,
}

/// The caller proves it holds the archive mutation guard by passing it; the
/// directory guard of `path`'s parent is taken here in one attempt.
#[allow(clippy::too_many_arguments)]
pub(crate) fn trim_parquet_file<G>(
    _mutation: &MutationGuard,
    root: &Path,
    path: &Path,
    tenant: &str,
    request: &TrimRequest<'_>,
    limits: &TrimLimits,
    deadline: Instant,
    on_rename: impl FnOnce() -> G,
) -> Result<TrimOutcome> {
    if root.canonicalize().map_err(io_error)? != root {
        return Err(failure("storage root must be canonical"));
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| failure("archive outside storage root"))?;
    let parts: Vec<Component<'_>> = relative.components().collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Ok(TrimOutcome::Unreachable(Unreachable::Layout));
    }
    if parts[0].as_os_str() != tenant {
        return Err(failure("archive belongs to a different tenant"));
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(TrimOutcome::Skipped(Skipped::Changed));
        }
        Err(error) => return Err(io_error(error)),
    };
    if hard_linked(&meta) {
        return Ok(TrimOutcome::Unreachable(Unreachable::HardLink));
    }
    if meta.len() > limits.max_file_bytes {
        return Ok(TrimOutcome::Unreachable(Unreachable::OnDisk));
    }
    if declared_decoded_bytes(path)? > limits.max_decoded_bytes {
        return Ok(TrimOutcome::Unreachable(Unreachable::Decoded));
    }

    let directory = path
        .parent()
        .ok_or_else(|| failure("archive parent missing"))?;
    let Some(_directory_lock) = try_archive_directory_guard(directory)? else {
        return Ok(TrimOutcome::Skipped(Skipped::Busy));
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| failure("invalid archive name"))?;
    match in_pending_repack(directory, name) {
        Ok(true) => return Ok(TrimOutcome::Unreachable(Unreachable::PendingRepack)),
        Ok(false) => {}
        Err(_) => return Ok(TrimOutcome::Skipped(Skipped::ReceiptUnreadable)),
    }
    let free = (limits.free_space)(directory).map_err(io_error)?;
    if free < meta.len().saturating_mul(2) {
        return Ok(TrimOutcome::Skipped(Skipped::Disk));
    }
    if fingerprint(path).ok().as_ref() != Some(request.expected) {
        return Ok(TrimOutcome::Skipped(Skipped::Changed));
    }

    let refused = Cell::new(false);
    let result = rewrite_locked(
        path,
        limits.max_file_bytes,
        deadline,
        RewriteOptions {
            expected: Some(request.expected),
            keep_mode: true,
        },
        on_rename,
        |source, output| drop_candidates(source, output, request, limits, deadline, &refused),
    );
    match result {
        Ok(report) => Ok(TrimOutcome::Rewritten {
            removed: report.removed,
        }),
        Err(_) if refused.get() => Ok(TrimOutcome::Skipped(Skipped::Transform)),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn hard_linked(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(not(unix))]
fn hard_linked(_: &fs::Metadata) -> bool {
    false
}

fn declared_decoded_bytes(path: &Path) -> Result<u64> {
    let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).map_err(io_error)?)?;
    Ok(builder
        .metadata()
        .row_groups()
        .iter()
        .map(|group| u64::try_from(group.total_byte_size()).unwrap_or(u64::MAX))
        .fold(0u64, u64::saturating_add))
}

#[derive(Deserialize)]
struct Receipt {
    source: String,
    outputs: Vec<String>,
}

/// Whether `name` is the source or an output of a repack whose source still
/// exists, which the next sweep resumes by hashing them.
fn in_pending_repack(directory: &Path, name: &str) -> Result<bool> {
    for entry in fs::read_dir(directory).map_err(io_error)? {
        let receipt_path = entry.map_err(io_error)?.path();
        let Some(receipt_name) = receipt_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let json = Path::new(receipt_name)
            .extension()
            .is_some_and(|extension| extension == "json");
        if !(receipt_name.contains(".parquet.repair.") && json) {
            continue;
        }
        let receipt: Receipt = serde_json::from_slice(&fs::read(&receipt_path).map_err(io_error)?)?;
        let pending = directory.join(&receipt.source).exists();
        if pending
            && (receipt.source == name || receipt.outputs.iter().any(|output| output == name))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Copies every row except the candidates, one source row group at a time so
/// each source group with kept rows becomes one output group. Refuses, through
/// `refused`, when a row named in `ids` is not a commit below its model's floor,
/// or when the rows dropped differ from the rows the index counted.
fn drop_candidates(
    source: &mut File,
    output: &mut File,
    request: &TrimRequest<'_>,
    limits: &TrimLimits,
    deadline: Instant,
    refused: &Cell<bool>,
) -> Result<ErasureReport> {
    let refuse = |message: &str| {
        refused.set(true);
        failure(message)
    };
    let builder = ParquetRecordBatchReaderBuilder::try_new(source.try_clone().map_err(io_error)?)?;
    let schema = builder.schema().clone();
    let groups = builder.metadata().num_row_groups();
    // The source codec is what the store wrote, so the rewrite keeps it.
    let codec = builder
        .metadata()
        .row_groups()
        .first()
        .and_then(|group| group.columns().first())
        .map_or(
            Compression::SNAPPY,
            parquet::file::metadata::ColumnChunkMetaData::compression,
        );
    drop(builder);
    let properties = WriterProperties::builder()
        .set_compression(codec)
        .set_statistics_truncate_length(None)
        .build();
    let mut writer = ArrowWriter::try_new(output, schema, Some(properties))?;
    let mut report = ErasureReport::default();
    for group in 0..groups {
        let reader =
            ParquetRecordBatchReaderBuilder::try_new(source.try_clone().map_err(io_error)?)?
                .with_row_groups(vec![group])
                .with_batch_size(64)
                .build()?;
        for batch in reader {
            check_deadline(deadline)?;
            let batch = batch?;
            if batch.get_array_memory_size() as u64 > limits.max_decoded_bytes {
                return Err(failure("batch exceeds decoded byte limit"));
            }
            let strings = |name: &str| {
                batch
                    .column_by_name(name)
                    .and_then(|column| column.as_any().downcast_ref::<StringArray>())
                    .ok_or_else(|| failure("invalid archive columns"))
            };
            let (ids, types, entities) = (
                strings("event_id")?,
                strings("event_type")?,
                strings("entity_id")?,
            );
            let versions = batch
                .column_by_name("version")
                .and_then(|column| column.as_any().downcast_ref::<UInt64Array>())
                .ok_or_else(|| failure("invalid version column"))?;
            let mut keep = Vec::with_capacity(batch.num_rows());
            for row in 0..batch.num_rows() {
                let candidate = !ids.is_null(row)
                    && Uuid::parse_str(ids.value(row)).is_ok_and(|id| request.ids.contains(&id));
                if !candidate {
                    keep.push(true);
                    continue;
                }
                let below_floor = !types.is_null(row)
                    && types.value(row) == MODEL_EVENT
                    && !entities.is_null(row)
                    && request
                        .floors
                        .get(entities.value(row))
                        .is_some_and(|floor| versions.value(row) < *floor);
                if !below_floor {
                    return Err(refuse("a trim id is not a commit below its floor"));
                }
                keep.push(false);
                report.removed += 1;
            }
            report.examined += batch.num_rows() as u64;
            let kept = filter_record_batch(&batch, &BooleanArray::from(keep))?;
            if kept.num_rows() > 0 {
                writer.write(&kept)?;
            }
        }
        if writer.in_progress_rows() > 0 {
            writer.flush()?;
        }
    }
    writer.close()?;
    if report.removed != request.candidate_rows {
        return Err(refuse("rows dropped differ from the rows indexed"));
    }
    Ok(report)
}

#[cfg(test)]
#[path = "storage_trim_tests.rs"]
mod tests;
