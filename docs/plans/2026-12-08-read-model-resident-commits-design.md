# Read-model commits out of Core's resident set: design

Date: 2026-12-08. Brief: [2026-12-08-read-model-resident-commits-brief.md](2026-12-08-read-model-resident-commits-brief.md).
Epic `t-ec833f`. Version 7. Versions 1–3 were drafted inside the
[read-model retention design](2026-12-05-read-model-retention-design.md) and split out as the
[draft](2026-12-05-read-model-resident-commits-design-draft.md); versions 4 and 5 are this file at `9c8d9966` and
`9849fa84`, version 6 at `22a39d9f`. The draft's
Phase B (trim) shipped in #455 under the retention design and is not part of this design. Review history is at the
end. Measurement: [2026-12-08-resident-commits-prod-measurement.json](../reports/data/2026-12-08-resident-commits-prod-measurement.json).

## Decision

Read-model commits (`allsource.read_model.committed`, `MODEL_EVENT`) never enter the resident event set
(`events` and its id, entity and type indexes) on any store, and no event-level read returns them, so every
event-level reader gives the same answer on a writer, a replica and a storage-less store. A commit is placed by
one function that writes it where the store keeps durable data and notifies only on the paths that notify
today. On a writable store with Parquet storage no memory holds a commit beyond the storage batch, an in-flight
flush and the bounded broadcast ring. A store whose archive cannot serve a restore keeps commits in
`resident_commits`, keyed by tenant, model entity and event id, charged to its own ledger owner. Restore reads
storage's batch and in-flight flushes, then the archive, then `resident_commits`, and refuses to cache a model
short of its entity version; a cached model behind its entity version is dropped and restored. Public ingest
paths and peer sync refuse commits. The checkpoint retires a WAL segment only when no batch or in-flight flush
still holds an event appended before the seal. Read-model and view endpoints do not change; event-level reads
stop returning commits; live subscribers and webhooks keep receiving them.

## Context

All paths are under `apps/core/src/` at `origin/main` on 2026-12-08.

- **Commit write.** `commit_model` (`store_read_model.rs:497-566`) holds the process-wide `read_models` mutex
  from the cache lookup through the cache insert, restores a missing model under it (`:521-529`), folds the
  commit into a clone, calls `ingest_with_expected_version(&event, Some(model.revision))` (`:556`) and inserts the
  folded model (`:558`). An error at `:556` returns before the insert, leaving the cached model behind the entity
  version. `with_model` (`:579-599`) restores a missing model under the same mutex and returns a cached one
  without comparing it to the entity version.
- **Ingest paths.** `ingest_with_expected_version_cancellable` (`store.rs:816-880`) runs `ensure_writable` and
  `validate_event` (`:823-827`), takes `cache_residency_gate` (read) and `durability_gate` (read), appends to the
  WAL inside the `entity_versions` entry lock and releases the entry (`:847-873`), then calls `ingest_post_wal`
  (`:885-969`) with both gates still held. `ingest_post_wal` takes `events.write()`, indexes, projects, runs
  pipelines, appends to storage, pushes into `events`, charges `events_resident`, broadcasts, dispatches
  webhooks, updates the geo index and schema evolution, metrics (including
  `storage_events_total.set(events.len())`, `:956`) and `total_ingested`. `ingest` (`:973-1116`) and
  `ingest_batch` (`:1125-1210`) repeat the sequence under the same gates; `ingest_batch` broadcasts only to the
  store ring and dispatches no webhooks. `ingest_replicated` (`:1219-1298`) takes `cache_residency_gate` (read)
  first (`:1223`) but not `durability_gate`, indexes, projects, adopts the leader's version, appends to storage
  only when not `read_only` (`:1258-1262`), pushes, broadcasts, counts metrics, and dispatches no webhooks.
- **Who writes commits.** HTTP ingest handlers call `protect_ingest` (`web/api.rs:259,372,414,466,2397`), which
  refuses `MODEL_EVENT` and `read-model:` entities (`web/read_model_api.rs:29`). RESP `XADD` calls `store.ingest`
  without it (`infrastructure/resp/commands.rs:166`). Archive work calls
  `ingest_with_expected_version(_cancellable)` behind `protect_ingest` (`web/archive_work.rs:64,68`). Fork merge
  calls `store.ingest` per fork event (`application/use_cases/manage_fork.rs:281`). Embedded peer sync reads
  `self_store.query(...)`, accepts each event in the peer's resolver, then calls `store.ingest`
  (`embedded/core.rs:407-421,457,471`); the server sync endpoint refuses commits and `read-model:` entities, and
  `apps/core/tests/shared_read_model_sync.rs:15-46` pins it. Test fixtures ingest commits directly:
  `infrastructure/persistence/storage_trim_tests.rs:54-60`, `store_feed_trim_tests.rs:36`,
  `store_tie_break_tests.rs:17`.
- **Restore.** `read_model_journal` (`store_read_model.rs:406-435`) holds `cache_residency_gate` (read), visits the
  tenant's archive for the entity under `storage.read()` (`visit_retained_entity`; file list fixed when the visit
  starts, `storage_retained_entity.rs:90`; a file that vanishes before it is opened fails the visit, `:101`), then
  scans resident `events`, keeping commits from the newest reset seen. `restore_read_model` (`:444-469`) folds from
  the newest reset and checks per-commit continuity, not the last revision. The cache holds at most 32 models and
  64 MiB (`:251-258`).
- **Flush.** `current_batches` is one `Mutex<HashMap<tenant, Vec<Event>>>` (`storage.rs:222`). `append_event`
  pushes under it and, at `batch_size`, calls `flush_tenant` (`:336-352`). `flush_tenant` takes the batch with
  `mem::take`, releases the mutex, writes, and on failure re-queues the batch ahead of newer events (`:478-502`).
  The timeout flush and `flush()` call `flush_tenant` per tenant and `flush()` returns `Ok` when every batch is
  empty (`:412-452`). Every caller holds only `storage.read()`. Pending bytes are charged to `storage.pending`
  (`:284,338`).
- **Checkpoint.** `checkpoint()` seals the WAL under `durability_gate` (write), calls `flush_storage`, syncs the
  feed log, and removes sealed segments (`store.rs:1726-1757`). Every event appended to a sealed segment through
  `ingest*` reached its tenant batch before the seal, since those paths hold `durability_gate` (read) through the
  storage append. A size flush that starts after the seal can take those events; if it then fails after
  `remove_sealed`, they are in memory only.
- **Boot recovery.** WAL events are indexed, projected, version-marked and pushed into `events`; on a writable
  store with storage the last `wal_new` entries of `events` are appended to storage (`store.rs:714-724`), flushed,
  the feed log synced, and the WAL truncated only if `buffered == wal_new` (`:621-756`). Recovery neither
  broadcasts nor dispatches webhooks.
