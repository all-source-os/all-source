use super::{
    ClaimRef, ClaimState, LifecycleEvent, LifecycleKind, claim_staleness, clamp_lease_secs,
    is_stale, lease_expiry, replay, replay_with_lost_steals,
};
use crate::domain::{
    order_key::{ArrivalOrder, Nonce, OrderKey, WriterTime},
    task::{Task, TaskStatus},
};

fn t(sec: u32) -> WriterTime {
    WriterTime::parse(&format!(
        "2026-12-17T10:{:02}:{:02}.000Z",
        sec / 60,
        sec % 60
    ))
    .expect("at")
}

fn n(x: u128) -> Nonce {
    Nonce::from_u128(x)
}

fn at(sec: u32, nonce: u128, kind: LifecycleKind) -> LifecycleEvent {
    LifecycleEvent {
        key: OrderKey::writer(t(sec), n(nonce)),
        nonce: Some(n(nonce)),
        kind,
    }
}

fn claim(sec: u32, nonce: u128, holder: &str, lease: Option<u64>) -> LifecycleEvent {
    at(
        sec,
        nonce,
        LifecycleKind::Claimed {
            holder: Some(holder.to_string()),
            lease_secs: lease,
            pair: ClaimRef::Absent,
        },
    )
}

fn steal_claim(sec: u32, nonce: u128, holder: &str, pair: u128) -> LifecycleEvent {
    at(
        sec,
        nonce,
        LifecycleKind::Claimed {
            holder: Some(holder.to_string()),
            lease_secs: Some(60),
            pair: ClaimRef::Id(n(pair)),
        },
    )
}

fn release(sec: u32, nonce: u128, claim_id: u128, steal: bool) -> LifecycleEvent {
    at(
        sec,
        nonce,
        LifecycleKind::Released {
            claim_id: ClaimRef::Id(n(claim_id)),
            steal,
        },
    )
}

fn renew(sec: u32, nonce: u128, claim_id: u128) -> LifecycleEvent {
    at(
        sec,
        nonce,
        LifecycleKind::Renewed {
            claim_id: ClaimRef::Id(n(claim_id)),
        },
    )
}

fn complete(sec: u32, nonce: u128) -> LifecycleEvent {
    at(sec, nonce, LifecycleKind::Completed)
}

/// 0.9.3 events: no writer key, ordered by arrival on this replica.
fn legacy(order: &mut ArrivalOrder, kind: LifecycleKind) -> LifecycleEvent {
    LifecycleEvent {
        key: order.key(None, None),
        nonce: None,
        kind,
    }
}

fn held(holder: &str, claim_id: u128, lease: Option<u64>, renewed: u32) -> ClaimState {
    ClaimState {
        status: TaskStatus::InProgress,
        holder: Some(holder.to_string()),
        claim_id: Some(n(claim_id)),
        lease_secs: lease,
        lease_renewed_at: Some(t(renewed)),
    }
}

fn done(holder: Option<&str>) -> ClaimState {
    ClaimState {
        status: TaskStatus::Done,
        holder: holder.map(str::to_string),
        ..ClaimState::open()
    }
}

// workflow.claimed without pair

#[test]
fn lifecycle_claim_on_open_takes_holder_nonce_lease_and_at() {
    assert_eq!(
        replay(&[claim(10, 1, "a", Some(3600))]),
        held("a", 1, Some(3600), 10)
    );
}

#[test]
fn lifecycle_claim_on_in_progress_does_nothing() {
    let events = [claim(10, 1, "a", Some(60)), claim(11, 2, "b", Some(60))];
    assert_eq!(replay(&events), held("a", 1, Some(60), 10));
}

#[test]
fn lifecycle_claim_after_done_does_nothing() {
    assert_eq!(
        replay(&[complete(5, 1), claim(10, 2, "a", None)]),
        done(None)
    );
}

#[test]
fn lifecycle_order_key_not_slice_order_decides() {
    let events = [claim(11, 2, "b", None), claim(10, 1, "a", None)];
    assert_eq!(replay(&events), held("a", 1, None, 10));
}

#[test]
fn lifecycle_legacy_claim_has_no_claim_id_and_no_lease() {
    let mut order = ArrivalOrder::new();
    let e = legacy(
        &mut order,
        LifecycleKind::Claimed {
            holder: Some("old".to_string()),
            lease_secs: None,
            pair: ClaimRef::Absent,
        },
    );
    let s = replay(&[e]);
    assert_eq!(s.status, TaskStatus::InProgress);
    assert_eq!(s.holder.as_deref(), Some("old"));
    assert_eq!(s.claim_id, None);
    assert_eq!(s.lease_secs, None);
    assert_eq!(s.lease_renewed_at, None);
}

