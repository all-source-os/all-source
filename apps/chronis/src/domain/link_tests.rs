use super::*;

fn refused(raw: &str) -> LinkRule {
    LinkTarget::parse(raw).expect_err(raw)
}

fn kind_of(raw: &str) -> LinkKind {
    LinkTarget::parse(raw).expect(raw).inferred_kind()
}

#[test]
fn link_parent_segment_is_refused() {
    assert_eq!(refused("../x"), LinkRule::ParentSegment);
    assert_eq!(refused("docs/../../etc/passwd"), LinkRule::ParentSegment);
}

#[test]
fn link_absolute_path_is_refused() {
    assert_eq!(refused("/abs/path"), LinkRule::Absolute);
}

#[test]
fn link_javascript_scheme_is_refused() {
    assert_eq!(
        refused("javascript:alert(1)"),
        LinkRule::NotHttps("javascript".into())
    );
}

#[test]
fn link_plain_http_is_refused() {
    assert_eq!(refused("http://x.y"), LinkRule::NotHttps("http".into()));
}

#[test]
fn link_userinfo_is_refused() {
    assert_eq!(refused("https://user@host/x"), LinkRule::Userinfo);
    assert_eq!(refused("https://user:pw@host/x"), LinkRule::Userinfo);
}

#[test]
fn link_url_over_2048_bytes_is_refused() {
    let long = format!("https://example.com/{}", "a".repeat(3 * 1024));
    assert_eq!(refused(&long), LinkRule::UrlTooLong(long.len()));
}

#[test]
fn link_url_of_exactly_2048_bytes_is_admitted() {
    let base = "https://example.com/";
    let exact = format!("{base}{}", "a".repeat(MAX_URL_BYTES - base.len()));
    assert_eq!(LinkTarget::parse(&exact).unwrap().as_str().len(), 2048);
}

#[test]
fn link_path_over_512_bytes_is_refused() {
    let long = format!("docs/{}", "a".repeat(600));
    assert_eq!(refused(&long), LinkRule::PathTooLong(long.len()));
}

#[test]
fn link_control_character_is_refused() {
    assert_eq!(refused("docs/a\x1b[31m.md"), LinkRule::ControlChar);
    assert_eq!(refused("https://exa\nmple.com/"), LinkRule::ControlChar);
}

#[test]
fn link_empty_target_is_refused() {
    assert_eq!(refused(""), LinkRule::Empty);
}

#[test]
fn link_https_without_host_is_refused() {
    assert!(matches!(refused("https://"), LinkRule::BadUrl(_)));
}

#[test]
fn link_adr_path_infers_adr() {
    assert_eq!(kind_of("docs/adr/024-x.md"), LinkKind::Adr);
}

#[test]
fn link_reports_path_infers_report() {
    assert_eq!(kind_of("docs/reports/2026-12-17-x.md"), LinkKind::Report);
}

#[test]
fn link_other_path_infers_doc() {
    assert_eq!(kind_of("docs/guide.md"), LinkKind::Doc);
    assert_eq!(kind_of("README.md"), LinkKind::Doc);
}

#[test]
fn link_github_pull_url_infers_pr() {
    assert_eq!(kind_of("https://github.com/o/r/pull/1"), LinkKind::Pr);
}

#[test]
fn link_other_https_infers_url() {
    assert_eq!(kind_of("https://example.com/x"), LinkKind::Url);
    assert_eq!(kind_of("https://github.com/o/r/issues/1"), LinkKind::Url);
    assert_eq!(kind_of("https://github.com/o/r/pull/abc"), LinkKind::Url);
}

#[test]
fn link_url_and_path_targets_keep_their_text() {
    assert_eq!(
        LinkTarget::parse("https://example.com/x").unwrap(),
        LinkTarget::Url("https://example.com/x".into())
    );
    assert_eq!(
        LinkTarget::parse("docs/a.md").unwrap(),
        LinkTarget::Path("docs/a.md".into())
    );
}

#[test]
fn link_write_kind_is_closed() {
    assert_eq!(parse_write_kind("adr"), Ok(LinkKind::Adr));
    assert_eq!(parse_write_kind("pr"), Ok(LinkKind::Pr));
    assert_eq!(
        parse_write_kind("slides"),
        Err(LinkRule::UnknownKind("slides".into()))
    );
}
