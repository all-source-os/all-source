use super::*;
use std::os::unix::fs::MetadataExt;

fn id() -> BackupId {
    BackupId::parse("20261217T030000Z").unwrap()
}

fn write(root: &Path, path: &str, body: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, body).unwrap();
}

#[test]
fn classify_follows_writer_behaviour() {
    assert_eq!(
        classify("wal/wal-0000000000000001.log"),
        Some(Class::AppendOnly)
    );
    assert_eq!(
        classify("__system/wal/wal-0000000000000001.log"),
        Some(Class::AppendOnly)
    );
    assert_eq!(
        classify("storage/_compaction_state.json"),
        Some(Class::InPlace)
    );
    for linked in [
        "storage/acme/events-1.parquet",
        "storage/acme/events-1.parquet.original.abc",
        "storage/acme/events-1.parquet.rolled-back",
        "storage/acme/events-1.parquet.corrupt-20261217",
        "storage/acme/_version_manifest.json",
        "__system/checkpoint/checkpoint-0000000000000009.json",
        "wal/quarantine/wal-0000000000000003.log",
        "something-new.bin",
    ] {
        assert_eq!(classify(linked), Some(Class::Linked), "{linked}");
    }
    for excluded in [
        "backup-staging",
        "backup-staging/20261217T030000Z/x",
        "lost+found/x",
        "wal/feed-log/acme.feed",
        "storage/acme/x.parquet.tmp",
        "storage/.archive-mutation.lock",
    ] {
        assert_eq!(classify(excluded), None, "{excluded}");
    }
}

#[test]
fn stage_links_everything_but_the_in_place_file_and_skips_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    write(data, "storage/acme/events-1.parquet", "parquet");
    write(
        data,
        "storage/acme/events-1.parquet.original.abc",
        "original",
    );
    write(data, "storage/_compaction_state.json", "{\"sweep\":1}");
    write(data, "wal/wal-0000000000000001.log", "entry\n");
    write(data, "wal/feed-log/acme.feed", "feed");
    write(data, "storage/acme/half.parquet.tmp", "tmp");
    write(data, "lost+found/orphan", "x");
    write(data, "__system/wal/wal-0000000000000001.log", "sys\n");
    write(data, "unknown.bin", "u");

    let staged = stage_files(data, id()).unwrap();
    let paths: Vec<&str> = staged.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "__system/wal/wal-0000000000000001.log",
            "storage/_compaction_state.json",
            "storage/acme/events-1.parquet",
            "storage/acme/events-1.parquet.original.abc",
            "unknown.bin",
            "wal/wal-0000000000000001.log",
        ]
    );
    for file in &staged.files {
        let live = fs::metadata(data.join(&file.path)).unwrap();
        if file.class == Class::InPlace {
            assert_ne!(live.ino(), file.ino, "in-place file must be a copy");
        } else {
            assert_eq!(live.ino(), file.ino, "{} must be a hard link", file.path);
        }
    }
}

#[test]
fn rewriting_the_in_place_file_after_staging_leaves_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    write(data, "storage/_compaction_state.json", "before");
    let staged = stage_files(data, id()).unwrap();
    fs::write(data.join("storage/_compaction_state.json"), "after!!").unwrap();
    assert_eq!(
        fs::read_to_string(&staged.files[0].staged).unwrap(),
        "before"
    );
}

#[test]
fn a_second_stage_with_the_same_id_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "storage/a.parquet", "x");
    stage_files(dir.path(), id()).unwrap();
    let failure = stage_files(dir.path(), id()).unwrap_err();
    assert_eq!(failure.stage, Stage::Freeze);
}

#[test]
fn oversized_in_place_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let full = dir.path().join("storage/_compaction_state.json");
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    File::create(&full)
        .unwrap()
        .set_len(MAX_IN_PLACE_BYTES + 1)
        .unwrap();
    assert_eq!(
        stage_files(dir.path(), id()).unwrap_err().stage,
        Stage::Freeze
    );
}

#[test]
fn remove_staging_deletes_only_the_staging_root() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "storage/a.parquet", "x");
    stage_files(dir.path(), id()).unwrap();
    remove_staging(dir.path()).unwrap();
    assert!(!dir.path().join(STAGING_DIR).exists());
    assert!(dir.path().join("storage/a.parquet").exists());
    remove_staging(dir.path()).unwrap();
}

#[test]
fn remove_staging_refuses_a_root_that_resolves_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write(elsewhere.path(), "keep", "x");
    std::os::unix::fs::symlink(elsewhere.path(), dir.path().join(STAGING_DIR)).unwrap();
    assert!(remove_staging(dir.path()).is_err());
    assert!(elsewhere.path().join("keep").exists());
}

use std::fs::File;
