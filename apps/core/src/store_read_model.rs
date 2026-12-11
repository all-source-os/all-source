use super::{
    CommitError, EventStore,
    feed::{FeedCursor, MODEL_EVENT},
};
use crate::{
    domain::{
        entities::Event,
        value_objects::{EntityId, EventType, TenantId},
    },
    error::{AllSourceError, Result},
    infrastructure::{
        hash_state::{FastDashMap, FastMap, fast_dashmap, fast_map},
        persistence::archive_budget::ArchiveReadBudget,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};
use tokio::sync::watch;

const MAX_MODEL_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_PAGE_BYTES: usize = 128 * 1024;

/// Commit signals for long-polling readers, keyed by store address, tenant
/// and model. Lives outside the model cache so a waiter holds no cache entry
/// and no request slot.
static WATCHERS: LazyLock<FastDashMap<String, watch::Sender<u64>>> = LazyLock::new(fast_dashmap);

fn watch_key(store: &EventStore, tenant: &str, name: &str) -> String {
    format!("{store:p}/{tenant}/{name}")
}

/// Wakes when a commit lands on one read model.
pub struct ModelWatch {
    key: String,
    receiver: watch::Receiver<u64>,
}

impl ModelWatch {
    /// `false` when no commit can arrive any more.
    pub async fn changed(&mut self) -> bool {
        self.receiver.changed().await.is_ok()
    }
}

impl Drop for ModelWatch {
    fn drop(&mut self) {
        // The count still includes this receiver.
        WATCHERS.remove_if(&self.key, |_, sender| sender.receiver_count() <= 1);
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ModelMeta {
    pub revision: u64,
    pub checkpoint: Option<FeedCursor>,
    pub ready: bool,
    pub reset_revision: u64,
    /// Keys with a retained version, deleted rows included.
    pub keys: usize,
    pub rows: usize,
}

/// `state: None` is a deleted row whose version is retained.
#[derive(Debug, Clone, Serialize)]
pub struct ModelRow {
    pub key: String,
    pub state: Option<Value>,
    pub version: u64,
}

#[derive(Debug)]
pub struct RowsPage {
    pub meta: ModelMeta,
    pub content_revision: u64,
    pub rows: Vec<ModelRow>,
    pub next: Option<String>,
}

#[derive(Debug)]
pub struct ChangesPage {
    pub meta: ModelMeta,
    pub changes: Vec<ModelRow>,
    pub revision: u64,
    pub caught_up: bool,
}

#[derive(Debug)]
pub enum ModelChanges {
    /// The cursor predates the last reset; the reader must re-read the rows.
    Reset {
        reset_revision: u64,
    },
    Page(ChangesPage),
}

#[derive(Debug, Default, Clone)]
pub struct ReadModel {
    pub revision: u64,
    pub checkpoint: Option<FeedCursor>,
    pub ready: bool,
    pub rows: BTreeMap<String, Value>,
    bytes: usize,
    versions: BTreeMap<String, u64>,
    reset_revision: u64,
    accessed: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCommit {
    pub expected_revision: u64,
    pub checkpoint: FeedCursor,
    pub ready: bool,
    #[serde(default)]
    pub reset: bool,
    /// Drops the retained versions of deleted rows. Changes no row and keeps
    /// the model's checkpoint and ready flag; readers of `changes` from before
    /// it must re-read the rows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prune: bool,
    pub changes: BTreeMap<String, Option<Value>>,
}

/// The fields of a commit that decide where a fold may start. Restore and the
/// archive trim both read resets through this, so they agree on which commit is
/// a model's newest reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct CommitHead {
    pub expected_revision: u64,
    #[serde(default)]
    pub reset: bool,
}

pub fn commit_head(payload: &Value) -> Result<CommitHead> {
    Ok(CommitHead::deserialize(payload)?)
}

/// [`commit_head`] over archived JSON text, skipping `changes` without
/// building it.
pub fn commit_head_json(payload: &str) -> Result<CommitHead> {
    Ok(serde_json::from_str(payload)?)
}

/// Collects one model's commits, keeping only those at or above the newest
/// decodable reset seen so far. A payload whose head cannot be decoded counts
/// as not a reset; below the newest reset it is dropped, above it the fold
/// reaches it and fails, as a restore from revision 0 would.
struct JournalFromNewestReset {
    commits: FastMap<uuid::Uuid, Event>,
    newest_reset: Option<i64>,
}

impl Default for JournalFromNewestReset {
    fn default() -> Self {
        Self {
            commits: fast_map(),
            newest_reset: None,
        }
    }
}

impl JournalFromNewestReset {
    fn add(&mut self, event: &Event) {
        let version = event.version();
        if self.newest_reset.is_some_and(|reset| version < reset) {
            return;
        }
        let is_reset = commit_head(event.payload()).is_ok_and(|head| head.reset);
        if is_reset && self.newest_reset.is_none_or(|reset| version > reset) {
            self.newest_reset = Some(version);
            self.commits.retain(|_, kept| kept.version() >= version);
        }
        self.commits
            .entry(event.id)
            .or_insert_with(|| event.clone());
    }
}

/// Folds commit payloads in journal order, starting from an empty model at
/// `seed_revision`. Seeding with a reset's `expected_revision` gives the same
/// state as folding from 0, because a reset clears everything a fold carries
/// except the revision.
pub fn fold_journal<'a>(
    seed_revision: u64,
    payloads: impl IntoIterator<Item = &'a Value>,
) -> Result<ReadModel> {
    let mut model = ReadModel {
        revision: seed_revision,
        ..ReadModel::default()
    };
    for payload in payloads {
        let commit: ModelCommit = serde_json::from_value(payload.clone())?;
        if commit.expected_revision != model.revision {
            return Err(AllSourceError::StorageError(
                "read model journal is incomplete".into(),
            ));
        }
        model.apply(&commit, model.revision + 1)?;
    }
    Ok(model)
}

#[derive(Debug, Serialize)]
pub struct ModelPage {
    pub revision: u64,
    pub content_revision: u64,
    pub checkpoint: Option<FeedCursor>,
    pub ready: bool,
    pub unchanged: bool,
    pub keys: usize,
    pub row_count: usize,
    pub rows: BTreeMap<String, Value>,
    pub next: Option<String>,
}

fn model_entity(tenant: &str, name: &str) -> Result<String> {
    TenantId::new(tenant.into())?;
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AllSourceError::InvalidInput(
            "read model name must contain 1..64 ASCII letters, digits, - or _".into(),
        ));
    }
    // Core's OCC marks use entity IDs; tenant identity must participate.
    let mut identity = Sha256::new();
    identity.update(tenant.as_bytes());
    identity.update([0]);
    identity.update(name.as_bytes());
    Ok(format!("read-model:{:x}", identity.finalize()))
}