- **Hydration and refresh.** Hydration decodes through `load_events_for_tenant` (`storage.rs:1326`) and splices
  with `append_loaded_event` (`store.rs:2466-2503`), which takes `events.write()`, dedupes by `index.get_by_id`,
  projects, observes the version and charges `tenant_loader` and `total_ingested`. A read-only store's
  `refresh_from_disk` (`store_refresh.rs:59-126`; a no-op on a writable store) lists and loads unseen Parquet
  files through `load_events_from_file_path` (`storage.rs:1106`), then re-reads the whole WAL when a segment
  stamp changed, then calls `append_loaded_event` for each event under `cache_residency_gate`. It never touches
  `read_models`.
- **Event-level reads that bypass `events`.** `query` delegates to `query_window` (`store.rs:2599-2600`);
  `query_window_scoped_ordered` (`:2666`) may call `query_window_from_archive` (`:2843-2881`), which loads an
  entity through `load_entity_events_for_tenant` (`storage.rs:1022`) with no type filter; callers are
  `web/api.rs:713`, `resp/commands.rs:337`, `embedded/core.rs:539`. Strict archive reads (`store_strict_read.rs`)
  and prefix reads (`store_prefix_read.rs`) visit the archive. Certified history refuses a read-model journal
  (`storage_retained_entity.rs:91-97`), pinned by `apps/core/tests/event_history.rs:389`. `get_event_by_id`
  (`store.rs:2555-2562`) reads only the index and `events`.
- **Per-event side effects beyond `events`.** Projections (`projections.process_event`, `store.rs:905,645,2488`)
  count events and write projection checkpoints at thresholds (`infrastructure/projections/projection.rs:415-464`);
  pipelines update per-pipeline stats (`pipeline.rs:265-305`); the geo index and schema evolution
  (`schema_evolution.rs:295-313`, visible at `GET /api/v1/schemas`) record every ingested event; durable consumer
  cursors are positions in `events` (`application/services/consumer.rs:26-29`).
- **Feed.** The tenant feed already skips commits (`store_feed.rs:263,451,563`).
- **Event search.** `EventSearch` subscribes to the store broadcast (ring capacity `STORE_RING_CAPACITY` = 1024,
  `store.rs:44`), counts every drained event toward `expected_total`, rescans on `Lagged`, and indexes every
  event; nothing filters `MODEL_EVENT` (`infrastructure/search/event_search.rs:155,188-229`).
- **Tooling.** `tooling/allsource-inspect/src/main.rs:329-340` (`cmd_read_models`) counts commits through
  `EmbeddedCore::query` with `event_type(MODEL_EVENT)`; `:321-327` measures all events.
- **Versions.** `ensure_version_for_entity` (`store.rs:1927-1964`) returns at once when the tenant or entity is
  resolved, else resolves from the version manifest under `version_index_limits` and may return
  `ArchiveIndexIncomplete`.
- **Memory ledger.** `allsource_core_ledger_owner_bytes{owner}` (`observability/metrics.rs:38-43`) reports each
  owner of `memory::ledger::Owner` (`infrastructure/memory/ledger.rs:15-42`); `rows_decoded_total` counts decoded
  archive rows (`ledger.rs:159-163`).
- **Locks.** `RwLock` here is `parking_lot`, which blocks new readers while a writer waits (`store.rs:40,262`).
  `try_evict_tenant` takes `cache_residency_gate` (write) and returns false on a store without storage
  (`store.rs:2323-2328`).

Production on 2026-12-08: the first hydration after the trim pass settled 19,833 entries and 1.98 GB of
`events.resident` below the level two earlier restarts that day returned to (100 KB per commit; compared stage for
stage in the measurement file, 22 minutes after that restart). About 10,500 commits, 0.79–1.05 GB, remain resident
and about 3,664 a week are added.

## Design

### Terms

- **Commit:** an event of type `MODEL_EVENT`. **Model entity:** `read-model:<sha256(tenant, name)>`.
  **Reserved event:** a commit or any event whose entity starts with `read-model:`.
- A store has two independent properties: **writable** or **read-only** (`read_only`), and **with storage** or
  **without storage** (`storage.is_some()`). **Archive-backed** means writable with storage. Refresh runs only on
  read-only stores (`store_refresh.rs:59-63`).
- **`resident_commits`:** per store, `Mutex<ResidentCommits>` with two maps, each
  `HashMap<tenant, HashMap<entity, BTreeMap<(version, id), Arc<Event>>>>`:
  - `wal_tail`: on a read-only store with storage, the commits in the WAL as the last refresh read it. Replaced
    as a whole on every WAL re-read.
  - `placed`: commits placed on a store that is not archive-backed by `Primary`, `Replicated` or `Recovery`
    (C1). Insert-if-absent by `(version, id)`; only a new insert charges. Never released: it is the only copy.
  Both are charged to a new ledger owner `read_model_commits`. Neither is touched by tenant eviction.
- **Placement:** writing a commit where the store keeps it. **Notification:** `events_ingested_total`,
  `events_ingested_by_type`, the store-ring and WebSocket broadcast, and webhook dispatch.
- **Append sequence:** a store-wide `u64` counter in `ParquetStorage`, taken under the batch mutex for every event
  `append_event` and `batch_write` queue. Batches and in-flight entries hold `(seq, Event)`.

### C1. One placement function, three notification modes

All four ingest functions and boot recovery send a commit to
`place_commit(&self, event: &Event, mode: PlaceMode) -> Result<()>` before taking any lock
the function takes for other events. `place_commit` never takes `events`, `cache_residency_gate`, the projection,
pipeline, geo or schema-evolution structures, and never bumps `total_ingested` or `storage_events_total`.

