use super::*;
use arrow::{
    array::{ArrayRef, Int64Array, StringArray},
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
    let dir = std::env::temp_dir().join(format!("archive-text-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// An archive-shaped file: `entity_id`, `payload`, `metadata` strings and a
/// `version` integer, one row per payload.
fn write_file(path: &Path, payloads: &[String], metadata: &[String]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let schema = Arc::new(Schema::new(vec![
        Field::new("entity_id", DataType::Utf8, false),
        Field::new("payload", DataType::Utf8, false),
        Field::new("metadata", DataType::Utf8, false),
        Field::new("version", DataType::Int64, false),
    ]));
    let ids: Vec<String> = (0..payloads.len()).map(|i| format!("entity-{i}")).collect();
    let versions: Vec<i64> = (0..payloads.len())
        .map(|i| i64::try_from(i).unwrap())
        .collect();
    let columns: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(ids)),
        Arc::new(StringArray::from(payloads.to_vec())),
        Arc::new(StringArray::from(metadata.to_vec())),
        Arc::new(Int64Array::from(versions)),
    ];
    let batch = RecordBatch::try_new(Arc::clone(&schema), columns).unwrap();
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_max_row_group_row_count(Some(100))
        .build();
    let mut writer =
        ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
}

#[test]
fn text_bytes_count_payload_and_metadata_values_only() {
    let dir = scratch();
    let payloads: Vec<String> = (0..250)
        .map(|i| format!("{{\"n\":{i},\"body\":\"{}\"}}", "x".repeat(i % 40)))
        .collect();
    let metadata: Vec<String> = (0..250).map(|i| format!("{{\"m\":{i}}}")).collect();
    let file = dir.0.join("t/2026-12/events-a.parquet");
    write_file(&file, &payloads, &metadata);

    let rows = measure(&dir.0).unwrap();

    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.file, Path::new("t/2026-12/events-a.parquet"));
    assert_eq!(row.rows, 250);
    assert_eq!(row.row_groups, 3);
    let expected: usize = payloads.iter().chain(&metadata).map(String::len).sum();
    assert_eq!(row.text_bytes, u64::try_from(expected).unwrap());
    assert!(row.decoded_bytes > 0);
}

#[test]
fn every_file_under_the_root_is_listed_in_path_order() {
    let dir = scratch();
    let one = vec!["{}".to_string()];
    write_file(&dir.0.join("b/2026-12/x.parquet"), &one, &one);
    write_file(&dir.0.join("a/2026-11/y.parquet"), &one, &one);

    let files: Vec<PathBuf> = measure(&dir.0)
        .unwrap()
        .into_iter()
        .map(|r| r.file)
        .collect();
    assert_eq!(
        files,
        [
            PathBuf::from("a/2026-11/y.parquet"),
            PathBuf::from("b/2026-12/x.parquet")
        ]
    );
}

#[test]
fn a_single_file_root_is_measured_by_its_name() {
    let dir = scratch();
    let file = dir.0.join("only.parquet");
    write_file(&file, &["{\"a\":1}".to_string()], &["{}".to_string()]);

    let rows = measure(&file).unwrap();
    assert_eq!(rows[0].file, Path::new("only.parquet"));
    assert_eq!(rows[0].text_bytes, 9);
}
