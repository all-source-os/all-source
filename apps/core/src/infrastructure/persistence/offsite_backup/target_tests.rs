use super::*;
use std::collections::HashMap;

const KEY_HEX: &str = "0707070707070707070707070707070707070707070707070707070707070707";

fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    move |name| vars.get(name).cloned()
}

fn s3(endpoint: &str) -> Vec<(&'static str, String)> {
    vec![
        (URL_VAR, "r2://bucket/core".into()),
        (SIGNING_KEY_VAR, KEY_HEX.into()),
        (ENDPOINT_VAR, endpoint.into()),
        (KEY_ID_VAR, "id".into()),
        (SECRET_VAR, "do-not-print-me".into()),
    ]
}

fn from(vars: &[(&'static str, String)]) -> Result<Option<BackupTarget>> {
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    BackupTarget::from_lookup(lookup(&pairs))
}

#[test]
fn unset_url_leaves_backups_off() {
    assert!(from(&[]).unwrap().is_none());
}

#[test]
fn admitted_configurations() {
    let target = from(&s3("https://acct.r2.cloudflarestorage.com"))
        .unwrap()
        .unwrap();
    assert_eq!(target.prefix.as_ref(), "core");
    assert_eq!(
        target.key("x/manifest.json").as_ref(),
        "core/x/manifest.json"
    );
    from(&s3("http://127.0.0.1:9000")).unwrap().unwrap();
    from(&s3("http://localhost:9000")).unwrap().unwrap();
    from(&s3("http://[::1]:9000")).unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let url = format!("file://{}", dir.path().display());
    let target = from(&[(URL_VAR, url), (SIGNING_KEY_VAR, KEY_HEX.into())])
        .unwrap()
        .unwrap();
    assert_eq!(target.key("a").as_ref(), "a");
}

#[test]
fn refused_configurations_name_the_variable_not_the_value() {
    let refused = |vars: Vec<(&'static str, String)>, mention: &str| {
        let err = from(&vars).unwrap_err().to_string();
        assert!(err.contains(mention), "{err} should mention {mention}");
        assert!(!err.contains("do-not-print-me"), "{err} leaks the secret");
    };
    let mut vars = s3("https://x");
    vars[0].1 = "gs://bucket".into();
    refused(vars, URL_VAR);

    refused(s3("http://10.0.0.5:9000"), ENDPOINT_VAR);
    refused(s3("ftp://x"), ENDPOINT_VAR);

    let mut vars = s3("https://x");
    vars.retain(|(k, _)| *k != SECRET_VAR);
    refused(vars, SECRET_VAR);

    let mut vars = s3("https://x");
    vars.retain(|(k, _)| *k != SIGNING_KEY_VAR);
    refused(vars, SIGNING_KEY_VAR);

    let mut vars = s3("https://x");
    vars[1].1 = "abcd".into();
    refused(vars, SIGNING_KEY_VAR);

    refused(
        vec![
            (URL_VAR, "file://relative/path".into()),
            (SIGNING_KEY_VAR, KEY_HEX.into()),
        ],
        URL_VAR,
    );
}

#[test]
fn layout_requires_every_store_under_the_data_dir_and_no_replication() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let wal = data.join("wal");
    let outside = tempfile::tempdir().unwrap();
    check_layout(data, &[("wal", Some(&wal)), ("system", None)], false).unwrap();
    assert!(check_layout(data, &[("wal", Some(outside.path()))], false).is_err());
    assert!(check_layout(data, &[("wal", Some(&data.join("../x")))], false).is_err());
    assert!(check_layout(data, &[], true).is_err());
}
