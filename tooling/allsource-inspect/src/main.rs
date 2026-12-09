/// Core's server allocator, so the trim's memory tests measure what production
/// runs. The shipped tool keeps the system allocator.
#[cfg(test)]
#[global_allocator]
static GLOBAL: cap::Cap<mimalloc::MiMalloc> = cap::Cap::new(mimalloc::MiMalloc, usize::MAX);

mod archive_ratios;
mod archive_text;
mod filter;
mod lifecycle;
mod read_models;
mod read_models_check_trim;
mod read_models_trim_acceptance;
mod stores;
mod text_storage;

#[cfg(test)]
#[path = "main_read_models_tests.rs"]
mod read_models_archive_tests;

use allsource_core::{
    embedded::{DurabilityStatus, EmbeddedCore, EventView, Query},
    store::StoreStats,
};
use anyhow::Context;
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

use crate::{filter::PayloadShape, lifecycle::LifecycleSpec};

/// Ceiling on events pulled into memory when a filter runs outside the store.
/// Payloads are multi-KB, so an unbounded scan of a large store is the
/// difference between a CLI and an out-of-memory kill.
const SCAN_CAP: usize = 100_000;

/// Every command opens the store read-only, so it is safe to point at a
/// directory a running application is writing.
#[derive(Parser)]
#[command(
    name = "allsource-inspect",
    about = "Read AllSource Core storage (WAL + Parquet) without a server, read-only",
    version
)]
struct Cli {
    /// Path to the store's data directory (holds `storage/` and `wal/`)
    #[arg(long, env = "ALLSOURCE_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,

    /// Output format
    #[arg(long, default_value = "table", global = true)]
    format: OutputFormat,

    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, ValueEnum)]
enum OutputFormat {
    Json,
    Table,
}

