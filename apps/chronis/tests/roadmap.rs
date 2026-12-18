//! `cn roadmap` (ADR-024 §9): the tree, `unanchored`, the renderers, and the built binary.

use std::{
    fs,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent};
use chronis::{
    application::roadmap::{RoadmapNode, RoadmapTree, UnanchoredReason, build, build_for_goal},
    domain::{
        error::ChronError,
        levels::LevelRule,
        order_key::WriterTime,
        task::{Task, TaskStatus},
    },
    presentation::roadmap::{human, json, toon},
};
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};

fn now() -> WriterTime {
    WriterTime::parse("2026-12-17T10:00:00.000Z").unwrap()
}

fn row(id: &str, parent: Option<&str>, task_type: &str, level: Option<&str>) -> Value {
    json!({
        "id": id, "title": id, "priority": "p2", "status": "open",
        "task_type": task_type, "parent": parent, "blocked_by": [],
        "level": level,
    })
}

fn task(v: Value) -> Task {
    serde_json::from_value(v).expect("task row")
}

fn goal(id: &str) -> Task {
    task(row(id, None, "epic", Some("goal")))
}

fn bet(id: &str, parent: Option<&str>, placed: bool) -> Task {
    let mut v = row(id, parent, "epic", Some("bet"));
    v["confidence"] = json!("rock");
    if placed {
        v["bet_placed_by"] = json!("ann@box");
    }
    task(v)
}

fn epic(id: &str, parent: Option<&str>) -> Task {
    task(row(id, parent, "epic", None))
}

fn leaf(id: &str, parent: &str) -> Task {
    task(row(id, Some(parent), "task", None))
}

fn ids(nodes: &[RoadmapNode]) -> Vec<&str> {
    nodes.iter().map(|n| n.task.id.as_str()).collect()
}

fn find<'a>(nodes: &'a [RoadmapNode], id: &str) -> Option<&'a RoadmapNode> {
    nodes.iter().find_map(|n| {
        if n.task.id == id {
            Some(n)
        } else {
            find(&n.children, id)
        }
    })
}

/// g → (b2 placed, b1 candidate) ; b2 → e → (t1, t2) ; b1 → e1
fn universe() -> Vec<Task> {
    vec![
        goal("t-g"),
        bet("t-b1", Some("t-g"), false),
        bet("t-b2", Some("t-g"), true),
        epic("t-e", Some("t-b2")),
        epic("t-e1", Some("t-b1")),
        leaf("t-t1", "t-e"),
        leaf("t-t2", "t-e"),
    ]
}

#[test]
fn roadmap_tree_orders_goal_then_placed_bet_then_candidate_then_epic_then_task() {
    let tree = build(&universe(), now());
    assert_eq!(ids(&tree.goals), ["t-g"]);
    let g = &tree.goals[0];
    assert_eq!(
        ids(&g.children),
        ["t-b2", "t-b1"],
        "placed before candidate"
    );
    assert_eq!(ids(&g.children[0].children), ["t-e"]);
    assert_eq!(ids(&g.children[0].children[0].children), ["t-t1", "t-t2"]);
    assert_eq!(ids(&g.children[1].children), ["t-e1"]);
    assert!(tree.unanchored.is_empty(), "{:?}", tree.unanchored);
}

