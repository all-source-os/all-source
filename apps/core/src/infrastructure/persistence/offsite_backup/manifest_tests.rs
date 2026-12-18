use super::*;
use chrono::TimeZone;

const KEY: &[u8] = &[7u8; 32];

fn entry(n: u64, path: &str, len: u64) -> FileEntry {
    FileEntry {
        n,
        path: path.into(),
        len,
        sha256: "0".repeat(64),
    }
}

fn manifest(id: &str, files: Vec<FileEntry>) -> Manifest {
    let total_bytes = files.iter().map(|f| f.len).sum();
    Manifest {
        format: FORMAT,
        backup_id: id.into(),
        core_version: "test".into(),
        freeze_ms: 1,
        files,
        total_bytes,
        hmac_sha256: None,
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 17, 4, 0, 0).unwrap()
}

fn signed(id: &str) -> Vec<u8> {
    let mut m = manifest(id, vec![entry(0, "storage/a/x.parquet", 3)]);
    m.sign(KEY).unwrap();
    serde_json::to_vec(&m).unwrap()
}

#[test]
fn id_round_trips_and_rejects_other_shapes() {
    let id = BackupId::parse("20261217T030000Z").unwrap();
    assert_eq!(id.to_string(), "20261217T030000Z");
    for bad in [
        "2026",
        "../x",
        "20261217T030000",
        "20261317T030000Z",
        "2026121xT030000Z",
    ] {
        assert!(BackupId::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn signed_manifest_is_admitted() {
    let m = admit(&signed("20261217T030000Z"), "20261217T030000Z", KEY, now()).unwrap();
    assert_eq!(m.files.len(), 1);
}

#[test]
fn tampered_body_is_refused() {
    let mut m: Manifest = serde_json::from_slice(&signed("20261217T030000Z")).unwrap();
    m.files[0].len = 4;
    m.total_bytes = 4;
    let bytes = serde_json::to_vec(&m).unwrap();
    assert!(admit(&bytes, "20261217T030000Z", KEY, now()).is_err());
}

#[test]
fn wrong_key_is_refused() {
    let bytes = signed("20261217T030000Z");
    assert!(admit(&bytes, "20261217T030000Z", &[8u8; 32], now()).is_err());
}

#[test]
fn unsigned_manifest_is_refused() {
    let m = manifest("20261217T030000Z", vec![]);
    let bytes = serde_json::to_vec(&m).unwrap();
    assert!(admit(&bytes, "20261217T030000Z", KEY, now()).is_err());
}

#[test]
fn id_mismatch_is_refused() {
    let bytes = signed("20261217T030000Z");
    assert!(admit(&bytes, "20261217T020000Z", KEY, now()).is_err());
}

#[test]
fn future_id_is_refused() {
    let bytes = signed("20261218T030000Z");
    assert!(admit(&bytes, "20261218T030000Z", KEY, now()).is_err());
}

#[test]
fn oversized_manifest_is_refused_before_parsing() {
    let bytes = vec![b' '; MAX_MANIFEST_BYTES + 1];
    assert!(admit(&bytes, "20261217T030000Z", KEY, now()).is_err());
}

#[test]
fn path_rule_refuses_every_listed_shape() {
    for bad in [
        "",
        "/etc/passwd",
        "../etc",
        "storage/../x",
        "storage/./x",
        "storage//x",
        "a\\b",
        "a\0b",
        "storage/x.tmp",
        "storage/x.restore-tmp",
        ".restore-in-progress",
        "backup-staging",
        "backup-staging/20261217T030000Z/x",
        "wal/feed-log",
        "wal/feed-log/t.feed",
    ] {
        assert!(check_path(bad).is_err(), "{bad:?}");
    }
    for good in [
        "storage/acme/events.parquet",
        "__system/wal/wal-0.log",
        "wal/wal-1.log",
    ] {
        check_path(good).unwrap();
    }
}

#[test]
fn duplicate_paths_are_refused() {
    let m = manifest(
        "20261217T030000Z",
        vec![entry(0, "a/b", 1), entry(1, "a/b", 1)],
    );
    assert!(check_files(&m).is_err());
}

#[test]
fn file_that_is_a_directory_of_another_is_refused() {
    let m = manifest(
        "20261217T030000Z",
        vec![entry(0, "a", 1), entry(1, "a/b", 1)],
    );
    assert!(check_files(&m).is_err());
    let m = manifest(
        "20261217T030000Z",
        vec![entry(0, "a/b", 1), entry(1, "a", 1)],
    );
    assert!(check_files(&m).is_err());
}

#[test]
fn index_and_total_must_match() {
    let m = manifest("20261217T030000Z", vec![entry(1, "a", 1)]);
    assert!(check_files(&m).is_err());
    let mut m = manifest("20261217T030000Z", vec![entry(0, "a", 1)]);
    m.total_bytes = 2;
    assert!(check_files(&m).is_err());
    let m = manifest(
        "20261217T030000Z",
        vec![entry(0, "a", 1), entry(1, "b/c", 2)],
    );
    check_files(&m).unwrap();
}

#[test]
fn erasure_record_signs_and_verifies() {
    let mut record = ErasureRecord {
        format: FORMAT,
        applied_at: now(),
        manifest: serde_json::json!({"version": 1}),
        hmac_sha256: None,
    };
    record.sign(KEY).unwrap();
    record.verify(KEY).unwrap();
    record.manifest = serde_json::json!({"version": 2});
    assert!(record.verify(KEY).is_err());
}
