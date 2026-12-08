//! `text-storage`: what payload text costs a store today, and what it would
//! cost as content-addressed, zstd-compressed blobs. The four measurements are
//! the gate in `docs/proposals/SKILL_TEXT_STORAGE.md`.
//!
//! Resident bytes use Core's own `json_heap_bytes`, which counts string
//! lengths rather than capacities, so every resident figure here is a floor.

use allsource_core::{embedded::EventView, infrastructure::observability::heap::json_heap_bytes};
use arrow::{
    array::{ArrayRef, StringArray},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use parquet::{
    arrow::ArrowWriter,
    basic::{Compression, ZstdLevel},
    file::properties::WriterProperties,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::Instant,
};

pub struct Options<'a> {
    pub text_prefix: &'a str,
    pub min_field_bytes: usize,
    pub small_file_bytes: usize,
    pub dict_bytes: usize,
}

#[derive(Serialize, Default)]
pub struct NamespaceRow {
    pub events: u64,
    pub payload_json_bytes: u64,
    pub payload_tree_bytes: u64,
}

#[derive(Serialize)]
pub struct Memory {
    pub events: u64,
    pub tree_bytes: u64,
    pub json_bytes: u64,
    pub json_zstd3_bytes: u64,
    pub parse_ns_per_event: f64,
    pub parse_mb_per_s: f64,
}

#[derive(Serialize)]
pub struct Corpus {
    pub events: u64,
    pub text_fields: u64,
    pub raw_bytes: u64,
    pub unique_fields: u64,
    pub unique_bytes: u64,
    pub unique_zstd3_bytes: u64,
    pub unique_zstd9_bytes: u64,
    pub unique_zstd19_bytes: u64,
    pub small_unique_fields: u64,
    pub small_unique_zstd9_bytes: u64,
    pub small_unique_dict_zstd9_bytes: Option<u64>,
    pub dict_bytes: Option<u64>,
    pub chain_full_zstd19_bytes: u64,
    pub chain_delta_zstd19_bytes: u64,
    pub payload_parquet_snappy_bytes: u64,
    pub payload_parquet_zstd3_bytes: u64,
    pub entities: u64,
    pub manifest_bytes: u64,
    pub new_unique_zstd9_bytes_by_day: BTreeMap<String, u64>,
    pub field_paths: BTreeMap<String, u64>,
}

/// How many event types `Report::top_event_types` keeps, largest trees first.
const TOP_EVENT_TYPES: usize = 25;

#[derive(Serialize)]
pub struct Report {
    pub namespaces: BTreeMap<String, NamespaceRow>,
    pub top_event_types: Vec<(String, NamespaceRow)>,
    pub memory: Memory,
    pub all_payload_parquet_snappy_bytes: u64,
    pub all_payload_parquet_zstd3_bytes: u64,
    pub corpus: Corpus,
}

/// The first segment of an event type, before the first `.`.
pub fn namespace_of(event_type: &str) -> &str {
    event_type.split('.').next().unwrap_or(event_type)
}

/// Heap bytes a payload tree holds, including its root `Value`.
pub fn tree_bytes(value: &Value) -> u64 {
    (std::mem::size_of::<Value>() + json_heap_bytes(value)) as u64
}

/// String leaves of at least `min` bytes, with their dot paths. Array
/// indices are written `[]` so every element of one list shares a path.
pub fn text_fields<'v>(value: &'v Value, min: usize, path: &str, out: &mut Vec<(String, &'v str)>) {
    match value {
        Value::String(text) if text.len() >= min => out.push((path.to_string(), text)),
        Value::Array(items) => {
            let child = format!("{path}[]");
            for item in items {
                text_fields(item, min, &child, out);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                text_fields(item, min, &child, out);
            }
        }
        _ => {}
    }
}

fn zstd_len(bytes: &[u8], level: i32) -> anyhow::Result<u64> {
    Ok(zstd::bulk::compress(bytes, level)?.len() as u64)
}