#[derive(Subcommand)]
enum Command {
    /// Query events with filters
    Events {
        /// Filter by entity ID (exact match)
        #[arg(long)]
        entity_id: Option<String>,

        /// Filter by event type (exact match)
        #[arg(long)]
        event_type: Option<String>,

        /// Filter by event type prefix (e.g. "order." matches "order.placed")
        #[arg(long)]
        event_type_prefix: Option<String>,

        /// Filter events after this time (RFC 3339)
        #[arg(long)]
        since: Option<String>,

        /// Filter events before this time (RFC 3339)
        #[arg(long)]
        until: Option<String>,

        /// Maximum number of events to return (oldest first)
        #[arg(long, default_value = "100")]
        limit: usize,

        /// Keep events whose payload text contains this (repeatable; all must match)
        #[arg(long)]
        contains: Vec<String>,

        /// Print only these payload fields, as dot paths (e.g. `steps.4.approval`)
        #[arg(long, value_delimiter = ',')]
        fields: Vec<String>,

        /// Print the payload's top-level keys instead of the payload
        #[arg(long)]
        keys: bool,
    },
    /// Show storage summary and stats
    Summary,
    /// Show WAL status and the events still in the WAL
    Wal {
        /// Accepted for compatibility; not implemented yet
        #[arg(long)]
        wal_only: bool,

        /// Maximum number of WAL events to display
        #[arg(long, default_value = "50")]
        limit: usize,
    },
    /// List the store data directories under a root (opens none of them)
    Stores {
        /// Directory to search, e.g. an application's support directory
        #[arg(long)]
        root: PathBuf,

        /// How many directory levels to descend
        #[arg(long, default_value = "6")]
        max_depth: usize,
    },
    /// Fold each entity's lifecycle events into one line: current state, when, how many events
    Lifecycle {
        /// Event type prefix shared by the lifecycle, e.g. `workflow_run.`
        #[arg(long)]
        event_type_prefix: String,

        /// Suffixes that set state, e.g. `started,completed,failed`
        #[arg(long, value_delimiter = ',', required = true)]
        states: Vec<String>,

        /// Only entities currently in this state
        #[arg(long)]
        state: Option<String>,

        /// Payload field naming the entity, when one logical entity spans entity ids
        #[arg(long)]
        key_field: Option<String>,

        /// Payload fields (dot paths) to print from each entity's state-setting event
        #[arg(long, value_delimiter = ',')]
        fields: Vec<String>,
    },
    /// Measure payload text: resident bytes by namespace, and the cost of storing
    /// one event family's text as content-addressed zstd blobs
    TextStorage {
        /// Event type prefix whose long string fields form the text corpus
        #[arg(long, default_value = "skill.")]
        text_prefix: String,

        /// A string field at least this long counts as text
        #[arg(long, default_value = "1024")]
        min_field_bytes: usize,

        /// Unique texts under this size are also compressed with a trained dictionary
        #[arg(long, default_value = "32768")]
        small_file_bytes: usize,

        /// Trained dictionary size
        #[arg(long, default_value = "65536")]
        dict_bytes: usize,
    },
    /// Replay every read model's commit journal: commits, resets, bytes before the
    /// last reset, folded state, and changes that rewrite an identical value
    ReadModels {
        /// Report what the read-model trim would remove from one tenant's archive,
        /// read-only (opens no store; needs --storage and --tenant)
        #[arg(long, requires_all = ["storage", "tenant"])]
        check_trim: bool,

        /// Run the trim pass on a copy of one tenant's archive in --scratch and
        /// compare each model's restore before and after (never writes --storage)
        #[arg(long, requires_all = ["storage", "tenant", "scratch"], conflicts_with = "check_trim")]
        trim_acceptance: bool,

        /// Archive root for --check-trim, laid out `<tenant>/<yyyy-mm>/*.parquet`
        #[arg(long)]
        storage: Option<PathBuf>,

        /// Tenant whose archive --check-trim reads
        #[arg(long)]
        tenant: Option<String>,

        /// Empty directory that receives a trimmed copy, to time the rewrite and the
        /// next index; without it --check-trim writes nothing
        #[arg(long)]
        scratch: Option<PathBuf>,
    },
    /// Per-tenant compression ratios from Parquet footers (opens no store, reads
    /// no column data): the calibration input for the decoded-byte admission ratio
    ArchiveRatios {
        /// Archive root, laid out `<tenant>/<yyyy-mm>/*.parquet`
        storage: PathBuf,

        /// Tenants below this many decoded bytes are left out of the maximum and aggregate
        #[arg(long, default_value_t = archive_ratios::DECODED_FLOOR_BYTES)]
        floor_bytes: u64,

        /// Files whose footer declares more decoded bytes than this are counted
        #[arg(long, default_value_t = archive_ratios::MAX_DECODED_BYTES_PER_FILE)]
        decoded_limit_bytes: u64,

        /// The deployed compressed-byte admission ratio
        #[arg(long, default_value_t = archive_ratios::DEPLOYED_BYTE_RATIO)]
        byte_ratio: u64,
    },
    /// Payload and metadata text bytes per archive file, by decoding it (opens no
    /// store): what Core's archive repack charges against its read budget
    ArchiveText {
        /// An archive root, a folder under it, or one Parquet file
        path: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if let Command::Stores { root, max_depth } = &cli.command {
        return cmd_stores(root, *max_depth, &cli.format);
    }
    if cmd_archive_files(&cli.command, &cli.format)? {
        return Ok(());
    }
    if let Some(report) = cmd_read_models_archive(&cli.command)? {
        println!("{report}");
        return Ok(());
    }

    let data_dir = cli
        .data_dir
        .as_deref()
        .context("--data-dir (or ALLSOURCE_DATA_DIR) is required for this command")?;
    eprintln!("reading {} (read-only)", data_dir.display());
    let core = stores::open_read_only(data_dir).await?;

    match cli.command {
        Command::Stores { .. } | Command::ArchiveRatios { .. } | Command::ArchiveText { .. } => {}
        Command::Events {
            entity_id,
            event_type,
            event_type_prefix,
            since,
            until,
            limit,
            contains,
            fields,
            keys,
        } => {
            let since_dt = since
                .as_deref()
                .map(str::parse::<DateTime<Utc>>)
                .transpose()?;
            let until_dt = until
                .as_deref()
                .map(str::parse::<DateTime<Utc>>)
                .transpose()?;

            let mut query = Query::new();
            if let Some(ref id) = entity_id {
                query = query.entity_id(id);
            }
            if let Some(ref et) = event_type {
                query = query.event_type(et);
            }
            if let Some(ref prefix) = event_type_prefix {
                query = query.event_type_prefix(prefix);
            }
            if let Some(dt) = since_dt {
                query = query.since(dt);
            }
            if let Some(dt) = until_dt {
                query = query.until(dt);
            }
            // The text filter runs here, not in the store, so the query cannot
            // carry `limit` — it would cut candidates before they are tested.
            // It still carries SCAN_CAP: without one, `--contains x --limit 10`
            // materializes every event in the store to print ten.
            let scan_cap = if contains.is_empty() { limit } else { SCAN_CAP };
            query = query.limit(scan_cap);

            let mut events = core.query(query).await?;
            let scanned = events.len();
            events.retain(|event| filter::payload_contains(&event.payload, &contains));
            events.truncate(limit);
            if !contains.is_empty() && scanned >= SCAN_CAP && events.len() < limit {
                eprintln!(
                    "warning: stopped after scanning {SCAN_CAP} events; \
                     matches beyond that point are not shown"
                );
            }
            print_events(
                &cli.format,
                &events,
                &PayloadShape::from_flags(keys, &fields),
            );
        }
        Command::Summary => {
            cmd_summary(&core, &cli.format);
        }
        Command::Wal { wal_only, limit } => {
            cmd_wal(&core, &cli.format, wal_only, limit);
        }
        Command::Lifecycle {
            event_type_prefix,
            states,
            state,
            key_field,
            fields,
        } => {
            let spec = LifecycleSpec {
                prefix: &event_type_prefix,
                states: &states,
                key_field: key_field.as_deref(),
                fields: &fields,
            };
            cmd_lifecycle(&core, &cli.format, &spec, state.as_deref()).await?;
        }
        Command::TextStorage {
            text_prefix,
            min_field_bytes,
            small_file_bytes,
            dict_bytes,
        } => {
            let options = text_storage::Options {
                text_prefix: &text_prefix,
                min_field_bytes,
                small_file_bytes,
                dict_bytes,
            };
            cmd_text_storage(&core, &options).await?;
        }
        Command::ReadModels { .. } => cmd_read_models(data_dir)?,
    }

    Ok(())
}

/// `read-models --trim-acceptance` and `--check-trim`, which read an archive
/// directly and open no store. The report as JSON, or `None` for any other command.
fn cmd_read_models_archive(command: &Command) -> anyhow::Result<Option<String>> {
    let Command::ReadModels {
        check_trim,
        trim_acceptance,
        storage: Some(storage),
        tenant: Some(tenant),
        scratch,
    } = command
    else {
        return Ok(None);
    };
    let report = match (trim_acceptance, scratch) {
        (true, Some(scratch)) => serde_json::to_string_pretty(
            &read_models_trim_acceptance::trim_acceptance(&read_models_trim_acceptance::Options {
                storage,
                tenant,
                scratch,
            })?,
        )?,
        _ if *check_trim => serde_json::to_string_pretty(&read_models_check_trim::check_trim(
            &read_models_check_trim::Options {
                storage,
                tenant,
                scratch: scratch.as_deref(),
            },
        )?)?,
        _ => return Ok(None),
    };
    Ok(Some(report))
}

async fn cmd_text_storage(
    core: &EmbeddedCore,
    options: &text_storage::Options<'_>,
) -> anyhow::Result<()> {
    let events = core.query(Query::new().limit(usize::MAX)).await?;
    eprintln!("measuring {} events", events.len());
    let report = text_storage::measure(&events, options)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Read-model commits never enter Core's resident event set, so `query`
/// returns none; they are read from every tenant's archive under `storage/`.
/// Commits still only in the WAL are not counted.
fn archived_read_model_commits(data_dir: &std::path::Path) -> anyhow::Result<Vec<EventView>> {
    use allsource_core::{
        infrastructure::persistence::storage::ParquetStorage, store::feed::MODEL_EVENT,
    };
    let storage_dir = data_dir.join("storage");
    let storage = ParquetStorage::open_existing(&storage_dir)
        .with_context(|| format!("cannot open {} read-only", storage_dir.display()))?;
    let mut commits = Vec::new();
    for entry in std::fs::read_dir(&storage_dir)? {
        let entry = entry?;
        let Some(tenant) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !entry.file_type()?.is_dir() || tenant.starts_with("__") {
            continue;
        }
        let events = storage.load_events_for_tenant(&tenant)?;
        commits.extend(
            events
                .iter()
                .filter(|event| event.event_type_str() == MODEL_EVENT)
                .map(EventView::from),
        );
    }
    Ok(commits)
}

fn cmd_read_models(data_dir: &std::path::Path) -> anyhow::Result<()> {
    let events = archived_read_model_commits(data_dir)?;
    eprintln!("replaying {} read-model commits", events.len());
    println!(
        "{}",
        serde_json::to_string_pretty(&read_models::measure(&events))?
    );
    Ok(())
}

async fn cmd_lifecycle(
    core: &EmbeddedCore,
    format: &OutputFormat,
    spec: &LifecycleSpec<'_>,
    state: Option<&str>,
) -> anyhow::Result<()> {
    let events = core
        .query(Query::new().event_type_prefix(spec.prefix).limit(SCAN_CAP))
        .await?;
    // A lifecycle is a fold, so a truncated scan reports a STALE state rather
    // than a short list — the later events that would have moved an entity on
    // are the ones dropped. Say so instead of printing a confident wrong answer.
    if events.len() >= SCAN_CAP {
        eprintln!(
            "warning: folded only the first {SCAN_CAP} events; \
             states may be stale. Narrow with --event-type-prefix."
        );
    }
    let lines: Vec<_> = lifecycle::fold(&events, spec)
        .into_iter()
        .filter(|line| state.is_none_or(|s| line["state"] == s))
        .collect();
    print_lifecycle(format, &lines);
    Ok(())
}

/// Runs `archive-ratios` or `archive-text`, which read Parquet files directly and
/// open no store; `false` for every other command.
fn cmd_archive_files(command: &Command, format: &OutputFormat) -> anyhow::Result<bool> {
    match command {
        Command::ArchiveRatios {
            storage,
            floor_bytes,
            decoded_limit_bytes,
            byte_ratio,
        } => {
            let options = archive_ratios::Options {
                floor_bytes: *floor_bytes,
                decoded_limit_bytes: *decoded_limit_bytes,
                byte_ratio: *byte_ratio,
            };
            let report = archive_ratios::measure(storage, &options)?;
            match format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
                OutputFormat::Table => archive_ratios::print_table(&report),
            }
        }
        Command::ArchiveText { path } => {
            let rows = archive_text::measure(path)?;
            match format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rows)?),
                OutputFormat::Table => archive_text::print_table(&rows),
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn cmd_stores(
    root: &std::path::Path,
    max_depth: usize,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    let described = stores::find(root, max_depth)?
        .iter()
        .map(|dir| stores::describe(root, dir))
        .collect::<anyhow::Result<Vec<_>>>()?;
    match format {
        OutputFormat::Json => {
            for store in &described {
                println!("{store}");
            }
        }
        OutputFormat::Table => stores::print_table(&described),
    }
    Ok(())
}

fn print_lifecycle(format: &OutputFormat, lines: &[serde_json::Value]) {
    match format {
        OutputFormat::Json => {
            for line in lines {
                println!("{line}");
            }
        }
        OutputFormat::Table => {
            if lines.is_empty() {
                println!("No entities reached a named state.");
                return;
            }
            let mut table = comfy_table::Table::new();
            table.set_header(vec!["Key", "State", "State at", "Events", "Fields"]);
            for line in lines {
                let text = |key: &str| {
                    line[key]
                        .as_str()
                        .map_or_else(|| line[key].to_string(), str::to_string)
                };
                table.add_row(vec![
                    text("key"),
                    text("state"),
                    text("state_at"),
                    line["events"].to_string(),
                    line["fields"].to_string(),
                ]);
            }
            println!("{table}");
            println!("\n{} entit(ies)", lines.len());
        }
    }
}

fn print_events(format: &OutputFormat, events: &[EventView], shape: &PayloadShape<'_>) {
    match format {
        OutputFormat::Json => {
            for event in events {
                println!("{}", filter::render(event, shape));
            }
        }
        OutputFormat::Table => {
            if events.is_empty() {
                println!("No events found.");
                return;
            }
            let mut table = comfy_table::Table::new();
            table.set_header(vec![
                "ID",
                "Entity ID",
                "Event Type",
                "Timestamp",
                "Payload (truncated)",
            ]);
            for event in events {
                let payload_str = shape.apply(&event.payload).to_string();
                let truncated = if payload_str.chars().count() > 80 {
                    format!("{}…", payload_str.chars().take(80).collect::<String>())
                } else {
                    payload_str
                };
                table.add_row(vec![
                    event.id.to_string(),
                    event.entity_id.clone(),
                    event.event_type.clone(),
                    event.timestamp.to_rfc3339(),
                    truncated,
                ]);
            }
            println!("{table}");
            println!("\n{} event(s) returned", events.len());
        }
    }
}

fn cmd_summary(core: &EmbeddedCore, format: &OutputFormat) {
    let status = core.durability_status();
    let stats = core.stats();
    let store = core.inner();
    let streams = store.list_streams();
    let event_types = store.list_event_types();

    // Find date range from streams
    let all_dates: Vec<DateTime<Utc>> = streams.iter().filter_map(|s| s.last_event_at).collect();
    let earliest = all_dates.iter().min().copied();
    let latest = all_dates.iter().max().copied();

    // Top 10 event types by count
    let mut sorted_types = event_types.clone();
    sorted_types.sort_by(|a, b| b.event_count.cmp(&a.event_count));
    sorted_types.truncate(10);

    match format {
        OutputFormat::Json => {
            let top_types: Vec<serde_json::Value> = sorted_types
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "event_type": t.event_type,
                        "count": t.event_count,
                    })
                })
                .collect();
            let summary = serde_json::json!({
                "total_events": stats.total_events,
                "total_entities": stats.total_entities,
                "total_event_types": stats.total_event_types,
                "date_range": {
                    "earliest": earliest.map(|d| d.to_rfc3339()),
                    "latest": latest.map(|d| d.to_rfc3339()),
                },
                "top_event_types": top_types,
                "durability": {
                    "durable": status.durable,
                    "memory_events": status.memory_events,
                    "wal_enabled": status.wal_enabled,
                    "wal_entries": status.wal_entries,
                    "wal_bytes": status.wal_bytes,
                    "wal_sequence": status.wal_sequence,
                    "parquet_enabled": status.parquet_enabled,
                    "parquet_files": status.parquet_files,
                    "parquet_bytes": status.parquet_bytes,
                    "parquet_pending_batch": status.parquet_pending_batch,
                },
                "warnings": status.warnings,
            });
            println!("{}", serde_json::to_string_pretty(&summary).unwrap());
        }
        OutputFormat::Table => {
            print_summary_table(&stats, &status, earliest, latest, &sorted_types);
        }
    }
}

