# Read-model commits out of the resident set: design draft

Date: 2026-12-05. Status: draft, not approved. Split from the
[read-model retention design](2026-12-05-read-model-retention-design.md) after its third review round; that
flow now covers the trim only. This draft is version 3 of the combined design. Its open findings are in
reviews r3a and r3b (`2026-12-05-read-model-retention-design-review-r3a.md`, `-r3b.md`): overlapping flushes
overwrite the in-flight slot, recovery and followers would re-send webhooks, embedded peer sync cannot carry
commits, event search keeps indexing commit payloads, `resident_commits` needs id dedupe and a WAL-tail-only
scope on replicas, the checkpoint can retire WAL segments while a flush is in flight, and a failed ingest after
the WAL append leaves a stale cached model. The next flow starts from these.
Evidence: [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md),
[measurements](../reports/data/2026-12-05-read-model-retention-measurements.json).

## Decision

Read-model commits (`allsource.read_model.committed`, `MODEL_EVENT`) never enter the resident event set
(`events` and its index) on any store, so every event-level reader treats them the same way everywhere. On a
writable store with Parquet storage they are held nowhere in memory: durable in the WAL and Parquet as today,
read back by restore from storage's batch and in-flight slot first and the archive second. Read-only
replicas and stores without storage keep them in a separate per-model map, `resident_commits`, because memory
is their only complete copy. Restore refuses a journal short of the entity's version. A trim pass removes a
model's commits older than its newest reset when the model folded from that reset equals the model already
cached. Read-model and view endpoints do not change; event-level reads stop returning commits; live
subscriptions and webhooks keep receiving them.

## Context

- **Write:** `commit_model` (`apps/core/src/store_read_model.rs:322-388`) holds the `read_models` mutex, folds
  the commit into the cached `ReadModel`, and calls `ingest_with_expected_version` (`store.rs:782-854`):
  `cache_residency_gate` (read), `durability_gate` (read), the `entity_versions` entry lock with the WAL
  append, then `ingest_post_wal` (`store.rs:859-920`), which takes `events.write()`, indexes, runs projections
  and pipelines, appends to storage under `storage.read()`, pushes into `events`, charges `events_resident`,
  updates ingest metrics, broadcasts, dispatches webhooks, and updates the geo index and schema evolution.
- **Other ingest paths** keep their own copies of the post-WAL sequence: `ingest` (`store.rs:947-1055`),
  `ingest_batch` (`:1101-1179`) and `ingest_replicated` (`:1197-1279`, from `wal_receiver.rs:463,539`; skips the
  storage append when `read_only`). RESP `XADD` calls `store.ingest` without `protect_ingest`
  (`infrastructure/resp/commands.rs:150-166`), unlike the HTTP handlers (`web/api.rs:259,372,414,466`); embedded
  peer sync re-ingests through `store.ingest` (`embedded/core.rs:471,782`).
- **Read:** read-model and view answers come from the cached `ReadModel`. Commits are read only by
  `read_model_journal` (`:260-289`: the archive via `visit_retained_entity`, whose file list is fixed when the
  visit starts, `storage_retained_entity.rs:81-82`; then resident `events`) when `restore_read_model`
  (`:291-304`) rebuilds a model missing from the 32-entry, 64 MiB cache. Restore checks per-commit continuity
  only, never the last revision.
- **Flush:** `flush_tenant` takes a batch under the batch mutex, releases it, writes, renames, and re-inserts
  only on failure (`storage.rs:477-500`); callers hold only `storage.read()`, including the size flush inside
  `append_event` (`:345-348`).
- **Load:** hydration splices archived events through `append_loaded_event` (`store.rs:2438-2475`), which also
  charges `tenant_loader.add_bytes` and `total_ingested`. Boot recovery pushes WAL events into `events`, bumps
  versions by `+= 1` (`store.rs:629-633`), re-buffers `events.iter().skip(events.len() - wal_new)`, flushes,
  syncs the feed log, and truncates only if `buffered == wal_new` (`store.rs:672-717`); read-only stores skip
  this. Replicas load the writer's WAL tail through `refresh_from_disk` → `append_loaded_event`
  (`store_refresh.rs:103-119`) and never write files.