| Mode | Caller | Placement | Notification |
|---|---|---|---|
| `Primary` | `ingest_internal_commit` | storage batch if archive-backed, else `placed` | `events_ingested_total`, `events_ingested_by_type`, `broadcast_ingested`, `dispatch_webhooks` |
| `Replicated` | `ingest_replicated` | storage batch if writable with storage (today's rule, `store.rs:1258-1262`), else `placed` | `events_ingested_total`, `events_ingested_by_type`, `broadcast_ingested`; no webhooks |
| `Recovery` | boot WAL recovery | none if archive-backed (the buffering loop of C5 is the only storage append), else `placed` | none |

The WAL append and the version bump before placement are unchanged on every path. In `ingest_replicated` the
commit branch runs first, before `cache_residency_gate` (`store.rs:1223`); see C3.

### C2. Only `commit_model` writes commits

`ingest`, `ingest_batch` and `ingest_with_expected_version_cancellable` (and so `ingest_with_expected_version`)
refuse a reserved event with `InvalidInput`, after `ensure_writable` and before any lock. A batch with one such
event writes nothing. Callers whose behaviour changes: RESP `XADD`, fork merge (a fork that holds a
reserved event fails to merge with `InvalidInput`, as intended), and the three test fixtures in Context, which move to `commit_read_model`.

`ingest_internal_commit(event, expected_version) -> Result<u64, CommitError>`, `pub(super)` in `store.rs`, is
the one path that skips the refusal; `commit_model` is its only caller. It runs `ensure_writable` and
`validate_event`, then takes `durability_gate` (read) and the `entity_versions` entry with the WAL append exactly
as `ingest_with_expected_version_cancellable` does, without `cache_residency_gate`, then calls
`place_commit(event, Primary)` while still holding `durability_gate` (read). Any error from `place_commit` is
returned as `CommitError::AfterWal`; any error before the WAL append as `CommitError::BeforeWal`.

```rust
pub(crate) enum CommitError {
    BeforeWal(AllSourceError),
    AfterWal(AllSourceError),
}
impl From<CommitError> for AllSourceError { /* either variant's inner error */ }
```

Embedded peer sync checks the reserved predicate before `peer_resolver.accept` (`embedded/core.rs:457`) and
skips a reserved event, counting it in the sync report, so it never accepts one and never aborts mid-batch. Its
source `query` returns no commit (C7), so the check catches only `read-model:` events written before deploy.
Replicating models between peers is not part of this design.

`ingest_replicated` keeps accepting commits: its source is the leader's WAL.

### C3. Cache coherence

- **Writer.** `commit_model` holds the `read_models` mutex across restore, check, ingest and cache insert. After
  `ingest_internal_commit` returns `Ok(version)`, it inserts the folded model only if its `revision == version`
  (`VERIFY(commit_cached)`); otherwise it removes the entry. On `CommitError::AfterWal` it removes the model's
  entry before returning the error, so the next access restores from storage, which holds the queued commit.
- **Every cache hit.** `with_model` and `commit_model` compare a cached model's `revision` with
  `get_entity_version(tenant, entity)`; a cached model behind it is removed and restored. This covers a follower
  after a replicated commit, a replica after a commit reached Parquet between two refreshes, and anything else
  that raises an entity version outside `commit_model`.
- **Replicated commit.** `ingest_replicated` handles a commit before `cache_residency_gate`: it takes the
  `read_models` mutex, places the commit, raises the entity version (`observe_entity_version`), removes the
  model's cache entry, and releases the mutex. It never takes `cache_residency_gate` for a commit.
- **Refresh.** See C5; refresh replaces `wal_tail` under the `resident_commits` mutex before it takes
  `cache_residency_gate`, and relies on the hit check for staleness.
- **Unresolved version.** `get_entity_version` returns 0 for an entity no path has observed (`store.rs:1303`),
  so the hit check serves the cached model; it never drops a model on an unresolved version.

### C4. In-flight flushes and the checkpoint

- `flush_tenant` registers the taken batch as `in_flight[tenant][flush_id] = InFlight { min_seq, events }` under
  the batch mutex, in the same critical section as the `mem::take`; `flush_id` comes from a store-wide counter.
  After the write and rename succeed, or after a failed write is re-queued into the batch, it removes its own
  entry under the batch mutex and notifies a condition variable. Overlapping flushes of one tenant hold separate
  entries.
- `pending_for_entity(tenant, entity)` clones, under the batch mutex, that entity's commits from the tenant's
  batch and from every in-flight entry of that tenant, then releases the mutex. It walks only that tenant's
  entries: at most `batch_size` (10,000) plus the in-flight entries' events.
- **`VERIFY(checkpoint_flushed)`.** While holding the seal (`durability_gate` write), `checkpoint()` reads
  `M = append_seq`. Every event `ingest*` appended to a sealed segment has `seq ≤ M`, because those paths hold
  `durability_gate` (read) through the storage append. After its own flush, the checkpoint waits on the condition
  variable until no in-flight entry has `min_seq ≤ M`, bounded by the checkpoint interval
  (`ALLSOURCE_CHECKPOINT_INTERVAL_SECONDS`), holding no other lock. Then, in one critical section of the batch
  mutex, it checks both conditions together: no in-flight entry has `min_seq ≤ M`, and no tenant batch's first
  entry has `seq ≤ M` (batches are append-ordered, so the first entry is the minimum; a failed flush re-queues
  ahead of newer events). If either fails it goes back to the wait (a re-queued batch can be taken again by a
  later size flush), and returns an error keeping the WAL once the deadline passes. Only after the combined check
  passes does it sync the feed log and `remove_sealed`.
- **Why the combined check is final.** Every append after the seal takes `seq > M`. An event with `seq ≤ M` can
  only be in a batch or in an in-flight entry, and moves only batch → in-flight → renamed file, or in-flight →
  batch on failure; an in-flight entry is removed only after its rename or its re-queue. When neither a batch
  nor an in-flight entry holds one, every pre-seal event is in a renamed file and none can come back, so
  `remove_sealed` may run outside the mutex. This holds whether the flush that took a pre-seal event started
  before or after the seal, and however many times it was re-queued.
- The same rule protects ordinary events, which today can lose their WAL copy the same way.
- Events `ingest_replicated` appends without `durability_gate` may take a `seq ≤ M` while belonging to a later
  segment; the check then keeps the WAL one checkpoint longer, never shorter.

### C5. Where each store keeps commits

| Store | `Primary` / `Replicated` | `Recovery` | Hydration | Refresh |
|---|---|---|---|---|
| writable, with storage | storage batch | buffering loop appends | commit rows filtered before decode; versions observed | n/a |
| writable, without storage | `placed` | `placed` | n/a | n/a |
| read-only, with storage | `Replicated` → `placed` | `placed` | as writable | WAL → `wal_tail`; Parquet → versions observed |
| read-only, without storage | `Replicated` → `placed` | `placed` | n/a | WAL → `wal_tail` |

- **Loader filter, residency loaders only.** The existing loaders keep returning every row, because compaction
  rewrites archive files from what `load_events_from_file_path` returns (`compaction.rs:1022`) and must keep
  commits. Two new variants, `load_events_for_tenant_without_commits` (beside
  `load_events_for_tenant_with_integrity`, used by hydration at `store.rs:2128`) and
  `load_events_from_file_path_without_commits` (used by refresh at `store_refresh.rs:85`), drop rows whose
  `event_type` column is `MODEL_EVENT` before decoding payloads and return each dropped row's
  `(entity, version, id)` beside the events. Hydration and refresh observe those versions; no commit payload is
  decoded and `rows_decoded_total` does not count them. Hydration never splices a commit and never charges
  `tenant_loader` or `total_ingested` for one. No other caller changes loader.
- **Boot recovery.** Recovery collects the recovered events into one list. Non-commits take today's path into
  `events`. Commits set their version with the same `mark+1`-or-stamped rule and go to `place_commit(Recovery)`.
  On an archive-backed store the buffering loop iterates the recovered list (commits included) instead of the
  tail of `events`, and is the only storage append for recovered events, so each recovered commit is appended
  once and `buffered == wal_new` counts every recovered event. The truncate condition is unchanged. Recovery runs
  before any flush task starts.
- **Refresh order.** `refresh_from_disk` reads the WAL (when a stamp changed) before it lists Parquet files, so a
  segment the writer retires after the WAL read has its file present for the listing. For the WAL read it
  observes the version of every commit and replaces `wal_tail` as a whole with the commits of this read, grouped
  by tenant and entity; a tenant absent from the read has no entry afterwards. For each newly loaded Parquet file
  it observes the versions the loader returns. It removes no cache entry: C3's hit check drops a cached model
  only when an observed version is above its revision, so models no newer commit touched stay cached.
  `wal_tail` is a refresh-owned view of the WAL, not a placement. `RefreshReport::new_events` counts a commit
  only when its id was not in the previous `wal_tail`.
- A commit retired from the WAL is in a Parquet file the writer renamed before retiring the segment (C4), which
  any restore reads directly.

### C6. Restore

1. **Resolve the version first.** `with_model` and `commit_model` call `ensure_version_for_entity(tenant, entity,
   None)` before taking the `read_models` mutex. It returns at once once the entity or tenant is resolved, so the
   version-index read happens at most once per entity per process and never under the mutex.
   `ArchiveIndexIncomplete` is remembered for this restore.
2. **Read in order** under the `read_models` mutex, without `cache_residency_gate`: `pending_for_entity`, then a
   clone of the entity's commits from `wal_tail` and `placed`, then the archive visit (as today, under
   `storage.read()` and the strict archive budget). Each commit is kept once by id; commits below the highest reset
   seen are dropped as today. The archive visit runs under the mutex as it does today and stalls other models'
   reads for at most the strict budget (Known limits).
