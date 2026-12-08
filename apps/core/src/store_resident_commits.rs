//! Read-model commits held in memory on stores whose archive cannot serve a
//! restore: a read-only store's view of the WAL tail, and every commit placed
//! on a store that is not writable with storage. A writable store with storage
//! keeps none here.

use crate::{
    domain::entities::Event,
    infrastructure::memory::ledger::{Owner, Tally},
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use uuid::Uuid;

type Journal = BTreeMap<(i64, Uuid), Arc<Event>>;
type Tenants = HashMap<String, HashMap<String, Journal>>;

pub(crate) struct ResidentCommits {
    /// A read-only store's commits in the WAL as the last refresh read it.
    wal_tail: Tenants,
    /// Commits placed on a store that is not writable with storage; the only copy.
    placed: Tenants,
    wal_tail_bytes: u64,
    charge: Tally,
}

impl Default for ResidentCommits {
    fn default() -> Self {
        Self {
            wal_tail: Tenants::default(),
            placed: Tenants::default(),
            wal_tail_bytes: 0,
            charge: Tally::new(Owner::ReadModelCommits),
        }
    }
}

fn insert(tenants: &mut Tenants, event: &Event) -> Option<u64> {
    let journal = tenants
        .entry(event.tenant_id_str().to_owned())
        .or_default()
        .entry(event.entity_id_str().to_owned())
        .or_default();
    let key = (event.version, event.id);
    if journal.contains_key(&key) {
        return None;
    }
    journal.insert(key, Arc::new(event.clone()));
    Some(event.resident_bytes())
}

fn journal<'a>(
    tenants: &'a Tenants,
    tenant: &str,
    entity: &str,
) -> impl Iterator<Item = &'a Event> {
    tenants
        .get(tenant)
        .and_then(|entities| entities.get(entity))
        .into_iter()
        .flat_map(BTreeMap::values)
        .map(Arc::as_ref)
}

fn count(tenants: &Tenants) -> usize {
    tenants
        .values()
        .flat_map(HashMap::values)
        .map(BTreeMap::len)
        .sum()
}

impl ResidentCommits {
    /// Keep a placed commit; returns whether it was new.
    pub(crate) fn place(&mut self, event: &Event) -> bool {
        let Some(bytes) = insert(&mut self.placed, event) else {
            return false;
        };
        self.charge.add(bytes);
        true
    }

    /// Replace the WAL-tail view with the commits of one WAL read. A tenant
    /// absent from `commits` keeps no entry. Returns the ids not in the
    /// previous view.
    pub(crate) fn replace_wal_tail(&mut self, commits: impl IntoIterator<Item = Event>) -> usize {
        let mut next = Tenants::default();
        let mut bytes = 0;
        let mut new = 0;
        for event in commits {
            let seen = journal(&self.wal_tail, event.tenant_id_str(), event.entity_id_str())
                .any(|old| old.id == event.id);
            if let Some(added) = insert(&mut next, &event) {
                bytes += added;
                new += usize::from(!seen);
            }
        }
        self.charge.adjust(self.wal_tail_bytes, bytes);
        self.wal_tail_bytes = bytes;
        self.wal_tail = next;
        new
    }

    /// The entity's commits from both views, in `(version, id)` order.
    pub(crate) fn journal(&self, tenant: &str, entity: &str) -> Vec<Event> {
        let mut commits: Vec<Event> = journal(&self.wal_tail, tenant, entity)
            .chain(journal(&self.placed, tenant, entity))
            .cloned()
            .collect();
        commits.sort_by_key(|event| (event.version, event.id));
        commits.dedup_by_key(|event| event.id);
        commits
    }

    pub(crate) fn entries(&self) -> usize {
        count(&self.wal_tail) + count(&self.placed)
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.charge.bytes()
    }

    #[cfg(test)]
    pub(crate) fn forget_placed(&mut self, tenant: &str, entity: &str) {
        if let Some(journal) = self.placed.get_mut(tenant).and_then(|e| e.remove(entity)) {
            self.charge
                .sub(journal.values().map(|event| event.resident_bytes()).sum());
        }
    }
}

/// Test-only interleavings for the checkpoint, restore and refresh rows.
#[cfg(test)]
use crate::infrastructure::persistence::storage::Pause;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct StoreHooks {
    pub(crate) checkpoint_after_seal: Option<Arc<Pause>>,
    pub(crate) restore_after_lock: Option<Arc<Pause>>,
    pub(crate) restore_after_resident_read: Option<Arc<Pause>>,
    pub(crate) refresh_after_wal_read: Option<Arc<Pause>>,
    /// The next `place_commit` queues its commit and then fails.
    pub(crate) fail_next_place: bool,
}

#[cfg(test)]
impl super::EventStore {
    /// Park at the hook `pick` names, if a test installed one, without
    /// holding the hooks lock while parked.
    pub(crate) fn test_hook(&self, pick: impl FnOnce(&mut StoreHooks) -> &mut Option<Arc<Pause>>) {
        let pause = pick(&mut self.test_hooks.lock()).take();
        if let Some(pause) = pause {
            pause.park();
        }
    }
}

#[cfg(test)]
#[path = "store_resident_commits_unit_tests.rs"]
mod tests;
