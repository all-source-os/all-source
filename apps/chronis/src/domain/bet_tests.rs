use super::*;
use crate::domain::{
    order_key::{Nonce, WriterTime},
    task::{Link, LinkKind, Priority, TaskType},
};

fn rec(id: &str, level: Option<Level>, parent: Option<&str>, conf: Option<Confidence>) -> Task {
    Task {
        id: id.into(),
        title: format!("title of {id}"),
        priority: Priority::P2,
        status: TaskStatus::Open,
        task_type: TaskType::Epic,
        parent: parent.map(String::from),
        claimed_by: None,
        blocked_by: vec![],
        created_at: None,
        done_reason: None,
        done_at: None,
        awaiting_approval: None,
        approved: None,
        approved_at: None,
        description: None,
        archived: false,
        task_type_raw: None,
        level,
        level_raw: None,
        confidence: conf,
        confidence_raw: None,
        links: Vec::new(),
        claim_id: None,
        lease_secs: None,
        lease_renewed_at: None,
        bet_placed_by: None,
        bet_placed_at: None,
        bet_unplaced_reason: None,
    }
}

fn goal() -> Task {
    rec("t-goal", Some(Level::Goal), None, None)
}

fn bet() -> Task {
    rec(
        "t-bet",
        Some(Level::Bet),
        Some("t-goal"),
        Some(Confidence::Rock),
    )
}

struct Fake {
    stdin: bool,
    stdout: bool,
    env: Vec<(&'static str, &'static str)>,
    line: Option<&'static str>,
    shown: Vec<BetPrompt>,
}

impl Fake {
    fn human(line: &'static str) -> Self {
        Self {
            stdin: true,
            stdout: true,
            env: Vec::new(),
            line: Some(line),
            shown: Vec::new(),
        }
    }
}

impl HumanPresence for Fake {
    fn stdin_is_terminal(&self) -> bool {
        self.stdin
    }
    fn stdout_is_terminal(&self) -> bool {
        self.stdout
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
        self.line.map(String::from)
    }
}

fn run(action: BetAction, task: Option<&Task>, goal: Option<&Task>, p: &mut Fake) -> BetRefusal {
    guard(action, "t-bet", task, goal, p).expect_err("guard should refuse")
}

fn place(task: Option<&Task>, goal: Option<&Task>, p: &mut Fake) -> BetRefusal {
    run(BetAction::Place, task, goal, p)
}

#[test]
fn check_1_refuses_a_missing_done_archived_or_non_bet_record() {
    let g = goal();
    let mut done = bet();
    done.status = TaskStatus::Done;
    let mut archived = bet();
    archived.archived = true;
    let mut not_bet = bet();
    not_bet.level = None;
    for (task, needle) in [
        (None, "no record t-bet"),
        (Some(&done), "done"),
        (Some(&archived), "archived"),
        (Some(&not_bet), "not a bet"),
    ] {
        let r = place(task, Some(&g), &mut Fake::human("t-bet"));
        assert_eq!(r.check, BetCheck::Record, "{needle}");
        assert!(r.to_string().contains("check 1 (record)"), "{r}");
        assert!(r.detail.contains(needle), "{r}");
    }
}

#[test]
fn check_1_refuses_a_bet_without_a_goal_parent() {
    let mut orphan = bet();
    orphan.parent = None;
    let r = place(Some(&orphan), None, &mut Fake::human("t-bet"));
    assert_eq!(r.check, BetCheck::Record);
    assert!(r.detail.contains("no parent goal"), "{r}");

    let r = place(Some(&bet()), None, &mut Fake::human("t-bet"));
    assert!(r.detail.contains("does not exist"), "{r}");

    let epic = rec("t-goal", None, None, None);
    let r = place(Some(&bet()), Some(&epic), &mut Fake::human("t-bet"));
    assert_eq!(r.check, BetCheck::Record);
    assert!(r.detail.contains("not a goal"), "{r}");
}

#[test]
fn check_2_refuses_a_sand_or_placed_bet_and_withdrawing_an_unplaced_one() {
    let g = goal();
    let mut sand = bet();
    sand.confidence = Some(Confidence::Sand);
    let r = place(Some(&sand), Some(&g), &mut Fake::human("t-bet"));
    assert_eq!(r.check, BetCheck::State);
    assert!(r.to_string().contains("check 2 (state)"), "{r}");
    assert!(r.detail.contains("confidence is sand"), "{r}");

    let mut placed = bet();
    placed.bet_placed_by = Some("ann@box".into());
    let r = place(Some(&placed), Some(&g), &mut Fake::human("t-bet"));
    assert_eq!(r.check, BetCheck::State);
    assert!(r.detail.contains("already placed by ann@box"), "{r}");

    let r = run(
        BetAction::Withdraw,
        Some(&bet()),
        Some(&g),
        &mut Fake::human("t-bet"),
    );
    assert_eq!(r.check, BetCheck::State);
    assert!(r.detail.contains("not placed"), "{r}");
}