3. **Why nothing is missed.** On an archive-backed store a commit only moves batch → in-flight → file, a failed
   write moves it back to the batch, and no commit for this model is placed while the mutex is held (C2, C3). A
   commit not in the first read was therefore in a file renamed before the archive listing. On a read-only store
   with storage, a commit leaves `wal_tail` only when a refresh re-reads a WAL from which the writer retired its
   segment, and the writer retires a segment only after the file holding its events is renamed (C4); a commit
   missing from the `wal_tail` clone was therefore in a renamed file before the archive listing that follows it.
   A file that vanishes
   between listing and open (compaction) fails the visit; restore refuses and nothing is cached.
4. **Tail check (`VERIFY(restore_complete)`).** After the fold, unless step 1 hit `ArchiveIndexIncomplete`, the
   folded `revision` must be at least `get_entity_version(tenant, entity)`; otherwise restore returns
   `StorageError("read model journal is incomplete")`, caches nothing, and counts
   `allsource_read_model_restore_refused_total`. When step 1 hit `ArchiveIndexIncomplete`, restore keeps the
   continuity check, skips the tail check, and counts `allsource_read_model_tail_check_skipped_total`.
5. `restore_read_model_entity` (tools, no mutex) uses the same read order.

### C7. Event-level reads

With commits out of `events` on every store, every reader of the resident set stops seeing them the same way:
`snapshot_events` (EventQL, GraphQL), `stats`, `stats_for_tenant`, `list_streams*`, `stream_sizes`,
`list_event_types*`, `get_event_by_id` and `resident_event_for_tenant` (resident-only already), entity state and
snapshot reads on `read-model:` entities, `events_after_offset` consumers, projection backfill and reset, replay,
analytics, `query` over resident data (and so embedded peer sync and fork creation).

Readers that load from the archive for an event-level answer drop commit rows with an explicit `MODEL_EVENT`
filter after loading: `query_window_from_archive` (its `load_entity_events_for_tenant` call stays unfiltered,
`store.rs:2865`), strict archive reads
(`store_strict_read.rs`), prefix reads (`store_prefix_read.rs`), and non-certified history reads
(`store_history.rs`). Certified history keeps refusing a read-model journal (`storage_retained_entity.rs:91-97`),
and `event_history.rs:389` stays as it is.

`EventSearch` skips commits in its drain without counting them toward `expected_total` and never indexes one.
Commits still occupy the store ring, so under commit traffic a slow drain can still see `Lagged` and rescan; at
about 520 commits a day against a 1,024-slot ring this is not a new rescan source, and the rescan reads
`events_after_offset`, which holds no commits.

`tooling/allsource-inspect` `cmd_read_models` reads commits from the archive through the public
`ParquetStorage::load_events_for_tenant` (`storage.rs:1326`, `pub mod storage` at `persistence/mod.rs:27`),
which stays unfiltered (C5), and keeps the rows whose type is `MODEL_EVENT` in the tool, not through
`EmbeddedCore::query`. It needs no new `pub` item in Core.

Durable consumers: `events_after_offset` serves WebSocket consumer replay (`web/websocket.rs:150`) and the
consumer poll endpoint (`web/api.rs:2504`). It reads `events`, so after deploy a durable consumer whose filter
matches `allsource.read_model.committed` no longer receives commits on replay or poll; it still receives them on
the live WebSocket stream. Read-model state is served by the read-model endpoints, which is where a consumer that
wants it reads. Whether any production consumer filters on that type was not checked (Known limits).

Unchanged: WebSocket and in-process subscribers (`subscribe_events`, RESP subscribe) and webhooks receive commits
on the paths C1 notifies.

### C8. The gauge

`resident_structures()` adds `read_model_commits` (entries and bytes of `resident_commits`), and the ledger
reports `allsource_core_ledger_owner_bytes{owner="read_model_commits"}`. On the production writer it reads 0;
`events.resident` minus its value before deploy is the commits' measured cost.

### Test seams

`#[cfg(test)]` hooks make the race and fault rows deterministic. Each is a `std::sync::Barrier` (or a flag) the
test installs before the run; production builds compile none of them.

| Hook | Where | Used by |
|---|---|---|
| `FlushHooks::after_take`, `after_rename` | `flush_tenant`, after the `mem::take` and after the rename | `overlap_flush`, `rename_window`, `checkpoint_*` |
| `fail_next_write` | `write_tenant_events` returns an error once | `after_wal_failure`, `checkpoint_pre_seal`, `checkpoint_post_seal`, `checkpoint_requeue_race` |
| `RestoreHooks::after_lock` | restore, after taking the `read_models` mutex, before the pending read | `replicated_eviction`, `rename_window` |
| `RestoreHooks::after_resident_read` | restore, after the `wal_tail`/`placed` clone, before the archive visit | `restore_vs_refresh` |
| `RefreshHooks::after_wal_read` | `refresh_from_disk`, between the WAL read and the Parquet listing | `refresh_between_reads` |

