use std::sync::Arc;

use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent};
use chronis::{
    domain::{
        repository::TaskRepository,
        task::TaskType,
        tolerant::{ReadField, ReadWarning},
    },
    infrastructure::{
        backend::CoreBackend, core_task_repo::CoreTaskRepository, projection::TaskProjection,
    },
    presentation::toon,
};
use serde_json::{Value, json};

async fn setup() -> CoreTaskRepository {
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
    CoreTaskRepository::new(Arc::new(CoreBackend::new_embedded(core)))
}

async fn created(repo: &CoreTaskRepository, id: &str, payload: Value) {
    repo.backend()
        .ingest(IngestEvent {
            entity_id: id,
            event_type: "task.created",
            payload,
            metadata: None,
            tenant_id: None,
        })
        .await
        .expect("ingest");
}

#[tokio::test]
async fn tolerant_repo_reads_unknown_task_type_as_epic_with_one_warning() {
    let repo = setup().await;
    created(
        &repo,
        "t-goal1",
        json!({"title": "newer", "priority": "p1", "task_type": "goal"}),
    )
    .await;
    created(
        &repo,
        "t-goal2",
        json!({"title": "newer too", "priority": "p1", "task_type": "goal"}),
    )
    .await;
    created(
        &repo,
        "t-old1",
        json!({"title": "older", "priority": "p2", "task_type": "task"}),
    )
    .await;

    let tasks = repo.list_tasks(None).expect("list survives unknown type");
    assert_eq!(tasks.len(), 3);
    let goal = tasks.iter().find(|t| t.id == "t-goal1").expect("goal row");
    assert_eq!(goal.task_type, TaskType::Epic);
    assert_eq!(goal.task_type_raw.as_deref(), Some("goal"));

    let warnings = repo.take_warnings();
    assert_eq!(
        warnings,
        [ReadWarning {
            field: ReadField::TaskType,
            raw: "goal".into(),
        }]
    );
    assert!(repo.take_warnings().is_empty(), "drained once per command");
}

#[tokio::test]
async fn tolerant_task_type_raw_reaches_json_and_show() {
    let repo = setup().await;
    created(
        &repo,
        "t-goal3",
        json!({"title": "newer", "priority": "p1", "task_type": "goal"}),
    )
    .await;

    let detail = repo.get_task_detail("t-goal3").await.expect("detail");
    let json = serde_json::to_value(&detail).expect("json");
    assert_eq!(json["task"]["task_type_raw"], json!("goal"));

    let shown = toon::task_detail(&detail);
    assert!(shown.contains("type:epic\n"), "{shown}");
    assert!(shown.contains("task_type_raw:goal\n"), "{shown}");
}

#[tokio::test]
async fn tolerant_show_omits_raw_line_for_known_type() {
    let repo = setup().await;
    created(
        &repo,
        "t-old2",
        json!({"title": "older", "priority": "p2", "task_type": "bug"}),
    )
    .await;
    let detail = repo.get_task_detail("t-old2").await.expect("detail");
    assert!(!toon::task_detail(&detail).contains("task_type_raw"));
}

#[tokio::test]
async fn tolerant_repo_still_fails_a_malformed_row_naming_it() {
    let repo = setup().await;
    created(
        &repo,
        "t-bad1",
        json!({"title": "broken", "priority": "p9", "task_type": "task"}),
    )
    .await;

    let err = repo.list_tasks(None).expect_err("malformed row fails");
    assert!(err.to_string().contains("t-bad1"), "{err}");
    let err = repo.get_task("t-bad1").expect_err("malformed row fails");
    assert!(err.to_string().contains("t-bad1"), "{err}");
}
