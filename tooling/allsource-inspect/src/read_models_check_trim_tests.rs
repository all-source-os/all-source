use super::*;
use allsource_core::{
    domain::entities::Event,
    store::{
        EventStore, EventStoreConfig,
        read_model::ModelCommit,
    },
};
use serde_json::json;

const TENANT: &str = "check-trim";

/// Writes model `m` with a reset at the third of four commits, plus unrelated
/// events, and flushes. Returns the tenant's archive files.
fn archive(root: &Path) -> Vec<PathBuf> {
    let store = EventStore::with_config(EventStoreConfig::with_persistence(root));
    for index in 0..10 {
        store
            .ingest(
                &Event::from_strings(
                    "synthetic.updated".into(),
                    format!("unrelated-{index}"),
                    TENANT.into(),
                    json!({"text": "x".repeat(4096)}),
                    None,
                )
                .unwrap(),
            )
            .unwrap();
    }
    for (revision, reset) in [false, false, true, false].into_iter().enumerate() {
        let head = store.tenant_feed(TENANT, None, 0).unwrap().head;
        store
            .commit_read_model(
                TENANT,
                "m",
                ModelCommit {
                    expected_revision: revision as u64,
                    checkpoint: head,
                    ready: true,
                    reset,
                    changes: [(format!("k{revision}"), Some(json!("v".repeat(512))))]
                        .into_iter()
                        .collect(),
                },
            )
            .unwrap();
    }
    store.flush_storage().unwrap();
    drop(store);
    let mut files = Vec::new();
    collect(&root.join(TENANT), &mut files);
    assert!(!files.is_empty());
    files
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "parquet") {
            files.push(path);
        }
    }
}

fn run(root: &Path, scratch: Option<&Path>) -> Report {
    check_trim(&Options {
        storage: root,
        tenant: TENANT,
        scratch,
    })
    .unwrap()
}

#[test]
fn a_model_with_a_reset_reports_its_candidates_and_equal_folds() {
    let root = tempfile::tempdir().unwrap();
    archive(root.path());
    let report = run(root.path(), None);
    assert_eq!(report.models.len(), 1);
    let model = &report.models[0];
    assert_eq!(model.verdict, "trim");
    assert_eq!(model.floor_version, Some(3));
    assert_eq!(model.folds_equal, Some(true));
    assert_eq!(model.candidate_commits, 2);
    assert!(model.candidate_bytes > 0);
    assert!(model.candidate_tree_bytes > 0);
    assert_eq!(model.reachable_candidate_bytes, model.candidate_bytes);
    assert!(model.unreachable_bytes_by_reason.is_empty());
    assert_eq!(report.index.commits, 4);
    let holding: Vec<&FileReport> = report
        .files
        .iter()
        .filter(|file| file.candidate_rows > 0)
        .collect();
    assert_eq!(holding.iter().map(|file| file.candidate_rows).sum::<u64>(), 2);
    assert!(holding.iter().all(|file| file.unreachable.is_none()));
    assert!(report.steady_state_index.is_none());
}

#[test]
fn an_unreadable_file_is_reported_unindexed() {
    let root = tempfile::tempdir().unwrap();
    let files = archive(root.path());
    let garbage = files[0].with_file_name("garbage.parquet");
    std::fs::write(&garbage, b"not parquet").unwrap();
    let report = run(root.path(), None);
    assert_eq!(report.index.unindexed.len(), 1);
    assert_eq!(report.index.unindexed[0].reason, "unreadable");
    assert_eq!(report.index.unindexed[0].file, garbage.display().to_string());
}

#[test]
fn the_rewrite_runs_on_the_scratch_copy_only() {
    let root = tempfile::tempdir().unwrap();
    let files = archive(root.path());
    let before: Vec<Vec<u8>> = files.iter().map(|file| std::fs::read(file).unwrap()).collect();
    let scratch = tempfile::tempdir().unwrap();
    let report = run(root.path(), Some(scratch.path()));
    let after: Vec<Vec<u8>> = files.iter().map(|file| std::fs::read(file).unwrap()).collect();
    assert_eq!(before, after);
    let steady = report.steady_state_index.as_ref().unwrap();
    assert_eq!(steady.commits, 2);
    assert!(
        report
            .files
            .iter()
            .filter(|file| file.candidate_rows > 0)
            .all(|file| file.rewrite_ms.is_some())
    );
    assert!(report.rewrite_peak_rss_bytes.is_some());
    assert!(report.feed_scan_ms.is_some(), "{:?}", report.feed_scan_error);
}
