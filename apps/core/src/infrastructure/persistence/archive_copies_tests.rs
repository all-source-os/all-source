use super::*;

fn write(root: &Path, relative: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn a_later_identical_file_is_removed_and_the_earliest_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = write(
        root,
        "default/2026-09/events-20260928-234839544-a.parquet",
        b"batch one",
    );
    let copy = write(
        root,
        "default/2026-10/events-20261001-113005285-b.parquet",
        b"batch one",
    );
    let later_copy = write(
        root,
        "default/2026-10/events-20261007-140629339-c.parquet",
        b"batch one",
    );

    assert_eq!(remove_identical_archive_copies(root).unwrap(), 2);
    assert!(original.exists());
    assert!(!copy.exists());
    assert!(!later_copy.exists());
}

#[test]
fn files_of_equal_size_but_different_bytes_all_stay() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = write(
        root,
        "default/2026-12/events-20261212-181253492-a.parquet",
        b"batch AAA",
    );
    let b = write(
        root,
        "default/2026-12/events-20261212-181518285-b.parquet",
        b"batch BBB",
    );

    assert_eq!(remove_identical_archive_copies(root).unwrap(), 0);
    assert!(a.exists() && b.exists());
}

#[test]
fn only_events_archives_are_compared() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let snapshot = write(root, "default/snapshot-1.parquet", b"same bytes");
    let events = write(
        root,
        "default/events-20260101-000000000-a.parquet",
        b"same bytes",
    );
    let manifest = write(root, "default/_version_manifest.json", b"same bytes");

    assert_eq!(remove_identical_archive_copies(root).unwrap(), 0);
    assert!(snapshot.exists() && events.exists() && manifest.exists());
}

#[test]
fn copies_larger_than_one_compare_chunk_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut bytes = vec![7u8; 200 * 1024];
    let original = write(root, "default/events-20260720-124018694-a.parquet", &bytes);
    let copy = write(root, "default/events-20260720-124822062-b.parquet", &bytes);
    bytes[150 * 1024] = 8;
    let differs_late = write(root, "default/events-20260720-124900000-c.parquet", &bytes);

    assert_eq!(remove_identical_archive_copies(root).unwrap(), 1);
    assert!(original.exists());
    assert!(!copy.exists());
    assert!(differs_late.exists());
}

#[test]
fn a_missing_storage_directory_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        remove_identical_archive_copies(&dir.path().join("storage")).unwrap(),
        0
    );
}

#[test]
fn identical_files_of_different_tenants_all_stay() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = write(
        root,
        "tenant-a/2026-12/events-20261201-000000000-a.parquet",
        b"same rows",
    );
    let b = write(
        root,
        "tenant-b/2026-12/events-20261202-000000000-b.parquet",
        b"same rows",
    );

    assert_eq!(remove_identical_archive_copies(root).unwrap(), 0);
    assert!(a.exists() && b.exists());
}

#[test]
fn a_manifest_covering_a_removed_copy_covers_the_original_instead() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let tenant = root.join("default");
    write(
        root,
        "default/2026-09/events-20260928-000000000-a.parquet",
        b"batch",
    );
    write(
        root,
        "default/2026-10/events-20261001-000000000-b.parquet",
        b"batch",
    );
    let mut manifest = VersionManifest::default();
    manifest.observe("entity-1", 3);
    manifest
        .covered
        .insert("2026-10/events-20261001-000000000-b.parquet".into());
    manifest.store(&tenant).unwrap();

    assert_eq!(remove_identical_archive_copies(root).unwrap(), 1);

    let manifest = VersionManifest::load(&tenant).unwrap();
    assert_eq!(
        manifest.covered.iter().cloned().collect::<Vec<_>>(),
        vec!["2026-09/events-20260928-000000000-a.parquet".to_string()]
    );
    assert_eq!(manifest.version_of("entity-1"), Some(3));
}