Two fault rows need no hook: `missing` raises the entity version with a WAL-only commit and then removes it from
`placed` through a test-only accessor, and `index_incomplete` opens the store with a version-index budget of
zero rows (`version_index_limits`, `store.rs:1880`), which makes `ensure_version_for_entity` return
`ArchiveIndexIncomplete`.

### Lock order

- Commit (`commit_model`): version resolve (no lock) → `read_models` mutex → `durability_gate` (read) →
  `entity_versions` entry (WAL append; released) → `storage.read()` → batch mutex (released), or
  `resident_commits` mutex when not archive-backed.
- Replicated commit: `read_models` mutex → `storage.read()` → batch mutex (released) or `resident_commits`
  (released) → `entity_versions` entry (released). No `cache_residency_gate`.
- Refresh: `refresh_state` → WAL read and Parquet loads under `storage.read()` (released) → `resident_commits`
  (released) → `cache_residency_gate` (read) → `events.write()` per non-commit. Refresh never takes
  `read_models`.
- Restore: version resolve (no lock) → `read_models` mutex → `storage.read()` → batch mutex (clone, released) →
  `resident_commits` (clone, released) → archive visit.
- Hydration: `events.write()` per event in `append_loaded_event`; commits never reach it.
- Checkpoint: `durability_gate` (write, seal and read `M`) → flush → in-flight condition variable with no lock
  held → batch mutex (check) → `remove_sealed`.
- Gauge: `read_models` mutex (released) → `resident_commits` (released).
- Compaction, trim and erasure: `archive_mutation_guard` → `storage.read()`; none takes `read_models` or
  `resident_commits`. Restore takes no archive guard.

No commit path takes `cache_residency_gate` or `events`, so eviction (`cache_residency_gate` write) and commits
never wait on each other, and no path holds `cache_residency_gate` while acquiring `read_models`.

## Alternatives

- **Release commits on trim** (drop trimmed ids from `events` after each pass): leaves the 10,500 since-reset
  commits resident and rebuilds the indexes under the `events` write lock per pass.
- **Keep commits in `events` on replicas and stores without storage:** event-level answers would differ between a
  writer and its replicas.
- **Checkpoint under `storage.write()`:** closes C4's hole too, but `storage.read()` is held across restore's
  archive visit and hydration (up to the strict budget), and a waiting writer blocks every ingest's storage append
  behind it.
- **Serialize `flush_tenant` per tenant:** a size flush on the ingest path would wait behind a timeout flush.
- **A flush lock taken by restore:** stalls restores behind flushes; the pending-first order needs none.
- **Replica keeps every commit it loads:** the archived journal would stay in a replica's memory.
- **Fold peer-sync commits into the peer's model:** a peer's versions interleave with the source's.

## Security and privacy

