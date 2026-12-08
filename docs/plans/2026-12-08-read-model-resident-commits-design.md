# Read-model commits out of Core's resident set: design

Date: 2026-12-08. Brief: [2026-12-08-read-model-resident-commits-brief.md](2026-12-08-read-model-resident-commits-brief.md).
Epic `t-ec833f`. Version 4 of the design first drafted inside the
[read-model retention design](2026-12-05-read-model-retention-design.md) and split out as the
[draft](2026-12-05-read-model-resident-commits-design-draft.md). The draft's Phase B (trim) shipped in #455
under the retention design and is out of scope here. Every open finding of reviews r3a and r3b
(`2026-12-05-read-model-retention-design-review-r3a.md`, `-r3b.md`) is resolved in the table at the end.
Measurement: [2026-12-08-resident-commits-prod-measurement.json](../reports/data/2026-12-08-resident-commits-prod-measurement.json).

## Decision

Read-model commits (`allsource.read_model.committed`, `MODEL_EVENT`) never enter the resident event set
(`events` and its id, entity and type indexes) on any store, so every event-level reader gives the same
answer on a writer, a replica and a storage-less store. A commit is placed by one function that writes it
where the store keeps durable data and notifies only on the paths that notify today. On a writable store
with Parquet storage no memory holds a commit beyond the storage batch, the in-flight flush and the bounded
broadcast ring. A store whose archive cannot serve a restore keeps commits in `resident_commits`, a map
keyed by model entity and event id, charged to its own ledger owner. Restore reads storage's batch and
in-flight flushes first, then the archive, then `resident_commits`, and refuses to cache a model short of
its entity version. Public ingest paths refuse commits. Read-model and view endpoints do not change;
event-level reads stop returning commits; live subscribers and webhooks keep receiving them.

## Context

All paths are under `apps/core/src/` at `origin/main` on 2026-12-08.

- **Commit write.** `commit_model` (`store_read_model.rs:497-566`) holds the process-wide `read_models` mutex
  from the cache lookup through the cache insert, restores a missing model under it (`:521-529`), folds the
  commit into a clone, and calls `ingest_with_expected_version(&event, Some(model.revision))` (`:556`). An
  error there returns before `models.insert`, leaving the cached model behind the entity version.
- **Ingest paths.** `ingest_with_expected_version_cancellable` (`store.rs:816-880`) takes
  `cache_residency_gate` (read), `durability_gate` (read), the `entity_versions` entry lock with the WAL
  append, then `ingest_post_wal` (`:885-969`), which takes `events.write()`, indexes, projects, runs
  pipelines, appends to storage, pushes into `events`, charges `events_resident`, broadcasts, dispatches
  webhooks, updates the geo index and schema evolution, metrics and `total_ingested`. `ingest`
  (`:973-1116`) and `ingest_batch` (`:1125-1210`) repeat that sequence; `ingest_batch` broadcasts only to
  the store ring and dispatches no webhooks. `ingest_replicated` (`:1219-1298`) indexes, projects, adopts the
  leader's version (`observe_entity_version`), appends to storage only when not `read_only`, pushes,
  broadcasts, counts metrics, and dispatches no webhooks.
- **Who writes commits.** HTTP ingest handlers call `protect_ingest` (`web/api.rs:259,372,414,466,2397`),
  which refuses `MODEL_EVENT` and `read-model:` entities (`web/read_model_api.rs:29`). RESP `XADD` calls
  `store.ingest` without it (`infrastructure/resp/commands.rs:166`). Archive work calls
  `ingest_with_expected_version(_cancellable)` behind `protect_ingest` (`web/archive_work.rs:64,68`).
  Embedded peer sync reads `self_store.query(...)` and re-ingests with `store.ingest`
  (`embedded/core.rs:407,471,782`); the server sync endpoint refuses commits and a test pins it
  (`apps/core/tests/shared_read_model_sync.rs`).
