//! `archive-ratios`: per-tenant compression ratios read from Parquet footers,
//! the calibration input for Core's decoded-byte admission ratio
//! (`docs/plans/2026-12-05-parquet-zstd-design.md`, Design 6).
//!
//! Footers only: no column data is read, so a production-sized archive costs
//! one footer read per file.

use anyhow::Context;
use parquet::file::reader::{FileReader, SerializedFileReader};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::{Component, Path, PathBuf},
};

/// Core's per-file decoded limit, the default for `--decoded-limit-bytes`.
pub use allsource_core::infrastructure::persistence::archive_budget::MAX_DECODED_BYTES_PER_FILE;

/// Below this decoded size the per-event admission term dominates, and the
/// footer's fixed cost would inflate the ratio.
pub const DECODED_FLOOR_BYTES: u64 = 1024 * 1024;

/// `ALLSOURCE_RESIDENT_BYTE_RATIO` as deployed; production sets no override.
pub const DEPLOYED_BYTE_RATIO: u64 = 16;

pub struct Options {
    pub floor_bytes: u64,
    pub decoded_limit_bytes: u64,
    pub byte_ratio: u64,
}

#[derive(Debug, Serialize, Default)]
pub struct TenantRow {
    pub tenant: String,
    pub files: usize,
    pub rows: u64,
    pub file_bytes: u64,
    pub compressed_bytes: u64,
    pub decoded_bytes: u64,
    /// Below a row's in-memory size when a column is dictionary-encoded:
    /// `total_byte_size` counts each dictionary value once.
    pub decoded_bytes_per_row: u64,
    pub file_to_decoded: f64,
    pub compressed_to_decoded: f64,
    pub files_over_decoded_limit: usize,
    pub codecs: Vec<String>,
    #[serde(skip)]
    pub decoded_bytes_per_file: Vec<u64>,
}

#[derive(Debug, Serialize, Default)]
pub struct Summary {
    pub floor_bytes: u64,
    pub decoded_limit_bytes: u64,
    pub byte_ratio: u64,
    pub tenants_above_floor: usize,
    pub max_file_to_decoded: Option<f64>,
    pub max_file_to_decoded_tenant: Option<String>,
    pub min_file_to_decoded: Option<f64>,
    pub aggregate_file_to_decoded: Option<f64>,
    /// `ceil(byte_ratio × max_file_to_decoded)`.
    pub decoded_ratio: Option<u64>,
    pub files_over_decoded_limit: usize,
}

#[derive(Debug, Serialize, Default)]
pub struct Report {
    pub tenants: Vec<TenantRow>,
    pub summary: Summary,
}

/// Core's rule (`tenant_id_from_path`): `<tenant>/<…>/file` belongs to
/// `<tenant>`; a file directly under the root is the legacy flat layout,
/// tenant `default`.
fn tenant_of(root: &Path, file: &Path) -> String {
    let Ok(rel) = file.strip_prefix(root) else {
        return "default".to_string();
    };
    let mut parts = rel.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(tenant)), Some(_)) => tenant.to_string_lossy().into_owned(),
        _ => "default".to_string(),
    }
}

pub(crate) fn parquet_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?
        {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "parquet") {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "byte counts stay far below 2^52"
)]
fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

fn add_file(row: &mut TenantRow, path: &Path, codecs: &mut BTreeSet<String>) -> anyhow::Result<()> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    row.file_bytes += file.metadata()?.len();
    let reader = SerializedFileReader::new(file)
        .with_context(|| format!("reading the footer of {}", path.display()))?;
    let metadata = reader.metadata();
    row.rows += u64::try_from(metadata.file_metadata().num_rows()).unwrap_or(0);
    let mut decoded = 0;
    for group in metadata.row_groups() {
        decoded += u64::try_from(group.total_byte_size()).unwrap_or(0);
        row.compressed_bytes += u64::try_from(group.compressed_size()).unwrap_or(0);
        for column in group.columns() {
            codecs.insert(format!("{:?}", column.compression()));
        }
    }
    row.decoded_bytes += decoded;
    row.decoded_bytes_per_file.push(decoded);
    row.files += 1;
    Ok(())
}

/// `ceil(byte_ratio × file_bytes ÷ decoded_bytes)` in integers, so the
/// calibrated value carries no float rounding.
pub fn decoded_ratio(byte_ratio: u64, tenant: &TenantRow) -> Option<u64> {
    if tenant.decoded_bytes == 0 {
        return None;
    }
    let scaled = u128::from(byte_ratio) * u128::from(tenant.file_bytes);
    u64::try_from(scaled.div_ceil(u128::from(tenant.decoded_bytes))).ok()
}