No new data is stored or sent. Commits stay in the tenant's WAL and archive. C2 closes RESP `XADD`, archive work
without `protect_ingest`, fork merge and embedded peer sync as ways to forge journal entries, and keeps a
read-only replica from placing a commit. Excluding commits from event-level reads narrows what a tenant reads;
read-model rows stay readable through their endpoints and live subscribers keep their stream.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| WAL append of a commit (unchanged) | Core volume | no (durable record) | the model's tenant |
| Storage append and Parquet write of a commit (unchanged; recovery appends once) | Core volume | no | same |
| Commits out of `events`; `resident_commits` where not archive-backed (C1, C5) | Core memory | yes, by redeploy | same |
| In-flight entries and append sequence (C4) | Core memory | yes | same: a miss refuses restore |
| Checkpoint keeps the WAL while a pre-seal event is in a batch or in flight (C4) | Core volume | yes: next checkpoint retires it | every tenant: a larger WAL until then |
| Recovery placing commits (C5) | Core volume, memory | no | same: a dropped commit loses a revision |
| Refusing reserved events on public ingest, fork merge and peer sync (C2) | API, RESP, embedded | yes, by redeploy | clients writing them; none found outside Core |
| Refusing `commit_model` on a read-only store (C2) | API | yes | none: refused today with `ReadOnly` |
| Webhook dispatch of a commit: `Primary` only (C1) | outbound HTTP | no (delivered) | webhook receivers |
| Broadcast of a commit: `Primary` and `Replicated` (C1) | WebSocket, in-process | no (delivered) | live subscribers |
| Cache entries removed after a post-WAL failure, a replicated or refreshed commit, or a version mismatch (C3, C5) | Core memory | yes | same: next read restores |
| Projections stop seeing commits: `event_counters` and engine projections no longer count `MODEL_EVENT`; projection checkpoint writes no longer triggered by commits (C1) | Core memory, projection checkpoint files | yes, by redeploy | readers of projection counts for `allsource.read_model.committed`; none found |
| Pipelines stop seeing commits: per-pipeline stats exclude them (C1) | Core memory | yes | pipeline owners filtering on `MODEL_EVENT`; none found |
| Geo index and schema evolution stop seeing commits; `GET /api/v1/schemas` no longer lists a new `MODEL_EVENT` schema version (C1) | Core memory, API | yes | schema listing readers |
| Durable consumer cursors shift once at deploy (C7) | consumer registry | no for a consumer that replayed | durable consumers whose ack counted commits |
| Durable consumer replay and poll stop returning commits (`events_after_offset`, C7) | WebSocket replay, consumer poll API | yes, by redeploy | durable consumers filtering on `allsource.read_model.committed`; not checked in production |
| Compaction keeps commit rows: it reads through the unfiltered loader (C5) | Core volume | no (a dropped row is gone) | the model's tenant |
| Cache budget, `total_ingested`, `storage_events_total` stop counting commits (C1, C5) | accounting | yes | every tenant: eviction order changes |
| Event-level reads, archive window reads and event search exclude commits (C7) | API responses, search index | yes, by redeploy | clients reading commits that way; none found |
| `allsource-inspect read-models` reads the archive instead of `query` (C7) | tooling | yes | the measurement gate |
| New gauges and counters (C6, C8) | metrics | yes | none |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(journal)` pending → `resident_commits` → archive | Memory | Deterministic I/O | no |
| `LOAD(archive rows)` with the commit filter | Memory | Deterministic I/O | no |
| `FOLD(journal)` | Execution, pure | Deterministic function | no |
| `RESOLVE(entity_version)` | Memory | Deterministic, budgeted I/O | no |
| `VERIFY(internal_commit)` | Normative | Deterministic checkpoint | no |
| `VERIFY(notify_mode)` | Normative | Deterministic checkpoint | no |
| `VERIFY(restore_complete)` | Normative | Deterministic checkpoint | no |
| `VERIFY(commit_cached)` | Normative | Deterministic checkpoint | no |
| `VERIFY(cache_current)` | Normative | Deterministic checkpoint | no |
| `VERIFY(checkpoint_flushed)` | Normative | Deterministic checkpoint | no |
| `VERIFY(recovery_flushed)` | Normative | Deterministic checkpoint | no |
| `INGEST(commit)` | Execution | Deterministic action | **yes** |
| `NOTIFY(commit)` webhooks and broadcast | Execution | Deterministic action | **yes** |
| `CACHE(ReadModel)` after restore, after commit, on hit | Execution | Deterministic action | **yes** |
| `RETIRE(wal segments)` at checkpoint | Execution | Deterministic action | **yes** |
| `TRUNCATE(wal)` after recovery | Execution | Deterministic action | **yes** |

Bindings, closed: `INGEST(commit)` takes `{event: Event where type == MODEL_EVENT, expected_version: u64}` and
returns `Result<u64, CommitError>`. `NOTIFY` takes `{event, mode: Primary | Replicated | Recovery}`. `CACHE` takes
`{key: tenant/name, model: ReadModel, entity_version: u64 | Unresolved}`. `RETIRE` takes `{active_segment,
seal_seq: u64}` and reads in-flight `min_seq` and batch heads. `TRUNCATE` takes `{buffered: usize, wal_new: usize,
flush: Result, feed_sync: Result}`.

### Taint and sinks

Sources: client JSON (commit payloads; any event a client sends that is reserved), archive and WAL contents, a
peer's events, a fork's events, the leader's replicated events, a concurrent flush.

| Sink | Cleared by | Check |
|---|---|---|
| `INGEST(commit)` | `VERIFY(internal_commit)` | the call came through `ingest_internal_commit`, which passed `ensure_writable` and `validate_event`; `ingest`, `ingest_batch`, `ingest_with_expected_version_cancellable` and peer sync refuse reserved events |
| `NOTIFY(commit)` | `VERIFY(notify_mode)` | webhooks only in `Primary`; broadcast only in `Primary` and `Replicated`; nothing in `Recovery` |
| `CACHE` after restore | `VERIFY(restore_complete)` | continuity from the newest reset or revision 0; folded `revision` ≥ entity version when it resolved |
| `CACHE` after commit | `VERIFY(commit_cached)` | `ingest_internal_commit` returned `Ok(v)` and the folded `revision == v` |
| `CACHE` on hit | `VERIFY(cache_current)` | cached `revision` ≥ `get_entity_version`, else removed and restored |
| `RETIRE(wal segments)` | `VERIFY(checkpoint_flushed)` | no in-flight entry with `min_seq ≤ seal_seq` and no batch head with `seq ≤ seal_seq` |
| `TRUNCATE(wal)` | `VERIFY(recovery_flushed)` | `buffered == wal_new` over the recovered list, `flush_storage` `Ok`, `sync_feed_log` `Ok` |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| reserved event on a public ingest path, fork merge or peer sync | path, tenant, entity | refused with `InvalidInput` (skipped and counted in peer sync); nothing written |
| `commit_model` on a read-only store | tenant, model | `ReadOnly`; nothing placed or notified |
| restore short of the entity version | entity, folded and entity revision; `restore_refused_total` | `StorageError`; not cached; next access retries |
| entity version unresolved at restore | entity; `tail_check_skipped_total` | tail check skipped; continuity check applies |
| post-WAL commit failure | entity, error | cache entry removed; error returned; next access restores |
| cached model behind its entity version | entity, both revisions | removed and restored |
| checkpoint with a pre-seal event still in a batch or in flight | tenant, `min_seq`, `seal_seq` | WAL kept; checkpoint error logged; next checkpoint retries |
| recovery not flushed or feed log not synced | buffered vs wal_new, error | WAL kept; next boot or checkpoint retries |

### ISA test matrix

Each row is one test named `resident_commits_<row>`; Acceptance 1 runs the filter `resident_commits_` and
requires the reported count to equal the number of rows below.

| Row | Case | Expectation | Seam |
|---|---|---|---|
| `refuse_public` | reserved event through RESP `XADD`, `ingest`, `ingest_batch`, `ingest_with_expected_version`, fork merge | refused; nothing in WAL, batch or memory | |
| `refuse_peer_sync` | source store holds a `read-model:` event written before deploy (injected on the sync input) | peer skips it, counts it, ingests the rest of the batch | |
| `refuse_read_only` | `commit_model` on a read-only store | `ReadOnly`; nothing placed, broadcast or dispatched | |
| `primary_once` | commit through `commit_model` | in the batch, not in `events`; one webhook, one broadcast | |
| `recovery_quiet` | recovery replays a commit | in Parquet once after boot; no webhook, broadcast or metric increment | |
| `replicated` | follower applies a replicated commit | placed; one broadcast; no webhook; a cached model on the follower is replaced on next read | |
| `replicated_eviction` | eviction queued while a restore holds `read_models` and a replicated commit arrives | no deadlock; both finish | `RestoreHooks::after_lock` |
| `overlap_flush` | two overlapping flushes of one tenant during a restore | journal complete | `FlushHooks` |
| `rename_window` | a flush renames between the pending read and the archive listing | journal complete | `FlushHooks`, `RestoreHooks::after_lock` |
| `missing` | a commit missing from every source | refused, not cached, counter increments | test-only `placed` accessor |
| `index_incomplete` | `ensure_version_for_entity` returns `ArchiveIndexIncomplete` | restore succeeds on continuity; skip counter increments | zero version-index budget |
| `after_wal_failure` | storage append fails after the WAL append, then the next commit | first returns an error and removes the cache entry; second succeeds without `VersionConflict` | `fail_next_write` |
| `checkpoint_pre_seal` | size flush starts before the seal, then fails | sealed segments kept; commit recovered after a crash | `FlushHooks`, `fail_next_write` |
| `checkpoint_post_seal` | size flush starts after the seal, takes pre-seal events, then fails | sealed segments kept; commit recovered after a crash | `FlushHooks`, `fail_next_write` |
| `checkpoint_requeue_race` | pre-seal flush fails and re-queues after the wait, a second size flush takes the batch before the combined check, then fails | sealed segments kept; commits recovered after a crash | `FlushHooks`, `fail_next_write` |
| `checkpoint_ok` | in-flight pre-seal flush succeeds | segments retired after it finishes | `FlushHooks` |
| `compaction_keeps_commits` | compaction merges files that hold commits | every commit id is in the merged file; restore equals the model before | |
| `projections_quiet` | commit through `commit_model` | `event_counters` and every engine projection unchanged; no projection checkpoint written | |
| `pipelines_quiet` | commit through `commit_model` with a pipeline registered | the pipeline's stats unchanged | |
| `schema_quiet` | commit through `commit_model` | `GET /api/v1/schemas` lists no `allsource.read_model.committed` schema; geo index unchanged | |
| `consumer_replay` | durable consumer with filter `allsource.read_model`, commits before and after its cursor | replay and poll return no commits; the live WebSocket stream delivers the new commit | |
| `refresh_idempotent` | replica refreshes twice over the same WAL | `wal_tail` entries and ledger bytes unchanged | |
| `refresh_retired` | a tenant's only WAL commit is flushed and its segment retired, then refresh | tenant has no `wal_tail` entry; replica restore equals the writer's model | |
| `restore_vs_refresh` | replica restore clones `wal_tail`; the writer flushes and retires the commit's segment and a refresh replaces `wal_tail` before the restore's archive listing | journal complete; no refusal | `RestoreHooks::after_resident_read` |
| `refresh_between_reads` | a commit moves WAL → Parquet between the refresh's two reads | restored with no refusal and no short model | `RefreshHooks::after_wal_read` |
| `replica_cached_read` | replica caches a model, the writer commits, flushes and retires the segment, replica refreshes, then reads | the read returns the writer's revision | |
| `memory_only_restore` | store without storage: commit, drop the cache entry, read | model equal to the one before; restored from `placed` | |
| `hydration` | hydration of a tenant with commits | `events` holds none; `rows_decoded_total` excludes their rows; `tenant_loader` bytes exclude them | |
| `window_query` | entity-scoped `/api/v1/events/query` on a `read-model:` entity after a flush, on writer and replica | no commits | |
| `search` | event search catch-up over a store with commits | `search` ledger owner unchanged by commits; no rescan from count drift | |
| `equal_answers` | writer and replica answer every C7 surface for the same data | identical answers | |

## Testing

- **Unit (`apps/core/src`):** `place_commit` modes; the refusal on each public path; `pending_for_entity` with
  overlapping in-flight entries; the checkpoint wait and the batch-head check; the loader filter; `wal_tail`
  replacement and `placed` insert-if-absent; restore read order, dedupe and tail check; the cache-hit version
  check.
- **Integration (`apps/core/tests/`):** every ISA matrix row; memory-ledger totals on writer and replica
  (Acceptance 2).
- **Fixtures that move:** `storage_trim_tests.rs:54-60`, `store_feed_trim_tests.rs:36` and
  `store_tie_break_tests.rs:17` write commits through `commit_read_model` (or, where a test needs a specific
  version or id, `ingest_internal_commit` under `#[cfg(test)]` visibility). `shared_read_model_sync.rs` keeps
  asserting refusal.
