//! `archive-text`: decodes archive files and counts their payload and
//! metadata text, the figure Core's archive repack charges against its read
//! budget (`archive_repack.rs`, via `storage::decoded_text_bytes`).
//!
//! Unlike `archive-ratios` this reads column data, one 64-row batch at a time.

use anyhow::Context;
use arrow::{array::StringArray, record_batch::RecordBatch};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde::Serialize;
use std::{
    fs::File,
    path::{Path, PathBuf},
};

/// The columns Core counts as decoded text, and only when they decode as
/// plain strings, matching `storage::decoded_text_bytes`.
const TEXT_COLUMNS: [&str; 2] = ["payload", "metadata"];

#[derive(Debug, Serialize, Default)]
pub struct FileRow {
    pub file: PathBuf,
    pub rows: u64,
    pub row_groups: usize,
    pub file_bytes: u64,
    pub decoded_bytes: u64,
    pub text_bytes: u64,
}

fn text_bytes(batch: &RecordBatch) -> u64 {
    TEXT_COLUMNS
        .iter()
        .filter_map(|name| {
            let index = batch.schema().index_of(name).ok()?;
            batch
                .column(index)
                .as_any()
                .downcast_ref::<StringArray>()
                .map(|values| values.value_data().len() as u64)
        })
        .sum()
}

fn measure_file(path: &Path, label: PathBuf) -> anyhow::Result<FileRow> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let file_bytes = file.metadata()?.len();
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .with_context(|| format!("reading {}", path.display()))?;
    let metadata = builder.metadata();
    let row_groups = metadata.num_row_groups();
    let decoded_bytes = metadata
        .row_groups()
        .iter()
        .map(|g| u64::try_from(g.total_byte_size()).unwrap_or(0))
        .sum();
    let mut row = FileRow {
        file: label,
        row_groups,
        file_bytes,
        decoded_bytes,
        ..FileRow::default()
    };
    for batch in builder.with_batch_size(64).build()? {
        let batch = batch.with_context(|| format!("decoding {}", path.display()))?;
        row.rows += batch.num_rows() as u64;
        row.text_bytes += text_bytes(&batch);
    }
    Ok(row)
}

/// Every Parquet file under `root`, or `root` itself when it is a file, in
/// path order, labelled relative to `root`.
pub fn measure(root: &Path) -> anyhow::Result<Vec<FileRow>> {
    if root.is_file() {
        let label = root.file_name().map(PathBuf::from).unwrap_or_default();
        return Ok(vec![measure_file(root, label)?]);
    }
    crate::archive_ratios::parquet_files(root)?
        .into_iter()
        .map(|path| {
            let label = path
                .strip_prefix(root)
                .map_or_else(|_| path.clone(), Path::to_path_buf);
            measure_file(&path, label)
        })
        .collect()
}

pub fn print_table(rows: &[FileRow]) {
    let mut table = comfy_table::Table::new();
    table.set_header(vec![
        "File",
        "Rows",
        "Row groups",
        "File bytes",
        "Decoded bytes",
        "Text bytes",
    ]);
    for r in rows {
        table.add_row(vec![
            r.file.display().to_string(),
            r.rows.to_string(),
            r.row_groups.to_string(),
            r.file_bytes.to_string(),
            r.decoded_bytes.to_string(),
            r.text_bytes.to_string(),
        ]);
    }
    println!("{table}");
}

#[cfg(test)]
#[path = "archive_text_tests.rs"]
mod tests;
