//! ADR-024 §9: the `cn serve` roadmap tab, and the escaping every web partial
//! applies to values from the stream.

use std::sync::Arc;

use allsource_core::embedded::{Config, EmbeddedCore};
use chronis::{
    domain::{
        repository::{NewTask, TaskRepository},
        task::{Confidence, Level, LinkKind, TaskType},
    },
    infrastructure::{
        backend::CoreBackend, core_task_repo::CoreTaskRepository, projection::TaskProjection,
    },
    presentation::web,
};

const SCRIPT_TITLE: &str = "\"><script>alert(1)</script>";
const EVIL_ID: &str = "t-<b>\"'";
const EVIL_ID_TEXT: &str = "t-&lt;b&gt;&quot;&#39;";
const EVIL_ID_URL: &str = "t-%3Cb%3E%22%27";
const HTTPS: &str = "https://example.com/a?b=1&c=2";

async fn setup() -> Arc<CoreTaskRepository> {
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
    Arc::new(CoreTaskRepository::new(Arc::new(
        CoreBackend::new_embedded(core).with_task_projection(projection),
    )))
}

async fn seed(repo: &CoreTaskRepository) {
    repo.create_task(&NewTask {
        task_type: TaskType::Epic,
        level: Some(Level::Goal),
        ..NewTask::new("t-goal", "the goal")
    })
    .await
    .unwrap();
    repo.create_task(&NewTask {
        task_type: TaskType::Epic,
        level: Some(Level::Bet),
        confidence: Some(Confidence::Rock),
        parent: Some("t-goal"),
        ..NewTask::new("t-bet", "the bet")
    })
    .await
    .unwrap();
    repo.create_task(&NewTask {
        task_type: TaskType::Epic,
        parent: Some("t-bet"),
        ..NewTask::new("t-epic", "the epic")
    })
    .await
    .unwrap();
    repo.create_task(&NewTask {
        parent: Some("t-epic"),
        ..NewTask::new("t-xss", SCRIPT_TITLE)
    })
    .await
    .unwrap();
    repo.create_task(&NewTask {
        parent: Some("t-epic"),
        ..NewTask::new(EVIL_ID, "evil id")
    })
    .await
    .unwrap();
    repo.create_task(&NewTask {
        task_type: TaskType::Epic,
        ..NewTask::new("t-loose", "unanchored epic")
    })
    .await
    .unwrap();
    // `add_link` writes the event as given; `cn link add` is what validates.
    repo.add_link("t-xss", "javascript:alert(1)", &LinkKind::Url, "test")
        .await
        .unwrap();
    repo.add_link("t-xss", HTTPS, &LinkKind::Url, "test")
        .await
        .unwrap();
}

async fn get(repo: &Arc<CoreTaskRepository>, path: &str) -> (u16, String) {
    let app = web::router(Arc::clone(repo), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let resp = reqwest::get(format!("http://{addr}{path}")).await.unwrap();
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap();
    server.abort();
    (status, body)
}

fn hrefs(body: &str) -> Vec<&str> {
    body.split("href=\"")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap_or(""))
        .collect()
}

fn assert_evil_id_escaped(body: &str) {
    assert!(!body.contains("<b>"), "{body}");
    assert!(!body.contains(EVIL_ID), "{body}");
    assert!(body.contains(EVIL_ID_TEXT), "{body}");
    assert!(
        body.contains(&format!("hx-get=\"/partials/task-detail/{EVIL_ID_URL}\"")),
        "{body}"
    );
}

#[tokio::test]
async fn roadmap_web_partial_escapes_and_links_https_only() {
    let repo = setup().await;
    seed(&repo).await;
    let (status, body) = get(&repo, "/partials/roadmap").await;
    assert_eq!(status, 200, "{body}");

    assert!(!body.contains("<script"), "{body}");
    assert!(
        body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{body}"
    );
    for href in hrefs(&body) {
        assert!(!href.contains("javascript:"), "{href} in {body}");
    }
    assert!(body.contains("javascript:alert(1)"), "{body}");
    assert!(
        body.contains("<a href=\"https://example.com/a?b=1&amp;c=2\" rel=\"noopener noreferrer\""),
        "{body}"
    );
    assert_evil_id_escaped(&body);
}

#[tokio::test]
async fn roadmap_web_partial_shows_the_fold() {
    let repo = setup().await;
    seed(&repo).await;
    let (_, body) = get(&repo, "/partials/roadmap").await;
    let goal = body.find("t-goal").expect("goal");
    let bet = body.find("t-bet").expect("bet");
    let epic = body.find("t-epic").expect("epic");
    let task = body.find("t-xss").expect("task");
    assert!(goal < bet && bet < epic && epic < task, "{body}");
    assert!(body.contains("candidate"), "{body}");
    assert!(body.contains("rock"), "{body}");
    assert!(body.contains("Unanchored"), "{body}");
    let unanchored = body.find("Unanchored").unwrap();
    assert!(body[unanchored..].contains("t-loose"), "{body}");
    assert!(body.contains("no goal ancestor"), "{body}");
    assert!(body.contains("0/4"), "goal done/total: {body}");
}

#[tokio::test]
async fn roadmap_web_goal_filter() {
    let repo = setup().await;
    seed(&repo).await;
    let (status, body) = get(&repo, "/partials/roadmap?goal=t-goal").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("t-goal") && !body.contains("t-loose"),
        "{body}"
    );
    let (status, _) = get(&repo, "/partials/roadmap?goal=t-bet").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn roadmap_web_page_and_nav() {
    let repo = setup().await;
    let (status, page) = get(&repo, "/roadmap").await;
    assert_eq!(status, 200);
    assert!(page.contains("hx-get=\"/partials/roadmap\""), "{page}");
    for path in ["/", "/kanban", "/graph", "/tree", "/roadmap"] {
        let (_, page) = get(&repo, path).await;
        assert!(page.contains("href=\"/roadmap\""), "{path}: nav");
    }
}

#[tokio::test]
async fn web_tree_partial_escapes_id() {
    let repo = setup().await;
    seed(&repo).await;
    let (_, body) = get(&repo, "/partials/tree").await;
    assert_evil_id_escaped(&body);
}

#[tokio::test]
async fn web_kanban_partial_escapes_id() {
    let repo = setup().await;
    seed(&repo).await;
    let (_, body) = get(&repo, "/partials/kanban").await;
    assert_evil_id_escaped(&body);
    assert!(
        body.contains(&format!("hx-post=\"/api/tasks/{EVIL_ID_URL}/claim\"")),
        "{body}"
    );
}

#[tokio::test]
async fn web_task_detail_partial_escapes_id() {
    let repo = setup().await;
    seed(&repo).await;
    let (status, body) = get(&repo, &format!("/partials/task-detail/{EVIL_ID_URL}")).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains("<b>"), "{body}");
    assert!(body.contains(EVIL_ID_TEXT), "{body}");
    assert!(
        body.contains(&format!("hx-post=\"/api/tasks/{EVIL_ID_URL}/done\"")),
        "{body}"
    );
}

#[tokio::test]
async fn web_task_list_and_graph_partials_escape_id() {
    let repo = setup().await;
    seed(&repo).await;
    for path in ["/partials/task-list", "/partials/graph"] {
        let (_, body) = get(&repo, path).await;
        assert_evil_id_escaped(&body);
    }
}