#[test]
fn check_3_refuses_when_stdin_or_stdout_is_not_a_terminal() {
    let (b, g) = (bet(), goal());
    for (stdin, stdout, needle) in [
        (false, true, "standard input"),
        (true, false, "standard output"),
    ] {
        let mut p = Fake {
            stdin,
            stdout,
            ..Fake::human("t-bet")
        };
        let r = place(Some(&b), Some(&g), &mut p);
        assert_eq!(r.check, BetCheck::Terminal);
        assert!(r.to_string().contains("check 3 (terminal)"), "{r}");
        assert!(r.detail.contains(needle), "{r}");
        assert!(p.shown.is_empty());
    }
}

#[test]
fn check_4_names_each_agent_marker_and_how_to_unset_it() {
    let (b, g) = (bet(), goal());
    for marker in AGENT_MARKERS {
        let mut p = Fake {
            env: vec![(marker, "1")],
            ..Fake::human("t-bet")
        };
        let r = place(Some(&b), Some(&g), &mut p);
        assert_eq!(r.check, BetCheck::AgentMarker, "{marker}");
        let text = r.to_string();
        assert!(text.contains("check 4 (agent marker)"), "{text}");
        assert!(text.contains(&format!("{marker} is set")), "{text}");
        assert!(text.contains(&format!("`unset {marker}`")), "{text}");
        assert!(p.shown.is_empty(), "prompt shown before check 4 passed");
    }
    for marker in ["CLAUDECODE", "CN_AGENT_ID", "CODEX_SANDBOX"] {
        assert!(AGENT_MARKERS.contains(&marker));
    }
}

fn assert_refuses_at_check_4(marker: &'static str) {
    let mut p = Fake {
        env: vec![(marker, "1")],
        ..Fake::human("t-bet")
    };
    let r = place(Some(&bet()), Some(&goal()), &mut p);
    assert_eq!(r.check, BetCheck::AgentMarker, "{marker}");
    assert!(r.to_string().contains(&format!("`unset {marker}`")), "{r}");
    assert!(p.shown.is_empty(), "prompt shown before check 4 passed");
}

#[test]
fn check_4_refuses_claude_code_entrypoint() {
    assert_refuses_at_check_4("CLAUDE_CODE_ENTRYPOINT");
}

#[test]
fn check_4_refuses_claude_code_child_session() {
    assert_refuses_at_check_4("CLAUDE_CODE_CHILD_SESSION");
}

#[test]
fn check_4_refuses_codex_session_id() {
    assert_refuses_at_check_4("CODEX_SESSION_ID");
}

#[test]
fn check_4_refuses_codex_thread_id() {
    assert_refuses_at_check_4("CODEX_THREAD_ID");
}

#[test]
fn check_4_refuses_ai_agent() {
    assert_refuses_at_check_4("AI_AGENT");
}

#[test]
fn an_empty_marker_still_counts_as_set() {
    let mut p = Fake {
        env: vec![("CODEX_SANDBOX", "")],
        ..Fake::human("t-bet")
    };
    let r = place(Some(&bet()), Some(&goal()), &mut p);
    assert_eq!(r.check, BetCheck::AgentMarker);
}

#[test]
fn check_5_refuses_a_typed_mismatch_or_no_line() {
    let (b, g) = (bet(), goal());
    for line in [
        Some("t-be"),
        Some(" t-bet"),
        Some("t-bet "),
        Some("T-BET"),
        None,
    ] {
        let mut p = Fake {
            line,
            ..Fake::human("")
        };
        let r = place(Some(&b), Some(&g), &mut p);
        assert_eq!(r.check, BetCheck::Confirmation, "{line:?}");
        assert!(r.to_string().contains("check 5 (confirmation)"), "{r}");
        assert_eq!(p.shown.len(), 1);
    }
}

#[test]
fn checks_run_in_the_documented_order() {
    let g = goal();
    let mut sand = bet();
    sand.confidence = Some(Confidence::Sand);
    let mut everything_wrong = Fake {
        stdin: false,
        stdout: false,
        env: vec![("CLAUDECODE", "1")],
        line: Some("nope"),
        shown: Vec::new(),
    };
    assert_eq!(
        place(Some(&sand), Some(&g), &mut everything_wrong).check,
        BetCheck::State
    );
    assert_eq!(
        place(Some(&bet()), Some(&g), &mut everything_wrong).check,
        BetCheck::Terminal
    );
    everything_wrong.stdin = true;
    everything_wrong.stdout = true;
    assert_eq!(
        place(Some(&bet()), Some(&g), &mut everything_wrong).check,
        BetCheck::AgentMarker
    );
}

#[test]
fn happy_path_shows_id_title_goal_and_links_then_passes_the_parent() {
    let mut b = bet();
    b.links = vec![Link {
        target: "docs/adr/024.md".into(),
        kind: LinkKind::Adr,
    }];
    let g = goal();
    let mut p = Fake::human("t-bet");
    let passed = guard(BetAction::Place, "t-bet", Some(&b), Some(&g), &mut p).expect("passes");
    assert_eq!(passed.parent, "t-goal");
    assert_eq!(
        p.shown,
        [BetPrompt {
            action: BetAction::Place,
            id: "t-bet".into(),
            title: "title of t-bet".into(),
            goal_id: "t-goal".into(),
            goal_title: "title of t-goal".into(),
            links: vec!["docs/adr/024.md".into()],
        }]
    );

    let mut placed = bet();
    placed.bet_placed_by = Some("ann@box".into());
    let mut p = Fake::human("t-bet");
    guard(
        BetAction::Withdraw,
        "t-bet",
        Some(&placed),
        Some(&g),
        &mut p,
    )
    .expect("withdraw passes");
}

