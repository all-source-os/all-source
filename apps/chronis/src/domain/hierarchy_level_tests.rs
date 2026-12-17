use super::*;
use crate::domain::task::{Level, Priority};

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

#[test]
fn bet_with_children_under_a_goal_does_not_warn_nested_epic() {
    let universe = vec![
        rec("g1", TaskType::Epic, Some(Level::Goal), None),
        rec("b1", TaskType::Epic, Some(Level::Bet), None),
        rec("e1", TaskType::Epic, None, Some("b1")),
    ];
    assert_eq!(check_reparent(&universe, "b1", Some("g1")), Ok(vec![]));
}

#[test]
fn epic_with_children_under_a_bet_does_not_warn_nested_epic() {
    let universe = vec![
        rec("g1", TaskType::Epic, Some(Level::Goal), None),
        rec("b1", TaskType::Epic, Some(Level::Bet), Some("g1")),
        rec("e1", TaskType::Epic, None, None),
        rec("t1", TaskType::Task, None, Some("e1")),
    ];
    assert_eq!(check_reparent(&universe, "e1", Some("b1")), Ok(vec![]));
}

#[test]
fn a_forced_non_epic_bet_parent_does_not_warn_parent_not_epic() {
    let universe = vec![
        rec("b1", TaskType::Task, Some(Level::Bet), None),
        rec("t1", TaskType::Task, None, None),
    ];
    assert_eq!(check_reparent(&universe, "t1", Some("b1")), Ok(vec![]));
}

#[test]
fn unlevelled_epic_nesting_still_warns() {
    let universe = vec![
        rec("e1", TaskType::Epic, None, None),
        rec("e2", TaskType::Epic, None, None),
        rec("t1", TaskType::Task, None, Some("e2")),
    ];
    assert_eq!(
        check_reparent(&universe, "e2", Some("e1")),
        Ok(vec![ReparentWarning::NestedEpic {
            id: "e2".into(),
            children: 1
        }])
    );
}