#[test]
fn roadmap_unanchored_lists_forced_bet_epic_without_goal_and_levelled_non_epic() {
    let mut tasks = universe();
    tasks.push(bet("t-forced", None, false));
    tasks.push(epic("t-loose", None));
    tasks.push(leaf("t-loose-child", "t-loose"));
    // 0.9.3 `cn task edit -t task` on a bet: a level on a non-epic.
    tasks.push(task(row("t-old", Some("t-g"), "task", Some("bet"))));

    let tree = build(&tasks, now());
    let reasons = |id: &str| {
        tree.unanchored
            .iter()
            .find(|u| u.node.task.id == id)
            .map(|u| u.reasons.clone())
    };
    assert_eq!(
        reasons("t-forced"),
        Some(vec![
            UnanchoredReason::Rule(LevelRule::BetParent),
            UnanchoredReason::NoGoalAncestor
        ])
    );
    assert_eq!(
        reasons("t-loose"),
        Some(vec![UnanchoredReason::NoGoalAncestor])
    );
    assert_eq!(
        reasons("t-old"),
        Some(vec![UnanchoredReason::Rule(LevelRule::LevelledIsEpic)])
    );
    assert_eq!(
        reasons("t-loose-child"),
        None,
        "a plain task is not unanchored"
    );
    assert_eq!(tree.unanchored.len(), 3);
    for id in ["t-forced", "t-loose", "t-old"] {
        assert!(find(&tree.goals, id).is_none(), "{id} also in the tree");
    }
    let loose = &tree
        .unanchored
        .iter()
        .find(|u| u.node.task.id == "t-loose")
        .unwrap()
        .node;
    assert_eq!((loose.done, loose.total), (0, 1));
    assert_eq!(ids(&loose.children), ["t-loose-child"]);
}

#[test]
fn roadmap_done_total_counts_every_descendant() {
    let mut tasks = universe();
    tasks[5].status = TaskStatus::Done; // t-t1
    let mut archived = leaf("t-arch", "t-e");
    archived.archived = true;
    tasks.push(archived);
    let tree = build(&tasks, now());
    let counts = |id: &str| {
        let n = find(&tree.goals, id).unwrap();
        (n.done, n.total)
    };
    assert_eq!(counts("t-e"), (1, 2), "archived rows are ignored");
    assert_eq!(counts("t-b2"), (1, 3));
    assert_eq!(counts("t-g"), (1, 6));
    assert_eq!(counts("t-t2"), (0, 0));
}

#[test]
fn roadmap_stale_column_follows_the_given_clock() {
    let mut tasks = universe();
    for t in tasks.iter_mut().filter(|t| t.id == "t-t1") {
        t.status = TaskStatus::InProgress;
        t.claimed_by = Some("claude:abc".into());
        t.lease_secs = Some(60);
        t.lease_renewed_at = Some(
            chrono::DateTime::parse_from_rfc3339("2026-12-17T09:58:00Z")
                .unwrap()
                .into(),
        );
    }
    for t in tasks.iter_mut().filter(|t| t.id == "t-t2") {
        t.status = TaskStatus::InProgress;
        t.claimed_by = Some("human".into());
        t.lease_secs = Some(0);
    }
    let tree = build(&tasks, now());
    assert_eq!(find(&tree.goals, "t-t1").unwrap().stale, Some(true));
    assert_eq!(find(&tree.goals, "t-t2").unwrap().stale, None, "unleased");
    assert_eq!(find(&tree.goals, "t-e").unwrap().stale, None, "unclaimed");

    let early = WriterTime::parse("2026-12-17T09:58:30.000Z").unwrap();
    let tree = build(&tasks, early);
    assert_eq!(find(&tree.goals, "t-t1").unwrap().stale, Some(false));

    let out = toon(&build(&tasks, now()));
    assert!(
        out.contains("3|t-t1|task|t-t1||in-progress|claude:abc|yes|0|0|0|\n"),
        "{out}"
    );
    assert!(
        out.contains("3|t-t2|task|t-t2||in-progress|human|-|0|0|0|\n"),
        "{out}"
    );
}