/// Bytes of one Parquet file holding `rows` as a single string column.
pub fn parquet_bytes(rows: &[&str], compression: Compression) -> anyhow::Result<u64> {
    let schema = Arc::new(Schema::new(vec![Field::new(
        "payload",
        DataType::Utf8,
        false,
    )]));
    let column: ArrayRef = Arc::new(StringArray::from(rows.to_vec()));
    let batch = RecordBatch::try_new(Arc::clone(&schema), vec![column])?;
    let props = WriterProperties::builder()
        .set_compression(compression)
        .build();
    let mut buffer = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut buffer, schema, Some(props))?;
    writer.write(&batch)?;
    writer.close()?;
    Ok(buffer.len() as u64)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "rates over byte and event counts far below 2^52"
)]
fn measure_memory(events: &[EventView], jsons: &[String]) -> anyhow::Result<Memory> {
    let mut tree = 0;
    let mut zstd3 = 0;
    for (event, json) in events.iter().zip(jsons) {
        tree += tree_bytes(&event.payload);
        zstd3 += zstd_len(json.as_bytes(), 3)?;
    }
    let json_total: u64 = jsons.iter().map(|j| j.len() as u64).sum();
    let started = Instant::now();
    for json in jsons {
        std::hint::black_box(serde_json::from_str::<Value>(json)?);
    }
    let elapsed = started.elapsed().as_secs_f64();
    let count = events.len().max(1) as f64;
    Ok(Memory {
        events: events.len() as u64,
        tree_bytes: tree,
        json_bytes: json_total,
        json_zstd3_bytes: zstd3,
        parse_ns_per_event: elapsed * 1e9 / count,
        parse_mb_per_s: if elapsed > 0.0 {
            json_total as f64 / 1e6 / elapsed
        } else {
            0.0
        },
    })
}

struct TextField<'v> {
    entity_id: &'v str,
    path: String,
    day: String,
    text: &'v str,
}