- **Storage-less stores** (`EventStore::new()`, WAL-only config) have `storage: None`; memory is the only copy
  (`store.rs:2296-2299`).
- **Versions:** `ensure_version_for_entity` (`store.rs:1885-1935`) resolves an entity's version from the
  manifest under `version_index_limits` and can return `ArchiveIndexIncomplete`.
- **Archive rewrites:** `erasure::rewrite` (`erasure.rs:205-260`) takes `archive_mutation_guard` and
  `archive_directory_guard`, checks the source is unchanged, writes a temporary file, and renames it over the
  original path, so the version manifest's `covered` keys stay valid (`version_manifest.rs:37,85-91`,
  `storage_retained_entity.rs:180-190`).
- **Compaction TTL** drops events by timestamp (`compaction.rs:1055-1066`) and selects fully expired snapshots
  by name range (`:832-870`).

Measured on Longhand's tenant: 3 models, 28,836 commits, 440.9 MB journal, 50.0 MB folded state, 329.8 MB
(74.8%) before each model's newest reset, ≥ 1,296 MB of resident payload trees.

## Design

### Terms

- **Commit:** an event of type `MODEL_EVENT`. **Model entity:** `read-model:<sha256(tenant, name)>`.
- **Newest reset:** the highest `version` of a commit on a model entity whose payload has `reset: true`.
- **Journal:** a model entity's commits in `(version, id)` order, deduplicated by id.
- **Archive-backed store:** `storage.is_some() && !read_only`.
- **`resident_commits`:** a map from model entity to its commits, held only on stores that are not
  archive-backed, charged to the memory ledger under the `read_models` owner.

### Phase A: commits out of the resident event set

1. **One commit branch.** `ingest_post_wal`, `ingest_replicated`, `ingest` and `ingest_batch` route a commit
   to one function, `place_commit`, that never takes `events.write()`: no index, projections, pipelines,
   `events` push, `events_resident`, geo index or schema evolution. It appends to storage when the store
   writes storage, inserts into `resident_commits` when the store is not archive-backed, updates the ingest
   metrics (`events_ingested_total`, `events_ingested_by_type`, `storage_events_total`) as today, broadcasts,
   and dispatches webhooks. WAL append and the version bump before it are unchanged.
2. **Who may write commits.** `ingest` and `ingest_batch` refuse a commit or any `read-model:` entity unless
   called through `ingest_internal_commit`, which `commit_model` and embedded peer sync use. That closes RESP
   `XADD` and any other path that reaches the store without `protect_ingest`.
3. **Hydration.** `append_loaded_event` for a commit calls `observe_entity_version`, inserts into
   `resident_commits` when the store is not archive-backed, and returns without splicing, charging neither
   `tenant_loader.add_bytes` nor `total_ingested`. `refresh_from_disk` reaches this path, so replicas hold the
   writer's WAL-tail commits in `resident_commits`.
4. **WAL recovery.** Recovery collects every recovered event into one list. Commits set their version with
   `observe_entity_version` (the version they carry) and go to `place_commit`; other events take today's path.
   Truncation needs `flush_storage` `Ok`, every recovered tenant's batch and in-flight slot empty, and
   `sync_feed_log` `Ok`, replacing the `buffered == wal_new` count. Read-only stores keep today's path, with
   commits going to `resident_commits`.
5. **In-flight slot.** `flush_tenant` moves the taken batch into a per-tenant `in_flight` slot under the batch
   mutex, writes and renames the file, then clears the slot (on failure, re-queues as today and clears the
   slot). `pending_for_entity(tenant, entity)` returns clones of that entity's events from the batch and the
   slot, under the batch mutex.