#[test]
fn roadmap_goal_filter_limits_to_one_goal_and_refuses_a_non_goal() {
    let mut tasks = universe();
    tasks.push(goal("t-g2"));
    tasks.push(bet("t-b3", Some("t-g2"), false));
    tasks.push(epic("t-loose", None));
    tasks.push(task(row("t-old", Some("t-g2"), "task", Some("bet"))));

    let tree = build_for_goal(&tasks, now(), "t-g2").unwrap();
    assert_eq!(ids(&tree.goals), ["t-g2"]);
    assert_eq!(ids(&tree.goals[0].children), ["t-b3"]);
    let unanchored: Vec<&str> = tree
        .unanchored
        .iter()
        .map(|u| u.node.task.id.as_str())
        .collect();
    assert_eq!(unanchored, ["t-old"], "only the goal's own subtree");

    assert!(matches!(
        build_for_goal(&tasks, now(), "t-e"),
        Err(ChronError::NotAGoal(id)) if id == "t-e"
    ));
    assert!(matches!(
        build_for_goal(&tasks, now(), "t-b3"),
        Err(ChronError::NotAGoal(_))
    ));
    assert!(matches!(
        build_for_goal(&tasks, now(), "t-none"),
        Err(ChronError::TaskNotFound(_))
    ));
}

#[test]
fn roadmap_toon_has_a_depth_column_and_escapes_titles() {
    let mut tasks = universe();
    tasks[0].title = "ship|it\nnow".into();
    tasks.push(bet("t-forced", None, false));
    let out = toon(&build(&tasks, now()));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0],
        "[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement]"
    );
    assert_eq!(lines[1], "0|t-g|goal|ship\\|it\\nnow||open||-|0|0|6|");
    assert_eq!(lines[2], "1|t-b2|bet|t-b2|rock|open||-|0|0|3|placed");
    assert_eq!(lines[3], "2|t-e|epic|t-e||open||-|0|0|2|");
    assert_eq!(lines[4], "3|t-t1|task|t-t1||open||-|0|0|0|");
    assert_eq!(lines[6], "1|t-b1|bet|t-b1|rock|open||-|0|0|1|candidate");
    assert!(lines.contains(&"unanchored:1"), "{out}");
    assert!(
        lines.contains(&"[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement|reason]"),
        "{out}"
    );
    assert!(
        lines.contains(&"0|t-forced|bet|t-forced|rock|open||-|0|0|0|candidate|rule 2: a bet's parent is a goal; no goal ancestor"),
        "{out}"
    );
}

#[test]
fn roadmap_toon_with_nothing_unanchored_prints_a_zero_count() {
    let out = toon(&RoadmapTree::default());
    assert_eq!(
        out,
        "[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement]\nunanchored:0\n"
    );
}

#[test]
fn roadmap_json_nests_children_and_carries_raw_fields_and_warnings() {
    let mut tasks = universe();
    for t in tasks.iter_mut().filter(|t| t.id == "t-e") {
        t.task_type_raw = Some("initiative".into());
        t.level_raw = Some("vision".into());
        t.confidence_raw = Some("granite".into());
    }
    tasks.push(epic("t-loose", None));
    let warnings =
        vec!["unknown task_type \"initiative\" read as epic; a newer cn wrote it".to_string()];
    let v = json(&build(&tasks, now()), &warnings);

    let g = &v["goals"][0];
    assert_eq!(g["id"], "t-g");
    assert_eq!(g["level"], "goal");
    let b2 = &g["children"][0];
    assert_eq!(b2["placement"], "placed");
    assert_eq!(b2["bet_placed_by"], "ann@box");
    assert_eq!(b2["confidence"], "rock");
    let e = &b2["children"][0];
    assert_eq!(e["id"], "t-e");
    assert_eq!(e["task_type_raw"], "initiative");
    assert_eq!(e["level_raw"], "vision");
    assert_eq!(e["confidence_raw"], "granite");
    assert_eq!(e["done"], 0);
    assert_eq!(e["total"], 2);
    assert_eq!(e["children"][1]["id"], "t-t2");
    assert_eq!(e["children"][1]["stale"], Value::Null);
    assert!(g.get("task_type_raw").is_none(), "absent raw stays absent");
    assert_eq!(g["children"][1]["placement"], "candidate");

    assert_eq!(v["unanchored"][0]["id"], "t-loose");
    assert_eq!(v["unanchored"][0]["reasons"], json!(["no goal ancestor"]));
    assert_eq!(v["warnings"], json!(warnings));
}

