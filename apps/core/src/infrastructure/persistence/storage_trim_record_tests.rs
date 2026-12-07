use super::*;
use crate::infrastructure::persistence::{
    archive_repack::{
        MUTATION_GUARD_TESTS as SERIAL, archive_directory_guard, mutation_guard_for_test,
    },
    storage_model_journal::fingerprint,
    version_manifest::VersionManifest,
};
use std::fs;

fn print(len: u64) -> Fingerprint {
    Fingerprint {
        len,
        mtime: None,
        inode: 7,
        dev: 1,
    }
}

fn record() -> TrimRecord {
    TrimRecord {
        files: "abc".into(),
        unindexed: vec![UnindexedFile {
            path: "2026-12/big.parquet".into(),
            fingerprint: Some(print(9)),
            reason: UnindexedReason::IndexSize,
        }],
        entities: BTreeMap::from([
            (
                "read-model:a".to_owned(),
                EntityRecord {
                    max_version: 4,
                    floor: Some(Floor {
                        version: 3,
                        id: Uuid::from_u128(3),
                    }),
                    complete: true,
                    unreachable: vec![],
                    refused: None,
                },
            ),
            (
                "read-model:b".to_owned(),
                EntityRecord {
                    max_version: 2,
                    floor: None,
                    complete: false,
                    unreachable: vec![],
                    refused: Some(Refusal::VersionMismatch),
                },
            ),
        ]),
    }
}

#[test]
fn a_record_round_trips() {
    let directory = tempfile::tempdir().unwrap();
    write_record(directory.path(), &record()).unwrap();
    assert_eq!(read_record(directory.path()), Some(record()));
}

#[test]
fn an_unparseable_or_missing_record_reads_as_absent() {
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(read_record(directory.path()), None);
    fs::write(directory.path().join(RECORD_FILE_NAME), b"{not json").unwrap();
    assert_eq!(read_record(directory.path()), None);
}

#[derive(Default)]
struct Recorder(Vec<String>);

impl RecordWrite for Recorder {
    fn write_temporary(&mut self, path: &Path, _: &[u8]) -> io::Result<()> {
        self.0.push(format!(
            "write {}",
            path.file_name().unwrap().to_string_lossy()
        ));
        Ok(())
    }
    fn sync_temporary(&mut self, _: &Path) -> io::Result<()> {
        self.0.push("sync temporary".into());
        Ok(())
    }
    fn rename(&mut self, _: &Path, to: &Path) -> io::Result<()> {
        self.0.push(format!(
            "rename to {}",
            to.file_name().unwrap().to_string_lossy()
        ));
        Ok(())
    }
    fn sync_directory(&mut self, _: &Path) -> io::Result<()> {
        self.0.push("sync directory".into());
        Ok(())
    }
}

#[test]
fn the_write_syncs_the_file_then_renames_then_syncs_the_directory() {
    let mut recorder = Recorder::default();
    write_record_with(&mut recorder, Path::new("/tenant"), &record()).unwrap();
    assert_eq!(recorder.0.len(), 4, "{:?}", recorder.0);
    let temporary = recorder.0[0].strip_prefix("write ").unwrap();
    let id = temporary
        .strip_prefix(&format!("{RECORD_FILE_NAME}."))
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .unwrap();
    assert!(Uuid::parse_str(id).is_ok(), "{temporary}");
    assert_eq!(
        &recorder.0[1..],
        [
            "sync temporary".to_owned(),
            format!("rename to {RECORD_FILE_NAME}"),
            "sync directory".to_owned(),
        ]
    );
}

#[test]
fn the_digest_ignores_listing_order_and_sees_any_fingerprint_change() {
    let a = (PathBuf::from("x/a.parquet"), print(1));
    let b = (PathBuf::from("x/b.parquet"), print(2));
    assert_eq!(
        files_digest(&[a.clone(), b.clone()]),
        files_digest(&[b.clone(), a.clone()])
    );
    let mut changed = b.clone();
    changed.1.inode += 1;
    assert_ne!(files_digest(&[a.clone(), b]), files_digest(&[a, changed]));
}

#[test]
fn a_settled_unchanged_tenant_is_skipped() {
    let record = record();
    assert!(skip_tenant(&record, "abc"));
    assert!(!skip_tenant(&record, "other"));
    let mut unsettled = record.clone();
    unsettled.entities.get_mut("read-model:a").unwrap().complete = false;
    assert!(!skip_tenant(&unsettled, "abc"));
}

