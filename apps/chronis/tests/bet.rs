//! `cn bet place` / `cn bet withdraw` and read-time placement (ADR-024 §4, §10),
//! through the fold, the application with a fake `HumanPresence`, and the built binary.

use std::{
    fs,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allsource_core::{
    application::services::projection::Projection,
    domain::entities::Event,
    embedded::{Config, EmbeddedCore, IngestEvent, Query},
};
use chronis::{
    application::bet_task::{BetActor, place_bet, withdraw_bet},
    domain::{
        bet::{BetCheck, BetPrompt, HumanPresence},
        error::ChronError,
        repository::{NewTask, TaskEdit, TaskRepository},
        task::{Confidence, Level, TaskType},
    },
    infrastructure::{
        backend::CoreBackend, core_task_repo::CoreTaskRepository, projection::TaskProjection,
    },
};
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};

const GOAL: &str = "t-goal";
const BET: &str = "t-bet";

fn stamp(sec: u32) -> String {
    format!("2026-12-17T10:00:{sec:02}.000Z")
}

fn ev(entity: &str, event_type: &str, mut payload: Value, sec: u32, n: u128) -> Event {
    payload["at"] = json!(stamp(sec));
    payload["nonce"] = json!(format!("{n:032x}"));
    Event::reconstruct_from_strings(
        uuid::Uuid::new_v4(),
        event_type.to_string(),
        entity.to_string(),
        "default".to_string(),
        payload,
        chrono::Utc::now(),
        None,
        1,
    )
}

fn creates() -> Vec<Event> {
    vec![
        ev(
            GOAL,
            "task.created",
            json!({"title": "g", "priority": "p2", "task_type": "epic", "level": "goal"}),
            0,
            1,
        ),
        ev(
            "t-goal2",
            "task.created",
            json!({"title": "g2", "priority": "p2", "task_type": "epic", "level": "goal"}),
            0,
            2,
        ),
        ev(
            BET,
            "task.created",
            json!({"title": "b", "priority": "p2", "task_type": "epic", "level": "bet",
                   "confidence": "rock", "parent": GOAL}),
            1,
            3,
        ),
    ]
}

fn placed(sec: u32, n: u128) -> Event {
    ev(
        BET,
        "task.bet.placed",
        json!({"placed_by": "ann@box", "agent_id": "ann@box", "confirmation": "tty",
               "parent": GOAL, "level": "bet", "confidence": "rock"}),
        sec,
        n,
    )
}

fn withdrawn(sec: u32, n: u128) -> Event {
    ev(
        BET,
        "task.bet.withdrawn",
        json!({"withdrawn_by": "ann@box", "reason": "reshaped", "agent_id": "ann@box",
               "confirmation": "tty"}),
        sec,
        n,
    )
}

fn update(sec: u32, n: u128, payload: Value) -> Event {
    ev(BET, "task.updated", payload, sec, n)
}

