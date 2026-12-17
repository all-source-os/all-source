//! `cn link add` / `cn link remove` and the links in `cn show` (ADR-024 §7, §8),
//! driven through the built binary in temp workspaces.

use std::{
    fs,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use allsource_core::embedded::{Config, EmbeddedCore, Query};
use serde_json::Value;
use tempfile::{NamedTempFile, TempDir};

const LINKS_HEADER: &str = "[target|kind]";

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Ws {
    dir: TempDir,
}

impl Ws {
    fn new() -> Self {
        let ws = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        ws.ok(&["init"]);
        ws
    }

    fn file(&self, rel: &str) {
        let path = self.dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }

    fn run(&self, args: &[&str]) -> (ExitStatus, String, String) {
        let stdout = NamedTempFile::new_in(self.dir.path()).unwrap();
        let stderr = NamedTempFile::new_in(self.dir.path()).unwrap();
        let mut child = OwnedChild(
            Command::new(env!("CARGO_BIN_EXE_cn"))
                .args(["--toon", "--timeout", "15"])
                .args(args)
                .current_dir(self.dir.path())
                .env_clear()
                .env("CN_AGENT_ID", "linker")
                .env("RUST_LOG", "off")
                .stdin(Stdio::null())
                .stdout(stdout.reopen().unwrap())
                .stderr(stderr.reopen().unwrap())
                .spawn()
                .expect("spawn source-built cn"),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.0.try_wait().expect("poll cn") {
                break status;
            }
            assert!(Instant::now() < deadline, "cn {args:?} exceeded deadline");
            thread::sleep(Duration::from_millis(10));
        };
        (
            status,
            fs::read_to_string(stdout.path()).unwrap(),
            fs::read_to_string(stderr.path()).unwrap(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (status, stdout, stderr) = self.run(args);
        assert!(
            status.success(),
            "cn {args:?}: {status}; stdout: {stdout}; stderr: {stderr}"
        );
        assert!(stderr.is_empty(), "cn {args:?}: stderr: {stderr}");
        stdout
    }

    fn fails(&self, args: &[&str]) -> String {
        let (status, stdout, stderr) = self.run(args);
        assert!(!status.success(), "cn {args:?} succeeded: {stdout}");
        assert!(stdout.is_empty(), "failure printed output: {stdout}");
        stderr
    }

    fn create(&self) -> String {
        let out = self.ok(&["task", "create", "linked"]);
        out.trim_end().split(':').nth(2).unwrap().to_string()
    }

    /// The raw `[target|kind]` rows of `cn show --toon`, still escaped.
    fn links(&self, id: &str) -> Vec<String> {
        let out = self.ok(&["show", id]);
        out.split_terminator('\n')
            .skip_while(|l| *l != LINKS_HEADER)
            .skip(1)
            .take_while(|l| !l.starts_with('['))
            .map(String::from)
            .collect()
    }

    fn link_events(&self, id: &str) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        let out_ref = &mut out;
        with_store(&self.dir.path().join(".chronis"), |core| async move {
            core.inner().hydrate_all_from_storage().expect("hydrate");
            *out_ref = core
                .query(Query::new().entity_id(id))
                .await
                .expect("query")
                .into_iter()
                .filter(|e| e.event_type.starts_with("task.link."))
                .map(|e| (e.event_type, e.payload))
                .collect();
            core
        });
        out
    }
}

fn with_store<F, Fut>(data_dir: &Path, f: F)
where
    F: FnOnce(EmbeddedCore) -> Fut,
    Fut: std::future::Future<Output = EmbeddedCore>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let config = Config::builder()
            .data_dir(data_dir)
            .single_tenant(true)
            .wal_fsync_interval_ms(100)
            .build()
            .unwrap();
        let core = EmbeddedCore::open(config).await.expect("open store");
        let core = f(core).await;
        core.shutdown().await.expect("shutdown store");
    });
}