- **Tooling:** `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml` covers `cmd_read_models` over a
  store whose commits are only in the archive.
- **Measurement:** the `heap_replay` fixture with a commit-heavy model, ledger owners before and after.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| C1–C2 placement and refusal | sand | `refuse_*`, `primary_once`, `recovery_quiet`, `replicated`, `*_quiet`, `consumer_replay` |
| C3 cache coherence | sand | `after_wal_failure`, `replicated`, `replica_cached_read` |
| C4 in-flight and checkpoint | sand | `overlap_flush`, `checkpoint_*` |
| C5 stores, hydration, refresh, compaction | sand | `refresh_*`, `hydration`, `memory_only_restore`, `compaction_keeps_commits`; the decode filter measured on the fixture |
| C6 restore | sand | `rename_window`, `missing`, `index_incomplete` |
| C7 event-level reads and search | sand | `window_query`, `search`, `equal_answers` |
| Lock order | sand | `replicated_eviction` |
| Effect on Core memory | sand | `events.resident` and `read_model_commits` before and after deploy |

## Acceptance

1. `cargo test -p allsource-core resident_commits_` reports exactly as many passing tests as the ISA matrix has
   rows (no other test uses the `resident_commits_` prefix) and no failures,
   the full `cargo test -p allsource-core` passes, and the `allsource-inspect` tests pass.
2. On the `heap_replay` fixture with a commit-heavy model, after hydration: the sum of
   `allsource_core_ledger_owner_bytes` over every owner falls by at least the commits' `resident_bytes` on the
   writer and on a replica over the same files; `read_model_commits` is 0 on the writer and equals the WAL tail's
   commits on the replica; `storage.pending` returns to its prior value after a flush; `search` and `read_models`
   do not grow. Every read-model endpoint answers identically (revision, reset_revision, rows hash).
3. Rows `primary_once`, `recovery_quiet` and `replicated` count webhooks and broadcasts with a recording
   subscriber and a recording webhook sink, and assert exactly one, zero and one-without-webhook.
4. After deploy, against the last value before it: `allsource_resident_structure_entries{structure="events"}`
   falls by the resident commit count (about 10,500), `allsource_core_ledger_owner_bytes{owner="events.resident"}`
   falls by at least 0.79 GB, `read_model_commits` reads 0, and over the following week
   `restore_refused_total` and `tail_check_skipped_total` stay at 0 and `events.resident` no longer rises with
   commit traffic.

## Known limits

- Durable consumer cursors are positions in `events`. Removing commits shifts later positions once at deploy, so
  a consumer whose ack counted commits may skip or replay events on its next replay. Lazy hydration already makes
  these positions depend on the restart.
- A durable consumer filtering on `allsource.read_model.committed` loses commits on replay and poll (C7).
  Production consumers' filters were not read for this design; the deploy step reads them from Core's consumer
  registry first.
- A read-only follower fed by `ingest_replicated` keeps every replicated commit in `placed`, its only copy: the
  same memory those commits take in `events` today, now under `read_model_commits`.
- A replicated commit takes `read_models`, so a follower's apply of a commit waits behind any restore's archive
  visit on that follower (up to the strict budget), and its replication lag grows by that wait.
- A fork created before deploy that holds a reserved event fails to merge with `InvalidInput`; the operator
  recreates the fork after deploy.
- Restore's archive visit runs under the process-wide `read_models` mutex, as today, and stalls other models'
  reads for up to the strict archive budget (production: 805,306,368 decoded bytes, 60 s).
- A tenant TTL shorter than a model's journal since its newest reset breaks that model's restore, before and after
  this change. No production tenant other than `system` has a TTL.
- A compaction that removes a file during a restore's archive visit fails that restore; the next access retries.
  This is today's behaviour.

## Review history

Round 1 against version 4 (`sha256:8a128fe6…f2f1e`): [review a](2026-12-08-read-model-resident-commits-design-review-a.md)
(4 blocking) and [review b](2026-12-08-read-model-resident-commits-design-review-b.md) (5 blocking), both
`findings`. Version 5 resolves them:

