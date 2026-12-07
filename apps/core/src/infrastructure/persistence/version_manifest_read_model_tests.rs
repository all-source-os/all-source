use super::*;

#[test]
fn a_manifest_written_by_the_previous_release_derives_the_flag() {
    let manifest: VersionManifest = serde_json::from_str(
        r#"{"entities":{"read-model:abc":3,"order-1":2},"covered":["2026-12/a.parquet"]}"#,
    )
    .unwrap();
    assert!(manifest.holds_read_model);
}

#[test]
fn a_manifest_without_a_model_entity_has_no_flag() {
    let manifest: VersionManifest =
        serde_json::from_str(r#"{"entities":{"order-1":2},"covered":[]}"#).unwrap();
    assert!(!manifest.holds_read_model);
}

#[test]
fn the_flag_is_not_written_to_disk() {
    let mut manifest = VersionManifest::default();
    manifest.observe("read-model:abc", 1);
    let written = serde_json::to_value(&manifest).unwrap();
    let keys: std::collections::BTreeSet<&str> = written
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        std::collections::BTreeSet::from(["covered", "entities"])
    );
}

#[test]
fn observing_a_model_entity_sets_the_flag() {
    let mut manifest = VersionManifest::default();
    manifest.observe("order-1", 1);
    assert!(!manifest.holds_read_model);
    manifest.observe("read-model:abc", 1);
    assert!(manifest.holds_read_model);
}

#[test]
fn load_derives_the_flag_from_disk() {
    let directory = tempfile::tempdir().unwrap();
    let mut manifest = VersionManifest::default();
    manifest.observe("read-model:abc", 1);
    manifest.store(directory.path()).unwrap();
    assert!(
        VersionManifest::load(directory.path())
            .unwrap()
            .holds_read_model
    );
}
