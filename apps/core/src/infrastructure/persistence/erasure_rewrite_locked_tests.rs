use super::*;
use crate::infrastructure::persistence::{
    archive_repack::{try_archive_directory_guard, try_archive_mutation_guard},
    storage_model_journal::{Fingerprint, fingerprint},
};
use std::{
    io::Write as _,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

/// The mutation guard is process-wide, so tests that take it run one at a time.
static SERIAL: parking_lot::Mutex<()> = parking_lot::const_mutex(());

fn source() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let canonical = directory.path().canonicalize().unwrap();
    let path = canonical.join("events.parquet");
    fs::write(&path, b"original bytes").unwrap();
    (directory, path)
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(3)
}

fn copy_and_remove_one(source: &mut File, output: &mut File) -> Result<ErasureReport> {
    std::io::copy(source, output).map_err(io_error)?;
    output.write_all(b" rewritten").map_err(io_error)?;
    Ok(ErasureReport {
        examined: 1,
        removed: 1,
        redacted: 0,
    })
}

fn locked_rewrite(
    path: &Path,
    options: RewriteOptions<'_>,
    on_rename: impl FnOnce() -> Box<dyn std::any::Any>,
) -> Result<ErasureReport> {
    let _mutation = try_archive_mutation_guard().expect("guard free");
    let _directory = try_archive_directory_guard(path.parent().unwrap())
        .unwrap()
        .expect("directory free");
    rewrite_locked(
        path,
        MAX_FILE_BYTES,
        soon(),
        options,
        on_rename,
        copy_and_remove_one,
    )
}

#[test]
fn rewrite_locked_runs_under_guards_its_caller_holds() {
    let _serial = SERIAL.lock();
    let (_directory, path) = source();
    let started = Instant::now();
    locked_rewrite(&path, RewriteOptions::default(), || Box::new(())).unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(fs::read(&path).unwrap(), b"original bytes rewritten");
}

#[test]
fn rewrite_locked_refuses_a_file_that_is_not_the_one_expected() {
    let _serial = SERIAL.lock();
    let (_directory, path) = source();
    let mut expected = fingerprint(&path).unwrap();
    expected.len += 1;
    let result = locked_rewrite(
        &path,
        RewriteOptions {
            expected: Some(&expected),
            keep_mode: true,
        },
        || Box::new(()),
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"original bytes");
}

#[cfg(unix)]
#[test]
fn rewrite_locked_can_keep_the_source_mode() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock();
    let (_directory, path) = source();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let expected: Fingerprint = fingerprint(&path).unwrap();
    locked_rewrite(
        &path,
        RewriteOptions {
            expected: Some(&expected),
            keep_mode: true,
        },
        || Box::new(()),
    )
    .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
}

#[cfg(unix)]
#[test]
fn offline_rewrite_still_writes_owner_only_files() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock();
    let (_directory, path) = source();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    rewrite(&path, MAX_FILE_BYTES, soon(), copy_and_remove_one).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn the_rename_guard_spans_the_rename() {
    let _serial = SERIAL.lock();
    let (_directory, path) = source();
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    struct SeesNewFile(PathBuf);
    impl Drop for SeesNewFile {
        fn drop(&mut self) {
            assert_eq!(fs::read(&self.0).unwrap(), b"original bytes rewritten");
        }
    }
    let watched = path.clone();
    locked_rewrite(&path, RewriteOptions::default(), move || {
        CALLS.fetch_add(1, Ordering::SeqCst);
        assert_eq!(fs::read(&watched).unwrap(), b"original bytes");
        Box::new(SeesNewFile(watched))
    })
    .unwrap();
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn nothing_removed_neither_renames_nor_calls_the_rename_guard() {
    let _serial = SERIAL.lock();
    let (_directory, path) = source();
    let _mutation = try_archive_mutation_guard().unwrap();
    let _lock = try_archive_directory_guard(path.parent().unwrap())
        .unwrap()
        .unwrap();
    let called = std::cell::Cell::new(false);
    rewrite_locked(
        &path,
        MAX_FILE_BYTES,
        soon(),
        RewriteOptions::default(),
        || called.set(true),
        |_, _| Ok(ErasureReport::default()),
    )
    .unwrap();
    assert!(!called.get());
    assert_eq!(fs::read(&path).unwrap(), b"original bytes");
}

#[test]
fn the_mutation_guard_try_does_not_wait() {
    let _serial = SERIAL.lock();
    let held = try_archive_mutation_guard().unwrap();
    let started = Instant::now();
    let other = std::thread::spawn(|| try_archive_mutation_guard().is_none())
        .join()
        .unwrap();
    assert!(other);
    assert!(started.elapsed() < Duration::from_millis(500));
    drop(held);
}

#[test]
fn the_directory_guard_try_makes_one_attempt() {
    let (_directory, path) = source();
    let parent = path.parent().unwrap();
    let held = archive_directory_guard(parent).unwrap();
    let started = Instant::now();
    assert!(try_archive_directory_guard(parent).unwrap().is_none());
    assert!(started.elapsed() < Duration::from_millis(500));
    drop(held);
    assert!(try_archive_directory_guard(parent).unwrap().is_some());
}