| Finding | Resolved in |
|---|---|
| a-1 replicated commit holds residency before `read_models` | C1, C3 (commit branch before `cache_residency_gate`); Lock order; `replicated_eviction` |
| a-2, b-1 post-seal flush takes pre-seal events and fails after retire | C4 append sequence and batch-head check; `checkpoint_post_seal` |
| a-3 replica serves a stale cached model | C3 version check on every hit; C5 refresh evicts touched models; `replica_cached_read` |
| a-4, b-5 inventory missing projections, pipelines, geo, schema, cursors | Side-effect inventory rows |
| a-5, b-4 recovered commits appended twice | C1 `Recovery` row; C5 boot recovery |
| a-6 `allsource-inspect` and a test read or write commits | C7 tooling; Testing fixtures |
| a-7 peer sync predicates differ, aborts mid-batch | C2 check before `peer_resolver.accept`; `refuse_peer_sync` |
| a-8, b-14 total ledger and `storage.pending` not measured | Acceptance 2 |
| a-9 matrix rows vacuous or unfiltered | Matrix row names and Acceptance 1 filter; `memory_only_restore`; Acceptance 3 |
| a-10 r3a-8/9/11 still live; r3a-7 partial | Earlier findings table |
| a-11, b-8 store categories overlap | Terms (two axes); C5 table |
| a-12 archive visit is under the mutex | C6 step 2; Known limits |
| a-13 cache insert on commit has no VERIFY | `VERIFY(commit_cached)` |
| a-14, b-18 `get_event_by_id` is resident-only | Context; C7 |
| a-15 `pending_for_entity` bound | C4 |
| a-16, b-13 confidence overstated | Confidence |
| b-2 `ingest_internal_commit` skips `ensure_writable`, `validate_event` | C2; `refuse_read_only` |
| b-3 window and archive readers unnamed | Context; C5 loader filter; C7; `window_query` |
| b-6 refresh reads Parquet before WAL; WAL versions unobserved | C5 refresh order; `refresh_between_reads` |
| b-7 tenants absent from a WAL read not cleared | Terms `wal_tail`; C5; `refresh_retired` |
| b-9 vacuous peer, evict and decode rows | `refuse_peer_sync`, `memory_only_restore`, `hydration` |
| b-10 fixtures and callers of refused paths | C2; Testing |
| b-11 certified history refusal | C7 |
| b-12 `CommitError` not closed | C2 |
| b-15 race rows have no seam | Test seams; matrix Seam column |
| b-16 lock order omissions | Lock order |
| b-17 Primary metrics | C1 table |
| b-19 fork merge caller | Context; C2 |
| b-20 search `Lagged` under commit traffic | C7 |

Round 2 against version 5 (`sha256:ff0acb35…fd3cd`): [review r2a](2026-12-08-read-model-resident-commits-design-review-r2a.md)
(every a-finding closed; 1 new blocking) and [review r2b](2026-12-08-read-model-resident-commits-design-review-r2b.md)
(b-5 and b-15 open; 3 new blocking), both `findings`. Version 6 resolves them:

| Finding | Resolved in |
|---|---|
| r2a-1 checkpoint check not atomic with a re-queue and a second flush | C4 combined check and why it is final; `checkpoint_requeue_race` |
| r2b-N1 the shared loader filter would make compaction drop commits | C5 residency-only loader variants; `compaction_keeps_commits`; inventory |
| r2b-N2 durable consumer replay and poll drop commits unstated | C7 durable consumers; inventory; `consumer_replay`; Known limits |
| r2b-N3 inspector cannot reach a `pub(crate)` reader | C7: the public `storage_model_journal` index the inspector already uses |
| b-5 no check for projections, pipelines, schema, cursors | `projections_quiet`, `pipelines_quiet`, `schema_quiet`, `consumer_replay` |
| b-15 race rows without a defined seam | Test seams table; matrix Seam column |

Carried to Plan from round 2, each a task when beads are cut: `ingest_internal_commit` single-caller gate (a
test asserting `commit_model` is its only caller); measure `pending_for_entity` clone cost on the `heap_replay`
fixture; confirm no production store runs writable with a WAL and without storage (checkpoint would retire its
WAL with `placed` as the only copy); `restore_read_model_entity` result is uncached and may miss a commit placed
mid-read; r3a-8, r3a-9 and r3a-11 stay open outside this design.

Round 3 against version 6 (`sha256:660dc9c6…76fb`): [review r3a](2026-12-08-read-model-resident-commits-design-review-r3a.md)
and [review r3b](2026-12-08-read-model-resident-commits-design-review-r3b.md), both `findings` with one blocking
each. Round 3 is the review cap; the owner chose, on 2026-12-08, "Apply fixes, approve v7 (Recommended)":
write both fixes into version 7 and approve it, carried items as Plan beads. Version 7:

| Finding | Resolved in |
|---|---|
| r3a-1 replica restore reads the archive before `wal_tail`; a refresh retiring the segment between them makes restore refuse | C6 step 2 order and step 3; Lock order; `restore_vs_refresh` |
| r3b r2b-N3 the `storage_model_journal` index carries no payloads | C7: public `ParquetStorage::load_events_for_tenant`, filtered in the tool |

Carried to Plan from round 3 (see each review's Carried to Plan): hit-check behaviour after
`ArchiveIndexIncomplete`; `placed` growth on a read-only store with storage; `place_commit` error mapping;
replicated-follower case in Acceptance 2; `restore_refused_total` around refresh in Acceptance 4; a storage-less
store in `equal_answers`; size flush inside `commit_model` under `read_models`; durable-consumer production check
before deploy.

Earlier findings, from reviews r3a and r3b of the retention design
(`2026-12-05-read-model-retention-design-review-r3a.md`, `-r3b.md`):

| Finding | Resolved in |
|---|---|
| r3a-1 one in-flight slot per tenant overwritten | C4 keyed in-flight entries; `overlap_flush` |
| r3a-2, r3b-3 recovery and followers re-send webhooks | C1 modes; `recovery_quiet`, `replicated` |
| r3a-3, r3b-4 `resident_commits` not deduplicated | Terms; C5; `refresh_idempotent` |
| r3a-4 refusal missing on `ingest_with_expected_version` | C2 |
| r3a-5 peer-sync commit during restore | C2 peer sync never places commits; C3 |
| r3a-6 stale cache after a post-WAL error | C3; `after_wal_failure` |
| r3a-7 checkpoint retires WAL under an in-flight flush | C4; `checkpoint_pre_seal`, `checkpoint_post_seal` |
| r3a-8, r3a-9, r3a-11 trim VERIFY, cold-tier write order, trim lock order | Open, not addressed here: they concern the trim and `erasure::rewrite` (`erasure.rs:259-272,298`), which #455 shipped; this design changes neither |
| r3a-10 `storage_events_total` | C1 |
| r3a-12 tail-check I/O under the mutex | C6 step 1 |
| r3a-13 `shared_read_model_sync.rs` | C2, Testing |
| r3b-1 peer sync cannot carry commits | C2 |
| r3b-2 event search indexes commits | C7; `search` |
| r3b-5 replica would hold the archived journal | Terms `wal_tail`; C5 |
| r3b-6 acceptance would miss memory moving elsewhere | Acceptance 2 |
| r3b-7 confidence misses side channels | Confidence |
| r3b-8 durable consumer cursors shift | Inventory; Known limits |
| r3b-9 lock order wording | Lock order |
| r3b-10 "held nowhere in memory" overstated | Decision |