fn print_summary_table(
    stats: &StoreStats,
    status: &DurabilityStatus,
    earliest: Option<DateTime<Utc>>,
    latest: Option<DateTime<Utc>>,
    top_types: &[allsource_core::store::EventTypeInfo],
) {
    println!("AllSource Core Storage Summary");
    println!("==============================\n");

    println!("Events:      {}", stats.total_events);
    println!("Entities:    {}", stats.total_entities);
    println!("Event Types: {}", stats.total_event_types);

    match (earliest, latest) {
        (Some(e), Some(l)) => println!("Date Range:  {} → {}", e.to_rfc3339(), l.to_rfc3339()),
        _ => println!("Date Range:  (no events)"),
    }

    println!(
        "\nDurability:  {}",
        if status.durable { "YES" } else { "NO" }
    );
    println!("Memory:      {} events", status.memory_events);

    println!(
        "\nWAL:         {}",
        if status.wal_enabled {
            "enabled"
        } else {
            "disabled"
        }
    );
    if status.wal_enabled {
        println!("  Entries:   {}", status.wal_entries);
        println!("  Bytes:     {}", format_bytes(status.wal_bytes));
        println!("  Sequence:  {}", status.wal_sequence);
    }

    println!(
        "\nParquet:     {}",
        if status.parquet_enabled {
            "enabled"
        } else {
            "disabled"
        }
    );
    if status.parquet_enabled {
        println!("  Files:     {}", status.parquet_files);
        println!("  Bytes:     {}", format_bytes(status.parquet_bytes));
        println!("  Pending:   {} events", status.parquet_pending_batch);
    }

    if !top_types.is_empty() {
        println!("\nTop Event Types:");
        let mut table = comfy_table::Table::new();
        table.set_header(vec!["Event Type", "Count", "Last Seen"]);
        for t in top_types {
            table.add_row(vec![
                t.event_type.clone(),
                t.event_count.to_string(),
                t.last_event_at
                    .map(|d| d.to_rfc3339())
                    .unwrap_or_else(|| "-".to_string()),
            ]);
        }
        println!("{table}");
    }

    if !status.warnings.is_empty() {
        println!("\nWarnings:");
        for w in &status.warnings {
            println!("  - {w}");
        }
    }
}