#[test]
fn link_add_refuses_each_broken_rule_and_writes_nothing() {
    let ws = Ws::new();
    let id = ws.create();
    let long_url = format!("https://example.com/{}", "a".repeat(3 * 1024));
    let cases: [(&str, &str); 8] = [
        ("../x", "`..` segment"),
        ("/abs/path", "not absolute"),
        ("javascript:alert(1)", "must use https"),
        ("http://x.y", "must use https"),
        ("https://user@host/x", "user name or password"),
        (&long_url, "at most 2048 bytes"),
        ("docs/missing.md", "no file at this path"),
        ("docs/a\x1b[31m.md", "control character"),
    ];
    for (target, rule) in cases {
        let stderr = ws.fails(&["link", "add", &id, target]);
        assert!(stderr.contains(rule), "{target:?}: {stderr}");
        assert!(!stderr.contains('\x1b'), "raw escape echoed: {stderr:?}");
    }
    assert!(ws.links(&id).is_empty());
    assert!(ws.link_events(&id).is_empty());
}

#[test]
fn link_add_infers_kind_and_show_lists_links() {
    let ws = Ws::new();
    ws.file("docs/guide.md");
    ws.file("docs/adr/024-x.md");
    let id = ws.create();
    for target in [
        "docs/guide.md",
        "docs/adr/024-x.md",
        "https://github.com/o/r/pull/1",
        "https://example.com/x",
    ] {
        assert_eq!(
            ws.ok(&["link", "add", &id, target]),
            format!("ok:linked:{id}\n")
        );
    }
    let mut links = ws.links(&id);
    links.sort();
    assert_eq!(
        links,
        [
            "docs/adr/024-x.md|adr",
            "docs/guide.md|doc",
            "https://example.com/x|url",
            "https://github.com/o/r/pull/1|pr",
        ]
    );
}

#[test]
fn link_add_writes_target_kind_agent_at_and_nonce() {
    let ws = Ws::new();
    ws.file("docs/guide.md");
    let id = ws.create();
    ws.ok(&["link", "add", &id, "docs/guide.md", "--kind", "report"]);
    let events = ws.link_events(&id);
    assert_eq!(events.len(), 1, "{events:?}");
    let (event_type, payload) = &events[0];
    assert_eq!(event_type, "task.link.added");
    assert_eq!(payload["target"], "docs/guide.md");
    assert_eq!(payload["kind"], "report");
    assert_eq!(payload["agent_id"], "linker");
    assert!(payload["at"].is_string(), "{payload}");
    assert!(payload["nonce"].is_string(), "{payload}");
}

#[test]
fn link_add_refuses_an_unknown_kind() {
    let ws = Ws::new();
    let id = ws.create();
    let stderr = ws.fails(&[
        "link",
        "add",
        &id,
        "https://example.com/",
        "--kind",
        "slides",
    ]);
    assert!(stderr.contains("slides"), "{stderr}");
    assert!(ws.link_events(&id).is_empty());
}

#[test]
fn link_remove_of_unknown_target_is_refused() {
    let ws = Ws::new();
    let id = ws.create();
    let stderr = ws.fails(&["link", "remove", &id, "https://example.com/x"]);
    assert!(stderr.contains("no link"), "{stderr}");
    assert!(ws.link_events(&id).is_empty());
}

#[test]
fn link_add_then_remove_leaves_no_link() {
    let ws = Ws::new();
    ws.file("docs/guide.md");
    let id = ws.create();
    ws.ok(&["link", "add", &id, "docs/guide.md"]);
    ws.ok(&["link", "add", &id, "https://example.com/x"]);
    assert_eq!(
        ws.ok(&["link", "remove", &id, "docs/guide.md"]),
        format!("ok:unlinked:{id}\n")
    );
    ws.ok(&["link", "remove", &id, "https://example.com/x"]);
    assert!(ws.links(&id).is_empty());
    let removed = ws.link_events(&id);
    let (event_type, payload) = removed.last().unwrap();
    assert_eq!(event_type, "task.link.removed");
    assert_eq!(payload["agent_id"], "linker");
    assert!(payload.get("kind").is_none(), "{payload}");
}

#[test]
fn link_show_escapes_the_target() {
    let ws = Ws::new();
    ws.file("docs/a|b.md");
    let id = ws.create();
    ws.ok(&["link", "add", &id, "docs/a|b.md"]);
    assert_eq!(ws.links(&id), [r"docs/a\|b.md|doc"]);
}