fn evict_model(models: &mut HashMap<String, ReadModel>, keep: &str) {
    let victim = models
        .iter()
        .filter(|(key, _)| key.as_str() != keep)
        .min_by_key(|(_, model)| model.accessed)
        .map(|(key, _)| key.clone());
    if let Some(key) = victim {
        models.remove(&key);
    }
}

fn bound_cache(models: &mut HashMap<String, ReadModel>, keep: &str) {
    while models.len() > 1
        && (models.len() > 32
            || models.values().map(|model| model.bytes).sum::<usize>() > 64 * 1024 * 1024)
    {
        evict_model(models, keep);
    }
}

fn model_bytes(models: &HashMap<String, ReadModel>) -> u64 {
    models.values().map(|model| model.bytes as u64).sum()
}

pub(super) fn cached_bytes(models: &HashMap<String, ReadModel>) -> u64 {
    model_bytes(models)
}

/// Drop the cached model stored under `entity`, whatever its name.
pub(super) fn forget_cached_entity(
    models: &mut HashMap<String, ReadModel>,
    tenant: &str,
    entity: &str,
) {
    models.retain(|key, _| {
        key.strip_prefix(tenant)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_none_or(|name| model_entity(tenant, name).ok().as_deref() != Some(entity))
    });
}

impl ReadModel {
    fn apply(&mut self, commit: &ModelCommit, revision: u64) -> Result<()> {
        if commit.prune {
            return self.prune(commit, revision);
        }
        if commit.reset {
            self.rows.clear();
            self.versions.clear();
            self.bytes = 0;
            self.reset_revision = revision;
        }
        for (key, value) in &commit.changes {
            if !self.versions.contains_key(key) {
                self.bytes += key.len() + 128;
            }
            self.versions.insert(key.clone(), revision);
            if key.len() > 512 {
                return Err(AllSourceError::InvalidInput(
                    "read model key exceeds 512 bytes".into(),
                ));
            }
            if let Some(old) = self.rows.remove(key) {
                self.bytes -= key.len() + serde_json::to_vec(&old)?.len();
            }
            if let Some(value) = value {
                let size = serde_json::to_vec(value)?.len();
                if size + key.len() > MAX_PAGE_BYTES - 4096 {
                    return Err(AllSourceError::InvalidInput(
                        "read model row exceeds bounded page".into(),
                    ));
                }
                self.bytes += key.len() + size;
                self.rows.insert(key.clone(), value.clone());
            }
        }
        if self.bytes > MAX_MODEL_BYTES || self.versions.len() > 100_000 {
            return Err(AllSourceError::InvalidInput(
                "read model exceeds 32 MiB or 100000 keys; shard model".into(),
            ));
        }
        self.revision = revision;
        self.checkpoint = Some(commit.checkpoint);
        self.ready = commit.ready;
        self.accessed = Some(std::time::Instant::now());
        Ok(())
    }