- **Restore.** `read_model_journal` (`store_read_model.rs:406-435`) holds `cache_residency_gate` (read),
  visits the tenant's archive for the entity (`visit_retained_entity`, file list fixed when the visit
  starts, `storage_retained_entity.rs:90`; a file that vanishes before it is opened fails the visit,
  `:101`), then scans resident `events`, keeping commits from the newest reset seen. `restore_read_model`
  (`:444-469`) folds from the newest reset and checks per-commit continuity, not the last revision.
  `with_model` (`:579-592`) and `commit_model` restore under the `read_models` mutex; the cache holds at most
  32 models and 64 MiB (`:251-258`).
- **Flush.** `append_event` pushes into the tenant batch under the batch mutex and, at `batch_size`, calls
  `flush_tenant` (`infrastructure/persistence/storage.rs:336-352`). `flush_tenant` takes the batch with
  `mem::take` under the mutex, releases it, writes, and on failure re-queues it ahead of newer events
  (`:478-502`). The timeout flush and `flush()` call `flush_tenant` per tenant (`:412-452`); callers hold
  only `storage.read()`, so two `flush_tenant` calls for one tenant can overlap.
- **Checkpoint.** `checkpoint()` seals the WAL under `durability_gate` (write), calls `flush_storage`, syncs
  the feed log, and removes sealed segments (`store.rs:1726-1757`). A batch already taken by a concurrent
  size flush is invisible to it.
- **Boot recovery.** WAL events are indexed, projected, version-marked (`mark+1` or the stamped version) and
  pushed into `events`; on a writable store with storage the last `wal_new` entries of `events` are buffered
  to storage, flushed, the feed log synced, and the WAL truncated only if `buffered == wal_new`
  (`store.rs:621-756`). Recovery neither broadcasts nor dispatches webhooks.
- **Hydration and refresh.** `append_loaded_event` dedupes by `index.get_by_id`, indexes, projects, observes
  the version, pushes, and charges `tenant_loader` and `total_ingested` (`store.rs:2466-2503`). A read-only
  replica's `refresh_from_disk` loads every unseen Parquet file and, on any WAL stamp change, the whole WAL
  (`store_refresh.rs:72-110`), then calls `append_loaded_event` for each event under
  `cache_residency_gate` (`:113-120`).
- **Feed.** The tenant feed already skips commits (`store_feed.rs:263,451,563`).
- **Event search.** `EventSearch` subscribes to the store broadcast, counts every drained event toward
  `expected_total`, and indexes it; nothing filters `MODEL_EVENT`
  (`infrastructure/search/event_search.rs:155,188-229`). It is built on first use by the search API
  (`web/search_api.rs:66`).
- **Versions.** `ensure_version_for_entity` (`store.rs:1927-1964`) returns at once when the tenant or entity
  is already resolved, else resolves from the version manifest under `version_index_limits` and may return
  `ArchiveIndexIncomplete`.
- **Memory ledger.** `allsource_core_ledger_owner_bytes{owner}` (`observability/metrics.rs:38-43`) reports
  each owner of `memory::ledger::Owner` (`infrastructure/memory/ledger.rs:15-42`). `events.resident` is the
  sum of `Event::resident_bytes` over `events`.

Production on 2026-12-08: the first hydration after the trim pass settled 19,833 entries and 1.98 GB of
`events.resident` below the level two earlier restarts that day returned to (100 KB per commit; compared
stage for stage in the measurement file, 22 minutes after that restart). About 10,500 commits,
0.79–1.05 GB, remain resident and about 3,664 a week are added.

## Design

### Terms

- **Commit:** an event of type `MODEL_EVENT`. **Model entity:** `read-model:<sha256(tenant, name)>`.
- **Archive-backed store:** `storage.is_some() && !read_only`.
- **Shared-archive replica:** `storage.is_some() && read_only`; it reads a live writer's Parquet files and
  WAL and never writes either.
- **Memory-only store:** any other store (`storage: None`, or a read-only WAL-shipping follower whose
  `ingest_replicated` skips the storage append).
