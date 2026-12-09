use super::*;
use allsource_core::{
    domain::entities::Event,
    store::{EventStore, EventStoreConfig, read_model::ModelCommit},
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
                    prune: false,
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
    assert_eq!(
        holding.iter().map(|file| file.candidate_rows).sum::<u64>(),
        2
    );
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
    assert_eq!(
        report.index.unindexed[0].file,
        garbage.display().to_string()
    );
}

#[test]
fn the_rewrite_runs_on_the_scratch_copy_only() {
    let root = tempfile::tempdir().unwrap();
    let files = archive(root.path());
    let before: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    let scratch = tempfile::tempdir().unwrap();
    let report = run(root.path(), Some(scratch.path()));
    let after: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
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
    assert!(
        report.feed_scan_ms.is_some(),
        "{:?}",
        report.feed_scan_error
    );
}

#[test]
fn a_file_declaring_128_to_256_mib_with_candidates_is_reachable() {
    use allsource_core::{infrastructure::persistence::ParquetStorage, store::feed::MODEL_EVENT};
    let root = tempfile::tempdir().unwrap();
    let mut events = (0..136)
        .map(|index| {
            Event::from_strings(
                "synthetic.updated".into(),
                format!("unrelated-{index}"),
                TENANT.into(),
                json!({"text": "x".repeat(1024 * 1024)}),
                None,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    for (revision, reset) in [false, false, true, false].into_iter().enumerate() {
        let mut commit = Event::from_strings(
            MODEL_EVENT.into(),
            "read-model:m".into(),
            TENANT.into(),
            json!({"expected_revision": revision, "reset": reset,
                   "checkpoint": {"epoch": 1, "position": 0},
                   "ready": true, "changes": {}}),
            None,
        )
        .unwrap();
        commit.version = i64::try_from(revision).unwrap() + 1;
        events.push(commit);
    }
    ParquetStorage::new(root.path())
        .unwrap()
        .write_atomic_parquet(TENANT, "snapshot.check-trim-large", &events)
        .unwrap();

    let report = run(root.path(), None);
    let holding: Vec<&FileReport> = report
        .files
        .iter()
        .filter(|file| file.candidate_rows > 0)
        .collect();
    assert_eq!(holding.len(), 1);
    let declared = holding[0].declared_decoded_bytes;
    assert!(declared > 128 * 1024 * 1024 && declared <= 256 * 1024 * 1024);
    assert_eq!(holding[0].unreachable, None);
}

#[test]
fn a_scratch_overlapping_the_storage_is_refused_before_anything_is_written() {
    let root = tempfile::tempdir().unwrap();
    let files = archive(root.path());
    let before: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    let mut listing_before = Vec::new();
    collect(root.path(), &mut listing_before);
    for scratch in [
        root.path().join("scratch"),
        root.path().join(TENANT).join("scratch"),
    ] {
        let refused = check_trim(&Options {
            storage: root.path(),
            tenant: TENANT,
            scratch: Some(&scratch),
        });
        assert!(refused.is_err(), "{}", scratch.display());
        assert!(!scratch.exists(), "{}", scratch.display());
    }
    let outer = tempfile::tempdir().unwrap();
    let inner = outer.path().join("storage");
    archive(&inner);
    assert!(
        check_trim(&Options {
            storage: &inner,
            tenant: TENANT,
            scratch: Some(outer.path()),
        })
        .is_err()
    );
    assert!(!outer.path().join(TENANT).exists());
    let after: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    assert_eq!(before, after);
    let mut listing_after = Vec::new();
    collect(root.path(), &mut listing_after);
    assert_eq!(listing_before, listing_after);
}

/// Resident bytes now, unlike `ru_maxrss`, which only rises.
fn current_rss_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut info = unsafe { std::mem::zeroed::<libc::proc_taskinfo>() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&raw mut info).cast(),
                size,
            )
        };
        if written == size {
            info.pti_resident_size
        } else {
            0
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|statm| statm.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map_or(0, |pages| pages * 4096)
    }
}

/// Live bytes and their high-water mark, from the `cap` wrapper around the
/// test binary's allocator. RSS above them is freed memory the allocator kept.
fn phase(name: &str) {
    eprintln!(
        "{name:<40} rss peak {:>13} B  rss now {:>13} B  live {:>13} B  live peak {:>13} B",
        peak_rss_bytes(),
        current_rss_bytes(),
        crate::GLOBAL.allocated(),
        crate::GLOBAL.max_allocated()
    );
}

struct AfterRename;

impl Drop for AfterRename {
    fn drop(&mut self) {
        phase("  after rename");
    }
}

