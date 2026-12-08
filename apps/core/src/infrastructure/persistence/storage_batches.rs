//! Where a queued event is between `append_event` and a renamed archive file.
//!
//! Every queued event takes a store-wide sequence number. A batch a flush has
//! taken stays visible as an in-flight entry until its file is renamed or the
//! batch is re-queued, so a restore can read events that are in neither the
//! batch nor a file, and a checkpoint can tell whether every event queued
//! before its seal is durable.

#[cfg(test)]
#[path = "storage_batches_tests.rs"]
mod tests;

use crate::{domain::entities::Event, store::feed::MODEL_EVENT};
use std::{
    collections::{BTreeMap, HashMap},
    ops::{Deref, DerefMut},
    sync::Arc,
};

pub(super) struct InFlight {
    pub(super) min_seq: u64,
    pub(super) events: Arc<Vec<Event>>,
}

/// The tenant batches, guarded by `ParquetStorage::current_batches`. Derefs to
/// the per-tenant event vectors, so readers that only look at pending events
/// stay as they were.
#[derive(Default)]
pub(super) struct Batches {
    events: HashMap<String, Vec<Event>>,
    /// Sequence of each non-empty batch's first event. Batches are append
    /// ordered and a failed flush re-queues ahead of newer events, so the
    /// first event carries the batch's lowest sequence.
    first_seq: HashMap<String, u64>,
    in_flight: HashMap<String, BTreeMap<u64, InFlight>>,
    next_seq: u64,
    next_flush: u64,
}

/// Whether every event queued at or before a sequence has reached a renamed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Durability {
    Durable,
    /// A flush holding such an event is still writing.
    InFlight,
    /// Such an event is back in a batch after a failed flush.
    Queued,
}

impl Deref for Batches {
    type Target = HashMap<String, Vec<Event>>;

    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl DerefMut for Batches {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.events
    }
}

impl Batches {
    /// Queue events for `tenant`; returns the tenant batch's length.
    pub(super) fn push(&mut self, tenant: &str, events: impl IntoIterator<Item = Event>) -> usize {
        let batch = self.events.entry(tenant.to_owned()).or_default();
        for event in events {
            self.next_seq += 1;
            if batch.is_empty() {
                self.first_seq.insert(tenant.to_owned(), self.next_seq);
            }
            batch.push(event);
        }
        batch.len()
    }

    /// The highest sequence handed out so far.
    pub(super) fn last_seq(&self) -> u64 {
        self.next_seq
    }

    /// Move `tenant`'s batch into a new in-flight entry; `None` when empty.
    pub(super) fn take(&mut self, tenant: &str) -> Option<(u64, Arc<Vec<Event>>)> {
        let events = std::mem::take(self.events.get_mut(tenant).filter(|v| !v.is_empty())?);
        let min_seq = self.first_seq.remove(tenant).unwrap_or(self.next_seq);
        self.next_flush += 1;
        let id = self.next_flush;
        let events = Arc::new(events);
        self.in_flight.entry(tenant.to_owned()).or_default().insert(
            id,
            InFlight {
                min_seq,
                events: Arc::clone(&events),
            },
        );
        Some((id, events))
    }

    /// The flush `id` renamed its file.
    pub(super) fn finish(&mut self, tenant: &str, id: u64) {
        self.remove_in_flight(tenant, id);
    }

    /// The flush `id` failed: its events go back ahead of anything queued
    /// since, keeping their sequence order.
    pub(super) fn requeue(&mut self, tenant: &str, id: u64, events: Arc<Vec<Event>>) {
        let min_seq = self.remove_in_flight(tenant, id);
        let batch = self.events.entry(tenant.to_owned()).or_default();
        let newer = std::mem::replace(batch, Arc::unwrap_or_clone(events));
        batch.extend(newer);
        if let Some(min_seq) = min_seq {
            self.first_seq.insert(tenant.to_owned(), min_seq);
        }
    }

    fn remove_in_flight(&mut self, tenant: &str, id: u64) -> Option<u64> {
        let flights = self.in_flight.get_mut(tenant)?;
        let removed = flights.remove(&id).map(|flight| flight.min_seq);
        if flights.is_empty() {
            self.in_flight.remove(tenant);
        }
        removed
    }

    /// The commits of `entity` in `tenant`'s batch and in-flight entries.
    pub(super) fn pending_commits(&self, tenant: &str, entity: &str) -> Vec<Event> {
        let is_commit = |event: &&Event| {
            event.event_type_str() == MODEL_EVENT && event.entity_id_str() == entity
        };
        let queued = self.events.get(tenant).into_iter().flatten();
        let flying = self
            .in_flight
            .get(tenant)
            .into_iter()
            .flat_map(BTreeMap::values)
            .flat_map(|flight| flight.events.iter());
        queued.chain(flying).filter(is_commit).cloned().collect()
    }

    pub(super) fn durability_through(&self, seq: u64) -> Durability {
        let in_flight = self
            .in_flight
            .values()
            .flat_map(BTreeMap::values)
            .any(|flight| flight.min_seq <= seq);
        if in_flight {
            Durability::InFlight
        } else if self.first_seq.values().any(|first| *first <= seq) {
            Durability::Queued
        } else {
            Durability::Durable
        }
    }

    #[cfg(test)]
    pub(super) fn in_flight_count(&self, tenant: &str) -> usize {
        self.in_flight.get(tenant).map_or(0, BTreeMap::len)
    }
}

/// A thread parks at a hook until the test, having seen it arrive, resumes it.
/// Each side panics after a few seconds instead of hanging, so a defect that
/// keeps the other thread from arriving fails the test.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Pause {
    state: std::sync::Mutex<(bool, bool)>,
    changed: std::sync::Condvar,
}

#[cfg(test)]
impl Pause {
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn wait_for(&self, ready: impl Fn(&(bool, bool)) -> bool, what: &str) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (state, _) = self
            .changed
            .wait_timeout_while(state, Self::PATIENCE, |state| !ready(state))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let arrived = ready(&state);
        drop(state);
        assert!(arrived, "pause: {what} never happened");
    }

    /// Called by the parked thread.
    pub(crate) fn park(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0 = true;
        self.changed.notify_all();
        self.wait_for(|state| state.1, "release");
    }

    /// Called by the test: returns once the other thread is parked.
    pub(crate) fn wait_reached(&self) {
        self.wait_for(|state| state.0, "the parked thread's arrival");
    }

    pub(crate) fn release(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1 = true;
        self.changed.notify_all();
    }
}

/// Test-only interleavings and faults for `flush_tenant`.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FlushHooks {
    pub(crate) after_take: Option<Arc<Pause>>,
    pub(crate) after_rename: Option<Arc<Pause>>,
    /// How many of the next writes fail.
    pub(crate) fail_writes: usize,
}
