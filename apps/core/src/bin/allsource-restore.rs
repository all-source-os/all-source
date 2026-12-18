//! List, verify and restore off-site backups of a Core data directory, and
//! record applied erasures beside them (ADR-025). Configured by the same
//! `ALLSOURCE_BACKUP_*` variables Core writes backups with; a read-only token
//! is enough for everything except `record-erasure`.

use allsource_core::infrastructure::persistence::offsite_backup::{
    restore::{self, RestoreOptions},
    target::BackupTarget,
};
use chrono::{DateTime, Utc};
use std::{path::PathBuf, process::ExitCode};

const USAGE: &str = "Usage:
  allsource-restore list
  allsource-restore verify <BACKUP_ID>
  allsource-restore restore <BACKUP_ID> <EMPTY_DATA_DIR> [--reapply <ERASURE_MANIFEST>]... [--accept-unverified-erasure <KEY>]...
  allsource-restore record-erasure <ERASURE_MANIFEST>    (run right after the apply)

Reads ALLSOURCE_BACKUP_URL, ALLSOURCE_BACKUP_SIGNING_KEY and, for s3:// or r2://,
ALLSOURCE_BACKUP_S3_ENDPOINT, ALLSOURCE_BACKUP_S3_ACCESS_KEY_ID,
ALLSOURCE_BACKUP_S3_SECRET_ACCESS_KEY and ALLSOURCE_BACKUP_S3_REGION.
Run restore as the user Core runs as, then start Core on the directory.";

enum Command {
    List,
    Verify(String),
    Restore(String, PathBuf, RestoreOptions),
    RecordErasure(PathBuf, DateTime<Utc>),
}

fn parse(args: &[String]) -> Option<Command> {
    match args.first()?.as_str() {
        "list" if args.len() == 1 => Some(Command::List),
        "verify" if args.len() == 2 => Some(Command::Verify(args[1].clone())),
        // The record time is now, never typed: a time later than the apply
        // makes a restore re-apply the erasure, an earlier one would skip it.
        "record-erasure" if args.len() == 2 => {
            Some(Command::RecordErasure(PathBuf::from(&args[1]), Utc::now()))
        }
        "restore" if args.len() >= 3 => {
            let mut options = RestoreOptions::default();
            let mut rest = args[3..].iter();
            while let Some(flag) = rest.next() {
                let value = rest.next()?;
                match flag.as_str() {
                    "--reapply" => options.reapply.push(PathBuf::from(value)),
                    "--accept-unverified-erasure" => options.accept_unverified.push(value.clone()),
                    _ => return None,
                }
            }
            Some(Command::Restore(
                args[1].clone(),
                PathBuf::from(&args[2]),
                options,
            ))
        }
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some(command) = parse(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let target = match BackupTarget::from_env() {
        Ok(Some(target)) => target,
        Ok(None) => {
            eprintln!("ALLSOURCE_BACKUP_URL is not set");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let now = Utc::now();
    let result: allsource_core::error::Result<serde_json::Value> = runtime.block_on(async {
        match command {
            Command::List => {
                let (manifests, rejected) = restore::list(&target, now).await?;
                let backups: Vec<_> = manifests
                    .iter()
                    .map(|m| {
                        serde_json::json!({
                            "backup_id": m.backup_id,
                            "files": m.files.len(),
                            "bytes": m.total_bytes,
                            "core_version": m.core_version,
                        })
                    })
                    .collect();
                Ok(serde_json::json!({"backups": backups, "rejected_manifests": rejected}))
            }
            Command::Verify(id) => {
                let m = restore::verify(&target, &id, now).await?;
                Ok(serde_json::json!({
                    "verified": m.backup_id, "files": m.files.len(), "bytes": m.total_bytes,
                }))
            }
            Command::Restore(id, dir, options) => {
                let report = restore::restore(&target, &id, &dir, &options, now).await?;
                Ok(serde_json::json!({
                    "restored": report.backup_id,
                    "files": report.files,
                    "bytes": report.bytes,
                    "reapplied_erasures": report.reapplied,
                    "accepted_unverified_erasure_records": report.accepted_unverified,
                }))
            }
            Command::RecordErasure(path, applied_at) => {
                let key = restore::record_erasure(&target, &path, applied_at).await?;
                Ok(serde_json::json!({"recorded": key}))
            }
        }
    });
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
