//! Regression: a clean embedded session must leave nothing for the next open
//! to replay, and an open must drop archive files that repeat earlier ones.
//!
//! Up to 0.31.2 `EmbeddedCore::shutdown` flushed Parquet but kept the WAL, and
//! the next open replayed that WAL into Parquet again: every cleanly closed
//! session's batches were written twice under new names. A 468 MB desktop store
//! held 114 such copies, and boot read 727,752 events to keep 368,005.
//!
//! Run: cargo test --features embedded --test embedded_wal_retired

#[cfg(feature = "embedded")]
mod tests {
    use std::path::{Path, PathBuf};

    use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent};
    use serde_json::json;
    use tempfile::TempDir;

    fn archive_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.join("storage")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "parquet") {
                    out.push(path);
                }
            }
        }
        out.sort();
        out
    }

    async fn open(data_dir: &Path) -> EmbeddedCore {
        EmbeddedCore::open(Config::builder().data_dir(data_dir).build().unwrap())
            .await
            .expect("open")
    }

    async fn ingest(core: &EmbeddedCore, entity: &str, count: usize) {
        for n in 0..count {
            core.ingest(IngestEvent {
                entity_id: entity,
                event_type: "thing.happened",
                payload: json!({ "n": n }),
                metadata: None,
                tenant_id: None,
            })
            .await
            .expect("ingest");
        }
    }

    fn wal_bytes(root: &Path) -> u64 {
        std::fs::read_dir(root.join("wal"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
            .map(|entry| entry.metadata().map_or(0, |meta| meta.len()))
            .sum()
    }

    /// The copy removal at open would hide a replay from the archive listing,
    /// so the WAL itself is what proves nothing is left to replay.
    #[tokio::test]
    async fn a_clean_shutdown_leaves_the_wal_empty() {
        let tmp = TempDir::new().unwrap();
        let core = open(tmp.path()).await;
        ingest(&core, "e-1", 25).await;
        assert!(wal_bytes(tmp.path()) > 0, "ingest writes the WAL");

        core.shutdown().await.expect("shutdown");

        assert_eq!(
            wal_bytes(tmp.path()),
            0,
            "shutdown kept WAL entries the next open would replay into Parquet"
        );
    }

    #[tokio::test]
    async fn reopening_after_a_clean_shutdown_writes_no_archive_file() {
        let tmp = TempDir::new().unwrap();
        {
            let core = open(tmp.path()).await;
            ingest(&core, "e-1", 25).await;
            core.shutdown().await.expect("shutdown");
        }
        let after_session = archive_files(tmp.path());
        assert!(!after_session.is_empty(), "shutdown flushes to Parquet");

        for _ in 0..2 {
            let core = open(tmp.path()).await;
            assert_eq!(core.stats().total_events, 25);
            core.shutdown().await.expect("shutdown");
        }

        assert_eq!(
            archive_files(tmp.path()),
            after_session,
            "an open after a clean shutdown replayed the WAL into Parquet again"
        );
    }

    #[tokio::test]
    async fn open_removes_a_file_that_repeats_an_earlier_one() {
        let tmp = TempDir::new().unwrap();
        {
            let core = open(tmp.path()).await;
            ingest(&core, "e-1", 10).await;
            core.shutdown().await.expect("shutdown");
        }
        let original = archive_files(tmp.path())
            .into_iter()
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("events-"))
            })
            .expect("an events archive file");
        // A copy as 0.31.2 wrote it: same bytes, a later name in the same tree.
        let copy = original.with_file_name("events-99991231-235959999-copy.parquet");
        std::fs::copy(&original, &copy).unwrap();

        let core = open(tmp.path()).await;

        assert!(original.exists());
        assert!(
            !copy.exists(),
            "the repeated archive file survived the open"
        );
        assert_eq!(core.stats().total_events, 10);
    }
}
