use super::*;
use crate::infrastructure::persistence::offsite_backup::{
    manifest::BackupId,
    stage::{remove_staging, stage_files},
    upload::{Limits, upload},
};
use chrono::TimeZone;

const KEY_HEX: &str = "0707070707070707070707070707070707070707070707070707070707070707";
const ID: &str = "20261217T030000Z";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 17, 4, 0, 0).unwrap()
}

fn target(dir: &Path) -> BackupTarget {
    let url = format!("file://{}", dir.display());
    BackupTarget::from_lookup(|name| match name {
        "ALLSOURCE_BACKUP_URL" => Some(url.clone()),
        "ALLSOURCE_BACKUP_SIGNING_KEY" => Some(KEY_HEX.into()),
        _ => None,
    })
    .unwrap()
    .unwrap()
}

fn write(root: &Path, path: &str, body: &[u8]) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, body).unwrap();
}

/// A data directory with one file of each class, backed up to a file target.
async fn backed_up() -> (tempfile::TempDir, tempfile::TempDir, BackupTarget) {
    let data = tempfile::tempdir().unwrap();
    let bucket = tempfile::tempdir().unwrap();
    write(
        data.path(),
        "storage/acme/events-1.parquet",
        b"parquet bytes",
    );
    write(
        data.path(),
        "storage/acme/big.parquet",
        &vec![42u8; super::super::upload::PART_BYTES + 1024],
    );
    write(data.path(), "storage/_compaction_state.json", b"{}");
    write(data.path(), "wal/wal-0000000000000001.log", b"entry one\n");
    write(
        data.path(),
        "__system/wal/wal-0000000000000001.log",
        b"sys\n",
    );
    let target = target(bucket.path());
    let staged = stage_files(data.path(), BackupId::parse(ID).unwrap()).unwrap();
    // Appends after the freeze are not part of the backup.
    fs::OpenOptions::new()
        .append(true)
        .open(data.path().join("wal/wal-0000000000000001.log"))
        .unwrap()
        .write_all(b"after freeze\n")
        .unwrap();
    let limits = Limits {
        deadline: Instant::now() + Duration::from_secs(60),
        min_free_bytes: 0,
    };
    upload(&target, data.path(), &staged, 1, &limits)
        .await
        .unwrap();
    remove_staging(data.path()).unwrap();
    (data, bucket, target)
}

#[tokio::test]
async fn restore_reproduces_freeze_time_bytes() {
    let (data, _bucket, target) = backed_up().await;
    let out = tempfile::tempdir().unwrap();
    let report = restore(&target, ID, out.path(), &RestoreOptions::default(), now())
        .await
        .unwrap();
    assert_eq!(report.files, 5);
    for path in [
        "storage/acme/events-1.parquet",
        "storage/acme/big.parquet",
        "storage/_compaction_state.json",
        "__system/wal/wal-0000000000000001.log",
    ] {
        assert_eq!(
            fs::read(out.path().join(path)).unwrap(),
            fs::read(data.path().join(path)).unwrap(),
            "{path}"
        );
    }
    assert_eq!(
        fs::read(out.path().join("wal/wal-0000000000000001.log")).unwrap(),
        b"entry one\n"
    );
    assert!(!out.path().join(RESTORE_MARKER).exists());
    let (listed, rejected) = list(&target, now()).await.unwrap();
    assert_eq!((listed.len(), rejected), (1, 0));
    verify(&target, ID, now()).await.unwrap();
}

#[tokio::test]
async fn upload_refuses_a_non_empty_prefix() {
    let (data, _bucket, target) = backed_up().await;
    let staged = stage_files(data.path(), BackupId::parse(ID).unwrap()).unwrap();
    let limits = Limits {
        deadline: Instant::now() + Duration::from_secs(60),
        min_free_bytes: 0,
    };
    let failure = upload(&target, data.path(), &staged, 1, &limits)
        .await
        .unwrap_err();
    assert_eq!(failure.stage, super::super::Stage::Upload);
}

#[tokio::test]
async fn a_linked_file_rewritten_after_the_freeze_fails_the_upload() {
    let data = tempfile::tempdir().unwrap();
    let bucket = tempfile::tempdir().unwrap();
    write(
        data.path(),
        "storage/acme/events-1.parquet",
        b"parquet bytes",
    );
    let staged = stage_files(data.path(), BackupId::parse(ID).unwrap()).unwrap();
    // A hard link shares the inode, so an in-place rewrite reaches the staged copy.
    std::thread::sleep(Duration::from_millis(20));
    fs::write(
        data.path().join("storage/acme/events-1.parquet"),
        b"rewritten in place",
    )
    .unwrap();
    let limits = Limits {
        deadline: Instant::now() + Duration::from_secs(60),
        min_free_bytes: 0,
    };
    let failure = upload(&target(bucket.path()), data.path(), &staged, 1, &limits)
        .await
        .unwrap_err();
    assert_eq!(failure.stage, super::super::Stage::Changed);
    assert!(
        list(&target(bucket.path()), now())
            .await
            .unwrap()
            .0
            .is_empty()
    );
}

