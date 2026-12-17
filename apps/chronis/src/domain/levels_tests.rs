use super::*;
use crate::domain::task::{Priority, TaskStatus};

fn rec(id: &str, kind: TaskType, level: Option<Level>, parent: Option<&str>) -> Task {
    Task {
        id: id.into(),
        title: id.into(),
        priority: Priority::P2,
        status: TaskStatus::Open,
        task_type: kind,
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
        confidence: None,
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

fn goal(id: &str, parent: Option<&str>) -> Task {
    rec(id, TaskType::Epic, Some(Level::Goal), parent)
}

fn bet(id: &str, parent: Option<&str>) -> Task {
    rec(id, TaskType::Epic, Some(Level::Bet), parent)
}

fn node<'a>(
    id: &'a str,
    task_type: TaskType,
    level: Option<Level>,
    parent: Option<&'a str>,
) -> LevelNode<'a> {
    LevelNode {
        id,
        task_type,
        level,
        parent,
    }
}

fn v(id: &str, rule: LevelRule) -> (String, LevelRule) {
    (id.to_string(), rule)
}

#[test]
fn rule_1_goal_under_a_non_goal_is_refused() {
    let universe = vec![rec("e1", TaskType::Epic, None, None)];
    let got = check_level_write(
        &universe,
        node("g1", TaskType::Epic, Some(Level::Goal), Some("e1")),
    );
    assert_eq!(got, vec![v("g1", LevelRule::GoalParent)]);
}

#[test]
fn rule_1_goal_at_root_or_under_a_goal_is_clean() {
    let universe = vec![goal("g0", None)];
    assert!(
        check_level_write(
            &universe,
            node("g1", TaskType::Epic, Some(Level::Goal), None)
        )
        .is_empty()
    );
    assert!(
        check_level_write(
            &universe,
            node("g1", TaskType::Epic, Some(Level::Goal), Some("g0"))
        )
        .is_empty()
    );
}

#[test]
fn rule_2_bet_without_a_goal_parent_is_refused() {
    let universe = vec![rec("e1", TaskType::Epic, None, None)];
    assert_eq!(
        check_level_write(
            &universe,
            node("b1", TaskType::Epic, Some(Level::Bet), None)
        ),
        vec![v("b1", LevelRule::BetParent)]
    );
    assert_eq!(
        check_level_write(
            &universe,
            node("b1", TaskType::Epic, Some(Level::Bet), Some("e1"))
        ),
        vec![v("b1", LevelRule::BetParent)]
    );
}

#[test]
fn rule_2_bet_under_a_goal_is_clean() {
    let universe = vec![goal("g1", None)];
    assert!(
        check_level_write(
            &universe,
            node("b1", TaskType::Epic, Some(Level::Bet), Some("g1"))
        )
        .is_empty()
    );
}

#[test]
fn rule_3_plain_record_under_a_goal_is_refused() {
    let universe = vec![goal("g1", None)];
    assert_eq!(
        check_level_write(&universe, node("t1", TaskType::Task, None, Some("g1"))),
        vec![v("t1", LevelRule::GoalChildren)]
    );
}

#[test]
fn rule_3_making_a_parent_of_tasks_a_goal_names_the_children() {
    let universe = vec![
        rec("e1", TaskType::Epic, None, None),
        rec("t1", TaskType::Task, None, Some("e1")),
    ];
    assert_eq!(
        check_level_write(
            &universe,
            node("e1", TaskType::Epic, Some(Level::Goal), None)
        ),
        vec![v("t1", LevelRule::GoalChildren)]
    );
}

#[test]
fn rule_4_level_on_a_non_epic_is_refused() {
    let universe = vec![goal("g1", None)];
    assert_eq!(
        check_level_write(
            &universe,
            node("b1", TaskType::Task, Some(Level::Bet), Some("g1"))
        ),
        vec![v("b1", LevelRule::LevelledIsEpic)]
    );
}

#[test]
fn epic_under_a_bet_is_clean() {
    let universe = vec![goal("g1", None), bet("b1", Some("g1"))];
    assert!(check_level_write(&universe, node("e1", TaskType::Epic, None, Some("b1"))).is_empty());
}

#[test]
fn a_pre_existing_child_violation_does_not_block_an_unrelated_write() {
    let universe = vec![rec("e1", TaskType::Epic, None, None), bet("b1", Some("e1"))];
    assert!(check_level_write(&universe, node("e1", TaskType::Epic, None, None)).is_empty());
}

#[test]
fn clearing_a_goal_with_bets_breaks_rule_2_on_the_children() {
    let universe = vec![goal("g1", None), bet("b1", Some("g1"))];
    assert_eq!(
        check_level_write(&universe, node("g1", TaskType::Epic, None, None)),
        vec![v("b1", LevelRule::BetParent)]
    );
}

#[test]
fn level_violations_lists_every_broken_record() {
    let tasks = vec![
        goal("g1", None),
        bet("b1", Some("g1")),
        rec("e1", TaskType::Epic, None, Some("b1")),
        rec("t1", TaskType::Task, None, Some("g1")),
        bet("b2", None),
        rec("x1", TaskType::Task, Some(Level::Goal), None),
    ];
    assert_eq!(
        level_violations(&tasks),
        vec![
            v("t1", LevelRule::GoalChildren),
            v("b2", LevelRule::BetParent),
            v("x1", LevelRule::LevelledIsEpic),
        ]
    );
}

#[test]
fn create_type_defaults_by_level() {
    assert_eq!(resolve_create_type(None, Some(Level::Goal)), TaskType::Epic);
    assert_eq!(resolve_create_type(None, None), TaskType::Task);
    assert_eq!(
        resolve_create_type(Some(TaskType::Bug), Some(Level::Bet)),
        TaskType::Bug
    );
}

#[test]
fn rule_text_names_the_number() {
    assert_eq!(
        LevelRule::BetParent.to_string(),
        "rule 2: a bet's parent is a goal"
    );
}