6. **Restore order.** `read_model_journal` reads, in this order: `pending_for_entity`, then the archive, then
   `resident_commits`. Events only move batch → slot → file, and restore holds the `read_models` mutex so no
   commit for this model arrives meanwhile, so a commit absent from the first read is in a file the later
   archive listing sees. While reading, the journal keeps the highest reset version seen and drops commits
   below it, so pre-reset commits are not held.
7. **Tail check.** After folding, restore calls `ensure_version_for_entity`. If it resolves, the folded
   `revision` must be at least `get_entity_version(entity)`, else
   `StorageError("read model journal is incomplete")` and nothing is cached. If it returns
   `ArchiveIndexIncomplete`, restore skips the tail check, keeps the continuity check, and counts
   `allsource_read_model_tail_check_skipped_total`; read-model reads still answer, as today.
8. **Event-level reads.** With commits out of `events` on every store, every reader of the resident set
   stops seeing them in the same way, including `snapshot_events` (EventQL, GraphQL), `stats` and
   `stats_for_tenant`, `list_streams` / `list_streams_for_tenant` / `stream_sizes`, `list_event_types*`,
   `get_event_by_id` / `resident_event_for_tenant`, `entity_state` / `entity_state_at` / `get_snapshot` /
   `reconstruct_state_for_tenant` on `read-model:` entities, `events_after_offset` consumers, projection
   backfill and reset, replay, analytics and event search. The paths that read the archive directly
   (`/api/v1/events/query` strict mode, history reads, archive-backed `get_event_by_id`) filter `MODEL_EVENT`
   out. Live subscriptions (`subscribe_events`, WebSocket) and webhooks keep receiving commits, as today.
   `total_ingested` stops counting commits. No caller in `apps/`, `sdks/` or `crates/` reads commits through
   the excluded paths (only `protect_ingest` tests and `apps/core/examples/heap_replay.rs`).

Lock order, commit path: `read_models` mutex → `cache_residency_gate` (read) → `durability_gate` (read) →
`entity_versions` entry → `storage.read()` → batch mutex, then `resident_commits` on non-archive-backed
stores; no `events` lock. Restore: `read_models` mutex → `cache_residency_gate` (read) → `storage.read()` →
batch mutex → archive visit → `resident_commits` → `ensure_version_for_entity` (budgeted archive I/O).

### Phase B: trim before the newest reset

1. **Candidate scan**, per tenant after compaction, streamed batch by batch under a maintenance read budget
   (`ArchiveReadLimits::maintenance()`, a new named budget with its own decoded-byte and time limits): from
   each commit row it keeps only `(entity, version, id, reset)`, decoding the payload into a struct with only
   `reset`. A model entity with any decode failure is not trimmed. Candidates are an entity's commits with
   version below its newest reset R.