fn cmd_wal(core: &EmbeddedCore, format: &OutputFormat, _wal_only: bool, limit: usize) {
    let status = core.durability_status();
    let store = core.inner();

    match format {
        OutputFormat::Json => {
            let mut wal_info = serde_json::json!({
                "enabled": status.wal_enabled,
                "entries": status.wal_entries,
                "bytes": status.wal_bytes,
                "sequence": status.wal_sequence,
            });

            // Recover WAL events to show them
            if status.wal_enabled
                && let Some(wal) = store.wal()
            {
                match wal.recover() {
                    Ok(events) => {
                        let capped: Vec<&_> = events.iter().take(limit).collect();
                        let event_views: Vec<EventView> =
                            capped.iter().map(|e| EventView::from(*e)).collect();
                        wal_info["recovered_events"] = serde_json::json!(event_views.len());
                        for ev in &event_views {
                            println!("{}", serde_json::to_string(ev).unwrap());
                        }
                        return;
                    }
                    Err(e) => {
                        wal_info["recovery_error"] = serde_json::json!(e.to_string());
                    }
                }
            }

            println!("{}", serde_json::to_string_pretty(&wal_info).unwrap());
        }
        OutputFormat::Table => {
            if !status.wal_enabled {
                println!("WAL is not enabled for this data directory.");
                return;
            }
            println!("WAL Status");
            println!("==========\n");
            println!("Entries:   {}", status.wal_entries);
            println!("Bytes:     {}", format_bytes(status.wal_bytes));
            println!("Sequence:  {}", status.wal_sequence);

            // Recover and display WAL events
            if let Some(wal) = store.wal() {
                match wal.recover() {
                    Ok(events) => {
                        if events.is_empty() {
                            println!("\nNo events in WAL.");
                            return;
                        }
                        println!("\nRecovered {} event(s) from WAL:", events.len());
                        let capped: Vec<&_> = events.iter().take(limit).collect();
                        let event_views: Vec<EventView> =
                            capped.iter().map(|e| EventView::from(*e)).collect();
                        print_events(&OutputFormat::Table, &event_views, &PayloadShape::Full);
                    }
                    Err(e) => {
                        println!("\nWAL recovery failed: {e}");
                    }
                }
            }
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