- **`resident_commits`:** `Mutex<HashMap<entity, BTreeMap<(version, id), Arc<Event>>>>` per tenant, charged
  to a new ledger owner `read_model_commits`. Insert is insert-if-absent by `(version, id)`; only a new
  insert charges.
- **Placement:** writing a commit where the store keeps it: the storage batch on an archive-backed store,
  `resident_commits` otherwise. **Notification:** `events_ingested_total`, `events_ingested_by_type`, the
  store-ring and WebSocket broadcast, and webhook dispatch.

### C1. One placement function, three notification modes

All four ingest functions and boot recovery send a commit to `place_commit(event, mode)`, which never takes
`events.write()` or `cache_residency_gate`, and so never indexes, projects, runs pipelines, pushes into
`events`, charges `events_resident`, touches the geo index or schema evolution, or bumps `total_ingested`
or `storage_events_total`.

| Mode | Caller | Placement | Notification |
|---|---|---|---|
| `Primary` | `ingest_internal_commit` | storage batch (archive-backed) or `resident_commits` | metrics, `broadcast_ingested`, `dispatch_webhooks`: as `ingest_post_wal` does today |
| `Replicated` | `ingest_replicated` | storage batch when not `read_only` and storage exists, else `resident_commits` | metrics and `broadcast_ingested`; no webhooks, as today |
| `Recovery` | boot WAL recovery | storage batch (archive-backed) or `resident_commits` | none, as today |

The WAL append and version bump before placement are unchanged on every path.

### C2. Only `commit_model` writes commits

`ingest`, `ingest_batch` and `ingest_with_expected_version_cancellable` (and so
`ingest_with_expected_version`) refuse, with `InvalidInput` and before any lock, an event whose type is
`MODEL_EVENT` or whose entity starts with `read-model:`. A batch with one such event writes nothing.
`ingest_internal_commit(event, expected_version)`, `pub(super)` in `store.rs`, is the one path that skips
the refusal; `commit_model` is its only caller. It takes `durability_gate` (read) and the `entity_versions`
entry with the WAL append exactly as `ingest_with_expected_version_cancellable` does, without
`cache_residency_gate`, then calls `place_commit(event, Primary)`. Its error type says whether the WAL
append happened (`CommitError::BeforeWal | AfterWal`).

Embedded peer sync refuses commits, like the server sync endpoint: its source `query` no longer returns
them (C7), and its `store.ingest` refuses a forged one. Replicating models between peers is not part of
this design.

`ingest_replicated` keeps accepting commits: its source is the leader's WAL.

### C3. Cache coherence for commits not written by `commit_model`

`commit_model` holds the `read_models` mutex across restore, check, ingest and cache insert, so on a writer
no commit for a model arrives while that model is being restored. Two other paths place commits:

- `ingest_replicated` for a commit takes the `read_models` mutex before placement and removes that model's
  cache entry after it, so a follower's next read restores the leader's revision.
- `refresh_from_disk` partitions what it loaded into commits and other events, handles the commits (C5)
  under the `read_models` mutex before it takes `cache_residency_gate`, and removes each touched model's
  cache entry.

On a post-WAL error (`CommitError::AfterWal`), `commit_model` removes the model's cache entry before
returning the error, so the next access restores from storage (which holds the queued commit) and passes
C6's tail check instead of failing every later commit with `VersionConflict`.

### C4. In-flight flushes and the checkpoint

- `flush_tenant` registers the taken batch as `in_flight[tenant][flush_id] = Arc<Vec<Event>>` under the
  batch mutex in the same critical section as the `mem::take`, with `flush_id` from a store-wide counter.
  After the write and rename succeed, or after a failed write is re-queued into the batch, it removes its
  own entry under the batch mutex. Overlapping flushes of one tenant hold separate entries; neither replaces
  the other.
- A failed flush increments `flush_failures`, a store-wide counter, under the batch mutex in the same
  critical section that re-queues the batch.