/// (bet_placed_by, bet_placed_at, bet_unplaced_reason) of the bet after folding.
fn placement(events: &[&Event]) -> (Value, Value, Value) {
    let proj = TaskProjection::new();
    for e in events {
        proj.process(e).expect("process");
    }
    let row = proj.get_state(BET).expect("row");
    let all = proj.get_state("__all").expect("all");
    let from_all = all["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == BET)
        .cloned()
        .unwrap();
    let pick = |r: &Value| {
        (
            r.get("bet_placed_by").cloned().unwrap_or(Value::Null),
            r.get("bet_placed_at").cloned().unwrap_or(Value::Null),
            r.get("bet_unplaced_reason").cloned().unwrap_or(Value::Null),
        )
    };
    assert_eq!(pick(&row), pick(&from_all), "single and __all reads differ");
    pick(&row)
}

/// Two stores get the same events after the creates, one forward, one reversed.
fn converge(rest: &[Event]) -> (Value, Value, Value) {
    let base = creates();
    let forward: Vec<&Event> = base.iter().chain(rest.iter()).collect();
    let backward: Vec<&Event> = base.iter().chain(rest.iter().rev()).collect();
    let a = placement(&forward);
    let b = placement(&backward);
    assert_eq!(a, b, "stores diverged");
    a
}

fn is_placed(p: &(Value, Value, Value)) -> bool {
    p.0 == json!("ann@box")
}

#[test]
fn bet_fold_placement_is_placed_with_writer_time() {
    let p = converge(&[placed(10, 10)]);
    assert_eq!(
        p,
        (json!("ann@box"), json!(stamp(10)), Value::Null),
        "placed bet"
    );
}

#[test]
fn bet_fold_placement_vs_concurrent_confidence_edit_converges_both_orders() {
    for edit_sec in [5, 15] {
        let p = converge(&[
            placed(10, 10),
            update(edit_sec, 20, json!({"confidence": "sand"})),
        ]);
        assert!(!is_placed(&p), "sand at {edit_sec}: {p:?}");
        assert_eq!(p.2, json!("confidence changed after placement"));
    }
    let p = converge(&[placed(10, 10), update(15, 20, json!({"title": "renamed"}))]);
    assert!(is_placed(&p), "a title edit keeps it placed: {p:?}");
}

#[test]
fn bet_fold_confidence_sand_then_rock_after_placement_is_not_placed() {
    let p = converge(&[
        placed(10, 10),
        update(15, 20, json!({"confidence": "sand"})),
        update(20, 30, json!({"confidence": "rock"})),
    ]);
    assert!(!is_placed(&p), "{p:?}");
    assert_eq!(p.2, json!("confidence changed after placement"));
}

#[test]
fn bet_fold_reparent_after_placement_is_a_candidate_with_reason() {
    let p = converge(&[placed(10, 10), update(15, 20, json!({"parent": "t-goal2"}))]);
    assert_eq!(
        p,
        (
            Value::Null,
            Value::Null,
            json!("parent changed after placement")
        )
    );
}

#[test]
fn bet_fold_withdraw_and_re_place_follow_the_greatest_key() {
    let p = converge(&[placed(10, 10), withdrawn(20, 20)]);
    assert_eq!(p, (Value::Null, Value::Null, json!("reshaped")));
    let p = converge(&[placed(10, 10), withdrawn(20, 20), placed(30, 30)]);
    assert_eq!(p.0, json!("ann@box"));
    assert_eq!(p.1, json!(stamp(30)));
}

#[test]
fn bet_fold_a_malformed_placement_is_dropped_with_a_warning() {
    let proj = TaskProjection::new();
    for e in creates() {
        proj.process(&e).unwrap();
    }
    proj.process(&ev(BET, "task.bet.placed", json!({"placed_by": 7}), 10, 10))
        .unwrap();
    let row = proj.get_state(BET).unwrap();
    assert!(row.get("bet_placed_by").is_none(), "{row}");
    assert!(
        proj.fold_warnings()
            .iter()
            .any(|w| w.event_type == "task.bet.placed"),
        "no warning"
    );
}

struct Fake {
    tty: bool,
    env: Vec<(&'static str, &'static str)>,
    line: Option<String>,
    shown: Vec<BetPrompt>,
}

impl Fake {
    fn human(line: &str) -> Self {
        Self {
            tty: true,
            env: Vec::new(),
            line: Some(line.to_string()),
            shown: Vec::new(),
        }
    }
}

impl HumanPresence for Fake {
    fn stdin_is_terminal(&self) -> bool {
        self.tty
    }
    fn stdout_is_terminal(&self) -> bool {
        self.tty
    }
    fn env(&self, name: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| (*v).to_string())
    }
    fn show(&mut self, prompt: &BetPrompt) {
        self.shown.push(prompt.clone());
    }
    fn read_line(&mut self) -> Option<String> {
        self.line.clone()
    }
}

const ACTOR: BetActor<'static> = BetActor {
    human: "ann@box",
    agent_id: "ann@env",
};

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

async fn seed(repo: &CoreTaskRepository, confidence: Confidence) {
    repo.create_task(&NewTask {
        task_type: TaskType::Epic,
        level: Some(Level::Goal),
        ..NewTask::new(GOAL, "the goal")
    })
    .await
    .unwrap();
    repo.create_task(&NewTask {
        task_type: TaskType::Epic,
        level: Some(Level::Bet),
        confidence: Some(confidence),
        parent: Some(GOAL),
        ..NewTask::new(BET, "the bet")
    })
    .await
    .unwrap();
}

async fn bet_events(repo: &CoreTaskRepository) -> Vec<(String, Value)> {
    repo.backend()
        .query(Query::new().entity_id(BET))
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type.starts_with("task.bet."))
        .map(|e| (e.event_type, e.payload))
        .collect()
}

