use super::archived_read_model_commits;
use allsource_core::store::{EventStore, EventStoreConfig, read_model::ModelCommit};
use std::collections::BTreeMap;

#[test]
fn read_models_counts_commits_that_live_only_in_the_archive() {
    let directory = tempfile::tempdir().unwrap();
    {
        let store = EventStore::with_config(EventStoreConfig::with_persistence(
            directory.path().join("storage"),
        ));
        for revision in 0..3 {
            let checkpoint = store.tenant_feed("default", None, 0).unwrap().head;
            store
                .commit_read_model(
                    "default",
                    "board",
                    ModelCommit {
                        expected_revision: revision,
                        checkpoint,
                        ready: true,
                        reset: false,
                        prune: false,
                        changes: BTreeMap::from([(
                            format!("k/{revision}"),
                            Some(serde_json::json!(revision)),
                        )]),
                    },
                )
                .unwrap();
        }
        store.flush_storage().unwrap();
    }
    let commits = archived_read_model_commits(directory.path()).unwrap();
    assert_eq!(commits.len(), 3);
}