#[test]
fn a_hard_linked_file_that_lost_its_link_ends_the_skip() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("x.parquet");
    fs::write(&file, b"x").unwrap();
    let link = directory.path().join("y.parquet");
    fs::hard_link(&file, &link).unwrap();
    let mut record = record();
    record
        .entities
        .get_mut("read-model:a")
        .unwrap()
        .unreachable
        .push(UnreachableFile {
            path: file.clone(),
            fingerprint: fingerprint(&file).unwrap(),
            reason: Unreachable::HardLink,
        });
    assert!(skip_tenant(&record, "abc"));
    fs::remove_file(&link).unwrap();
    assert!(!skip_tenant(&record, "abc"));
}

#[test]
fn only_a_manifest_without_models_proves_a_tenant_holds_none() {
    let directory = tempfile::tempdir().unwrap();
    assert!(
        !holds_no_model(directory.path()),
        "no manifest proves nothing"
    );
    let mut manifest = VersionManifest::default();
    manifest.observe("order-1", 1);
    manifest.store(directory.path()).unwrap();
    assert!(holds_no_model(directory.path()));
    manifest.observe("read-model:a", 1);
    manifest.store(directory.path()).unwrap();
    assert!(!holds_no_model(directory.path()));
}

#[test]
fn only_exactly_named_temporaries_are_removed() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let tenant = directory.path();
    let partition = tenant.join("2026-12");
    fs::create_dir(&partition).unwrap();
    let id = Uuid::new_v4();
    let erasure = partition.join(format!(".erasure-{id}.pending"));
    let meta = partition.join(format!(".erasure-meta-{id}.pending"));
    let foreign = partition.join(".erasure-not-a-uuid.pending");
    let archive = partition.join("events.parquet");
    let record_temporary = tenant.join(format!("{RECORD_FILE_NAME}.{id}.tmp"));
    let record = tenant.join(RECORD_FILE_NAME);
    for path in [
        &erasure,
        &meta,
        &foreign,
        &archive,
        &record_temporary,
        &record,
    ] {
        fs::write(path, b"x").unwrap();
    }
    let mutation = mutation_guard_for_test();
    let cleanup = remove_stale_temporaries(&mutation, tenant).unwrap();
    assert!(!cleanup.busy);
    let mut removed = cleanup.removed;
    removed.sort();
    let mut expected = vec![erasure.clone(), record_temporary.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    for kept in [&meta, &foreign, &archive, &record] {
        assert!(kept.exists(), "{}", kept.display());
    }
}

#[test]
fn a_partition_whose_directory_guard_is_held_keeps_its_temporary() {
    let _serial = SERIAL.lock();
    let directory = tempfile::tempdir().unwrap();
    let tenant = directory.path();
    let partition = tenant.join("2026-12");
    fs::create_dir(&partition).unwrap();
    let pending = partition.join(format!(".erasure-{}.pending", Uuid::new_v4()));
    fs::write(&pending, b"in use by another rewrite").unwrap();
    let held_elsewhere = archive_directory_guard(&partition).unwrap();
    let mutation = mutation_guard_for_test();
    let cleanup = remove_stale_temporaries(&mutation, tenant).unwrap();
    assert!(cleanup.busy);
    assert!(cleanup.removed.is_empty());
    assert!(pending.exists());
    drop(held_elsewhere);
}

#[cfg(unix)]
#[test]
fn cleanup_follows_no_symlink_out_of_the_tenant() {
    let _serial = SERIAL.lock();
    let tenant = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let outside_pending = outside.path().join(format!(".erasure-{id}.pending"));
    let outside_record = outside.path().join("record.tmp");
    fs::write(&outside_pending, b"not the trim's").unwrap();
    fs::write(&outside_record, b"not the trim's").unwrap();
    std::os::unix::fs::symlink(outside.path(), tenant.path().join("2026-12")).unwrap();
    std::os::unix::fs::symlink(
        &outside_record,
        tenant.path().join(format!("{RECORD_FILE_NAME}.{id}.tmp")),
    )
    .unwrap();

    let mutation = mutation_guard_for_test();
    let cleanup = remove_stale_temporaries(&mutation, tenant.path()).unwrap();
    assert!(cleanup.removed.is_empty(), "{:?}", cleanup.removed);
    assert!(outside_pending.exists());
    assert!(outside_record.exists());
    assert!(!outside.path().join(".archive-mutation.lock").exists());
}
