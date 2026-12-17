use std::{collections::HashSet, path::Path, sync::Arc};

use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent, Query};
use chronis::{
    application::claim_task::{DEFAULT_LEASE_SECS, resolve_lease_secs, steal_task},
    domain::{
        clock::FixedClock,
        error::ChronError,
        order_key::{Nonce, WriterTime},
        repository::{NewTask, TaskEdit, TaskRepository},
        task::{TaskStatus, TaskType},
    },
    infrastructure::{
        backend::CoreBackend,
        config::{ChronisConfig, ClaimsConfig},
        core_task_repo::CoreTaskRepository,
        projection::TaskProjection,
    },
    presentation::{cli::Cli, dispatch::dispatch, web},
};
use clap::Parser;
use serde_json::{Value, json};

async fn setup() -> Arc<CoreTaskRepository> {
    let config = Config::builder()
        .single_tenant(true)
        .build()
        .expect("config");
    let core = Arc::new(EmbeddedCore::open(config).await.expect("core"));
    core.inner()
        .register_projection_with_backfill(
            &(Arc::new(TaskProjection::new()) as Arc<dyn allsource_core::application::Projection>),
        )
        .expect("projection");
    Arc::new(CoreTaskRepository::new(Arc::new(
        CoreBackend::new_embedded(core),
    )))
}

async fn create(repo: &CoreTaskRepository, id: &str, task_type: TaskType, parent: Option<&str>) {
    repo.create_task(&NewTask {
        task_type,
        parent,
        ..NewTask::new(id, id)
    })
    .await
    .unwrap();
}

async fn run_cn(
    repo: &CoreTaskRepository,
    config: &ChronisConfig,
    args: &[&str],
) -> Result<(), ChronError> {
    let mut argv = vec!["cn"];
    argv.extend_from_slice(args);
    let cli = Cli::try_parse_from(argv).expect("cli parses");
    dispatch(&cli.command, repo, Path::new("."), config, false).await
}

fn config_with_lease(lease_secs: Option<u64>) -> ChronisConfig {
    ChronisConfig {
        claims: Some(ClaimsConfig { lease_secs }),
        ..ChronisConfig::default()
    }
}

async fn raw_events(repo: &CoreTaskRepository, id: &str) -> Vec<(String, Value)> {
    repo.backend()
        .query(Query::new().entity_id(id))
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.event_type, e.payload))
        .collect()
}

#[test]
fn resolve_lease_bounds() {
    assert_eq!(resolve_lease_secs(None, None).unwrap(), 7200);
    assert_eq!(DEFAULT_LEASE_SECS, 7200);
    assert_eq!(resolve_lease_secs(Some(0), Some(600)).unwrap(), 0);
    assert_eq!(resolve_lease_secs(None, Some(600)).unwrap(), 600);
    assert_eq!(resolve_lease_secs(Some(60), None).unwrap(), 60);
    assert_eq!(resolve_lease_secs(Some(604_800), None).unwrap(), 604_800);
    for bad in [1, 59, 604_801] {
        let err = resolve_lease_secs(Some(bad), None).unwrap_err();
        assert!(
            matches!(err, ChronError::LeaseOutOfRange(v) if v == bad),
            "{bad}: {err}"
        );
        let msg = err.to_string();
        assert!(msg.contains("60") && msg.contains("604800"), "{msg}");
    }
}

#[tokio::test]
async fn lease_flag_1_refused() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;

    let err = run_cn(
        &repo,
        &ChronisConfig::default(),
        &["claim", "t-0001", "--lease", "1"],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ChronError::LeaseOutOfRange(1)), "{err}");

    assert_eq!(repo.get_task("t-0001").unwrap().status, TaskStatus::Open);
    let events = raw_events(&repo, "t-0001").await;
    assert!(events.iter().all(|(t, _)| t != "workflow.claimed"));
}

#[tokio::test]
async fn config_lease_1_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".chronis")).unwrap();
    std::fs::write(
        dir.path().join(".chronis/config.toml"),
        "[claims]\nlease_secs = 1\n",
    )
    .unwrap();
    let config = ChronisConfig::load(dir.path()).unwrap();
    assert_eq!(config.claim_lease_secs(), Some(1));

    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    let err = run_cn(&repo, &config, &["claim", "t-0001"])
        .await
        .unwrap_err();
    assert!(matches!(err, ChronError::LeaseOutOfRange(1)), "{err}");
    assert_eq!(repo.get_task("t-0001").unwrap().status, TaskStatus::Open);
}