- `pending_for_entity(tenant, entity)` clones, under the batch mutex, the commits of that entity from the
  tenant's batch and every in-flight entry, then releases the mutex.
- `checkpoint()` records `flush_failures` and the set of in-flight flush ids while holding the seal
  (`durability_gate` write), flushes, then waits on a condition variable until every recorded flush id has
  left `in_flight`, with the checkpoint's own deadline (the WAL's existing checkpoint interval). It retires
  sealed segments only if the wait finished and `flush_failures` is unchanged; otherwise it returns an error
  and keeps the WAL, and the next checkpoint retries. This is `VERIFY(checkpoint_flushed)`.

This also closes the same hole for ordinary events, which today lose their WAL copy when a concurrent size
flush that the checkpoint could not see fails after the segments are retired.

### C5. Where each store keeps commits

| Store | Primary / Replicated placement | Recovery placement | Hydration (`append_loaded_event`) | Refresh |
|---|---|---|---|---|
| archive-backed | storage batch | storage batch | observe version, return | n/a (writer) |
| shared-archive replica | n/a (read-only) | `resident_commits` | observe version, return | Parquet: observe, return; WAL read: replace the tenant's `resident_commits` with the commits in this WAL read |
| memory-only | `resident_commits` | `resident_commits` | n/a (no archive) | n/a |

- Hydration never splices a commit: no `tenant_loader.add_bytes`, no `total_ingested`, no dedupe probe
  (the commit was never indexed). The loader filters commit rows by the `event_type` column before it
  decodes payloads and observes their versions from the entity and version columns, so a hydration does not
  decode commit payloads at all.
- A shared-archive replica's `resident_commits` is the WAL tail: the writer retires a WAL segment only after
  its events are in Parquet, which a restore reads directly, so the map never holds the archived journal.
  Each refresh that re-reads the WAL replaces the set, so repeated refreshes over the same WAL leave its
  size and charge unchanged. `RefreshReport::new_events` counts a commit only when its id was not in the
  previous set.
- `resident_commits` is never released by tenant eviction: on a memory-only store it is the only copy, and
  on a replica it is reloaded only on the next WAL change.
- Boot recovery collects the recovered events into one list. Non-commits take today's path. Commits set
  their version with the same `mark+1`-or-stamped rule and go to `place_commit(Recovery)`. The storage
  buffering iterates that list, not the tail of `events`, so `buffered == wal_new` still counts every
  recovered event and the truncate condition (`buffered == wal_new`, `flush_storage` `Ok`, `sync_feed_log`
  `Ok`) is unchanged. Recovery runs before any flush task starts, so no in-flight flush exists then.

### C6. Restore

1. **Resolve the version first.** `with_model` and `commit_model` call
   `ensure_version_for_entity(tenant, entity, None)` before taking the `read_models` mutex. It returns at
   once once the entity or tenant is resolved, so archive I/O happens at most once per entity per process
   and never under the mutex. `ArchiveIndexIncomplete` is remembered for this restore.
2. **Read in order** under the `read_models` mutex, without `cache_residency_gate`:
   `pending_for_entity`, then the archive visit, then a clone of the entity's `resident_commits`. Each
   commit is kept once by id; commits below the highest reset seen are dropped as today.
3. **Why nothing is missed.** On an archive-backed store a commit only moves batch → in-flight → file, a
   failed write moves it back to the batch, and no commit for this model is placed while the mutex is held
   (C2, C3). A commit not in the first read was therefore in a file before the archive listing. A file that
   vanishes between listing and open (compaction) fails the visit with an unreadable-file error; restore
   refuses and nothing is cached.
4. **Tail check (`VERIFY(restore_complete)`).** After the fold, unless step 1 hit
   `ArchiveIndexIncomplete`, the folded `revision` must be at least `get_entity_version(tenant, entity)`;
   otherwise restore returns `StorageError("read model journal is incomplete")`, caches nothing, and counts
   `allsource_read_model_restore_refused_total`. When step 1 hit `ArchiveIndexIncomplete`, restore keeps the
   continuity check, skips the tail check, and counts `allsource_read_model_tail_check_skipped_total`.
