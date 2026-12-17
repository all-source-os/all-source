//! Levels, confidence and the level rules on create, edit and reparent
//! (ADR-024 §4, §7), in process and through the built binary.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allsource_core::embedded::{Config, EmbeddedCore, Query};
use chronis::{
    domain::{
        error::ChronError,
        levels::LevelRule,
        repository::{NewTask, TaskRepository},
        task::{Confidence, Level, Task, TaskType},
    },
    infrastructure::{
        backend::CoreBackend, config::ChronisConfig, core_task_repo::CoreTaskRepository,
        projection::TaskProjection,
    },
    presentation::{cli::Cli, dispatch::dispatch},
};
use clap::Parser;
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};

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

async fn seed(
    repo: &CoreTaskRepository,
    id: &str,
    task_type: TaskType,
    level: Option<Level>,
    parent: Option<&str>,
) {
    repo.create_task(&NewTask {
        task_type,
        level,
        parent,
        ..NewTask::new(id, id)
    })
    .await
    .unwrap();
}

async fn seed_goal(repo: &CoreTaskRepository, id: &str, parent: Option<&str>) {
    seed(repo, id, TaskType::Epic, Some(Level::Goal), parent).await;
}

async fn seed_bet(repo: &CoreTaskRepository, id: &str, parent: Option<&str>) {
    seed(repo, id, TaskType::Epic, Some(Level::Bet), parent).await;
}

async fn cn(repo: &CoreTaskRepository, args: &[&str]) -> Result<(), ChronError> {
    let mut argv = vec!["cn"];
    argv.extend_from_slice(args);
    let cli = Cli::try_parse_from(argv).expect("cli parses");
    dispatch(
        &cli.command,
        repo,
        Path::new("."),
        &ChronisConfig::default(),
        true,
    )
    .await
}

fn by_title(repo: &CoreTaskRepository, title: &str) -> Option<Task> {
    repo.list_tasks_all(None)
        .unwrap()
        .into_iter()
        .find(|t| t.title == title)
}

fn rules(err: &ChronError) -> Vec<LevelRule> {
    match err {
        ChronError::LevelRule { violations, .. } => violations.iter().map(|(_, r)| *r).collect(),
        other => panic!("expected LevelRule, got {other}"),
    }
}