#[tokio::test]
async fn repo_refuses_out_of_range_lease() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    let err = repo.claim_task("t-0001", "a", Some(1)).await.unwrap_err();
    assert!(matches!(err, ChronError::LeaseOutOfRange(1)), "{err}");
    assert_eq!(repo.get_task("t-0001").unwrap().status, TaskStatus::Open);
}

#[tokio::test]
async fn lease_flag_0_is_unleased() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;

    run_cn(
        &repo,
        &config_with_lease(Some(600)),
        &["claim", "t-0001", "--lease", "0"],
    )
    .await
    .unwrap();

    let task = repo.get_task("t-0001").unwrap();
    assert_eq!(task.status, TaskStatus::InProgress);
    assert_eq!(task.lease_secs, None);
    assert!(task.claim_id.is_some());
    let events = raw_events(&repo, "t-0001").await;
    let (_, claimed) = events
        .iter()
        .find(|(t, _)| t == "workflow.claimed")
        .unwrap();
    assert!(claimed.get("lease_secs").is_none(), "{claimed}");
}

#[tokio::test]
async fn default_lease_is_7200() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    run_cn(&repo, &ChronisConfig::default(), &["claim", "t-0001"])
        .await
        .unwrap();
    let task = repo.get_task("t-0001").unwrap();
    assert_eq!(task.lease_secs, Some(7200));
    assert!(task.lease_renewed_at.is_some());
}

#[tokio::test]
async fn config_lease_used_and_flag_wins() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    create(&repo, "t-0002", TaskType::Task, None).await;
    let config = config_with_lease(Some(3600));

    run_cn(&repo, &config, &["claim", "t-0001"]).await.unwrap();
    run_cn(&repo, &config, &["claim", "t-0002", "--lease", "120"])
        .await
        .unwrap();

    assert_eq!(repo.get_task("t-0001").unwrap().lease_secs, Some(3600));
    assert_eq!(repo.get_task("t-0002").unwrap().lease_secs, Some(120));
}

#[tokio::test]
async fn cascade_children_each_get_a_lease() {
    let repo = setup().await;
    create(&repo, "t-epic", TaskType::Epic, None).await;
    create(&repo, "t-c1", TaskType::Task, Some("t-epic")).await;
    create(&repo, "t-c2", TaskType::Task, Some("t-epic")).await;

    run_cn(
        &repo,
        &ChronisConfig::default(),
        &["claim", "t-epic", "--cascade", "--lease", "600"],
    )
    .await
    .unwrap();

    for id in ["t-epic", "t-c1", "t-c2"] {
        let task = repo.get_task(id).unwrap();
        assert_eq!(task.status, TaskStatus::InProgress, "{id}");
        assert_eq!(task.lease_secs, Some(600), "{id}");
    }
}

#[tokio::test]
async fn every_written_event_has_at_and_nonce() {
    let repo = setup().await;
    create(&repo, "t-dep", TaskType::Task, None).await;
    create(&repo, "t-epic", TaskType::Epic, None).await;
    repo.create_task(&NewTask {
        priority: "p1",
        blocked_by: &["t-dep".to_string()],
        description: Some("d"),
        ..NewTask::new("t-0001", "work")
    })
    .await
    .unwrap();
    repo.edit_task(
        "t-0001",
        &TaskEdit {
            title: Some("renamed".into()),
            ..TaskEdit::default()
        },
    )
    .await
    .unwrap();
    repo.reparent_task("t-0001", Some("t-epic")).await.unwrap();
    repo.remove_dependency("t-0001", "t-dep").await.unwrap();
    repo.add_dependency("t-0001", "t-dep").await.unwrap();
    repo.claim_task("t-0001", "a", Some(7200)).await.unwrap();
    repo.release_task("t-0001", "b", Some("why")).await.unwrap();
    repo.claim_task("t-0001", "c", None).await.unwrap();
    repo.approve_task("t-0001").await.unwrap();
    repo.complete_task("t-0001", Some("done")).await.unwrap();
    repo.archive_task("t-0001").await.unwrap();
    repo.unarchive_task("t-0001").await.unwrap();

    let events = raw_events(&repo, "t-0001").await;
    let types: HashSet<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    for expected in [
        "task.created",
        "task.updated",
        "task.dependency.added",
        "task.dependency.removed",
        "workflow.claimed",
        "workflow.released",
        "workflow.approval.granted",
        "workflow.step.completed",
        "task.archived",
        "task.unarchived",
    ] {
        assert!(types.contains(expected), "missing {expected}");
    }

    let mut nonces = HashSet::new();
    let mut previous: Option<WriterTime> = None;
    for (event_type, payload) in &events {
        let at = payload["at"]
            .as_str()
            .unwrap_or_else(|| panic!("{event_type}: no at"));
        let at = WriterTime::parse(at).unwrap_or_else(|e| panic!("{event_type}: {e}"));
        let nonce = payload["nonce"]
            .as_str()
            .unwrap_or_else(|| panic!("{event_type}: no nonce"));
        Nonce::parse(nonce).unwrap_or_else(|e| panic!("{event_type}: {e}"));
        assert!(
            nonces.insert(nonce.to_string()),
            "{event_type}: nonce reused"
        );
        if let Some(prev) = previous {
            assert!(at > prev, "{event_type}: {at} not after {prev}");
        }
        previous = Some(at);
    }
}

