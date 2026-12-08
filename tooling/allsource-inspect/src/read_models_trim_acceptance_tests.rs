use super::*;
use allsource_core::{
    domain::entities::Event,
    store::{EventStore, EventStoreConfig, read_model::ModelCommit},
};
use serde_json::json;
use std::path::PathBuf;

const TENANT: &str = "acceptance";

/// Model `m` with a reset at the third of five commits, beside unrelated
/// events. Returns the tenant's archive files.
fn archive(root: &Path) -> Vec<PathBuf> {
    let store = EventStore::with_config(EventStoreConfig::with_persistence(root));
    for index in 0..4 {
        store
            .ingest(
                &Event::from_strings(
                    "synthetic.updated".into(),
                    format!("unrelated-{index}"),
                    TENANT.into(),
                    json!({"text": "x".repeat(1024)}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();
    }
    for revision in 0..5u64 {
        let head = store.tenant_feed(TENANT, None, 0).unwrap().head;
        store
            .commit_read_model(
                TENANT,
                "m",
                ModelCommit {
                    expected_revision: revision,
                    checkpoint: head,
                    ready: true,
                    reset: revision == 2,
                    prune: false,
                    changes: [(format!("k{revision}"), Some(json!({"v": "v".repeat(256)})))]
                        .into_iter()
                        .collect(),
                },
            )
            .unwrap();
    }
    store.flush_storage().unwrap();
    drop(store);
    let mut files = Vec::new();
    let mut stack = vec![root.join(TENANT)];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "parquet") {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn the_trimmed_copy_restores_every_model_unchanged_and_drops_the_candidates() {
    let root = tempfile::tempdir().unwrap();
    let files = archive(root.path());
    let before: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    let scratch = tempfile::tempdir().unwrap();
    let report = trim_acceptance(&Options {
        storage: root.path(),
        tenant: TENANT,
        scratch: scratch.path(),
    })
    .unwrap();

    let after: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    assert_eq!(before, after, "the source archive is never written");
    assert_eq!(report.pass.rows_removed, 2, "{report:?}");
    assert!(report.pass.refused.is_empty(), "{report:?}");
    assert_eq!(report.models.len(), 1);
    let model = &report.models[0];
    assert!(model.same_fold_state, "{model:?}");
    assert_eq!(model.revision_before, 5);
    assert_eq!(model.revision_after, 5);
    assert_eq!(model.digest_before, model.digest_after);
    assert!(report.candidate_tree_bytes > 0);
    assert_eq!(
        report.commit_tree_bytes_before - report.commit_tree_bytes_after,
        report.candidate_tree_bytes
    );
}

#[test]
fn a_scratch_that_already_holds_the_tenant_is_refused() {
    let root = tempfile::tempdir().unwrap();
    archive(root.path());
    let scratch = tempfile::tempdir().unwrap();
    std::fs::create_dir(scratch.path().join(TENANT)).unwrap();
    assert!(
        trim_acceptance(&Options {
            storage: root.path(),
            tenant: TENANT,
            scratch: scratch.path(),
        })
        .is_err()
    );
}

fn tree(root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

#[test]
fn a_scratch_inside_the_storage_is_refused_before_anything_is_written() {
    let root = tempfile::tempdir().unwrap();
    archive(root.path());
    let before = tree(root.path());
    for scratch in [
        root.path().join("scratch"),
        root.path().join(TENANT).join("scratch"),
    ] {
        assert!(
            trim_acceptance(&Options {
                storage: root.path(),
                tenant: TENANT,
                scratch: &scratch,
            })
            .is_err(),
            "{}",
            scratch.display()
        );
    }
    assert_eq!(tree(root.path()), before);
}

#[test]
fn a_storage_inside_the_scratch_is_refused_before_anything_is_written() {
    let scratch = tempfile::tempdir().unwrap();
    let storage = scratch.path().join("storage");
    archive(&storage);
    let before = tree(scratch.path());
    assert!(
        trim_acceptance(&Options {
            storage: &storage,
            tenant: TENANT,
            scratch: scratch.path(),
        })
        .is_err()
    );
    assert_eq!(tree(scratch.path()), before);
}