5. `restore_read_model_entity` (tools, no mutex) uses the same read order; on a read-only store nothing but
   refresh places commits, and tools call it on stores no refresh runs on.

### C7. Event-level reads

With commits out of `events` on every store, every reader of the resident set stops seeing them the same
way: `snapshot_events` (EventQL, GraphQL), `stats`, `stats_for_tenant`, `list_streams*`, `stream_sizes`,
`list_event_types*`, resident `get_event_by_id` and `resident_event_for_tenant`, entity state and snapshot
reads on `read-model:` entities, `events_after_offset` consumers, projections, projection backfill and
reset, replay, analytics, `query` (and so embedded peer sync).

Paths that read the archive directly filter `MODEL_EVENT` rows out: strict archive queries
(`store_strict_read.rs`), history reads (`store_history.rs`), prefix reads (`store_prefix_read.rs`), and
archive-backed `get_event_by_id` (`store.rs:2555`). `EventSearch` skips commits in its drain without
counting them toward `expected_total`, and never indexes one, so the `search` ledger owner does not grow by
commit payloads and its rescan trigger compares like with like.

Unchanged: WebSocket and in-process subscribers (`subscribe_events`, RESP subscribe) and webhooks receive
commits on the paths C1 notifies; the store ring holds a commit only until it is delivered or overwritten
(`STORE_RING_CAPACITY`).

No caller in `apps/`, `sdks/` or `crates/` reads commits through the excluded paths. Tests that do:
`protect_ingest` tests, `apps/core/tests/shared_read_model_sync.rs` (asserts the refusal; stays a
refusal), and `apps/core/examples/heap_replay.rs`.

### C8. The gauge

`resident_structures()` adds `read_model_commits` (entries and bytes of `resident_commits`), and the ledger
reports `allsource_core_ledger_owner_bytes{owner="read_model_commits"}`. On the production writer it reads
0; `events.resident` minus its value before deploy is the commits' measured cost.

### Lock order

- Commit (`commit_model`): `read_models` mutex → `durability_gate` (read) → `entity_versions` entry (WAL
  append) → `storage.read()` → batch mutex (released), or `resident_commits` mutex on a memory-only store.
- Replicated commit: `read_models` mutex → `storage.read()` → batch mutex (released) or
  `resident_commits`.
- Refresh: `refresh_state` → `read_models` mutex → `resident_commits` (released) → `cache_residency_gate`
  (read) for the other events. Refresh never holds `cache_residency_gate` while waiting for `read_models`.
- Restore: version resolve (no lock) → `read_models` mutex → `storage.read()` → batch mutex (clone,
  released) → archive visit → `resident_commits` (clone, released).
- Checkpoint: `durability_gate` (write, seal and snapshot only) → flush → in-flight condition variable with
  no other lock held.

No commit path takes `cache_residency_gate` or `events`, so eviction and commits never wait on each other.

## Alternatives

- **Release commits on trim** (drop trimmed ids from `events` after each pass): leaves the 10,500
  since-reset commits resident and rebuilds the indexes under the `events` write lock per pass.
- **Keep commits in `events` on replicas and memory-only stores:** event-level answers would differ between
  a writer and its replicas.
- **Serialize `flush_tenant` per tenant** instead of keyed in-flight entries: a size flush on the ingest
  path would wait behind a timeout flush's write.
- **A flush lock taken by restore:** stalls restores behind flushes; the pending-first order needs none.
- **Replica keeps every commit it loads:** the archived journal (28,836 commits before the trim) would stay
  in a replica's memory; the WAL tail is the only part its archive cannot serve.
- **Fold peer-sync commits into the peer's model:** a peer's own versions interleave with the source's and
  break continuity; a model sync needs its own design.

## Security and privacy