// workflow.claimed with pair (steal)

#[test]
fn lifecycle_steal_claim_applies_after_its_release_applied() {
    let events = [
        claim(0, 1, "a", Some(60)),
        release(100, 2, 1, true),
        steal_claim(100, 3, "b", 2),
    ];
    assert_eq!(replay(&events), held("b", 3, Some(60), 100));
}

#[test]
fn lifecycle_steal_claim_without_its_release_does_not_apply() {
    let events = [steal_claim(100, 3, "b", 2)];
    assert_eq!(replay(&events), ClaimState::open());
}

#[test]
fn lifecycle_steal_claim_whose_release_did_not_apply_stays_out() {
    // The holder's own release reopens it; the steal's claim still needs its release.
    let events = [
        claim(0, 1, "a", Some(600)),
        release(100, 2, 1, true),
        release(101, 4, 1, false),
        steal_claim(102, 3, "b", 2),
    ];
    assert_eq!(replay(&events), ClaimState::open());
}

#[test]
fn lifecycle_invalid_pair_never_applies() {
    let e = at(
        5,
        1,
        LifecycleKind::Claimed {
            holder: Some("b".to_string()),
            lease_secs: None,
            pair: ClaimRef::Invalid,
        },
    );
    assert_eq!(replay(&[e]), ClaimState::open());
}

// workflow.released with claim_id

#[test]
fn lifecycle_release_with_current_claim_id_opens() {
    let events = [claim(0, 1, "a", Some(60)), release(5, 2, 1, false)];
    assert_eq!(replay(&events), ClaimState::open());
}

#[test]
fn lifecycle_release_with_other_claim_id_does_nothing() {
    let events = [claim(0, 1, "a", Some(60)), release(5, 2, 9, false)];
    assert_eq!(replay(&events), held("a", 1, Some(60), 0));
}

#[test]
fn lifecycle_release_on_open_does_nothing() {
    let events = [release(5, 2, 1, false), claim(10, 1, "a", None)];
    assert_eq!(replay(&events), held("a", 1, None, 10));
}

#[test]
fn lifecycle_release_after_done_does_not_reopen() {
    let events = [
        claim(0, 1, "a", None),
        complete(5, 2),
        release(6, 3, 1, false),
    ];
    assert_eq!(replay(&events), done(Some("a")));
}

#[test]
fn lifecycle_steal_release_applies_only_when_stale_at_its_own_at() {
    let live = [claim(0, 1, "a", Some(60)), release(60, 2, 1, true)];
    assert_eq!(
        replay(&live),
        held("a", 1, Some(60), 0),
        "expiry == at is not stale"
    );
    let stale = [claim(0, 1, "a", Some(60)), release(61, 2, 1, true)];
    assert_eq!(replay(&stale), ClaimState::open());
}

#[test]
fn lifecycle_steal_release_of_unleased_claim_never_applies() {
    for lease in [None, Some(0)] {
        let events = [claim(0, 1, "a", lease), release(3000, 2, 1, true)];
        assert_eq!(replay(&events).status, TaskStatus::InProgress);
    }
}

#[test]
fn lifecycle_steal_release_without_writer_time_never_applies() {
    let mut order = ArrivalOrder::new();
    let events = [
        claim(0, 1, "a", Some(60)),
        legacy(
            &mut order,
            LifecycleKind::Released {
                claim_id: ClaimRef::Id(n(1)),
                steal: true,
            },
        ),
    ];
    assert_eq!(replay(&events).status, TaskStatus::InProgress);
}

#[test]
fn lifecycle_release_with_invalid_claim_id_never_applies() {
    let events = [
        claim(0, 1, "a", None),
        at(
            5,
            2,
            LifecycleKind::Released {
                claim_id: ClaimRef::Invalid,
                steal: false,
            },
        ),
    ];
    assert_eq!(replay(&events), held("a", 1, None, 0));
}

// workflow.released without claim_id (0.9.3)

#[test]
fn lifecycle_legacy_release_opens_any_in_progress_claim() {
    let mut order = ArrivalOrder::new();
    let release = LifecycleKind::Released {
        claim_id: ClaimRef::Absent,
        steal: false,
    };
    let legacy_claim = LifecycleKind::Claimed {
        holder: Some("old".to_string()),
        lease_secs: None,
        pair: ClaimRef::Absent,
    };
    let events = [
        legacy(&mut order, legacy_claim),
        legacy(&mut order, release.clone()),
    ];
    assert_eq!(replay(&events), ClaimState::open());

    let events = [claim(0, 1, "a", Some(60)), at(5, 2, release)];
    assert_eq!(replay(&events), ClaimState::open());
}