fn key(sec: u32, n: u128) -> OrderKey {
    let at = WriterTime::parse(&format!("2026-12-17T10:00:{sec:02}.000Z")).unwrap();
    OrderKey::writer(at, Nonce::from_u128(n))
}

fn placed(sec: u32, n: u128) -> (OrderKey, PlacementEvent) {
    (
        key(sec, n),
        PlacementEvent::Placed {
            placed_by: "ann@box".into(),
            snapshot: Snapshot {
                parent: "t-goal".into(),
                level: "bet".into(),
                confidence: "rock".into(),
            },
        },
    )
}

fn withdrawn(sec: u32, n: u128) -> (OrderKey, PlacementEvent) {
    (
        key(sec, n),
        PlacementEvent::Withdrawn {
            reason: "reshaped".into(),
        },
    )
}

const ROCK_BET: CurrentFields<'static> = CurrentFields {
    parent: Some("t-goal"),
    level: Some("bet"),
    confidence: Some("rock"),
};

fn write(sec: u32, field: SnapshotField, value: Option<&str>) -> FieldWrite {
    FieldWrite {
        key: key(sec, 900 + u128::from(sec)),
        field,
        value: value.map(String::from),
    }
}

#[test]
fn placement_is_absent_without_placement_events() {
    assert_eq!(derive_placement(&[], ROCK_BET, &[]), None);
}

#[test]
fn placed_when_the_latest_placement_is_placed_and_the_fields_match() {
    let p = derive_placement(&[placed(10, 1)], ROCK_BET, &[]).unwrap();
    assert_eq!(p.placed_by.as_deref(), Some("ann@box"));
    assert_eq!(p.placed_at.as_deref(), Some("2026-12-17T10:00:10.000Z"));
    assert_eq!(p.unplaced_reason, None);
}

#[test]
fn the_greatest_key_decides_between_placed_and_withdrawn() {
    for events in [
        vec![placed(10, 1), withdrawn(20, 2)],
        vec![withdrawn(20, 2), placed(10, 1)],
    ] {
        let p = derive_placement(&events, ROCK_BET, &[]).unwrap();
        assert_eq!(p.placed_by, None);
        assert_eq!(p.unplaced_reason.as_deref(), Some("reshaped"));
    }
    let p = derive_placement(&[withdrawn(20, 2), placed(30, 3)], ROCK_BET, &[]).unwrap();
    assert_eq!(p.placed_by.as_deref(), Some("ann@box"));
}

#[test]
fn a_current_field_mismatch_names_the_field() {
    let sand = CurrentFields {
        confidence: Some("sand"),
        ..ROCK_BET
    };
    let p = derive_placement(&[placed(10, 1)], sand, &[]).unwrap();
    assert_eq!(p.placed_by, None);
    assert_eq!(
        p.unplaced_reason.as_deref(),
        Some("confidence changed after placement")
    );
}

#[test]
fn drifting_back_to_rock_after_placement_does_not_re_place() {
    let writes = [
        write(15, SnapshotField::Confidence, Some("sand")),
        write(20, SnapshotField::Confidence, Some("rock")),
    ];
    let p = derive_placement(&[placed(10, 1)], ROCK_BET, &writes).unwrap();
    assert_eq!(p.placed_by, None);
    assert_eq!(
        p.unplaced_reason.as_deref(),
        Some("confidence changed after placement")
    );
}

#[test]
fn a_reparent_away_and_back_after_placement_unplaces() {
    let writes = [
        write(15, SnapshotField::Parent, Some("t-other")),
        write(16, SnapshotField::Parent, Some("t-goal")),
    ];
    let p = derive_placement(&[placed(10, 1)], ROCK_BET, &writes).unwrap();
    assert_eq!(
        p.unplaced_reason.as_deref(),
        Some("parent changed after placement")
    );
}

#[test]
fn writes_before_the_placement_or_equal_to_the_snapshot_keep_it_placed() {
    let writes = [
        write(5, SnapshotField::Confidence, Some("sand")),
        write(6, SnapshotField::Confidence, Some("rock")),
        write(15, SnapshotField::Confidence, Some("rock")),
        write(16, SnapshotField::Level, Some("bet")),
    ];
    let p = derive_placement(&[placed(10, 1)], ROCK_BET, &writes).unwrap();
    assert_eq!(p.placed_by.as_deref(), Some("ann@box"));
}

#[test]
fn snapshot_field_names_round_trip() {
    for f in SnapshotField::ALL {
        assert_eq!(SnapshotField::from_name(f.name()), Some(f));
    }
    assert_eq!(SnapshotField::from_name("title"), None);
}
