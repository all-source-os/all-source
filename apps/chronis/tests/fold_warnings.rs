//! ADR-024 §2, §3: a payload field the fold drops is reported like a read
//! warning, once per distinct (entity, event type, field), on every surface.

use std::{
    fs,
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent};
use chronis::{
    domain::repository::{NewTask, TaskRepository},
    infrastructure::{
        backend::CoreBackend, core_task_repo::CoreTaskRepository, projection::TaskProjection,
    },
    presentation::web,
};
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};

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
        ws.ok(&["--toon", "init"]);
        ws
    }

    fn run(&self, args: &[&str]) -> (ExitStatus, String, String) {
        let stdout = NamedTempFile::new_in(self.dir.path()).unwrap();
        let stderr = NamedTempFile::new_in(self.dir.path()).unwrap();
        let mut child = OwnedChild(
            Command::new(env!("CARGO_BIN_EXE_cn"))
                .args(["--timeout", "15"])
                .args(args)
                .current_dir(self.dir.path())
                .env_clear()
                .env("CN_AGENT_ID", "setup")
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

    fn ok(&self, args: &[&str]) -> (String, String) {
        let (status, stdout, stderr) = self.run(args);
        assert!(
            status.success(),
            "cn {args:?}: {status}; stdout: {stdout:?}; stderr: {stderr:?}"
        );
        (stdout, stderr)
    }

    fn create(&self, title: &str) -> String {
        let (out, _) = self.ok(&["--toon", "task", "create", title]);
        out.trim_end().split(':').nth(2).unwrap().to_string()
    }

    fn seed_raw(&self, id: &str, event_type: &str, payload: &Value, times: usize) {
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
            for _ in 0..times {
                core.ingest(IngestEvent {
                    entity_id: id,
                    event_type,
                    payload: payload.clone(),
                    metadata: None,
                    tenant_id: None,
                })
                .await
                .expect("seed ingest");
            }
            core.shutdown().await.expect("shutdown store");
        });
    }
}

fn warning_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|l| l.starts_with("warning:"))
        .collect()
}

fn bad_link() -> Value {
    json!({"target": 5, "kind": "doc"})
}

#[test]
fn fold_warning_ill_typed_link_target_prints_one_stderr_line() {
    let ws = Ws::new();
    let id = ws.create("linked");
    ws.seed_raw(&id, "task.link.added", &bad_link(), 1);
    let (_, err) = ws.ok(&["list"]);
    let lines = warning_lines(&err);
    assert_eq!(lines.len(), 1, "{err:?}");
    assert!(lines[0].contains(&id), "{err:?}");
    assert!(lines[0].contains("target"), "{err:?}");
    assert!(lines[0].contains("task.link.added"), "{err:?}");
}

#[test]
fn fold_warning_same_malformed_event_twice_prints_once() {
    let ws = Ws::new();
    let id = ws.create("linked");
    ws.seed_raw(&id, "task.link.added", &bad_link(), 2);
    let (_, err) = ws.ok(&["list"]);
    assert_eq!(warning_lines(&err).len(), 1, "{err:?}");
}

#[test]
fn fold_warning_roadmap_json_carries_it() {
    let ws = Ws::new();
    let id = ws.create("linked");
    ws.seed_raw(&id, "task.link.added", &bad_link(), 1);
    let (out, _) = ws.ok(&["roadmap", "--format", "json"]);
    let value: Value = serde_json::from_str(&out).expect("roadmap json");
    let warnings = value["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings.len(), 1, "{value}");
    let w = warnings[0].as_str().unwrap();
    assert!(w.contains(&id) && w.contains("target"), "{w}");
}

#[tokio::test]
async fn fold_warning_web_stats_partial_shows_it_escaped() {
    let config = Config::builder()
        .single_tenant(true)
        .build()
        .expect("config");
    let core = Arc::new(EmbeddedCore::open(config).await.expect("core"));
    let projection = Arc::new(TaskProjection::new());
    core.inner()
        .register_projection_with_backfill(
            &(Arc::clone(&projection) as Arc<dyn allsource_core::application::Projection>),
        )
        .expect("projection");
    let repo = Arc::new(CoreTaskRepository::new(Arc::new(
        CoreBackend::new_embedded(core).with_task_projection(projection),
    )));
    repo.create_task(&NewTask::new("t-0001", "plain"))
        .await
        .unwrap();
    repo.backend()
        .ingest(IngestEvent {
            entity_id: "t-<b>x",
            event_type: "task.link.added",
            payload: bad_link(),
            metadata: None,
            tenant_id: None,
        })
        .await
        .unwrap();
    assert_eq!(repo.warnings().len(), 1, "{:?}", repo.warnings());

    let app = web::router(Arc::clone(&repo), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let body = reqwest::get(format!("http://{addr}/partials/stats"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    server.abort();

    assert!(body.contains("1 warning"), "{body}");
    assert!(body.contains("t-&lt;b&gt;x"), "{body}");
    assert!(!body.contains("<b>"), "{body}");
}