#[tokio::test]
async fn restore_refuses_a_non_empty_directory_before_writing() {
    let (_data, _bucket, target) = backed_up().await;
    let out = tempfile::tempdir().unwrap();
    write(out.path(), "keep", b"x");
    let err = restore(&target, ID, out.path(), &RestoreOptions::default(), now()).await;
    assert!(err.is_err());
    assert!(!out.path().join(RESTORE_MARKER).exists());
    assert!(!out.path().join("storage").exists());
}

#[tokio::test]
async fn lost_and_found_does_not_make_a_directory_non_empty() {
    let (_data, _bucket, target) = backed_up().await;
    let out = tempfile::tempdir().unwrap();
    fs::create_dir(out.path().join("lost+found")).unwrap();
    restore(&target, ID, out.path(), &RestoreOptions::default(), now())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_corrupted_object_fails_verify_and_keeps_the_restore_marker() {
    let (_data, bucket, target) = backed_up().await;
    let object = bucket.path().join(ID).join("files").join("0");
    let mut bytes = fs::read(&object).unwrap();
    bytes[0] ^= 0xff;
    fs::write(&object, bytes).unwrap();
    assert!(verify(&target, ID, now()).await.is_err());
    let out = tempfile::tempdir().unwrap();
    assert!(
        restore(&target, ID, out.path(), &RestoreOptions::default(), now())
            .await
            .is_err()
    );
    assert!(out.path().join(RESTORE_MARKER).exists());
}

#[tokio::test]
async fn a_manifest_signed_with_another_key_is_not_restorable() {
    let (_data, bucket, target) = backed_up().await;
    let path = bucket.path().join(ID).join("manifest.json");
    let mut m: Manifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    m.sign(&[1u8; 32]).unwrap();
    fs::write(&path, serde_json::to_vec(&m).unwrap()).unwrap();
    let out = tempfile::tempdir().unwrap();
    assert!(
        restore(&target, ID, out.path(), &RestoreOptions::default(), now())
            .await
            .is_err()
    );
    assert_eq!(list(&target, now()).await.unwrap().1, 1);
}

#[tokio::test]
async fn a_manifest_with_a_traversal_path_is_refused_before_writing() {
    let (_data, bucket, target) = backed_up().await;
    let path = bucket.path().join(ID).join("manifest.json");
    let mut m: Manifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    m.files[0].path = "../escape".into();
    m.sign(&target.signing_key).unwrap();
    fs::write(&path, serde_json::to_vec(&m).unwrap()).unwrap();
    let parent = tempfile::tempdir().unwrap();
    let out = parent.path().join("data");
    fs::create_dir(&out).unwrap();
    assert!(
        restore(&target, ID, &out, &RestoreOptions::default(), now())
            .await
            .is_err()
    );
    assert!(!parent.path().join("escape").exists());
    assert!(!out.join(RESTORE_MARKER).exists());
}

async fn put_record(target: &BackupTarget, name: &str, record: &ErasureRecord) {
    target
        .store
        .put(
            &target.key(&format!("erasures/{name}")),
            PutPayload::from(serde_json::to_vec(record).unwrap()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_later_erasure_must_be_reapplied() {
    let (_data, _bucket, target) = backed_up().await;
    let manifest = tempfile::NamedTempFile::new().unwrap();
    fs::write(
        manifest.path(),
        br#"{"version":1,"tenant_id":"acme","entity_ids":["e1"],"copies":[{"wal_dir":"/app/data/wal","storage_dir":"/app/data/storage","backup_dir":null}],"external_copies":[]}"#,
    )
    .unwrap();
    record_erasure(&target, manifest.path(), now())
        .await
        .unwrap();
    let out = tempfile::tempdir().unwrap();
    let err = restore(&target, ID, out.path(), &RestoreOptions::default(), now())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("--reapply"), "{err}");
    assert!(!out.path().join(RESTORE_MARKER).exists());
}

#[tokio::test]
async fn an_unverifiable_erasure_record_refuses_unless_named() {
    let (_data, _bucket, target) = backed_up().await;
    let mut junk = ErasureRecord {
        format: FORMAT,
        applied_at: now(),
        manifest: serde_json::json!({}),
        hmac_sha256: None,
    };
    junk.sign(&[3u8; 32]).unwrap();
    put_record(&target, "junk.json", &junk).await;
    let out = tempfile::tempdir().unwrap();
    let err = restore(&target, ID, out.path(), &RestoreOptions::default(), now())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("--accept-unverified-erasure"),
        "{err}"
    );

    let key = target.key("erasures/junk.json").to_string();
    let options = RestoreOptions {
        accept_unverified: vec![key.clone()],
        ..Default::default()
    };
    let report = restore(&target, ID, out.path(), &options, now())
        .await
        .unwrap();
    assert_eq!(report.accepted_unverified, vec![key]);
}

#[tokio::test]
async fn naming_a_record_that_verifies_is_refused() {
    let (_data, _bucket, target) = backed_up().await;
    let options = RestoreOptions {
        accept_unverified: vec!["erasures/none.json".into()],
        ..Default::default()
    };
    let out = tempfile::tempdir().unwrap();
    assert!(
        restore(&target, ID, out.path(), &options, now())
            .await
            .is_err()
    );
}