/// Prints peak and current RSS at each phase of a pass over the archive copy.
/// Diagnostic only: no assertion. Run alone, like the ceiling test.
#[test]
#[ignore = "needs ALLSOURCE_TRIM_ARCHIVE_COPY, the archive copy's storage root"]
fn the_trim_pass_memory_by_phase() {
    use allsource_core::infrastructure::persistence::{
        storage_trim::TrimLimits,
        storage_trim_pass::{PassOptions, TrimPassState, run_pass},
        storage_trim_record::RECORD_FILE_NAME,
    };
    use std::cell::Cell;
    phase("start");
    let source = PathBuf::from(
        std::env::var("ALLSOURCE_TRIM_ARCHIVE_COPY").expect("ALLSOURCE_TRIM_ARCHIVE_COPY"),
    );
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("storage");
    copy_tree(&source, &root).unwrap();
    phase("after copy_tree");

    let mut rewrite_order: Vec<PathBuf> = Vec::new();
    let mut tenants = Vec::new();
    for tenant in std::fs::read_dir(&root).unwrap() {
        let tenant = tenant.unwrap().path();
        if !tenant.is_dir() || tenant.file_name().is_some_and(|name| name == "__system") {
            continue;
        }
        let index = journal::index_tenant(
            &parquet_files(&tenant).unwrap(),
            Instant::now() + std::time::Duration::from_secs(240),
            &ArchiveReadLimits::maintenance_file(),
            &ArchiveReadLimits::maintenance_batch(),
        )
        .unwrap()
        .unwrap();
        for verdict in journal::verdicts(&index.entries) {
            if let Outcome::Trim { candidates, .. } = verdict.outcome {
                rewrite_order.extend(candidates.into_iter().map(|(file, _)| file.to_path_buf()));
            }
        }
        tenants.push(tenant);
    }
    rewrite_order.sort();
    rewrite_order.dedup();
    phase("after the test's index_tenant loop");

    let leader = || true;
    let options = |limits| PassOptions {
        deadline: Instant::now() + std::time::Duration::from_secs(240),
        is_leader: &leader,
        limits,
    };
    let index_only = run_pass(
        &root,
        &mut TrimPassState::default(),
        &options(TrimLimits {
            max_file_bytes: 0,
            ..TrimLimits::default()
        }),
        || (),
        |_| (),
    )
    .unwrap();
    assert_eq!(index_only.rows_removed, 0, "{index_only:?}");
    phase("after the pass's index (no rewrite)");
    for tenant in &tenants {
        let _ = std::fs::remove_file(tenant.join(RECORD_FILE_NAME));
    }

    let renamed = Cell::new(0usize);
    let report = run_pass(
        &root,
        &mut TrimPassState::default(),
        &options(TrimLimits::default()),
        || (),
        |_| {
            let position = renamed.get();
            renamed.set(position + 1);
            if let Some(file) = rewrite_order.get(position) {
                let report =
                    describe_file(file, std::fs::metadata(file).map_or(0, |m| m.len())).unwrap();
                eprintln!(
                    "file {position}: {} on disk {} B, declared decoded {} B",
                    file.file_name().unwrap().to_string_lossy(),
                    report.on_disk_bytes,
                    report.declared_decoded_bytes
                );
            }
            phase("  rewrite done, before rename");
            AfterRename
        },
    )
    .unwrap();
    phase("after the pass");
    eprintln!("{report:?}");
}

/// Peak RSS of this test's run on Longhand's archive copy under mimalloc, after
/// the index and after the pass, plus 25%; the plan's US-012 entry names the run.
const INDEX_PEAK_RSS: u64 = 261_140_480;
const REWRITE_PEAK_RSS: u64 = 278_609_920;

/// Run alone, `--ignored` with an exact filter, so no other test shares the
/// process maximum. The copy is a production archive and stays out of the repo.
#[test]
#[ignore = "needs ALLSOURCE_TRIM_ARCHIVE_COPY, the archive copy's storage root"]
fn the_trim_pass_stays_within_the_check_trim_peak_rss() {
    use allsource_core::infrastructure::persistence::{
        storage_trim::TrimLimits,
        storage_trim_pass::{PassOptions, TrimPassState, run_pass},
    };
    let source = PathBuf::from(
        std::env::var("ALLSOURCE_TRIM_ARCHIVE_COPY").expect("ALLSOURCE_TRIM_ARCHIVE_COPY"),
    );
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("storage");
    copy_tree(&source, &root).unwrap();
    for tenant in std::fs::read_dir(&root).unwrap() {
        let tenant = tenant.unwrap().path();
        if !tenant.is_dir() || tenant.file_name().is_some_and(|name| name == "__system") {
            continue;
        }
        journal::index_tenant(
            &parquet_files(&tenant).unwrap(),
            Instant::now() + std::time::Duration::from_secs(240),
            &ArchiveReadLimits::maintenance_file(),
            &ArchiveReadLimits::maintenance_batch(),
        )
        .unwrap()
        .unwrap();
    }
    let after_index = peak_rss_bytes();
    let leader = || true;
    let report = run_pass(
        &root,
        &mut TrimPassState::default(),
        &PassOptions {
            deadline: Instant::now() + std::time::Duration::from_secs(240),
            is_leader: &leader,
            limits: TrimLimits::default(),
        },
        || (),
        |_| (),
    )
    .unwrap();
    let after_pass = peak_rss_bytes();
    eprintln!("index peak {after_index} B, pass peak {after_pass} B, {report:?}");
    assert!(report.rows_removed > 0, "{report:?}");
    assert!(report.refused.is_empty(), "{report:?}");
    assert!(after_index <= INDEX_PEAK_RSS, "index peak {after_index} B");
    assert!(after_pass <= REWRITE_PEAK_RSS, "pass peak {after_pass} B");
}