fn refused_check(result: Result<(), ChronError>) -> BetCheck {
    match result {
        Err(ChronError::BetGuard(r)) => r.check,
        other => panic!("expected BetGuard, got {other:?}"),
    }
}

#[tokio::test]
async fn bet_place_happy_path_writes_the_snapshot_with_tty_confirmation() {
    let repo = setup().await;
    seed(&repo, Confidence::Rock).await;
    let mut p = Fake::human(BET);
    place_bet(&repo, &mut p, BET, &ACTOR).await.expect("placed");

    assert_eq!(p.shown.len(), 1);
    assert_eq!(p.shown[0].goal_title, "the goal");
    let events = bet_events(&repo).await;
    assert_eq!(events.len(), 1);
    let (event_type, payload) = &events[0];
    assert_eq!(event_type, "task.bet.placed");
    for (field, want) in [
        ("placed_by", "ann@box"),
        ("agent_id", "ann@env"),
        ("confirmation", "tty"),
        ("parent", GOAL),
        ("level", "bet"),
        ("confidence", "rock"),
    ] {
        assert_eq!(payload[field], json!(want), "{field}: {payload}");
    }
    assert!(payload["at"].is_string() && payload["nonce"].is_string());

    let bet = repo.get_task(BET).unwrap();
    assert_eq!(bet.bet_placed_by.as_deref(), Some("ann@box"));
    assert!(bet.bet_placed_at.is_some());
    assert_eq!(bet.bet_unplaced_reason, None);
}

#[tokio::test]
async fn bet_withdraw_happy_path_writes_reason_and_unplaces() {
    let repo = setup().await;
    seed(&repo, Confidence::Rock).await;
    place_bet(&repo, &mut Fake::human(BET), BET, &ACTOR)
        .await
        .unwrap();
    withdraw_bet(&repo, &mut Fake::human(BET), BET, "reshaped", &ACTOR)
        .await
        .expect("withdrawn");

    let events = bet_events(&repo).await;
    let (event_type, payload) = events.last().unwrap();
    assert_eq!(event_type, "task.bet.withdrawn");
    for (field, want) in [
        ("withdrawn_by", "ann@box"),
        ("reason", "reshaped"),
        ("agent_id", "ann@env"),
        ("confirmation", "tty"),
    ] {
        assert_eq!(payload[field], json!(want), "{field}: {payload}");
    }
    let bet = repo.get_task(BET).unwrap();
    assert_eq!(bet.bet_placed_by, None);
    assert_eq!(bet.bet_unplaced_reason.as_deref(), Some("reshaped"));
}

#[tokio::test]
async fn bet_guard_refusals_emit_nothing() {
    let repo = setup().await;
    seed(&repo, Confidence::Sand).await;
    assert_eq!(
        refused_check(place_bet(&repo, &mut Fake::human(BET), BET, &ACTOR).await),
        BetCheck::State
    );
    assert_eq!(
        refused_check(place_bet(&repo, &mut Fake::human(GOAL), GOAL, &ACTOR).await),
        BetCheck::Record
    );
    assert_eq!(
        refused_check(place_bet(&repo, &mut Fake::human("t-none"), "t-none", &ACTOR).await),
        BetCheck::Record
    );

    repo.edit_task(
        BET,
        &TaskEdit {
            confidence: Some(Some(Confidence::Rock)),
            ..TaskEdit::default()
        },
    )
    .await
    .unwrap();
    let mut no_tty = Fake {
        tty: false,
        ..Fake::human(BET)
    };
    assert_eq!(
        refused_check(place_bet(&repo, &mut no_tty, BET, &ACTOR).await),
        BetCheck::Terminal
    );
    let mut agent = Fake {
        env: vec![("CLAUDECODE", "1")],
        ..Fake::human(BET)
    };
    assert_eq!(
        refused_check(place_bet(&repo, &mut agent, BET, &ACTOR).await),
        BetCheck::AgentMarker
    );
    assert_eq!(
        refused_check(place_bet(&repo, &mut Fake::human("t-bat"), BET, &ACTOR).await),
        BetCheck::Confirmation
    );
    assert_eq!(
        refused_check(withdraw_bet(&repo, &mut Fake::human(BET), BET, "x", &ACTOR).await),
        BetCheck::State
    );
    assert!(bet_events(&repo).await.is_empty());
}

