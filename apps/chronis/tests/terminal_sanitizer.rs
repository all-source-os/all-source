//! ADR-024 §11: stream text reaches the terminal with control characters
//! replaced by `?`, on human stdout and on stderr. Driven through the built
//! binary in temp workspaces.

use std::{
    fs,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent};
use serde_json::json;
use tempfile::{NamedTempFile, TempDir};

const HOSTILE_TITLE: &str = "a\x1b[2Jb\x1b]8;;http://x\x07c\u{9b}d";
const CLEAN_TITLE: &str = "a?[2Jb?]8;;http://x?c?d";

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
        ws.ok(&["--toon", "init"], "setup");
        ws
    }

    fn run(&self, args: &[&str], agent: &str) -> (ExitStatus, String, String) {
        let stdout = NamedTempFile::new_in(self.dir.path()).unwrap();
        let stderr = NamedTempFile::new_in(self.dir.path()).unwrap();
        let mut child = OwnedChild(
            Command::new(env!("CARGO_BIN_EXE_cn"))
                .args(["--timeout", "15"])
                .args(args)
                .current_dir(self.dir.path())
                .env_clear()
                .env("CN_AGENT_ID", agent)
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

    fn ok(&self, args: &[&str], agent: &str) -> (String, String) {
        let (status, stdout, stderr) = self.run(args, agent);
        assert!(
            status.success(),
            "cn {args:?}: {status}; stdout: {stdout:?}; stderr: {stderr:?}"
        );
        (stdout, stderr)
    }

    fn create(&self, title: &str) -> String {
        let (out, _) = self.ok(&["--toon", "task", "create", title], "setup");
        out.trim_end().split(':').nth(2).unwrap().to_string()
    }

    fn seed_created(&self, id: &str, task_type: &str) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let config = Config::builder()
                .data_dir(self.dir.path().join(".chronis"))
                .single_tenant(true)
                .wal_fsync_interval_ms(100)
                .build()
                .unwrap();
            let core = EmbeddedCore::open(config).await.expect("open store");
            core.ingest(IngestEvent {
                entity_id: id,
                event_type: "task.created",
                payload: json!({"title": "raw", "priority": "p2", "task_type": task_type}),
                metadata: None,
                tenant_id: None,
            })
            .await
            .expect("seed ingest");
            core.shutdown().await.expect("shutdown store");
        });
    }
}

fn assert_no_controls(stream: &str, text: &str) {
    let bad: Vec<char> = text
        .chars()
        .filter(|c| c.is_control() && *c != '\n')
        .collect();
    assert!(bad.is_empty(), "{stream} carries {bad:?}: {text:?}");
}

#[test]
fn sanitize_human_show_prints_question_marks_for_controls() {
    let ws = Ws::new();
    let id = ws.create(HOSTILE_TITLE);
    let (out, err) = ws.ok(&["show", &id], "setup");
    assert!(out.contains(&format!("Title: {CLEAN_TITLE}\n")), "{out:?}");
    assert_no_controls("stdout", &out);
    assert_no_controls("stderr", &err);
}

#[test]
fn sanitize_human_list_table_prints_question_marks_for_controls() {
    let ws = Ws::new();
    ws.create(HOSTILE_TITLE);
    let (out, err) = ws.ok(&["list", "--format", "table"], "setup");
    assert!(out.contains(CLEAN_TITLE), "{out:?}");
    assert_no_controls("stdout", &out);
    assert_no_controls("stderr", &err);
}

#[test]
fn sanitize_error_holder_with_escape_prints_sanitized_on_stderr() {
    let ws = Ws::new();
    let id = ws.create("held");
    ws.ok(&["claim", &id, "--lease", "600"], "ag\x1b[31ment");
    let (status, out, err) = ws.run(&["renew", &id], "other");
    assert!(!status.success(), "renew by non-holder succeeded: {out:?}");
    assert!(err.contains("held by ag?[31ment, not other"), "{err:?}");
    assert_no_controls("stderr", &err);
}

#[test]
fn sanitize_raw_task_type_warning_prints_sanitized_on_stderr() {
    let ws = Ws::new();
    ws.seed_created("t-raw1", "go\x1bal");
    let (out, err) = ws.ok(&["show", "t-raw1"], "setup");
    assert!(err.contains("warning:"), "{err:?}");
    assert!(out.contains("Stored type: go?al\n"), "{out:?}");
    assert_no_controls("stdout", &out);
    assert_no_controls("stderr", &err);
}