    /// The revision at which each row was last written.
    pub fn versions(&self) -> &BTreeMap<String, u64> {
        &self.versions
    }

    /// Every field a fold produces, so a field added to `ReadModel` fails to
    /// compile here until it is either compared or named as excluded.
    pub fn same_fold_state(&self, other: &ReadModel) -> bool {
        let ReadModel {
            revision,
            checkpoint,
            ready,
            rows,
            bytes,
            versions,
            reset_revision,
            accessed: _,
        } = self;
        *revision == other.revision
            && *checkpoint == other.checkpoint
            && *ready == other.ready
            && *rows == other.rows
            && *bytes == other.bytes
            && *versions == other.versions
            && *reset_revision == other.reset_revision
    }

    fn meta(&self) -> ModelMeta {
        ModelMeta {
            revision: self.revision,
            checkpoint: self.checkpoint,
            ready: self.ready,
            reset_revision: self.reset_revision,
            keys: self.versions.len(),
            rows: self.rows.len(),
        }
    }

    fn content_revision(&self, prefix: &str) -> u64 {
        self.versions
            .range(prefix.to_string()..)
            .take_while(|(key, _)| key.starts_with(prefix))
            .map(|(_, revision)| *revision)
            .max()
            .unwrap_or(0)
            .max(self.reset_revision)
    }

    /// The commit's checkpoint and ready flag are ignored: a prune folds nothing.
    fn prune(&mut self, commit: &ModelCommit, revision: u64) -> Result<()> {
        if commit.reset || !commit.changes.is_empty() {
            return Err(AllSourceError::InvalidInput(
                "a prune commit carries no changes and no reset".into(),
            ));
        }
        let rows = &self.rows;
        let mut dropped = 0;
        self.versions.retain(|key, _| {
            let keep = rows.contains_key(key);
            if !keep {
                dropped += key.len() + 128;
            }
            keep
        });
        self.bytes -= dropped;
        self.reset_revision = revision;
        self.revision = revision;
        self.accessed = Some(std::time::Instant::now());
        Ok(())
    }
}

fn check_bounds(limit: usize, prefix: &str, after: Option<&str>) -> Result<()> {
    if !(1..=500).contains(&limit) || prefix.len() > 512 || after.is_some_and(|s| s.len() > 512) {
        return Err(AllSourceError::InvalidInput(
            "bounded read requires limit 1..500 and keys <=512 bytes".into(),
        ));
    }
    Ok(())
}

fn row_bytes(key: &str, state: Option<&Value>) -> Result<usize> {
    Ok(serde_json::to_vec(key)?.len()
        + state.map_or(Ok(4), |state| {
            serde_json::to_vec(state).map(|bytes| bytes.len())
        })?
        + 32)
}