async fn event_count(repo: &CoreTaskRepository, id: &str) -> usize {
    repo.backend()
        .query(Query::new().entity_id(id))
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn hierarchy_rule_1_goal_under_epic_refused_then_forced() {
    let repo = setup().await;
    seed(&repo, "t-e1", TaskType::Epic, None, None).await;

    let args = ["task", "create", "G", "--level", "goal", "--parent", "t-e1"];
    let err = cn(&repo, &args).await.unwrap_err();
    assert_eq!(rules(&err), vec![LevelRule::GoalParent]);
    let msg = err.to_string();
    assert!(msg.contains("rule 1") && msg.contains("--force"), "{msg}");
    assert!(by_title(&repo, "G").is_none());

    let mut forced = args.to_vec();
    forced.push("--force");
    cn(&repo, &forced).await.unwrap();
    assert_eq!(by_title(&repo, "G").unwrap().level, Some(Level::Goal));
}

#[tokio::test]
async fn hierarchy_rule_2_bet_without_goal_refused_then_forced() {
    let repo = setup().await;
    let err = cn(&repo, &["task", "create", "B", "--level", "bet"])
        .await
        .unwrap_err();
    assert_eq!(rules(&err), vec![LevelRule::BetParent]);
    assert!(err.to_string().contains("rule 2"));
    assert!(by_title(&repo, "B").is_none());

    cn(&repo, &["task", "create", "B", "--level", "bet", "--force"])
        .await
        .unwrap();
    assert_eq!(by_title(&repo, "B").unwrap().level, Some(Level::Bet));
}

#[tokio::test]
async fn hierarchy_rule_3_task_under_goal_refused_on_create_and_reparent() {
    let repo = setup().await;
    seed_goal(&repo, "t-g1", None).await;
    seed(&repo, "t-t1", TaskType::Task, None, None).await;

    let err = cn(&repo, &["task", "create", "T", "--parent", "t-g1"])
        .await
        .unwrap_err();
    assert_eq!(rules(&err), vec![LevelRule::GoalChildren]);

    let before = event_count(&repo, "t-t1").await;
    let err = cn(&repo, &["task", "reparent", "t-t1", "t-g1"])
        .await
        .unwrap_err();
    assert_eq!(rules(&err), vec![LevelRule::GoalChildren]);
    assert!(err.to_string().contains("rule 3"));
    assert_eq!(event_count(&repo, "t-t1").await, before, "refusal wrote");

    cn(&repo, &["task", "reparent", "t-t1", "t-g1", "--force"])
        .await
        .unwrap();
    assert_eq!(
        repo.get_task("t-t1").unwrap().parent.as_deref(),
        Some("t-g1")
    );
}

#[tokio::test]
async fn hierarchy_rule_4_level_with_non_epic_type_refused_then_forced() {
    let repo = setup().await;
    let err = cn(
        &repo,
        &["task", "create", "X", "--level", "goal", "-t", "task"],
    )
    .await
    .unwrap_err();
    assert_eq!(rules(&err), vec![LevelRule::LevelledIsEpic]);
    assert!(err.to_string().contains("rule 4"));

    cn(
        &repo,
        &[
            "task", "create", "X", "--level", "goal", "-t", "task", "--force",
        ],
    )
    .await
    .unwrap();
    let x = by_title(&repo, "X").unwrap();
    assert_eq!((x.task_type, x.level), (TaskType::Task, Some(Level::Goal)));
}

#[tokio::test]
async fn hierarchy_type_task_on_a_levelled_record_refused() {
    let repo = setup().await;
    seed_goal(&repo, "t-g1", None).await;
    let before = event_count(&repo, "t-g1").await;

    let err = cn(&repo, &["task", "edit", "t-g1", "--type", "task"])
        .await
        .unwrap_err();
    assert_eq!(rules(&err), vec![LevelRule::LevelledIsEpic]);
    assert_eq!(event_count(&repo, "t-g1").await, before);

    cn(
        &repo,
        &["task", "edit", "t-g1", "--type", "task", "--force"],
    )
    .await
    .unwrap();
    assert_eq!(repo.get_task("t-g1").unwrap().task_type, TaskType::Task);
}

#[tokio::test]
async fn hierarchy_edit_level_goal_on_a_parent_of_tasks_names_the_child() {
    let repo = setup().await;
    seed(&repo, "t-e1", TaskType::Epic, None, None).await;
    seed(&repo, "t-t1", TaskType::Task, None, Some("t-e1")).await;

    let err = cn(&repo, &["task", "edit", "t-e1", "--level", "goal"])
        .await
        .unwrap_err();
    match &err {
        ChronError::LevelRule { violations, .. } => {
            assert_eq!(violations, &vec![("t-t1".into(), LevelRule::GoalChildren)]);
        }
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn hierarchy_bet_under_goal_and_epic_under_bet_reparent_without_warning() {
    let repo = setup().await;
    seed_goal(&repo, "t-g1", None).await;
    seed_bet(&repo, "t-b1", Some("t-g1")).await;
    seed_bet(&repo, "t-b2", Some("t-g1")).await;
    seed(&repo, "t-e1", TaskType::Epic, None, Some("t-b2")).await;
    seed(&repo, "t-k1", TaskType::Task, None, Some("t-e1")).await;
    seed(&repo, "t-k2", TaskType::Task, None, Some("t-b2")).await;

    cn(&repo, &["task", "reparent", "t-e1", "t-b1"])
        .await
        .unwrap();
    seed_goal(&repo, "t-g2", None).await;
    cn(&repo, &["task", "reparent", "t-b2", "t-g2"])
        .await
        .unwrap();
    assert_eq!(
        repo.get_task("t-b2").unwrap().parent.as_deref(),
        Some("t-g2")
    );
}

#[tokio::test]
async fn hierarchy_create_level_goal_without_type_is_epic() {
    let repo = setup().await;
    cn(
        &repo,
        &[
            "task",
            "create",
            "Goal",
            "--level",
            "goal",
            "--confidence",
            "sand",
        ],
    )
    .await
    .unwrap();
    let goal = by_title(&repo, "Goal").unwrap();
    assert_eq!(goal.task_type, TaskType::Epic);
    assert_eq!(goal.level, Some(Level::Goal));
    assert_eq!(goal.confidence, Some(Confidence::Sand));

    cn(&repo, &["task", "create", "Plain"]).await.unwrap();
    assert_eq!(by_title(&repo, "Plain").unwrap().task_type, TaskType::Task);
}

#[test]
fn hierarchy_cli_rejects_unknown_level_and_confidence() {
    let err = Cli::try_parse_from(["cn", "task", "create", "x", "--level", "epic"])
        .err()
        .expect("--level epic parsed");
    assert!(err.to_string().contains("unknown level: epic"), "{err}");

    let err = Cli::try_parse_from(["cn", "task", "create", "x", "--confidence", "high"])
        .err()
        .expect("--confidence high parsed");
    assert!(
        err.to_string().contains("unknown confidence: high"),
        "{err}"
    );

    assert!(
        Cli::try_parse_from(["cn", "task", "edit", "t", "--level", "bet", "--clear-level"])
            .is_err()
    );
    assert!("goal".parse::<Level>().is_ok());
    assert!(matches!(
        "epic".parse::<Level>(),
        Err(ChronError::InvalidLevel(v)) if v == "epic"
    ));
    assert!(matches!(
        "high".parse::<Confidence>(),
        Err(ChronError::InvalidConfidence(v)) if v == "high"
    ));
}

#[tokio::test]
async fn hierarchy_clear_level_sends_null_and_the_fold_clears() {
    let repo = setup().await;
    seed_goal(&repo, "t-g1", None).await;
    cn(&repo, &["task", "edit", "t-g1", "--confidence", "rock"])
        .await
        .unwrap();
    assert_eq!(
        repo.get_task("t-g1").unwrap().confidence,
        Some(Confidence::Rock)
    );

    cn(
        &repo,
        &[
            "task",
            "edit",
            "t-g1",
            "--clear-level",
            "--clear-confidence",
        ],
    )
    .await
    .unwrap();

    let events = repo
        .backend()
        .query(Query::new().entity_id("t-g1"))
        .await
        .unwrap();
    let last: &Value = &events.last().unwrap().payload;
    assert_eq!(last.get("level"), Some(&json!(null)));
    assert_eq!(last.get("confidence"), Some(&json!(null)));
    let row = repo.get_task("t-g1").unwrap();
    assert_eq!((row.level, row.confidence), (None, None));
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_bin(dir: &Path, args: &[&str]) -> (ExitStatus, String, String) {
    let stdout = NamedTempFile::new_in(dir).unwrap();
    let stderr = NamedTempFile::new_in(dir).unwrap();
    let mut child = OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_cn"))
            .args(["--toon", "--timeout", "15"])
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("CN_AGENT_ID", "levels-test")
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

fn ok(dir: &Path, args: &[&str]) -> String {
    let (status, stdout, stderr) = run_bin(dir, args);
    assert!(status.success(), "cn {args:?}: {status}; {stderr}");
    stdout
}

fn created_id(out: &str) -> String {
    out.trim_end().split(':').nth(2).unwrap().to_string()
}

fn show(dir: &Path, id: &str) -> BTreeMap<String, String> {
    ok(dir, &["show", id])
        .lines()
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn hierarchy_binary_round_trip_goal_bet_epic() {
    let dir: TempDir = tempfile::tempdir().unwrap();
    let d = dir.path();
    ok(d, &["init"]);

    let goal_out = ok(
        d,
        &[
            "task",
            "create",
            "Ship roadmap",
            "--level",
            "goal",
            "--confidence",
            "sand",
        ],
    );
    assert!(goal_out.starts_with("created:epic:"), "{goal_out}");
    let goal = created_id(&goal_out);

    let bet = created_id(&ok(
        d,
        &[
            "task",
            "create",
            "Levels",
            "--level",
            "bet",
            "--confidence",
            "rock",
            "--parent",
            &goal,
        ],
    ));
    let epic = created_id(&ok(
        d,
        &["task", "create", "CLI", "-t", "epic", "--parent", &bet],
    ));

    let (status, stdout, stderr) = run_bin(d, &["task", "create", "Loose", "--level", "bet"]);
    assert!(!status.success(), "{stdout}");
    assert!(
        stderr.contains("rule 2") && stderr.contains("--force"),
        "{stderr}"
    );

    let g = show(d, &goal);
    assert_eq!(g["type"], "epic");
    assert_eq!(g["level"], "goal");
    assert_eq!(g["confidence"], "sand");
    let b = show(d, &bet);
    assert_eq!(b["level"], "bet");
    assert_eq!(b["confidence"], "rock");
    assert_eq!(b["parent"], goal);
    let e = show(d, &epic);
    assert_eq!(e["type"], "epic");
    assert_eq!(e["parent"], bet);
    assert!(!e.contains_key("level"), "{e:?}");
}
