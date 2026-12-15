use crate::sdk::{is_semver, Sdk};

#[test]
fn reads_each_version_file_shape() {
    assert_eq!(
        Sdk::TypeScript.parse_version(r#"{"name":"@allsourcedev/client","version":"0.31.1"}"#),
        Some("0.31.1".into())
    );
    let pyproject = "[project]\nname = \"allsource-client\"\nversion = \"0.31.1\"\n";
    assert_eq!(Sdk::Python.parse_version(pyproject), Some("0.31.1".into()));
    let cargo = "[package]\nname = \"allsource\"\nversion = \"0.31.1\"\n[dependencies]\nserde = { version = \"1\" }\n";
    assert_eq!(Sdk::Rust.parse_version(cargo), Some("0.31.1".into()));
    let go = "package allsource\n\n// Version is the SDK version.\nconst Version = \"0.31.1\"\n";
    assert_eq!(Sdk::Go.parse_version(go), Some("0.31.1".into()));
}

#[test]
fn go_gets_the_subdirectory_tag_the_proxy_resolves() {
    assert_eq!(
        Sdk::Go.tags("0.31.1"),
        vec!["sdk-go-v0.31.1", "sdks/go/v0.31.1"]
    );
    assert_eq!(Sdk::Python.tags("0.31.1"), vec!["sdk-python-v0.31.1"]);
    assert_eq!(
        Sdk::Go.registry_url("0.31.1"),
        "https://proxy.golang.org/github.com/all-source-os/all-source/sdks/go/@v/v0.31.1.info"
    );
}

#[test]
fn version_must_be_plain_semver() {
    assert!(is_semver("0.31.1"));
    assert!(!is_semver("v0.31.1"));
    assert!(!is_semver("0.31"));
    assert!(!is_semver("0.31.1-rc1"));
}