2. **VERIFY before any file changes**, per entity: the expected model is the one in the cache (restored
   through A6–A7 if absent, at the entity's current version). Fold B starts at the reset commit R, seeds
   `revision` from its `expected_revision`, and folds commits ≥ R from the same sources as A6. Rows,
   versions, revision, reset_revision, checkpoint and ready of fold B must equal the expected model.
   Otherwise the entity is refused and logged. Only commits ≥ R are decoded in full, 45.9 MB for the active
   model, under the maintenance budget.
3. **Rewrite** with `erasure::rewrite` and a trim transform that drops the cleared candidate rows: same guards
   as compaction and erasure, source checked unchanged, renamed over the original path, so the manifest's
   `covered` keys stay valid and no reader sees both files or neither. A file whose rows are all candidates is
   rewritten with zero rows, as erasure does. When a cold tier is configured, the dropped rows are written
   there before the rename.
4. Any read, decode, write or rename error leaves the original in place; the next pass retries.
5. **Restore from the newest reset**: A6 already drops commits below the newest reset seen; the fold starts at
   that reset with `revision` from its `expected_revision`. A journal with no reset starts at
   `expected_revision == 0` as today.

## Alternatives

- **Release commits from `events` after flush** (`compact_entity_tokens`, `store.rs:1547-1618`): a full index
  rebuild under the write lock per release. Rejected.
- **Keep commits in `events` on replicas and storage-less stores:** answers would differ between a writer
  and its replicas on every event-level surface. Rejected for `resident_commits`.
- **A flush lock taken by restore:** stalls restores behind flushes. Rejected for the pending-first order.
- **Exempt commits from TTL:** fully expired snapshots would be re-selected and rewritten on every pass.
  Rejected; recorded under Known limit.
- **Snapshot commits; a latest-state file per model; no-op change elision:** as in the proposal. Rejected or
  deferred.

## Security and privacy

No new data is stored or sent. Commits stay in the tenant's own archive and WAL. A2 removes a way to forge
journal entries through RESP or other paths without `protect_ingest`. Excluding commits from event-level reads
narrows what a tenant can read; read-model rows stay readable through their endpoints, and subscribers keep
the live stream they had. Trim deletes only rows the tenant's own newest reset has made unreachable, after a
fold proves it, and archives them first when a cold tier exists.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| WAL append of a commit (unchanged) | Core volume | no (durable record) | the model's tenant |
| Storage append of a commit (unchanged) | Core volume | no | same |
| In-flight slot during flush (A5) | Core memory | yes | same: a miss refuses restore |
| Commits out of `events`; `resident_commits` on non-archive-backed stores (A1, A3) | Core memory | yes, by redeploy | same |
| Refusing commits and `read-model:` entities on public ingest (A2) | API, RESP | yes, by redeploy | any client writing them; none found outside Core |
| Recovery placing commits and the new truncate condition (A4) | Core volume | no | same: a dropped commit loses a revision |
| Cache budget and `total_ingested` stop counting commits (A3, A8) | memory accounting | yes | every tenant: eviction order changes |
| Event-level reads exclude commits (A8) | API responses | yes, by redeploy | clients reading commits that way; none found |
| Trim rewrite of archive files (B3) | Core volume, cold tier | no without a cold tier | the model's tenant |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `DECODE(commit.reset)` | Memory | Deterministic parse of tenant JSON | no |
| `LOAD(journal)` pending → archive → `resident_commits` | Memory | Deterministic I/O | no |
| `FOLD(journal)` | Execution, pure | Deterministic function | no |
| `VERIFY(internal_commit)` | Normative | Deterministic checkpoint | no |
| `VERIFY(restore_complete)` | Normative | Deterministic checkpoint | no |
| `VERIFY(trim_preserves_model)` | Normative | Deterministic checkpoint | no |
| `VERIFY(recovery_flushed)` | Normative | Deterministic checkpoint | no |
| `INGEST(commit)` | Execution | Deterministic action | **yes** |
| `CACHE(ReadModel)` after restore | Execution | Deterministic action | **yes** |
| `TRUNCATE(wal)` after recovery | Execution | Deterministic action | **yes** |
| `REWRITE(archive file)` | Execution | Deterministic action | **yes** |

Bindings: `DECODE` reads the payload into `{reset: bool}` (serde, unknown fields ignored) or fails.
`REWRITE` takes `{file, rows_to_drop: [event_id]}`, every id a cleared commit of one tenant. `CACHE` takes a
folded `ReadModel` and its entity. `INGEST(commit)` takes one `Event` of type `MODEL_EVENT`.

### Taint and sinks

- **Sources:** client JSON (commit payloads, and any event a client sends with type `MODEL_EVENT`), archive and
  WAL contents, a concurrent flush.

| Sink | Cleared by | Check |
|---|---|---|
| `INGEST(commit)` | `VERIFY(internal_commit)` | the call came through `ingest_internal_commit`; public `ingest`/`ingest_batch` refuse `MODEL_EVENT` and `read-model:` entities |
| `CACHE(ReadModel)` | `VERIFY(restore_complete)` | continuity from revision 0 or the newest reset; folded `revision` ≥ the entity version when it resolves |
| `TRUNCATE(wal)` | `VERIFY(recovery_flushed)` | `flush_storage` `Ok`, every recovered tenant's batch and in-flight slot empty, `sync_feed_log` `Ok` |
| `REWRITE(archive file)` | `VERIFY(trim_preserves_model)` | fold B from the newest reset equals the cached model for every entity touched, before any file of the pass changes; no decode failure in the entity |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| commit on a public ingest path | path, tenant, entity | refused with `InvalidInput` |
| restore short of the entity version | entity, folded and entity revision | `StorageError`; not cached; next restore retries |
| entity version unresolved at restore | entity | tail check skipped, counted; continuity check applies |
| fold B differs from the cached model | tenant, entity, first differing field | entity skipped, `read_model_trim_refused` logged; files untouched |
| recovery not flushed or feed log not synced | tenants with events left, sync error | WAL kept; next checkpoint retries |

### ISA test matrix

| Case | Expectation |
|---|---|
| flush between take and rename during restore | journal complete |
| flush that renames between the pending read and the archive listing | journal complete |
| a commit missing from every source | refused, not cached |
| `ensure_version_for_entity` returns `ArchiveIndexIncomplete` | restore succeeds on continuity; counter increments |
| commit through RESP `XADD`, `ingest`, `ingest_batch` | refused |
| commit through embedded peer sync | accepted through `ingest_internal_commit` |
| trim, entity with a decode failure | nothing dropped for it |
| trim, fold B differs from the cache | entity refused, files untouched |
| trim, two passes with a reset arriving between them | second pass trims to the new reset; folds equal |
| trim, file whose rows are all candidates | rewritten with zero rows; history-certified read still succeeds |
| recovery, crash between commit and flush | commit in Parquet after reboot; WAL truncated only then |
| recovery, flush fails, then a commit | WAL kept; commit succeeds without `VersionConflict` |

## Testing

- **Unit:** `place_commit` from all four ingest paths; the public-ingest refusal; `append_loaded_event` for
  commits; `pending_for_entity`; pending-first journal order; reset pruning while reading; the tail check and
  its skip; the trim candidate scan's decode.
- **Integration (`apps/core/tests/`):** every ISA matrix case; storage-less store: evict and restore keeps the
  model; read-only replica: writer commits, replica refreshes before the writer flushes, replica restore
  equals the writer's model; writable follower: commits not resident, model restores; writer and replica
  give identical answers on every A8 surface; a history-certified read after a trim.
- **Measurement:** `allsource-inspect read-models` and `text-storage` on the archive copy before and after a
  trim; the `heap_replay` fixture with a commit-heavy model.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| A1–A3 | sand | the four-path, replica, storage-less and follower tests |
| A4 recovery | sand | the crash and failed-flush recovery tests |
| A5–A7 | sand | the two flush-window restore tests |
| A8 | sand | the writer-versus-replica equality test over every surface |
| B | sand | a prototype over the archive copy: trimmed bytes and fold equality for the three models |
| Effect on Core RSS | sand | `allsource_process_resident_bytes` before and after deploy |

## Acceptance

1. `cargo test -p allsource-core` covers every case in Testing and the ISA matrix, and passes.
2. On a store hydrated from the archive copy, `resident_structures()` events bytes drop by at least the
   commits' share (≥ 1,296 MB of trees measured); for each of the three models every read-model endpoint
   answers identically (revision, reset_revision, rows hash), and the restored revision equals
   `get_entity_version(model entity)`.
3. After a trim of the archive copy, `allsource-inspect read-models` reports `bytes_before_last_reset: 0` and
   the same `state_bytes`, `rows` and per-model revision.
4. After deploy, `allsource_resident_structure_bytes{structure="events"}` and `allsource_process_resident_bytes`
   fall, and restore refusals (`read model journal is incomplete`) and tail-check skips stay at zero.

## Known limit

A tenant TTL shorter than a model's journal since its newest reset breaks that model's restore, today and
after this change: TTL retention drops commits by timestamp. No production tenant other than `system` has a
TTL today.