pub fn measure(storage: &Path, opts: &Options) -> anyhow::Result<Report> {
    let mut rows: BTreeMap<String, (TenantRow, BTreeSet<String>)> = BTreeMap::new();
    for path in parquet_files(storage)? {
        let tenant = tenant_of(storage, &path);
        let (row, codecs) = rows.entry(tenant.clone()).or_insert_with(|| {
            (
                TenantRow {
                    tenant,
                    ..TenantRow::default()
                },
                BTreeSet::new(),
            )
        });
        add_file(row, &path, codecs)?;
    }

    let tenants: Vec<TenantRow> = rows
        .into_values()
        .map(|(mut row, codecs)| {
            row.decoded_bytes_per_row = row.decoded_bytes.checked_div(row.rows).unwrap_or(0);
            row.file_to_decoded = ratio(row.file_bytes, row.decoded_bytes);
            row.compressed_to_decoded = ratio(row.compressed_bytes, row.decoded_bytes);
            row.files_over_decoded_limit = row
                .decoded_bytes_per_file
                .iter()
                .filter(|&&d| d > opts.decoded_limit_bytes)
                .count();
            row.codecs = codecs.into_iter().collect();
            row
        })
        .collect();

    let above: Vec<&TenantRow> = tenants
        .iter()
        .filter(|t| t.decoded_bytes >= opts.floor_bytes)
        .collect();
    let max = above
        .iter()
        .copied()
        .max_by(|a, b| a.file_to_decoded.total_cmp(&b.file_to_decoded));
    let min = above
        .iter()
        .map(|t| t.file_to_decoded)
        .min_by(f64::total_cmp);
    let aggregate = (!above.is_empty()).then(|| {
        ratio(
            above.iter().map(|t| t.file_bytes).sum(),
            above.iter().map(|t| t.decoded_bytes).sum(),
        )
    });
    let summary = Summary {
        floor_bytes: opts.floor_bytes,
        decoded_limit_bytes: opts.decoded_limit_bytes,
        byte_ratio: opts.byte_ratio,
        tenants_above_floor: above.len(),
        max_file_to_decoded: max.map(|t| t.file_to_decoded),
        max_file_to_decoded_tenant: max.map(|t| t.tenant.clone()),
        min_file_to_decoded: min,
        aggregate_file_to_decoded: aggregate,
        decoded_ratio: max.and_then(|t| decoded_ratio(opts.byte_ratio, t)),
        files_over_decoded_limit: tenants.iter().map(|t| t.files_over_decoded_limit).sum(),
    };
    Ok(Report { tenants, summary })
}

pub fn print_table(report: &Report) {
    let mut table = comfy_table::Table::new();
    table.set_header(vec![
        "Tenant",
        "Files",
        "Rows",
        "File bytes",
        "Chunk bytes",
        "Decoded bytes",
        "Decoded/row",
        "File/decoded",
        "Chunk/decoded",
        "Over limit",
        "Codecs",
    ]);
    for t in &report.tenants {
        table.add_row(vec![
            t.tenant.clone(),
            t.files.to_string(),
            t.rows.to_string(),
            t.file_bytes.to_string(),
            t.compressed_bytes.to_string(),
            t.decoded_bytes.to_string(),
            t.decoded_bytes_per_row.to_string(),
            format!("{:.4}", t.file_to_decoded),
            format!("{:.4}", t.compressed_to_decoded),
            t.files_over_decoded_limit.to_string(),
            t.codecs.join(","),
        ]);
    }
    println!("{table}");
    let s = &report.summary;
    let show = |value: Option<f64>| value.map_or_else(|| "-".to_string(), |v| format!("{v:.4}"));
    println!(
        "\nTenants at or above {} decoded bytes: {}",
        s.floor_bytes, s.tenants_above_floor
    );
    println!(
        "Max file/decoded: {} ({})",
        show(s.max_file_to_decoded),
        s.max_file_to_decoded_tenant.as_deref().unwrap_or("-")
    );
    println!("Min file/decoded: {}", show(s.min_file_to_decoded));
    println!(
        "Aggregate file/decoded: {}",
        show(s.aggregate_file_to_decoded)
    );
    println!(
        "decoded_ratio = ceil({} x max): {}",
        s.byte_ratio,
        s.decoded_ratio
            .map_or_else(|| "-".to_string(), |r| r.to_string())
    );
    println!(
        "Files over {} decoded bytes: {}",
        s.decoded_limit_bytes, s.files_over_decoded_limit
    );
}

#[cfg(test)]
#[path = "archive_ratios_tests.rs"]
mod tests;