impl EventStore {
    /// The model's journal from its newest reset, or whole when it has none.
    /// The journal is one entity, so only that entity's archived rows are
    /// decoded; the rest of the tenant's history never counts against the
    /// strict budget. Commits below the newest reset seen so far are dropped
    /// as they are read, since a reset clears everything before it.
    ///
    /// Reads storage's queued and in-flight commits, then `resident_commits`,
    /// then the archive. A commit only moves batch → in-flight → renamed file,
    /// and leaves a replica's WAL tail only after its file is renamed, so one
    /// missing from an earlier read is in a file the archive listing sees.
    pub(super) fn read_model_journal(&self, tenant: &str, entity: &str) -> Result<Vec<Event>> {
        let mut budget = ArchiveReadBudget::new(self.strict_archive_limits.clone());
        let mut journal = JournalFromNewestReset::default();
        if let Some(storage) = &self.storage {
            for event in storage.read().pending_for_entity(tenant, entity) {
                journal.add(&event);
            }
        }
        for event in self.resident_commits.lock().journal(tenant, entity) {
            journal.add(&event);
        }
        #[cfg(test)]
        self.test_hook(|hooks| &mut hooks.restore_after_resident_read);
        if let Some(storage) = &self.storage {
            storage
                .read()
                .visit_retained_entity(tenant, entity, &mut budget, |event, work| {
                    work.check()?;
                    if event.event_type_str() == MODEL_EVENT {
                        journal.add(event);
                    }
                    Ok(())
                })?;
        }
        let mut commits: Vec<_> = journal.commits.into_values().collect();
        // Id breaks version ties so the replay order is reproducible.
        commits.sort_by_key(|event| (event.version(), event.id));
        Ok(commits)
    }

    /// The model stored under `entity`, restored from the archive and the
    /// resident set by the same path a cache miss takes, without caching it.
    /// For operators and tools that hold entity ids rather than model names.
    pub fn restore_read_model_entity(&self, tenant: &str, entity: &str) -> Result<ReadModel> {
        let resolved = self.resolve_model_version(tenant, entity)?;
        self.restore_read_model(tenant, entity, resolved)
    }

