//! The fan-out trusts nothing the headless run says until it parses and
//! validates, and resumes only hosts that did not finish.

use seo_evidence::fanout::{
    AgentOutcome, AgentReport, Check, Expect, Severity, Status, Summary, TregCall, load_manifest,
    matrix, pending, probe,
};

fn report(json: &str) -> AgentReport {
    serde_json::from_str(json).expect("report parses")
}

#[test]
fn a_report_for_another_host_is_rejected() {
    let r = report(
        r#"{"domain":"b.test","checks":[{"id":"x","status":"pass","severity":"low","evidence":"","source":"s"}],"treg_spend_usd":0.0}"#,
    );
    assert!(r.validate("a.test").is_err());
}

#[test]
fn a_failure_without_evidence_is_rejected() {
    let r = report(
        r#"{"domain":"a.test","checks":[{"id":"x","status":"fail","severity":"high","evidence":" ","source":"s"}],"treg_spend_usd":0.0}"#,
    );
    assert!(r.validate("a.test").is_err());
}

#[test]
fn spend_must_equal_the_recorded_calls() {
    let mut r = report(
        r#"{"domain":"a.test","checks":[{"id":"x","status":"pass","severity":"low","evidence":"","source":"s"}],"treg_spend_usd":0.10}"#,
    );
    assert!(r.validate("a.test").is_err());
    r.treg_calls.push(TregCall {
        call_id: "c1".to_owned(),
        tool: "t".to_owned(),
        usd: 0.10,
    });
    assert!(r.validate("a.test").is_ok());
}

#[test]
fn an_unknown_field_or_status_does_not_parse() {
    assert!(
        serde_json::from_str::<AgentReport>(
            r#"{"domain":"a","checks":[],"treg_spend_usd":0,"score":97}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<AgentReport>(
            r#"{"domain":"a","checks":[{"id":"x","status":"ok","severity":"low","evidence":"","source":"s"}],"treg_spend_usd":0}"#
        )
        .is_err()
    );
}

#[test]
fn robots_disallow_all_needs_the_star_group() {
    assert!(probe::disallows_all("User-agent: *\nDisallow: /\n"));
    assert!(probe::disallows_all(
        "User-agent: GPTBot\nUser-agent: *\nDisallow: /"
    ));
    assert!(!probe::disallows_all(
        "User-agent: GPTBot\nDisallow: /\n\nUser-agent: *\nDisallow: /admin\n"
    ));
    assert!(!probe::disallows_all("User-agent: *\nDisallow:\n"));
}

#[test]
fn noindex_is_read_from_header_or_meta() {
    let page = |x_robots: Option<&str>, body: &str| probe::Fetched {
        status: 200,
        location: None,
        x_robots: x_robots.map(str::to_owned),
        body: body.to_owned(),
    };
    assert!(probe::noindex(&page(Some("noindex, nofollow"), "")));
    assert!(probe::noindex(&page(
        None,
        r#"<meta name="robots" content="NOINDEX">"#
    )));
    assert!(!probe::noindex(&page(
        None,
        r#"<meta name="robots" content="index, follow">"#
    )));
}

fn summary(domain: &str, agent: AgentOutcome, checks: Vec<Check>) -> Summary {
    Summary {
        domain: domain.to_owned(),
        expect: Expect::Indexable,
        captured_at: chrono::Utc::now(),
        checks,
        agent,
    }
}

#[test]
fn resume_skips_finished_hosts_and_retries_failed_or_corrupt_ones() {
    let dir = std::env::temp_dir().join(format!("fanout-resume-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let manifest = dir.join("sites.json");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &manifest,
        r#"[{"domain":"done.test","expect":"private"},{"domain":"failed.test","expect":"indexable"},{"domain":"corrupt.test","expect":"private"},{"domain":"new.test","expect":"private"}]"#,
    )
    .unwrap();
    let write = |domain: &str, body: String| {
        std::fs::create_dir_all(dir.join(domain)).unwrap();
        std::fs::write(dir.join(domain).join("summary.json"), body).unwrap();
    };
    write(
        "done.test",
        serde_json::to_string(&summary("done.test", AgentOutcome::NotNeeded, vec![])).unwrap(),
    );
    write(
        "failed.test",
        serde_json::to_string(&summary(
            "failed.test",
            AgentOutcome::Failed {
                reason: "deadline".to_owned(),
            },
            vec![],
        ))
        .unwrap(),
    );
    write("corrupt.test", "{\"domain\":".to_owned());

    let sites = load_manifest(&manifest).unwrap();
    let owed: Vec<&str> = pending(&sites, &dir)
        .iter()
        .map(|s| s.domain.as_str())
        .collect();
    assert_eq!(owed, ["failed.test", "corrupt.test", "new.test"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_redirect_host_without_a_target_is_rejected() {
    let dir = std::env::temp_dir().join(format!("fanout-manifest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = dir.join("sites.json");
    std::fs::write(&manifest, r#"[{"domain":"a.test","expect":"redirect"}]"#).unwrap();
    assert!(load_manifest(&manifest).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_matrix_puts_critical_first_and_omits_passes() {
    let check = |id: &str, status, severity| Check::new(id, status, severity, "seen", "raw/x");
    let out = matrix::render(
        &[
            summary(
                "b.test",
                AgentOutcome::NotNeeded,
                vec![check("low-one", Status::Warn, Severity::Low)],
            ),
            summary(
                "a.test",
                AgentOutcome::NotNeeded,
                vec![
                    check("passes", Status::Pass, Severity::Critical),
                    check("crit", Status::Fail, Severity::Critical),
                ],
            ),
        ],
        None,
    );
    let crit = out.find("`crit`").expect("critical listed");
    let low = out.find("`low-one`").expect("low listed");
    assert!(crit < low);
    assert!(!out.contains("`passes`"));
}