No new data is stored or sent. Commits stay in the tenant's WAL and archive. C2 closes RESP `XADD`, archive
work called without `protect_ingest`, and embedded peer sync as ways to forge journal entries. Excluding
commits from event-level reads narrows what a tenant reads; read-model rows stay readable through their
endpoints and live subscribers keep the stream they have.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| WAL append of a commit (unchanged) | Core volume | no (durable record) | the model's tenant |
| Storage append and Parquet write of a commit (unchanged) | Core volume | no | same |
| Commits out of `events`; `resident_commits` on replicas and memory-only stores (C1, C5) | Core memory | yes, by redeploy | same |
| In-flight entries during a flush (C4) | Core memory | yes | same: a miss refuses restore |
| Checkpoint keeps the WAL while a pre-seal flush is in flight or failed (C4) | Core volume | yes: next checkpoint retires it | every tenant: a larger WAL until then |
| Recovery placing commits (C5) | Core volume | no | same: a dropped commit loses a revision |
| Refusing commits and `read-model:` entities on public ingest and peer sync (C2) | API, RESP, embedded | yes, by redeploy | clients writing them; none found outside Core |
| Webhook dispatch of a commit: primary only, not recovery or followers (C1) | outbound HTTP | no (delivered) | webhook receivers |
| Broadcast of a commit: primary and replicated, not recovery (C1) | WebSocket, in-process | no (delivered) | live subscribers |
| Cache entry removed after a replicated, refreshed or post-WAL-failed commit (C3) | Core memory | yes | same: next read restores |
| Cache budget, `total_ingested`, `storage_events_total` stop counting commits (C5, C1) | accounting | yes | every tenant: eviction order changes |
| Event-level reads and event search exclude commits (C7) | API responses, search index | yes, by redeploy | clients reading commits that way; none found |
| New gauges and counters (C6, C8) | metrics | yes | none |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(journal)` pending → archive → `resident_commits` | Memory | Deterministic I/O | no |
| `FOLD(journal)` | Execution, pure | Deterministic function | no |
| `RESOLVE(entity_version)` | Memory | Deterministic, budgeted I/O | no |
| `VERIFY(internal_commit)` | Normative | Deterministic checkpoint | no |
| `VERIFY(restore_complete)` | Normative | Deterministic checkpoint | no |
| `VERIFY(checkpoint_flushed)` | Normative | Deterministic checkpoint | no |
| `VERIFY(recovery_flushed)` | Normative | Deterministic checkpoint | no |
| `VERIFY(notify_mode)` | Normative | Deterministic checkpoint | no |
| `INGEST(commit)` | Execution | Deterministic action | **yes** |
| `NOTIFY(commit)` webhooks and broadcast | Execution | Deterministic action | **yes** |
| `CACHE(ReadModel)` after restore | Execution | Deterministic action | **yes** |
| `RETIRE(wal segments)` at checkpoint | Execution | Deterministic action | **yes** |
| `TRUNCATE(wal)` after recovery | Execution | Deterministic action | **yes** |

Bindings, closed: `INGEST(commit)` takes `{event: Event where type == MODEL_EVENT, expected_version: u64}`
and returns `Result<u64, CommitError>`. `NOTIFY` takes `{event, mode: Primary | Replicated | Recovery}`.
`CACHE` takes `{key: tenant/name, model: ReadModel, entity_version: u64 | Unresolved}`. `RETIRE` takes
`{active_segment, recorded_flush_ids: Set<u64>, flush_failures_at_seal: u64}`. `TRUNCATE` takes
`{buffered: usize, wal_new: usize, flush: Result, feed_sync: Result}`.

### Taint and sinks

Sources: client JSON (commit payloads, and any event a client sends with type `MODEL_EVENT` or a
`read-model:` entity), archive and WAL contents, a peer's events, the leader's replicated events, a
concurrent flush.

| Sink | Cleared by | Check |
|---|---|---|
| `INGEST(commit)` | `VERIFY(internal_commit)` | the call came through `ingest_internal_commit`; `ingest`, `ingest_batch`, `ingest_with_expected_version_cancellable` and peer sync refuse `MODEL_EVENT` and `read-model:` entities |
| `NOTIFY(commit)` | `VERIFY(notify_mode)` | webhooks only in `Primary`; broadcast only in `Primary` and `Replicated`; nothing in `Recovery` |
| `CACHE(ReadModel)` | `VERIFY(restore_complete)` | continuity from the newest reset or revision 0; folded `revision` ≥ entity version when it resolved |
| `RETIRE(wal segments)` | `VERIFY(checkpoint_flushed)` | every flush id recorded at the seal has left `in_flight` and `flush_failures` is unchanged |
| `TRUNCATE(wal)` | `VERIFY(recovery_flushed)` | `buffered == wal_new` over the recovered list, `flush_storage` `Ok`, `sync_feed_log` `Ok` |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| commit on a public ingest path or peer sync | path, tenant, entity | refused with `InvalidInput`, nothing written |
| restore short of the entity version | entity, folded and entity revision; `restore_refused_total` | `StorageError`; not cached; next access retries |
| entity version unresolved at restore | entity; `tail_check_skipped_total` | tail check skipped; continuity check applies |
| post-WAL commit failure | entity, error | cache entry removed; error returned; next access restores |
| checkpoint with a pre-seal flush in flight or failed | flush ids, failure count | WAL kept; checkpoint error logged; next checkpoint retries |
| recovery not flushed or feed log not synced | buffered vs wal_new, error | WAL kept; next boot or checkpoint retries |

### ISA test matrix

| Case | Expectation |
|---|---|
| commit through RESP `XADD`, `ingest`, `ingest_batch`, `ingest_with_expected_version` | refused; nothing in WAL, batch or memory |
| commit through embedded peer sync | refused |
| commit through `commit_model` | placed in the batch; not in `events`; webhook and broadcast once |
| recovery replays a commit | in Parquet after boot; no webhook, no broadcast, no metric increment |
| follower applies a replicated commit | placed; broadcast once; no webhook; follower's cached model removed |
| two overlapping flushes of one tenant during a restore | journal complete |
| a flush renames between the pending read and the archive listing | journal complete |
| a commit missing from every source | refused, not cached, counter increments |
| `ensure_version_for_entity` returns `ArchiveIndexIncomplete` | restore succeeds on continuity; skip counter increments |
| storage append fails after the WAL append, then the next commit | first returns an error and removes the cache entry; second succeeds without `VersionConflict` |
| checkpoint while a pre-seal size flush is in flight, flush then fails | sealed segments kept; commit recovered after a crash |
| checkpoint while a pre-seal size flush is in flight, flush succeeds | segments retired after it finishes |
| replica refreshes twice over the same WAL | `resident_commits` entries and ledger bytes unchanged |
| replica refresh after the writer flushes and retires the WAL segment | the commit leaves `resident_commits`; replica restore equals the writer's model |
| memory-only store: evict every tenant, restore | model equal to before |
| hydration of a tenant with commits | `events` holds none; their payloads are not decoded; `tenant_loader` bytes exclude them |
| event search catch-up over a store with commits | `search` ledger owner unchanged by commits; no rescan from count drift |
| writer and replica answer every C7 surface for the same data | identical answers |

## Testing

- **Unit (`apps/core/src`):** `place_commit` modes; the refusal on each public path; `pending_for_entity`
  with overlapping in-flight entries; the checkpoint wait and failure counter; hydration filter;
  `resident_commits` insert-if-absent and WAL-set replacement; restore read order, dedupe and tail check.
- **Integration (`apps/core/tests/`):** every ISA matrix row; writer versus replica equality over C7;
  memory-ledger totals on writer and replica (C8, Acceptance 2).
- **Measurement:** the `heap_replay` fixture with a commit-heavy model, ledger owners before and after.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| C1–C2 placement and refusal | rock | the four-path refusal and notification-mode tests |
| C3 cache coherence | sand | the follower, refresh and post-WAL-failure tests |
| C4 in-flight and checkpoint | sand | the overlapping-flush and checkpoint-failure tests |
| C5 replica and hydration | sand | the refresh-idempotence and WAL-retire tests; the hydration decode filter measured on the fixture |
| C6 restore | sand | the two flush-window tests and the tail-check tests |
| C7 event-level reads and search | sand | the writer-versus-replica equality test and the search ledger test |
| Effect on Core memory | sand | `events.resident` and `read_model_commits` before and after deploy |

## Acceptance

1. `cargo test -p allsource-core` runs every ISA matrix row and the Testing cases, and passes.
2. On the `heap_replay` fixture with a commit-heavy model, after hydration: the ledger's `events.resident`
   falls by at least the commits' `resident_bytes`; `read_model_commits` is 0 on the archive-backed store;
   `search` and `read_models` do not grow; on a replica over the same files, `read_model_commits` holds only
   the WAL tail. Every read-model endpoint answers identically (revision, reset_revision, rows hash).
3. After deploy, against the last value before it: `allsource_resident_structure_entries{structure="events"}`
   falls by the resident commit count (about 10,500), `allsource_core_ledger_owner_bytes{owner="events.resident"}`
   falls by at least 0.79 GB, `read_model_commits` reads 0, and over the following week
   `restore_refused_total` and `tail_check_skipped_total` stay at 0 and `events.resident` no longer rises
   with commit traffic.

## Known limits

- Durable consumer cursors are positions in `events`. Removing commits shifts later positions once at
  deploy, so a consumer whose ack counted commits may skip or replay events on its next replay. Lazy
  hydration already makes these positions depend on the restart.
- A tenant TTL shorter than a model's journal since its newest reset breaks that model's restore, before
  and after this change. No production tenant other than `system` has a TTL.
- A compaction that removes a file during a restore's archive visit fails that restore; the next access
  retries. This is today's behaviour.

## Findings from r3a and r3b

| Finding | Resolved in |
|---|---|
| r3a-1 one in-flight slot per tenant overwritten by overlapping flushes | C4 keyed in-flight entries; matrix row |
| r3a-2, r3b-3 recovery and followers re-send webhooks | C1 modes; inventory rows; matrix rows |
| r3a-3, r3b-4 `resident_commits` not deduplicated | Terms (insert-if-absent), C5 WAL-set replacement; matrix row |
| r3a-4 refusal missing on `ingest_with_expected_version`; Context contradiction | C2; Context names `ingest_with_expected_version` as today's call |
| r3a-5 peer-sync commit during restore | C2 peer sync refuses commits; C3 for the remaining non-`commit_model` paths |
| r3a-6 stale cache after a post-WAL error | C3 `CommitError::AfterWal`; matrix row |
| r3a-7 checkpoint retires WAL under an in-flight flush | C4 `VERIFY(checkpoint_flushed)`; matrix rows |
| r3a-8, r3a-9, r3a-11 trim VERIFY, cold-tier write, trim lock order | Phase B shipped in #455 under the retention design; out of scope |
| r3a-10 `storage_events_total` is a gauge of `events.len()` | C1 (not touched by placement) |
| r3a-12 tail-check I/O under the `read_models` mutex | C6 step 1 resolves before the mutex |
| r3a-13 `shared_read_model_sync.rs` forged commit | C7 names it; it asserts refusal |
| r3b-1 peer sync cannot and should not carry commits | C2 |
| r3b-2 event search keeps indexing commits | C7; matrix row |
| r3b-5 replica would hold the whole archived journal | C5 WAL tail only; Alternatives |
| r3b-6 acceptance would miss memory moving elsewhere | Acceptance 2 checks ledger owners on writer and replica |
| r3b-7 confidence conditions miss side channels | Confidence rows C3–C7 |
| r3b-8 durable consumer cursors shift | Known limits |
| r3b-9 lock order read as holding the batch mutex | Lock order: batch mutex released before the archive visit |
| r3b-10 "held nowhere in memory" overstated | Decision and C7: batch, in-flight and the bounded ring |
