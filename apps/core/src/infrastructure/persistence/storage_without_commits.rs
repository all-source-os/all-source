//! Residency loaders drop read-model commit rows from a decoded Arrow batch
//! before any payload is parsed, keeping only what version tracking needs.

use super::{ENTITY_ID_COLUMN, VERSION_COLUMN};
use crate::{
    error::{AllSourceError, Result},
    store::feed::MODEL_EVENT,
};
use arrow::{
    array::{Array, BooleanArray, StringArray, UInt64Array},
    compute::filter_record_batch,
    record_batch::RecordBatch,
};

/// What a skipped commit row leaves behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitHead {
    pub(crate) entity: String,
    pub(crate) version: u64,
    pub(crate) id: uuid::Uuid,
}

const EVENT_ID_COLUMN: usize = 0;
const EVENT_TYPE_COLUMN: usize = 1;

fn strings(batch: &RecordBatch, column: usize) -> Result<&StringArray> {
    batch
        .column(column)
        .as_any()
        .downcast_ref::<StringArray>()
        .ok_or_else(|| AllSourceError::StorageError(format!("Invalid string column {column}")))
}

/// `batch` without its commit rows; each commit's head is pushed to `heads`.
pub(super) fn split(batch: &RecordBatch, heads: &mut Vec<CommitHead>) -> Result<RecordBatch> {
    let types = strings(batch, EVENT_TYPE_COLUMN)?;
    let is_commit: Vec<bool> = (0..batch.num_rows())
        .map(|row| !types.is_null(row) && types.value(row) == MODEL_EVENT)
        .collect();
    if !is_commit.contains(&true) {
        return Ok(batch.clone());
    }
    let ids = strings(batch, EVENT_ID_COLUMN)?;
    let entities = strings(batch, ENTITY_ID_COLUMN)?;
    let versions = batch
        .column(VERSION_COLUMN)
        .as_any()
        .downcast_ref::<UInt64Array>()
        .ok_or_else(|| AllSourceError::StorageError("Invalid version column".into()))?;
    for row in (0..batch.num_rows()).filter(|row| is_commit[*row]) {
        heads.push(CommitHead {
            entity: entities.value(row).to_owned(),
            version: versions.value(row),
            id: uuid::Uuid::parse_str(ids.value(row))
                .map_err(|error| AllSourceError::StorageError(format!("Invalid UUID: {error}")))?,
        });
    }
    let keep = BooleanArray::from(is_commit.iter().map(|commit| !commit).collect::<Vec<_>>());
    Ok(filter_record_batch(batch, &keep)?)
}
