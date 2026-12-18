use super::*;
use crate::infrastructure::persistence::offsite_backup::manifest::{FORMAT, Signed};
use chrono::TimeZone;
use object_store::PutPayload;

const KEY_HEX: &str = "0707070707070707070707070707070707070707070707070707070707070707";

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

async fn put_manifest(target: &BackupTarget, key_id: &str, body_id: &str, key: &[u8]) {
    let mut m = Manifest {
        format: FORMAT,
        backup_id: body_id.into(),
        core_version: "test".into(),
        freeze_ms: 1,
        files: vec![],
        total_bytes: 0,
        hmac_sha256: None,
    };
    m.sign(key).unwrap();
    target
        .store
        .put(
            &target.key(&format!("{key_id}/manifest.json")),
            PutPayload::from(serde_json::to_vec(&m).unwrap()),
        )
        .await
        .unwrap();
}

#[test]
fn due_when_none_or_older_than_max_age() {
    let max = Duration::from_hours(20);
    assert!(is_due(None, now(), max));
    let at = |hours: i64| Some(BackupId::at(now() - chrono::Duration::hours(hours)));
    assert!(!is_due(at(19), now(), max));
    assert!(is_due(at(21), now(), max));
}

#[test]
fn durations_fall_back_on_bad_values() {
    assert_eq!(duration_from(None, 1, DEFAULT_TICK), DEFAULT_TICK);
    assert_eq!(
        duration_from(Some("x".into()), 1, DEFAULT_TICK),
        DEFAULT_TICK
    );
    assert_eq!(
        duration_from(Some("0".into()), 1, DEFAULT_TICK),
        DEFAULT_TICK
    );
    assert_eq!(
        duration_from(Some("2".into()), 3600, DEFAULT_MAX_AGE),
        Duration::from_secs(7200)
    );
}

#[tokio::test]
async fn forged_and_future_manifests_do_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let target = target(dir.path());
    let key = target.signing_key.clone();
    put_manifest(&target, "20261216T070000Z", "20261216T070000Z", &key).await;
    put_manifest(&target, "20261217T030000Z", "20261217T030000Z", &[9u8; 32]).await;
    put_manifest(&target, "20261218T030000Z", "20261218T030000Z", &key).await;
    put_manifest(&target, "20261217T020000Z", "20261216T070000Z", &key).await;
    target
        .store
        .put(
            &target.key("20261217T035000Z/files/0"),
            PutPayload::from_static(b"incomplete"),
        )
        .await
        .unwrap();

    let (newest, rejected) = newest_verified(&target, now()).await.unwrap();
    let (id, _) = newest.unwrap();
    assert_eq!(id.to_string(), "20261216T070000Z");
    assert_eq!(rejected, 3);
    assert!(
        is_due(Some(id), now(), DEFAULT_MAX_AGE),
        "a forged newer manifest must not suppress a due backup"
    );
}

#[tokio::test]
async fn an_oversized_manifest_is_rejected_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let target = target(dir.path());
    let key = target.signing_key.clone();
    put_manifest(&target, "20261216T070000Z", "20261216T070000Z", &key).await;
    let planted = target.key("20261217T030000Z/manifest.json");
    target
        .store
        .put(&planted, PutPayload::from_static(b"{}"))
        .await
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(dir.path().join(planted.as_ref()))
        .unwrap()
        .set_len(manifest::MAX_MANIFEST_BYTES as u64 + 1)
        .unwrap();

    let (newest, rejected) = newest_verified(&target, now()).await.unwrap();
    assert_eq!(newest.unwrap().0.to_string(), "20261216T070000Z");
    assert_eq!(rejected, 1);
}

#[tokio::test]
async fn erasure_records_are_not_backup_ids() {
    let dir = tempfile::tempdir().unwrap();
    let target = target(dir.path());
    target
        .store
        .put(
            &target.key("erasures/x.json"),
            PutPayload::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert!(list_ids(&target).await.unwrap().is_empty());
}