#[tokio::test]
async fn bet_edit_to_sand_and_back_after_placement_reads_as_candidate() {
    let repo = setup().await;
    seed(&repo, Confidence::Rock).await;
    place_bet(&repo, &mut Fake::human(BET), BET, &ACTOR)
        .await
        .unwrap();
    for c in [Confidence::Sand, Confidence::Rock] {
        repo.edit_task(
            BET,
            &TaskEdit {
                confidence: Some(Some(c)),
                ..TaskEdit::default()
            },
        )
        .await
        .unwrap();
    }
    let bet = repo.get_task(BET).unwrap();
    assert_eq!(bet.bet_placed_by, None);
    assert_eq!(
        bet.bet_unplaced_reason.as_deref(),
        Some("confidence changed after placement")
    );
    place_bet(&repo, &mut Fake::human(BET), BET, &ACTOR)
        .await
        .expect("re-placing after a mismatch needs a new placement");
    assert!(repo.get_task(BET).unwrap().bet_placed_by.is_some());
}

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

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> (ExitStatus, String, String) {
        let stdout = NamedTempFile::new_in(self.dir.path()).unwrap();
        let stderr = NamedTempFile::new_in(self.dir.path()).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cn"));
        cmd.args(["--timeout", "15"])
            .args(args)
            .current_dir(self.dir.path())
            .env_clear()
            .env("RUST_LOG", "off")
            .stdin(Stdio::null())
            .stdout(stdout.reopen().unwrap())
            .stderr(stderr.reopen().unwrap());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = OwnedChild(cmd.spawn().expect("spawn source-built cn"));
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

    fn toon(&self, args: &[&str], env: &[(&str, &str)]) -> (ExitStatus, String, String) {
        let mut argv = vec!["--toon"];
        argv.extend_from_slice(args);
        self.run_env(&argv, env)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (status, stdout, stderr) = self.toon(args, &[]);
        assert!(
            status.success(),
            "cn {args:?}: {status}; stdout: {stdout}; stderr: {stderr}"
        );
        stdout
    }

    fn fails(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let (status, stdout, stderr) = self.toon(args, env);
        assert!(!status.success(), "cn {args:?} succeeded: {stdout}");
        assert!(stdout.is_empty(), "refusal printed to stdout: {stdout}");
        stderr
    }

    fn create(&self, args: &[&str]) -> String {
        let mut argv = vec!["task", "create"];
        argv.extend_from_slice(args);
        let out = self.ok(&argv);
        out.trim_end().split(':').nth(2).unwrap().to_string()
    }

    fn goal_and_bet(&self) -> (String, String) {
        let goal = self.create(&["g", "--level", "goal"]);
        let bet = self.create(&[
            "b",
            "--level",
            "bet",
            "--confidence",
            "rock",
            "--parent",
            &goal,
        ]);
        (goal, bet)
    }

    fn bet_events(&self, id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let out_ref = &mut out;
        with_store(&self.dir.path().join(".chronis"), |core| async move {
            core.inner().hydrate_all_from_storage().expect("hydrate");
            *out_ref = core
                .query(Query::new().entity_id(id))
                .await
                .expect("query")
                .into_iter()
                .filter(|e| e.event_type.starts_with("task.bet."))
                .map(|e| e.event_type)
                .collect();
            core
        });
        out
    }

    fn ingest(&self, id: &str, event_type: &str, payload: Value) {
        with_store(&self.dir.path().join(".chronis"), |core| async move {
            core.ingest(IngestEvent {
                entity_id: id,
                event_type,
                payload,
                metadata: None,
                tenant_id: None,
            })
            .await
            .expect("ingest");
            core
        });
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
fn bet_binary_place_without_a_terminal_refuses_naming_check_3() {
    let ws = Ws::new();
    let (_, bet) = ws.goal_and_bet();
    let stderr = ws.fails(&["bet", "place", &bet], &[]);
    assert!(stderr.contains("check 3 (terminal)"), "{stderr}");
    assert!(stderr.contains("standard input"), "{stderr}");
    assert!(ws.bet_events(&bet).is_empty());
}

#[test]
fn bet_binary_with_claudecode_and_no_terminal_refuses_at_check_3_first() {
    let ws = Ws::new();
    let (_, bet) = ws.goal_and_bet();
    let stderr = ws.fails(&["bet", "place", &bet], &[("CLAUDECODE", "1")]);
    assert!(stderr.contains("check 3 (terminal)"), "{stderr}");
    assert!(
        !stderr.contains("check 4"),
        "§10 order: terminal before markers: {stderr}"
    );
    assert!(ws.bet_events(&bet).is_empty());
}

#[cfg(target_os = "macos")]
fn script_args(cmd: &[&str]) -> Vec<String> {
    ["-q", "/dev/null"]
        .into_iter()
        .chain(cmd.iter().copied())
        .map(String::from)
        .collect()
}

/// util-linux `script` runs `-c` through `/bin/sh` when `SHELL` is unset.
#[cfg(target_os = "linux")]
fn script_args(cmd: &[&str]) -> Vec<String> {
    let quoted: Vec<String> = cmd
        .iter()
        .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
        .collect();
    vec!["-qec".into(), quoted.join(" "), "/dev/null".into()]
}

/// Under a pseudo-terminal from `script`, check 3 passes and check 4 names the marker.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn bet_binary_on_a_terminal_with_claudecode_refuses_naming_it() {
    let script = Path::new("/usr/bin/script");
    if !script.exists() {
        eprintln!(
            "skipped: {} not found; no pseudo-terminal to test check 4",
            script.display()
        );
        return;
    }
    let ws = Ws::new();
    let (_, bet) = ws.goal_and_bet();
    let out = NamedTempFile::new_in(ws.dir.path()).unwrap();
    let cn = env!("CARGO_BIN_EXE_cn");
    let mut child = OwnedChild(
        Command::new(script)
            .args(script_args(&[cn, "--timeout", "15", "bet", "place", &bet]))
            .current_dir(ws.dir.path())
            .env_clear()
            .env("RUST_LOG", "off")
            .env("CLAUDECODE", "1")
            .stdin(Stdio::null())
            .stdout(out.reopen().unwrap())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn script"),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.0.try_wait().expect("poll script").is_none() {
        assert!(Instant::now() < deadline, "script exceeded deadline");
        thread::sleep(Duration::from_millis(10));
    }
    let text = fs::read_to_string(out.path()).unwrap();
    assert!(text.contains("check 4 (agent marker)"), "{text}");
    assert!(text.contains("CLAUDECODE is set"), "{text}");
    assert!(text.contains("`unset CLAUDECODE`"), "{text}");
    assert!(
        !text.contains("Type the bet id"),
        "prompt before check 4: {text}"
    );
    assert!(ws.bet_events(&bet).is_empty());
}

#[test]
fn bet_binary_withdraw_needs_a_non_empty_reason() {
    let ws = Ws::new();
    let (_, bet) = ws.goal_and_bet();
    let stderr = ws.fails(&["bet", "withdraw", &bet, "--reason", " "], &[]);
    assert!(stderr.contains("reason"), "{stderr}");
    assert!(ws.bet_events(&bet).is_empty());
}

#[test]
fn bet_binary_show_prints_placement_state() {
    let ws = Ws::new();
    let (goal, bet) = ws.goal_and_bet();
    let show = ws.ok(&["show", &bet]);
    assert!(show.contains("placement:candidate\n"), "{show}");

    ws.ingest(
        &bet,
        "task.bet.placed",
        json!({"placed_by": "ann@box", "agent_id": "ann@box", "confirmation": "tty",
               "parent": goal, "level": "bet", "confidence": "rock",
               "at": "2099-01-01T00:00:00.000Z", "nonce": "0123456789abcdef0123456789abcdef"}),
    );
    let show = ws.ok(&["show", &bet]);
    assert!(show.contains("placement:placed\n"), "{show}");
    assert!(show.contains("bet_placed_by:ann@box\n"), "{show}");
    assert!(
        show.contains("bet_placed_at:2099-01-01T00:00:00.000Z\n"),
        "{show}"
    );
    let (status, human, _) = ws.run_env(&["show", &bet], &[]);
    assert!(status.success());
    assert!(human.contains("placed by ann@box"), "{human}");

    ws.ok(&["task", "edit", &bet, "--confidence", "sand"]);
    let show = ws.ok(&["show", &bet]);
    assert!(show.contains("placement:candidate\n"), "{show}");
    assert!(
        show.contains("bet_unplaced_reason:confidence changed after placement\n"),
        "{show}"
    );
}
