//! Egress admission after a restart whose WAL holds an entry out of file
//! order. On 2026-10-24 a Complete appended after a restart landed at the end
//! of the oldest segment, replayed before its Reserve, invalidated the account
//! and every later Reserve was refused for 12 hours.

use allsource_core::{
    domain::{
        entities::{Tenant, TenantQuotas, egress::*},
        repositories::TenantRepository,
        value_objects::TenantId,
    },
    infrastructure::{
        persistence::SystemMetadataStore, repositories::EventSourcedTenantRepository,
    },
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use tempfile::TempDir;

fn segments(wal_dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(wal_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "log"))
        .collect();
    files.sort();
    files
}

fn segment_name(index: u64) -> String {
    format!("wal-{index:016x}.log")
}

#[tokio::test]
async fn reserve_is_admitted_after_restart_with_misplaced_complete() {
    let directory = TempDir::new().unwrap();
    let system_dir = directory.path().join("system");
    let store = Arc::new(SystemMetadataStore::new(&system_dir).unwrap());
    let repo = EventSourcedTenantRepository::new(store);
    let tenant_id = TenantId::new("egress-restart".into()).unwrap();
    let mut tenant = Tenant::new(
        tenant_id.clone(),
        "Egress restart".into(),
        TenantQuotas::standard(),
    )
    .unwrap();
    tenant.update_metadata(json!({"subscription":{"tier":"indie","status":"active"}}));
    repo.create_initialized(tenant).await.unwrap();
    repo.mutate_egress(
        &tenant_id,
        EgressCommand::Configure {
            included_bytes: 8 * MAX_RESPONSE_BYTES,
        },
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();

    let operation = uuid::Uuid::new_v4().to_string();
    repo.mutate_egress(
        &tenant_id,
        EgressCommand::Reserve {
            id: operation.clone(),
        },
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    repo.mutate_egress(
        &tenant_id,
        EgressCommand::Complete {
            id: operation.clone(),
            bytes: 1024,
        },
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    drop(repo);

    // Move the Complete to the end of the oldest segment and the Reserve to
    // the newest, keeping every line (and its sequence and checksum) intact.
    let wal_dir = system_dir.join("wal");
    let files = segments(&wal_dir);
    let mut lines = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        lines.extend(
            text.lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string),
        );
        std::fs::remove_file(path).unwrap();
    }
    let position = |lines: &[String], op: &str| {
        lines
            .iter()
            .position(|l| l.contains(&operation) && l.contains(&format!("\"operation\":\"{op}\"")))
            .unwrap_or_else(|| panic!("no {op} entry in the system WAL"))
    };
    let complete = lines.remove(position(&lines, "complete"));
    let reserve = lines.remove(position(&lines, "reserve"));
    lines.push(complete);
    std::fs::write(wal_dir.join(segment_name(0)), lines.join("\n") + "\n").unwrap();
    std::fs::write(wal_dir.join(segment_name(1)), reserve + "\n").unwrap();

    let store = Arc::new(SystemMetadataStore::new(&system_dir).unwrap());
    let reopened = EventSourcedTenantRepository::new(store);
    let admitted = reopened
        .mutate_egress(
            &tenant_id,
            EgressCommand::Reserve {
                id: uuid::Uuid::new_v4().to_string(),
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        admitted.is_ok(),
        "Reserve after restart must be admitted, got {admitted:?}"
    );
    let snapshot = reopened.egress_snapshot(&tenant_id).await.unwrap().unwrap();
    assert_eq!(
        snapshot.used_bytes, 1024,
        "the Complete must replay after its Reserve"
    );
}