/// Sum of each version chain stored as zstd-19 deltas against the previous
/// distinct version. Identical consecutive versions cost nothing: a content
/// store keeps them once.
fn chain_costs(fields: &[TextField<'_>]) -> anyhow::Result<(u64, u64)> {
    let mut chains: HashMap<(&str, &str), Vec<&str>> = HashMap::new();
    for field in fields {
        let chain = chains
            .entry((field.entity_id, field.path.as_str()))
            .or_default();
        if chain.last() != Some(&field.text) {
            chain.push(field.text);
        }
    }
    let (mut full, mut delta) = (0, 0);
    for chain in chains.values() {
        let mut previous: Option<&str> = None;
        for text in chain {
            let whole = zstd_len(text.as_bytes(), 19)?;
            full += whole;
            delta += match previous {
                Some(base) => {
                    let mut compressor =
                        zstd::bulk::Compressor::with_dictionary(19, base.as_bytes())?;
                    compressor.compress(text.as_bytes())?.len() as u64
                }
                None => whole,
            };
            previous = Some(text);
        }
    }
    Ok((full, delta))
}

fn dictionary_cost(small: &[&str], dict_bytes: usize) -> (Option<u64>, Option<u64>) {
    let samples: Vec<&[u8]> = small.iter().map(|text| text.as_bytes()).collect();
    let Ok(dict) = zstd::dict::from_samples(&samples, dict_bytes) else {
        return (None, None);
    };
    let Ok(mut compressor) = zstd::bulk::Compressor::with_dictionary(9, &dict) else {
        return (None, None);
    };
    let mut total = 0;
    for sample in &samples {
        match compressor.compress(sample) {
            Ok(out) => total += out.len() as u64,
            Err(_) => return (None, None),
        }
    }
    (Some(total), Some(dict.len() as u64))
}

/// A manifest entry per entity: each text field's path, BLAKE3 hash and size,
/// at the entity's latest version.
fn manifest_bytes(fields: &[TextField<'_>]) -> u64 {
    let mut latest: BTreeMap<&str, BTreeMap<&str, (String, usize)>> = BTreeMap::new();
    for field in fields {
        let hash = format!("blake3:{}", blake3::hash(field.text.as_bytes()).to_hex());
        latest
            .entry(field.entity_id)
            .or_default()
            .insert(field.path.as_str(), (hash, field.text.len()));
    }
    latest
        .iter()
        .map(|(entity, files)| {
            let files: BTreeMap<_, _> = files
                .iter()
                .map(|(path, (hash, size))| {
                    (*path, serde_json::json!({ "hash": hash, "size": size }))
                })
                .collect();
            serde_json::json!({ "id": entity, "files": files })
                .to_string()
                .len() as u64
        })
        .sum()
}

fn measure_corpus(events: &[&EventView], opts: &Options<'_>) -> anyhow::Result<Corpus> {
    let mut fields = Vec::new();
    for event in events {
        let mut found = Vec::new();
        text_fields(&event.payload, opts.min_field_bytes, "", &mut found);
        for (path, text) in found {
            fields.push(TextField {
                entity_id: &event.entity_id,
                path,
                day: event.timestamp.format("%Y-%m-%d").to_string(),
                text,
            });
        }
    }

    let mut field_paths = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut unique: Vec<&str> = Vec::new();
    let mut by_day: BTreeMap<String, u64> = BTreeMap::new();
    for field in &fields {
        *field_paths.entry(field.path.clone()).or_insert(0) += 1;
        if seen.insert(blake3::hash(field.text.as_bytes())) {
            unique.push(field.text);
            *by_day.entry(field.day.clone()).or_insert(0) += zstd_len(field.text.as_bytes(), 9)?;
        }
    }

    let mut levels = [0u64; 3];
    for text in &unique {
        for (slot, level) in levels.iter_mut().zip([3, 9, 19]) {
            *slot += zstd_len(text.as_bytes(), level)?;
        }
    }
    let small: Vec<&str> = unique
        .iter()
        .copied()
        .filter(|t| t.len() < opts.small_file_bytes)
        .collect();
    let mut small_zstd9 = 0;
    for text in &small {
        small_zstd9 += zstd_len(text.as_bytes(), 9)?;
    }
    let (small_dict, dict_len) = dictionary_cost(&small, opts.dict_bytes);
    let (chain_full, chain_delta) = chain_costs(&fields)?;

    let payloads: Vec<String> = events.iter().map(|e| e.payload.to_string()).collect();
    let rows: Vec<&str> = payloads.iter().map(String::as_str).collect();
    let entities: HashSet<&str> = fields.iter().map(|f| f.entity_id).collect();

    Ok(Corpus {
        events: events.len() as u64,
        text_fields: fields.len() as u64,
        raw_bytes: fields.iter().map(|f| f.text.len() as u64).sum(),
        unique_fields: unique.len() as u64,
        unique_bytes: unique.iter().map(|t| t.len() as u64).sum(),
        unique_zstd3_bytes: levels[0],
        unique_zstd9_bytes: levels[1],
        unique_zstd19_bytes: levels[2],
        small_unique_fields: small.len() as u64,
        small_unique_zstd9_bytes: small_zstd9,
        small_unique_dict_zstd9_bytes: small_dict,
        dict_bytes: dict_len,
        chain_full_zstd19_bytes: chain_full,
        chain_delta_zstd19_bytes: chain_delta,
        payload_parquet_snappy_bytes: parquet_bytes(&rows, Compression::SNAPPY)?,
        payload_parquet_zstd3_bytes: parquet_bytes(
            &rows,
            Compression::ZSTD(ZstdLevel::try_new(3)?),
        )?,
        entities: entities.len() as u64,
        manifest_bytes: manifest_bytes(&fields),
        new_unique_zstd9_bytes_by_day: by_day,
        field_paths,
    })
}

pub fn measure(events: &[EventView], opts: &Options<'_>) -> anyhow::Result<Report> {
    let jsons: Vec<String> = events.iter().map(|e| e.payload.to_string()).collect();
    let mut namespaces: BTreeMap<String, NamespaceRow> = BTreeMap::new();
    let mut types: HashMap<&str, NamespaceRow> = HashMap::new();
    for (event, json) in events.iter().zip(&jsons) {
        let tree = tree_bytes(&event.payload);
        for row in [
            namespaces
                .entry(namespace_of(&event.event_type).to_string())
                .or_default(),
            types.entry(event.event_type.as_str()).or_default(),
        ] {
            row.events += 1;
            row.payload_json_bytes += json.len() as u64;
            row.payload_tree_bytes += tree;
        }
    }
    let mut top_event_types: Vec<(String, NamespaceRow)> = types
        .into_iter()
        .map(|(name, row)| (name.to_string(), row))
        .collect();
    top_event_types.sort_by_key(|(_, row)| std::cmp::Reverse(row.payload_tree_bytes));
    top_event_types.truncate(TOP_EVENT_TYPES);
    let rows: Vec<&str> = jsons.iter().map(String::as_str).collect();
    let text_events: Vec<&EventView> = events
        .iter()
        .filter(|e| e.event_type.starts_with(opts.text_prefix))
        .collect();
    Ok(Report {
        namespaces,
        top_event_types,
        memory: measure_memory(events, &jsons)?,
        all_payload_parquet_snappy_bytes: parquet_bytes(&rows, Compression::SNAPPY)?,
        all_payload_parquet_zstd3_bytes: parquet_bytes(
            &rows,
            Compression::ZSTD(ZstdLevel::try_new(3)?),
        )?,
        corpus: measure_corpus(&text_events, opts)?,
    })
}

#[cfg(test)]
#[path = "text_storage_tests.rs"]
mod tests;