#[test]
fn lifecycle_legacy_release_on_open_does_nothing() {
    let e = at(
        5,
        2,
        LifecycleKind::Released {
            claim_id: ClaimRef::Absent,
            steal: false,
        },
    );
    assert_eq!(replay(&[e]), ClaimState::open());
}

// workflow.lease.renewed

#[test]
fn lifecycle_renewal_of_current_claim_moves_renewed_at_forward_only() {
    let events = [claim(0, 1, "a", Some(60)), renew(50, 2, 1), renew(30, 3, 1)];
    assert_eq!(replay(&events), held("a", 1, Some(60), 50));
}

#[test]
fn lifecycle_renewal_of_another_claim_does_nothing() {
    let events = [claim(0, 1, "a", Some(60)), renew(50, 2, 9)];
    assert_eq!(replay(&events), held("a", 1, Some(60), 0));
}

#[test]
fn lifecycle_renewal_before_its_claim_does_nothing() {
    let events = [renew(5, 2, 1), claim(10, 1, "a", Some(60))];
    assert_eq!(replay(&events), held("a", 1, Some(60), 10));
}

#[test]
fn lifecycle_late_renewal_keeps_claim_live_against_a_steal() {
    let events = [
        claim(0, 1, "a", Some(60)),
        renew(50, 4, 1),
        release(100, 2, 1, true),
        steal_claim(100, 3, "b", 2),
    ];
    assert_eq!(replay(&events), held("a", 1, Some(60), 50));
}

// workflow.step.completed

#[test]
fn lifecycle_completion_always_lands_done_and_drops_claim_id_and_lease() {
    assert_eq!(replay(&[complete(1, 1)]), done(None));
    assert_eq!(
        replay(&[claim(0, 1, "a", Some(60)), complete(5, 2)]),
        done(Some("a"))
    );
}

// Bounds

#[test]
fn lifecycle_lease_clamp() {
    assert_eq!(clamp_lease_secs(0), 0);
    assert_eq!(clamp_lease_secs(1), 60);
    assert_eq!(clamp_lease_secs(59), 60);
    assert_eq!(clamp_lease_secs(60), 60);
    assert_eq!(clamp_lease_secs(7200), 7200);
    assert_eq!(clamp_lease_secs(604_800), 604_800);
    assert_eq!(clamp_lease_secs(604_801), 604_800);
    assert_eq!(clamp_lease_secs(u64::MAX), 604_800);
}

#[test]
fn lifecycle_is_stale_boundaries() {
    assert!(!is_stale(t(0), 60, t(59)));
    assert!(!is_stale(t(0), 60, t(60)));
    assert!(is_stale(t(0), 60, t(61)));
    assert!(!is_stale(t(0), 0, t(3000)), "unleased never stale");
}

#[test]
fn lifecycle_is_stale_overflow_reads_not_stale() {
    let far = t(3000);
    assert!(!is_stale(t(0), u64::MAX, far));
    assert!(!is_stale(t(0), u64::MAX / 2, far));
}

// lost steals and the stale column

#[test]
fn lifecycle_second_steal_of_one_claim_is_reported_lost() {
    let events = [
        claim(0, 1, "a", Some(60)),
        release(100, 2, 1, true),
        steal_claim(100, 3, "b", 2),
        release(200, 4, 1, true),
        steal_claim(200, 5, "c", 4),
    ];
    let (state, lost) = replay_with_lost_steals(&events);
    assert_eq!(state, held("b", 3, Some(60), 100));
    assert_eq!(lost, ["c"]);
    assert_eq!(
        replay_with_lost_steals(&events[..3]).1,
        Vec::<String>::new()
    );
}

fn task_row(status: TaskStatus, lease: Option<u64>, renewed: u32) -> Task {
    serde_json::from_value(serde_json::json!({
        "id": "t-1", "title": "t", "priority": "p2",
        "status": status.to_string(), "blocked_by": [],
        "lease_secs": lease, "lease_renewed_at": t(renewed).to_string(),
    }))
    .expect("task")
}

#[test]
fn lifecycle_claim_staleness_and_expiry() {
    let live = task_row(TaskStatus::InProgress, Some(60), 0);
    assert_eq!(claim_staleness(&live, t(60)), Some(false));
    assert_eq!(claim_staleness(&live, t(61)), Some(true));
    assert_eq!(lease_expiry(&live), Some(t(60)));
    let unleased = task_row(TaskStatus::InProgress, None, 0);
    assert_eq!(claim_staleness(&unleased, t(3000)), None);
    assert_eq!(lease_expiry(&unleased), None);
    let open = task_row(TaskStatus::Open, Some(60), 0);
    assert_eq!(claim_staleness(&open, t(3000)), None);
    assert_eq!(lease_expiry(&open), None);
}
