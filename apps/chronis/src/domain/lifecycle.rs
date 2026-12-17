//! Claim lifecycle replay and lease staleness (ADR-024 §5, §6).

use std::collections::HashSet;

use super::{
    error::ChronError,
    order_key::{Nonce, OrderKey, WriterTime},
    task::{Task, TaskStatus},
};

pub const LEASE_MIN_SECS: u64 = 60;
pub const LEASE_MAX_SECS: u64 = 604_800;

/// Write-side bounds: 0 (unleased) or `60..=604800`; anything else is refused.
pub fn check_lease_secs(secs: u64) -> Result<u64, ChronError> {
    if secs == 0 || (LEASE_MIN_SECS..=LEASE_MAX_SECS).contains(&secs) {
        Ok(secs)
    } else {
        Err(ChronError::LeaseOutOfRange(secs))
    }
}

/// 0 stays unleased; anything else is pulled into `60..=604800`.
pub fn clamp_lease_secs(secs: u64) -> u64 {
    if secs == 0 {
        0
    } else {
        secs.clamp(LEASE_MIN_SECS, LEASE_MAX_SECS)
    }
}

/// A leased claim is stale when its renewal plus its lease is earlier than `now`.
/// An unleased claim never is, and neither is one whose expiry overflows.
pub fn is_stale(lease_renewed_at: WriterTime, lease_secs: u64, now: WriterTime) -> bool {
    lease_secs != 0
        && lease_renewed_at
            .checked_add_secs(lease_secs)
            .is_some_and(|expiry| expiry < now)
}

/// When a task's current leased claim expires; `None` when it is not
/// in progress, unleased, or the expiry overflows.
pub fn lease_expiry(task: &Task) -> Option<WriterTime> {
    if task.status != TaskStatus::InProgress {
        return None;
    }
    let secs = task.lease_secs.filter(|s| *s != 0)?;
    WriterTime::from_datetime(task.lease_renewed_at?).checked_add_secs(secs)
}

/// The `stale` column: `None` (`-`) for an unclaimed or unleased record.
pub fn claim_staleness(task: &Task, now: WriterTime) -> Option<bool> {
    if task.status != TaskStatus::InProgress {
        return None;
    }
    let secs = task.lease_secs.filter(|s| *s != 0)?;
    let renewed = WriterTime::from_datetime(task.lease_renewed_at?);
    Some(is_stale(renewed, secs, now))
}

/// A nonce a lifecycle payload names: a claim id or a steal's `pair`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimRef {
    Absent,
    Id(Nonce),
    /// Present but not a nonce: it matches nothing.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleKind {
    Claimed {
        holder: Option<String>,
        lease_secs: Option<u64>,
        pair: ClaimRef,
    },
    Released {
        claim_id: ClaimRef,
        steal: bool,
    },
    Renewed {
        claim_id: ClaimRef,
    },
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleEvent {
    pub key: OrderKey,
    /// The event's own nonce; `None` for an event written by 0.9.3.
    pub nonce: Option<Nonce>,
    pub kind: LifecycleKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimState {
    pub status: TaskStatus,
    pub holder: Option<String>,
    pub claim_id: Option<Nonce>,
    pub lease_secs: Option<u64>,
    pub lease_renewed_at: Option<WriterTime>,
}

impl ClaimState {
    pub fn open() -> Self {
        Self {
            status: TaskStatus::Open,
            holder: None,
            claim_id: None,
            lease_secs: None,
            lease_renewed_at: None,
        }
    }
}

/// Replays one record's lifecycle in order-key order from `open`. Each rule
/// reads only the state built from events earlier in the order.
pub fn replay<'a>(events: impl IntoIterator<Item = &'a LifecycleEvent>) -> ClaimState {
    replay_with_lost_steals(events).0
}

/// As [`replay`], plus the holder of every steal claim that did not apply.
pub fn replay_with_lost_steals<'a>(
    events: impl IntoIterator<Item = &'a LifecycleEvent>,
) -> (ClaimState, Vec<String>) {
    let mut ordered: Vec<&LifecycleEvent> = events.into_iter().collect();
    ordered.sort_by_key(|e| e.key);

    let mut state = ClaimState::open();
    let mut lost = Vec::new();
    let mut applied_releases: HashSet<Nonce> = HashSet::new();
    for event in ordered {
        match &event.kind {
            LifecycleKind::Claimed {
                holder,
                lease_secs,
                pair,
            } => {
                let paired = match pair {
                    ClaimRef::Absent => true,
                    ClaimRef::Id(release) => applied_releases.contains(release),
                    ClaimRef::Invalid => false,
                };
                if state.status == TaskStatus::Open && paired {
                    state = ClaimState {
                        status: TaskStatus::InProgress,
                        holder: holder.clone(),
                        claim_id: event.nonce,
                        lease_secs: *lease_secs,
                        lease_renewed_at: event.key.at(),
                    };
                } else if !matches!(pair, ClaimRef::Absent)
                    && let Some(holder) = holder
                {
                    lost.push(holder.clone());
                }
            }
            LifecycleKind::Released { claim_id, steal } => {
                if state.status != TaskStatus::InProgress {
                    continue;
                }
                let applies = match claim_id {
                    ClaimRef::Absent => true,
                    ClaimRef::Id(id) => {
                        state.claim_id == Some(*id) && (!steal || stale_at(&state, event.key.at()))
                    }
                    ClaimRef::Invalid => false,
                };
                if applies {
                    state = ClaimState::open();
                    if let Some(nonce) = event.nonce {
                        applied_releases.insert(nonce);
                    }
                }
            }
            LifecycleKind::Renewed { claim_id } => {
                if let (ClaimRef::Id(id), Some(at)) = (claim_id, event.key.at())
                    && state.claim_id == Some(*id)
                {
                    state.lease_renewed_at = state.lease_renewed_at.max(Some(at));
                }
            }
            // The holder stays on a done row, as in 0.9.3; claim id and lease go.
            LifecycleKind::Completed => {
                state = ClaimState {
                    status: TaskStatus::Done,
                    holder: state.holder.take(),
                    ..ClaimState::open()
                };
            }
        }
    }
    (state, lost)
}

fn stale_at(state: &ClaimState, now: Option<WriterTime>) -> bool {
    match (state.lease_renewed_at, state.lease_secs, now) {
        (Some(renewed), Some(lease), Some(now)) => is_stale(renewed, lease, now),
        _ => false,
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
