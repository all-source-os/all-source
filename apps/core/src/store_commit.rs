//! The one path a read-model commit takes into a store. Commits never enter
//! `events`, its indexes, projections, pipelines, the geo index or schema
//! evolution; `place_commit` writes them where the store keeps durable data
//! and notifies as the calling path always has.

use super::{EventStore, entity_version_key, feed::MODEL_EVENT};
use crate::{
    domain::entities::Event,
    error::{AllSourceError, Result},
    infrastructure::persistence::storage_model_journal::MODEL_ENTITY_PREFIX,
};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaceMode {
    /// `commit_model` on this store: metrics, broadcast and webhooks.
    Primary,
    /// The leader's commit applied by a follower: metrics and broadcast.
    Replicated,
    /// Boot WAL recovery: no notification.
    Recovery,
}

/// Whether a failed commit reached the WAL.
#[derive(Debug)]
pub(crate) enum CommitError {
    BeforeWal(AllSourceError),
    AfterWal(AllSourceError),
}

impl From<CommitError> for AllSourceError {
    fn from(error: CommitError) -> Self {
        match error {
            CommitError::BeforeWal(error) | CommitError::AfterWal(error) => error,
        }
    }
}

/// A commit, or any event on a model entity: only `commit_model` writes these.
pub(crate) fn is_reserved(event: &Event) -> bool {
    event.event_type_str() == MODEL_EVENT || event.entity_id_str().starts_with(MODEL_ENTITY_PREFIX)
}

pub(crate) fn refuse_reserved(event: &Event) -> Result<()> {
    if is_reserved(event) {
        return Err(AllSourceError::InvalidInput(
            "read-model commits and read-model entities are written through the read-model API"
                .into(),
        ));
    }
    Ok(())
}

impl EventStore {
    pub(crate) fn is_archive_backed(&self) -> bool {
        self.storage.is_some() && !self.read_only
    }

    pub(crate) fn place_commit(&self, event: &Event, mode: PlaceMode) -> Result<()> {
        let to_storage = match mode {
            PlaceMode::Primary => self.is_archive_backed(),
            PlaceMode::Replicated => !self.read_only && self.storage.is_some(),
            PlaceMode::Recovery => false,
        };
        if to_storage {
            if let Some(storage) = &self.storage {
                storage.read().append_event(event.clone())?;
            }
        } else if !(mode == PlaceMode::Recovery && self.storage.is_some()) {
            // A recovering store with storage either re-buffers the WAL into
            // it (writable) or seeds `wal_tail` from the same read (read-only).
            self.resident_commits.lock().place(event);
        }
        // As a size flush failing inside `append_event` does: queued, then Err.
        #[cfg(test)]
        if std::mem::take(&mut self.test_hooks.lock().fail_next_place) {
            return Err(AllSourceError::StorageError(
                "injected placement failure".into(),
            ));
        }

        if mode == PlaceMode::Recovery {
            return Ok(());
        }
        #[cfg(feature = "server")]
        {
            self.metrics.events_ingested_total.inc();
            self.metrics
                .events_ingested_by_type
                .with_label_values(&[event.event_type_str()])
                .inc();
        }
        self.broadcast_ingested(Arc::new(event.clone()), event.resident_bytes());
        #[cfg(feature = "server")]
        if mode == PlaceMode::Primary {
            self.dispatch_webhooks(event);
        }
        Ok(())
    }

    /// A leader's commit applied by a follower. Holds `read_models` so no
    /// restore of this model is mid-read, and never takes
    /// `cache_residency_gate`: eviction takes that for write and a restore
    /// already holds `read_models`.
    pub(super) fn replicate_commit(&self, event: &Event) -> Result<()> {
        let mut models = self.read_models.lock();
        self.place_commit(event, PlaceMode::Replicated)?;
        self.observe_entity_version(event);
        super::read_model::forget_cached_entity(
            &mut models,
            event.tenant_id_str(),
            event.entity_id_str(),
        );
        self.read_models_charge
            .set_to(super::read_model::cached_bytes(&models));
        Ok(())
    }

    /// Test fixtures that need a commit with an exact payload write it here.
    #[cfg(test)]
    pub(crate) fn ingest_commit_for_test(&self, event: &Event) -> Result<u64> {
        let current = self.get_entity_version(event.tenant_id_str(), event.entity_id_str());
        Ok(self.ingest_internal_commit(event, current)?)
    }

    /// The write path of `commit_model`, and the only one that accepts a
    /// reserved event. The version check and WAL append are atomic, as in
    /// `ingest_with_expected_version`.
    pub(super) fn ingest_internal_commit(
        &self,
        event: &Event,
        expected_version: u64,
    ) -> std::result::Result<u64, CommitError> {
        self.ensure_writable().map_err(CommitError::BeforeWal)?;
        self.validate_event(event).map_err(CommitError::BeforeWal)?;
        self.ensure_version_for_entity(event.tenant_id_str(), event.entity_id_str(), None)
            .map_err(CommitError::BeforeWal)?;

        let _durable = self.durability_gate.read();
        let mut stored = event.clone();
        let next = {
            let key = entity_version_key(event.tenant_id_str(), event.entity_id_str());
            self.charge_entity_version(&key);
            let mut version = self.entity_versions.entry(key).or_insert(0);
            let current = *version;
            if current != expected_version {
                return Err(CommitError::BeforeWal(AllSourceError::VersionConflict {
                    expected: expected_version,
                    current,
                }));
            }
            let next = current.checked_add(1).ok_or_else(|| {
                CommitError::BeforeWal(AllSourceError::InvalidInput(
                    "Entity version exhausted".into(),
                ))
            })?;
            stored.version = i64::try_from(next).map_err(|_| {
                CommitError::BeforeWal(AllSourceError::InvalidInput(
                    "Entity version exhausted".into(),
                ))
            })?;
            if let Some(wal) = &self.wal {
                wal.append(stored.clone()).map_err(CommitError::BeforeWal)?;
            }
            *version = next;
            next
        };
        self.place_commit(&stored, PlaceMode::Primary)
            .map_err(CommitError::AfterWal)?;
        Ok(next)
    }
}
