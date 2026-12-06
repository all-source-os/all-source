//! The read-model trim's live-heap bound on a synthetic archive, in every
//! gate. The archive is built in a child process, so this process's peak is
//! the pass's alone.

use allsource_core::{
    infrastructure::persistence::{
        storage_trim::TrimLimits,
        storage_trim_pass::{PassOptions, TrimPassState, run_pass},
    },
    store::{EventStore, EventStoreConfig, read_model::ModelCommit},
};
use std::{collections::BTreeMap, path::Path, time::Duration};

#[global_allocator]
static GLOBAL: cap::Cap<mimalloc::MiMalloc> = cap::Cap::new(mimalloc::MiMalloc, usize::MAX);

const FILES: u64 = 10;
const COMMITS_PER_FILE: u64 = 200;
const PAYLOAD_BYTES: usize = 4096;
const ARCHIVE_DIR: &str = "TRIM_CEILING_ARCHIVE_DIR";

/// Commit payload text across the archive.
const ARCHIVE_TEXT_BYTES: u64 = FILES * COMMITS_PER_FILE * PAYLOAD_BYTES as u64;

fn build(dir: &Path) {
    let store = EventStore::with_config(EventStoreConfig::with_persistence(dir));
    let reset = (FILES - 1) * COMMITS_PER_FILE;
    for revision in 0..FILES * COMMITS_PER_FILE {
        let checkpoint = store.tenant_feed("tenant", None, 0).unwrap().head;
        let text: String = (0..PAYLOAD_BYTES)
            .map(|index| char::from(b'a' + ((index as u64 * 7 + revision) % 26) as u8))
            .collect();
        store
            .commit_read_model(
                "tenant",
                "board",
                ModelCommit {
                    expected_revision: revision,
                    checkpoint,
                    ready: true,
                    reset: revision == reset,
                    prune: false,
                    changes: BTreeMap::from([(
                        format!("k/{}", revision % 50),
                        Some(serde_json::json!(text)),
                    )]),
                },
            )
            .unwrap();
        if (revision + 1) % COMMITS_PER_FILE == 0 {
            store.flush_storage().unwrap();
        }
    }
}

/// The child half: builds the archive when the parent asks for it.
#[test]
#[ignore = "run by the_trim_pass_holds_less_than_half_the_archive_text in a child process"]
fn build_the_ceiling_archive() {
    let dir = std::env::var(ARCHIVE_DIR).expect(ARCHIVE_DIR);
    build(Path::new(&dir));
}

#[test]
fn the_trim_pass_holds_less_than_half_the_archive_text() {
    let dir = tempfile::tempdir().unwrap();
    let built = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "build_the_ceiling_archive"])
        .env(ARCHIVE_DIR, dir.path())
        .status()
        .unwrap();
    assert!(built.success(), "the child failed to build the archive");

    let before = GLOBAL.allocated();
    let leader = || true;
    let report = run_pass(
        dir.path(),
        &mut TrimPassState::default(),
        &PassOptions {
            deadline: std::time::Instant::now() + Duration::from_secs(240),
            is_leader: &leader,
            limits: TrimLimits::default(),
        },
        || (),
        |_| (),
    )
    .unwrap();
    let peak = GLOBAL.max_allocated() - before;

    assert_eq!(report.files_rewritten, FILES - 1, "{report:?}");
    assert!(report.refused.is_empty(), "{report:?}");
    assert!(
        (peak as u64) < ARCHIVE_TEXT_BYTES / 2,
        "live heap peak {peak} B, archive text {ARCHIVE_TEXT_BYTES} B"
    );
}
