use super::*;
use arrow::{
    array::{ArrayRef, StringArray},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use parquet::{arrow::ArrowWriter, basic::Compression, file::properties::WriterProperties};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch() -> Scratch {
    let dir = std::env::temp_dir().join(format!("archive-ratios-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// Writes `rows` distinct values built from `text` as one Snappy string column.
/// Distinct, because a repeated value is dictionary-encoded once and its
/// `total_byte_size` would not grow with the row count.
fn write_file(path: &Path, rows: usize, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let schema = Arc::new(Schema::new(vec![Field::new(
        "payload",
        DataType::Utf8,
        false,
    )]));
    let values: Vec<String> = (0..rows).map(|i| format!("{i:08} {text}")).collect();
    let column: ArrayRef = Arc::new(StringArray::from(values));
    let batch = RecordBatch::try_new(Arc::clone(&schema), vec![column]).unwrap();
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut writer =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

fn options(decoded_limit: u64) -> Options {
    Options {
        floor_bytes: 1024 * 1024,
        decoded_limit_bytes: decoded_limit,
        byte_ratio: 16,
    }
}

#[test]
fn tenants_are_measured_from_footers_and_the_floor_excludes_small_ones() {
    let dir = scratch();
    let text = "skill body line that repeats ".repeat(40);
    let big_a = dir.0.join("big/2026-11/events-a.parquet");
    let big_b = dir.0.join("big/2026-12/events-b.parquet");
    let small = dir.0.join("small/2026-12/events-c.parquet");
    let flat = dir.0.join("events-legacy.parquet");
    write_file(&big_a, 2_000, &text);
    write_file(&big_b, 400, &text);
    write_file(&small, 10, &text);
    write_file(&flat, 5, &text);

    let report = measure(&dir.0, &options(u64::MAX)).unwrap();

    let names: Vec<&str> = report.tenants.iter().map(|t| t.tenant.as_str()).collect();
    assert_eq!(names, ["big", "default", "small"]);
    let big = &report.tenants[0];
    assert_eq!(big.files, 2);
    assert_eq!(big.rows, 2_400);
    assert_eq!(big.file_bytes, file_len(&big_a) + file_len(&big_b));
    assert!(
        big.decoded_bytes >= 1024 * 1024,
        "fixture must sit above the floor"
    );
    assert!(big.decoded_bytes_per_row >= u64::try_from(text.len()).unwrap());
    assert!(big.compressed_bytes < big.decoded_bytes);
    assert!(
        big.file_bytes > big.compressed_bytes,
        "file bytes include the footer"
    );
    assert_eq!(big.codecs, ["SNAPPY"]);
    assert_eq!(report.tenants[1].rows, 5);

    assert_eq!(report.summary.tenants_above_floor, 1);
    assert_eq!(
        report.summary.max_file_to_decoded_tenant.as_deref(),
        Some("big")
    );
    assert_eq!(
        report.summary.max_file_to_decoded,
        Some(big.file_to_decoded)
    );
    assert_eq!(
        report.summary.aggregate_file_to_decoded,
        Some(big.file_to_decoded)
    );
    let expected = (16 * big.file_bytes).div_ceil(big.decoded_bytes);
    assert_eq!(report.summary.decoded_ratio, Some(expected));
    assert_eq!(report.summary.files_over_decoded_limit, 0);
}

#[test]
fn files_over_the_decoded_limit_are_counted_per_tenant_and_in_total() {
    let dir = scratch();
    let text = "x".repeat(512);
    let large = dir.0.join("t/2026-12/large.parquet");
    let tiny = dir.0.join("t/2026-12/tiny.parquet");
    write_file(&large, 1_000, &text);
    write_file(&tiny, 2, &text);

    let all = measure(&dir.0, &options(u64::MAX)).unwrap();
    let per_file: Vec<u64> = all.tenants[0].decoded_bytes_per_file.clone();
    let limit = per_file.iter().copied().min().unwrap();

    let report = measure(&dir.0, &options(limit)).unwrap();
    assert_eq!(report.tenants[0].files_over_decoded_limit, 1);
    assert_eq!(report.summary.files_over_decoded_limit, 1);
}

#[test]
fn an_archive_with_no_tenant_above_the_floor_derives_no_ratio() {
    let dir = scratch();
    write_file(&dir.0.join("t/2026-12/a.parquet"), 3, "short");

    let report = measure(&dir.0, &options(u64::MAX)).unwrap();
    assert_eq!(report.tenants.len(), 1);
    assert_eq!(report.tenants[0].rows, 3);
    assert_eq!(report.summary.tenants_above_floor, 0);
    assert_eq!(report.summary.decoded_ratio, None);
    assert_eq!(report.summary.max_file_to_decoded, None);
}

#[test]
fn default_decoded_limit_counts_a_file_over_256_mib_and_not_one_between_128_and_256() {
    let dir = scratch();
    let mib = |count: usize| "x".repeat(count * 1024 * 1024);
    write_file(&dir.0.join("t/2026-12/between.parquet"), 1, &mib(160));
    write_file(&dir.0.join("t/2026-12/over.parquet"), 1, &mib(260));

    let report = measure(&dir.0, &options(MAX_DECODED_BYTES_PER_FILE)).unwrap();
    assert_eq!(report.summary.decoded_limit_bytes, 256 * 1024 * 1024);
    assert_eq!(report.summary.files_over_decoded_limit, 1);
}

#[test]
fn the_cli_defaults_to_cores_decoded_limit() {
    use clap::Parser;

    let cli =
        crate::Cli::try_parse_from(["allsource-inspect", "archive-ratios", "/archive"]).unwrap();
    let crate::Command::ArchiveRatios {
        decoded_limit_bytes,
        ..
    } = cli.command
    else {
        panic!("parsed another command");
    };
    assert_eq!(decoded_limit_bytes, 256 * 1024 * 1024);
}

#[test]
fn an_unreadable_footer_is_reported_not_skipped() {
    let dir = scratch();
    let bad = dir.0.join("t/2026-12/bad.parquet");
    std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
    std::fs::write(&bad, b"not parquet").unwrap();

    let error = measure(&dir.0, &options(u64::MAX)).unwrap_err().to_string();
    assert!(error.contains("bad.parquet"), "{error}");
}