    /// Resolve the entity's version from the archive before `read_models` is
    /// taken, so that I/O never runs under it. `false` when the version index
    /// could not finish, in which case a restore skips its tail check.
    fn resolve_model_version(&self, tenant: &str, entity: &str) -> Result<bool> {
        match self.ensure_version_for_entity(tenant, entity, None) {
            Ok(()) => Ok(true),
            Err(AllSourceError::ArchiveIndexIncomplete { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// `VERIFY(restore_complete)`: a journal that folds short of the entity's
    /// version is missing commits and is never cached.
    pub(super) fn restore_read_model(
        &self,
        tenant: &str,
        entity: &str,
        resolved: bool,
    ) -> Result<ReadModel> {
        let model = self.fold_read_model(tenant, entity)?;
        if !resolved {
            #[cfg(feature = "server")]
            self.metrics()
                .read_model_restore()
                .tail_check_skipped_total
                .inc();
            return Ok(model);
        }
        let version = self.get_entity_version(tenant, entity);
        if model.revision < version {
            #[cfg(feature = "server")]
            self.metrics().read_model_restore().refused_total.inc();
            tracing::warn!(
                tenant,
                entity,
                revision = model.revision,
                version,
                "read model restore refused: journal ends below the entity version"
            );
            return Err(AllSourceError::StorageError(
                "read model journal is incomplete".into(),
            ));
        }
        Ok(model)
    }

    /// Make `key` cached and current. `VERIFY(cache_current)`: a cached model
    /// behind its entity version (a commit applied outside `commit_model`, or
    /// one a replica observed) is dropped and restored. An unobserved entity
    /// reads version 0, so it never drops a model.
    fn load_model(
        &self,
        models: &mut HashMap<String, ReadModel>,
        tenant: &str,
        entity: &str,
        key: &str,
        resolved: bool,
    ) -> Result<()> {
        #[cfg(test)]
        self.test_hook(|hooks| &mut hooks.restore_after_lock);
        if models
            .get(key)
            .is_some_and(|model| model.revision < self.get_entity_version(tenant, entity))
        {
            models.remove(key);
        }
        if !models.contains_key(key) {
            if models.len() >= 32 {
                evict_model(models, key);
            }
            models.insert(
                key.to_owned(),
                self.restore_read_model(tenant, entity, resolved)?,
            );
            bound_cache(models, key);
            self.read_models_charge.set_to(model_bytes(models));
        }
        Ok(())
    }

    fn fold_read_model(&self, tenant: &str, entity: &str) -> Result<ReadModel> {
        let commits = self.read_model_journal(tenant, entity)?;
        let heads: Vec<_> = commits
            .iter()
            .map(|event| commit_head(event.payload()))
            .collect();
        // The fold starts at the newest reset in journal order. Commits ahead of
        // it share its version (the journal holds nothing below it) and a fold
        // from 0 would apply them before the reset clears them, so they are
        // skipped; one that does not decode still refuses, as the fold would.
        let Some(start) = heads
            .iter()
            .rposition(|head| head.as_ref().is_ok_and(|head| head.reset))
        else {
            return fold_journal(0, commits.iter().map(Event::payload));
        };
        if let Some(Err(error)) = heads[..start].iter().find(|head| head.is_err()) {
            return Err(AllSourceError::StorageError(format!(
                "read model journal has an undecodable commit at its newest reset: {error}"
            )));
        }
        let seed = heads[start]
            .as_ref()
            .map_or(0, |head| head.expected_revision);
        fold_journal(seed, commits[start..].iter().map(Event::payload))
    }

    pub fn commit_read_model(&self, tenant: &str, name: &str, commit: ModelCommit) -> Result<u64> {
        Ok(self.commit_model(tenant, name, commit, true)?.revision)
    }

    /// [`Self::commit_read_model`], answering the committed model's meta.
    pub fn commit_read_model_meta(
        &self,
        tenant: &str,
        name: &str,
        commit: ModelCommit,
    ) -> Result<ModelMeta> {
        self.commit_model(tenant, name, commit, true)
    }

    /// For models Core writes itself (view definitions and their index). Their
    /// checkpoint records when they were written, not how far a fold has read,
    /// so it is neither bound to the current feed epoch nor required to advance.
    pub(super) fn commit_core_read_model(
        &self,
        tenant: &str,
        name: &str,
        commit: ModelCommit,
    ) -> Result<u64> {
        Ok(self.commit_model(tenant, name, commit, false)?.revision)
    }

    fn commit_model(
        &self,
        tenant: &str,
        name: &str,
        commit: ModelCommit,
        fold_checkpoint: bool,
    ) -> Result<ModelMeta> {
        self.ensure_writable()?;
        // A prune keeps the model's checkpoint, so the one it carries is not checked.
        let fold_checkpoint = fold_checkpoint && !commit.prune;
        if serde_json::to_vec(&commit)?.len() > 240 * 1024 || commit.changes.len() > 500 {
            return Err(AllSourceError::InvalidInput(
                "read model commit exceeds 500 changes or 240 KiB".into(),
            ));
        }
        let entity = model_entity(tenant, name)?;
        if fold_checkpoint {
            let head = self.tenant_feed(tenant, None, 0)?.head;
            if commit.checkpoint.epoch != head.epoch || commit.checkpoint.position > head.position {
                return Err(AllSourceError::InvalidInput(
                    "read model checkpoint is outside current feed generation".into(),
                ));
            }
        }
        let key = format!("{tenant}/{name}");
        let resolved = self.resolve_model_version(tenant, &entity)?;
        let mut models = self.read_models.lock();
        self.load_model(&mut models, tenant, &entity, &key, resolved)?;
        let model = models.get(&key).expect("inserted read model");
        if model.revision != commit.expected_revision {
            return Err(AllSourceError::VersionConflict {
                expected: commit.expected_revision,
                current: model.revision,
            });
        }
        if fold_checkpoint
            && !commit.reset
            && model.checkpoint.is_some_and(|old| {
                old.epoch != commit.checkpoint.epoch || old.position > commit.checkpoint.position
            })
        {
            return Err(AllSourceError::InvalidInput(
                "read model checkpoint cannot regress; rebuild with reset".into(),
            ));
        }
        let mut next = model.clone();
        let revision = model.revision + 1;
        next.apply(&commit, revision)?;
        let event = Event::new(
            EventType::new(MODEL_EVENT.into())?,
            EntityId::new(entity)?,
            TenantId::new(tenant.into())?,
            serde_json::to_value(commit)?,
        );
        let version = match self.ingest_internal_commit(&event, model.revision) {
            Ok(version) => version,
            Err(error) => {
                // A commit already in the WAL and the batch puts the entity
                // ahead of this cached model; the next access restores it.
                if matches!(error, CommitError::AfterWal(_)) {
                    models.remove(&key);
                    self.read_models_charge.set_to(model_bytes(&models));
                }
                return Err(error.into());
            }
        };
        let meta = next.meta();
        self.record_view_rows(tenant, name, meta.rows);
        // `VERIFY(commit_cached)`: the commit is durable either way, but a
        // fold that disagrees with the entity version is not cached.
        if next.revision == version {
            models.insert(key, next);
        } else {
            tracing::warn!(
                tenant,
                name,
                revision = next.revision,
                version,
                "read model fold disagrees with its entity version; not cached"
            );
            models.remove(&key);
        }
        bound_cache(&mut models, &format!("{tenant}/{name}"));
        self.read_models_charge.set_to(model_bytes(&models));
        drop(models);
        if let Some(sender) = WATCHERS.get(&watch_key(self, tenant, name)) {
            sender.send_replace(revision);
        }
        Ok(meta)
    }

    /// Subscribe before reading, so a commit landing between the read and the
    /// wait still wakes the waiter.
    pub fn read_model_watch(&self, tenant: &str, name: &str) -> ModelWatch {
        let key = watch_key(self, tenant, name);
        let receiver = WATCHERS
            .entry(key.clone())
            .or_insert_with(|| watch::channel(0).0)
            .subscribe();
        ModelWatch { key, receiver }
    }

    fn with_model<R>(
        &self,
        tenant: &str,
        name: &str,
        read: impl FnOnce(&ReadModel) -> Result<R>,
    ) -> Result<R> {
        let entity = model_entity(tenant, name)?;
        let key = format!("{tenant}/{name}");
        let resolved = self.resolve_model_version(tenant, &entity)?;
        let mut models = self.read_models.lock();
        self.load_model(&mut models, tenant, &entity, &key, resolved)?;
        let model = models.get_mut(&key).expect("inserted read model");
        model.accessed = Some(std::time::Instant::now());
        self.record_view_rows(tenant, name, model.rows.len());
        read(model)
    }

    /// Workers poll their view, so after a restart a live queue's backlog
    /// reappears within one poll, not only on its next commit.
    #[cfg_attr(not(feature = "server"), allow(unused_variables))]
    fn record_view_rows(&self, tenant: &str, name: &str, rows: usize) {
        #[cfg(feature = "server")]
        if let Some(view) = name.strip_prefix(super::view::VIEW_MODEL_PREFIX) {
            self.metrics.views().record_rows(tenant, view, rows);
        }
    }

    pub fn read_model_meta(&self, tenant: &str, name: &str) -> Result<ModelMeta> {
        self.with_model(tenant, name, |model| Ok(model.meta()))
    }

    /// One row and the revision that last wrote it.
    pub fn read_model_row(
        &self,
        tenant: &str,
        name: &str,
        key: &str,
    ) -> Result<(ModelMeta, Option<(Value, u64)>)> {
        if key.len() > 512 {
            return Err(AllSourceError::InvalidInput(
                "read model key exceeds 512 bytes".into(),
            ));
        }
        self.with_model(tenant, name, |model| {
            let row = model.rows.get(key).map(|state| {
                let version = model.versions.get(key).copied().unwrap_or(model.revision);
                (state.clone(), version)
            });
            Ok((model.meta(), row))
        })
    }

    /// Like [`Self::read_model_page`], with each row's version.
    pub fn read_model_rows(
        &self,
        tenant: &str,
        name: &str,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<RowsPage> {
        check_bounds(limit, prefix, after)?;
        self.with_model(tenant, name, |model| {
            let mut page = RowsPage {
                meta: model.meta(),
                content_revision: model.content_revision(prefix),
                rows: Vec::new(),
                next: None,
            };
            let mut bytes = 4096;
            for (key, value) in model.rows.range(prefix.to_string()..) {
                if !key.starts_with(prefix) {
                    break;
                }
                if after.is_some_and(|after| key.as_str() <= after) {
                    continue;
                }
                let size = row_bytes(key, Some(value))?;
                if page.rows.len() == limit || bytes + size > MAX_PAGE_BYTES {
                    page.next = page.rows.last().map(|row| row.key.clone());
                    break;
                }
                bytes += size;
                page.rows.push(ModelRow {
                    key: key.clone(),
                    state: Some(value.clone()),
                    version: model.versions.get(key).copied().unwrap_or(model.revision),
                });
            }
            Ok(page)
        })
    }

    /// Rows written after revision `after`, ordered by version then key.
    /// Deleted rows keep their version and come back with `state: None`.
    /// One commit is never split across pages, so a page may exceed `limit`
    /// or the page size by the rows of a single commit (at most 500 rows and
    /// 240 KiB).
    pub fn read_model_changes(
        &self,
        tenant: &str,
        name: &str,
        after: u64,
        limit: usize,
    ) -> Result<ModelChanges> {
        check_bounds(limit, "", None)?;
        self.with_model(tenant, name, |model| {
            if after < model.reset_revision {
                return Ok(ModelChanges::Reset {
                    reset_revision: model.reset_revision,
                });
            }
            let mut changed: Vec<(u64, &str)> = model
                .versions
                .iter()
                .filter(|(_, version)| **version > after)
                .map(|(key, version)| (*version, key.as_str()))
                .collect();
            changed.sort_unstable();
            let mut changes = Vec::new();
            let mut bytes = 4096;
            let mut caught_up = true;
            let mut start = 0;
            while start < changed.len() {
                let version = changed[start].0;
                let end = changed[start..]
                    .iter()
                    .position(|(other, _)| *other != version)
                    .map_or(changed.len(), |offset| start + offset);
                let mut group = Vec::with_capacity(end - start);
                let mut group_bytes = 0;
                for (_, key) in &changed[start..end] {
                    let state = model.rows.get(*key).cloned();
                    group_bytes += row_bytes(key, state.as_ref())?;
                    group.push(ModelRow {
                        key: (*key).to_owned(),
                        state,
                        version,
                    });
                }
                if !changes.is_empty()
                    && (changes.len() + group.len() > limit || bytes + group_bytes > MAX_PAGE_BYTES)
                {
                    caught_up = false;
                    break;
                }
                bytes += group_bytes;
                changes.extend(group);
                start = end;
            }
            let revision = if caught_up {
                model.revision
            } else {
                changes.last().map_or(after, |row: &ModelRow| row.version)
            };
            Ok(ModelChanges::Page(ChangesPage {
                meta: model.meta(),
                changes,
                revision,
                caught_up,
            }))
        })
    }

    pub fn read_model_page(
        &self,
        tenant: &str,
        name: &str,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
        revision: Option<u64>,
    ) -> Result<ModelPage> {
        check_bounds(limit, prefix, after)?;
        self.with_model(tenant, name, |model| {
            Self::model_page(model, prefix, after, limit, revision)
        })
    }

    fn model_page(
        model: &ReadModel,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
        revision: Option<u64>,
    ) -> Result<ModelPage> {
        let content_revision = model.content_revision(prefix);
        let unchanged = revision == Some(content_revision);
        let mut page = ModelPage {
            revision: model.revision,
            content_revision,
            checkpoint: model.checkpoint,
            ready: model.ready,
            unchanged,
            keys: model.versions.len(),
            row_count: model.rows.len(),
            rows: BTreeMap::new(),
            next: None,
        };
        if unchanged {
            return Ok(page);
        }
        let mut bytes = 4096;
        for (key, value) in model.rows.range(prefix.to_string()..) {
            if !key.starts_with(prefix) {
                break;
            }
            if after.is_some_and(|after| key.as_str() <= after) {
                continue;
            }
            let size = serde_json::to_vec(key)?.len() + serde_json::to_vec(value)?.len() + 8;
            if page.rows.len() == limit || bytes + size > MAX_PAGE_BYTES {
                page.next = page.rows.keys().next_back().cloned();
                break;
            }
            bytes += size;
            page.rows.insert(key.clone(), value.clone());
        }
        Ok(page)
    }
}

#[cfg(test)]
#[path = "store_read_model_tests.rs"]
mod tests;
