//! Nothing opens a data directory that `allsource-restore` has not finished:
//! the container entrypoint stops before the storage migrator, and the erase
//! and repack tools refuse (ADR-025).

use std::process::Command;
use tempfile::TempDir;

const MARKER: &str = ".restore-in-progress";

fn data_dir_with_marker() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("storage/acme")).unwrap();
    std::fs::create_dir_all(dir.path().join("wal")).unwrap();
    std::fs::write(dir.path().join("storage/acme/events.parquet"), b"x").unwrap();
    std::fs::write(dir.path().join(MARKER), b"").unwrap();
    dir
}

#[test]
fn entrypoint_stops_before_the_migrator() {
    let dir = data_dir_with_marker();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/docker-entrypoint.sh");
    let output = Command::new("sh")
        .arg(script)
        .env("ALLSOURCE_DATA_DIR", dir.path())
        .env("ALLSOURCE_MIGRATE_FLAT_TO_TENANT", "true")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(MARKER), "{stderr}");
    assert!(!stdout.contains("running flat"), "migrator ran: {stdout}");
}

#[test]
fn erase_refuses_a_restoring_directory() {
    let dir = data_dir_with_marker();
    let manifest = dir.path().join("erase.json");
    std::fs::write(
        &manifest,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "tenant_id": "acme",
            "entity_ids": ["e1"],
            "copies": [{
                "wal_dir": dir.path().join("wal"),
                "storage_dir": dir.path().join("storage"),
                "backup_dir": null
            }],
            "external_copies": []
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_allsource-erase"))
        .args(["preview"])
        .arg(&manifest)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unfinished restore"), "{stderr}");
}

#[test]
fn repack_refuses_a_restoring_directory() {
    let dir = data_dir_with_marker();
    let output = Command::new(env!("CARGO_BIN_EXE_allsource-repack-archive"))
        .arg("inspect")
        .arg(dir.path().join("storage/acme/events.parquet"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unfinished restore"), "{stderr}");
}