#[tokio::test]
async fn hlc_never_stamps_earlier_than_greatest_at() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    repo.backend()
        .ingest(IngestEvent {
            entity_id: "t-0001",
            event_type: "task.updated",
            payload: json!({
                "title": "from the future",
                "at": "2999-01-01T00:00:00.000Z",
                "nonce": "0123456789abcdef0123456789abcdef",
            }),
            metadata: None,
            tenant_id: None,
        })
        .await
        .unwrap();

    repo.edit_task(
        "t-0001",
        &TaskEdit {
            title: Some("now".into()),
            ..TaskEdit::default()
        },
    )
    .await
    .unwrap();

    let events = raw_events(&repo, "t-0001").await;
    let (_, last) = events.last().unwrap();
    assert_eq!(last["at"], json!("2999-01-01T00:00:00.001Z"));
    assert_eq!(repo.get_task("t-0001").unwrap().title, "now");
}

#[tokio::test]
async fn claim_then_plain_release_leaves_task_open() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    repo.claim_task("t-0001", "holder", Some(7200))
        .await
        .unwrap();
    let claim_id = repo.get_task("t-0001").unwrap().claim_id.expect("claim id");

    repo.release_task("t-0001", "someone", None).await.unwrap();

    let task = repo.get_task("t-0001").unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.claimed_by, None);
    assert_eq!(task.claim_id, None);
    let events = raw_events(&repo, "t-0001").await;
    let (_, claimed) = events
        .iter()
        .find(|(t, _)| t == "workflow.claimed")
        .unwrap();
    let (_, released) = events
        .iter()
        .find(|(t, _)| t == "workflow.released")
        .unwrap();
    assert_eq!(claimed["nonce"], json!(claim_id));
    assert_eq!(released["claim_id"], json!(claim_id));
}

#[tokio::test]
async fn steal_judges_staleness_at_the_injected_clock() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;
    repo.claim_task("t-0001", "holder", Some(60)).await.unwrap();

    let err = steal_task(&*repo, "t-0001", "thief", 600)
        .await
        .unwrap_err();
    assert!(matches!(err, ChronError::NotStale { .. }), "{err}");

    let later = WriterTime::from_datetime(chrono::Utc::now() + chrono::Duration::seconds(120));
    let thief =
        CoreTaskRepository::with_clock(Arc::clone(repo.backend_arc()), Arc::new(FixedClock(later)));
    assert_eq!(
        steal_task(&thief, "t-0001", "thief", 600).await.unwrap(),
        "holder"
    );
    let task = repo.get_task("t-0001").unwrap();
    assert_eq!(task.claimed_by.as_deref(), Some("thief"));
    assert_eq!(task.lease_secs, Some(600));
}

#[tokio::test]
async fn web_api_claim_records_default_lease() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;

    let app = web::router(Arc::clone(&repo), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/api/tasks/t-0001/claim"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    server.abort();

    let task = repo.get_task("t-0001").unwrap();
    assert_eq!(task.status, TaskStatus::InProgress);
    assert_eq!(task.lease_secs, Some(7200));
}

#[tokio::test]
async fn web_api_claim_refuses_out_of_range_config() {
    let repo = setup().await;
    create(&repo, "t-0001", TaskType::Task, None).await;

    let app = web::router(Arc::clone(&repo), Some(1));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/api/tasks/t-0001/claim"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    server.abort();
    assert_eq!(repo.get_task("t-0001").unwrap().status, TaskStatus::Open);
}