#[test]
fn roadmap_human_output_indents_by_depth() {
    let mut tasks = universe();
    tasks.push(epic("t-loose", None));
    let lines = human(&build(&tasks, now()));
    assert_eq!(lines[0], "t-g [goal] t-g (open, 0/6 done)");
    assert_eq!(lines[1], "  t-b2 [bet] t-b2 (open, 0/3 done, rock, placed)");
    assert_eq!(lines[2], "    t-e [epic] t-e (open, 0/2 done)");
    assert_eq!(lines[3], "      t-t1 [task] t-t1 (open, 0/0 done)");
    assert!(lines.contains(&"Unanchored:".to_string()), "{lines:?}");
    assert!(
        lines.contains(&"  t-loose [epic] t-loose (open, 0/0 done) [no goal ancestor]".to_string()),
        "{lines:?}"
    );
}

fn json_ids(nodes: &Value, out: &mut Vec<String>) {
    for n in nodes.as_array().unwrap() {
        out.push(n["id"].as_str().unwrap().to_string());
        if let Some(children) = n.get("children") {
            json_ids(children, out);
        }
    }
}

#[test]
fn roadmap_every_record_appears_exactly_once_under_a_forced_goal() {
    let mut forced_goal = goal("t-g");
    forced_goal.parent = Some("t-e0".into());
    let tasks = vec![
        epic("t-e0", None),
        forced_goal,
        bet("t-b", Some("t-g"), false),
        epic("t-e", Some("t-b")),
        leaf("t-t", "t-e"),
        leaf("t-t0", "t-e0"),
    ];
    let all = ["t-e0", "t-g", "t-b", "t-e", "t-t", "t-t0"];
    let tree = build(&tasks, now());

    let out = toon(&tree);
    let toon_ids: Vec<&str> = out
        .lines()
        .filter(|l| !l.starts_with('[') && !l.starts_with("unanchored:"))
        .filter_map(|l| l.split('|').nth(1))
        .collect();
    let v = json(&tree, &[]);
    let mut json_seen = Vec::new();
    json_ids(&v["goals"], &mut json_seen);
    json_ids(&v["unanchored"], &mut json_seen);
    let text = human(&tree);

    for id in all {
        let in_toon = toon_ids.iter().filter(|x| **x == id).count();
        let in_json = json_seen.iter().filter(|x| *x == id).count();
        let prefix = format!("{id} [");
        let in_text = text
            .iter()
            .filter(|l| l.trim_start().starts_with(&prefix))
            .count();
        assert_eq!(
            (in_toon, in_json, in_text),
            (1, 1, 1),
            "{id}\n{out}\n{v}\n{text:?}"
        );
    }

    let g = tree
        .unanchored
        .iter()
        .find(|u| u.node.task.id == "t-g")
        .expect("forced goal is unanchored");
    assert_eq!(ids(&g.node.children), ["t-b"]);
    assert_eq!(ids(&g.node.children[0].children), ["t-e"]);
    assert!(
        out.contains("1|t-b|bet|t-b|rock|open||-|0|0|2|candidate|\n"),
        "{out}"
    );
    assert!(
        text.contains(&"    t-b [bet] t-b (open, 0/2 done, rock, candidate)".to_string()),
        "{text:?}"
    );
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
        stdout
    }

    fn create(&self, args: &[&str]) -> String {
        let mut argv = vec!["--toon", "task", "create"];
        argv.extend_from_slice(args);
        let out = self.ok(&argv);
        out.trim_end().split(':').nth(2).unwrap().to_string()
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
fn roadmap_binary_round_trip_in_a_temp_workspace() {
    let ws = Ws::new();
    let goal = ws.create(&["Ship 1.0", "--level", "goal"]);
    let placed = ws.create(&[
        "Rock bet",
        "--level",
        "bet",
        "--confidence",
        "rock",
        "--parent",
        &goal,
    ]);
    let candidate = ws.create(&[
        "Sand bet",
        "--level",
        "bet",
        "--confidence",
        "sand",
        "--parent",
        &goal,
    ]);
    let epic = ws.create(&["Epic a|b", "-t", "epic", "--parent", &placed]);
    let leaf = ws.create(&["Leaf", "--parent", &epic]);
    let loose = ws.create(&["Loose epic", "-t", "epic"]);
    ws.ingest(
        &placed,
        "task.bet.placed",
        json!({"placed_by": "ann@box", "agent_id": "ann@box", "confirmation": "tty",
               "parent": goal, "level": "bet", "confidence": "rock",
               "at": "2099-01-01T00:00:00.000Z", "nonce": "0123456789abcdef0123456789abcdef"}),
    );
    ws.ok(&["--toon", "done", &leaf]);

    let out = ws.ok(&["--toon", "roadmap"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[..5],
        [
            "[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement]",
            &format!("0|{goal}|goal|Ship 1.0||open||-|0|1|4|"),
            &format!("1|{placed}|bet|Rock bet|rock|open||-|0|1|2|placed"),
            &format!("2|{epic}|epic|Epic a\\|b||open||-|0|1|1|"),
            &format!("3|{leaf}|task|Leaf||done||-|0|0|0|"),
        ],
        "{out}"
    );
    assert_eq!(
        lines[5],
        format!("1|{candidate}|bet|Sand bet|sand|open||-|0|0|0|candidate")
    );
    assert_eq!(lines[6], "unanchored:1");
    assert_eq!(
        lines[8],
        format!("0|{loose}|epic|Loose epic||open||-|0|0|0||no goal ancestor")
    );

    let scoped = ws.ok(&["--toon", "roadmap", "--goal", &goal]);
    assert!(!scoped.contains(&loose), "{scoped}");
    let (status, stdout, stderr) = ws.run(&["--toon", "roadmap", "--goal", &epic]);
    assert!(!status.success() && stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("is not a goal"), "{stderr}");

    let v: Value = serde_json::from_str(&ws.ok(&["roadmap", "--format", "json"])).unwrap();
    assert_eq!(
        v["goals"][0]["children"][0]["children"][0]["id"],
        json!(epic)
    );
    assert_eq!(v["warnings"], json!([]));

    let text = ws.ok(&["roadmap"]);
    assert!(
        text.starts_with(&format!("{goal} [goal] Ship 1.0 (open, 1/4 done)\n")),
        "{text}"
    );
}

#[test]
fn roadmap_binary_show_prints_raw_level_and_confidence() {
    let ws = Ws::new();
    ws.ingest(
        "t-raw",
        "task.created",
        json!({"title": "from the future", "priority": "p2", "task_type": "epic",
               "level": "vision", "confidence": "granite",
               "at": "2026-12-17T10:00:00.000Z", "nonce": "00000000000000000000000000000001"}),
    );
    let (status, show, stderr) = ws.run(&["--toon", "show", "t-raw"]);
    assert!(status.success(), "{stderr}");
    assert!(show.contains("level_raw:vision\n"), "{show}");
    assert!(show.contains("confidence_raw:granite\n"), "{show}");
    let human = ws.ok(&["show", "t-raw"]);
    assert!(human.contains("Stored level: vision"), "{human}");
    assert!(human.contains("Stored confidence: granite"), "{human}");

    let v: Value = serde_json::from_str(&ws.ok(&["roadmap", "--format", "json"])).unwrap();
    assert_eq!(v["unanchored"][0]["level_raw"], "vision");
    assert!(
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("vision")),
        "{v}"
    );
}
