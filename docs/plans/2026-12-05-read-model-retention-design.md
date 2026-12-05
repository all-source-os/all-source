# Read-model commit retention: design

Date: 2026-12-05. Brief: [2026-12-05-read-model-retention-brief.md](2026-12-05-read-model-retention-brief.md).
Evidence: [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md),
[read-model measurements](../reports/data/2026-12-05-read-model-retention-measurements.json),
[text storage measurements](../reports/data/2026-12-05-text-storage-measurements.json).
Review history: rounds 1–3 (r1a … r3b) reviewed a design that also moved commits out of the resident event
set; after round 3 the owner split it, and that change continues from
[the draft](2026-12-05-read-model-resident-commits-design-draft.md). The trim design's reviews are t1a … t6b,
resolved below.

## Decision

Two steps, shipped in order.

1. **Restore from the newest reset.** Restore folds a model's journal from its newest reset instead of from
   revision 0. Read-only; safe to roll back.
2. **Trim**, behind `ALLSOURCE_READ_MODEL_TRIM` (default off), enabled only after step 1 runs on every Core
   machine. A maintenance pass on the leader removes each model's commits older than its newest archived reset,
   from the files it can rewrite, after a continuity check and two folds show the removal cannot change the
   model. A per-tenant trim record is written before any file changes and marked complete after. After the
   first trim, rollback is only to a release that has step 1.

Commits stay resident and are written exactly as today; no ingest path changes. On Longhand's tenant the
candidates are 329.8 MB of 440.9 MB of commit JSON (74.8% of the bytes; 19,859 of 28,836 commits). What the
first pass removes is the part of that in files the rewrite can reach, which `--check-trim` reports. If that
part is small, step 1 ships alone and step 2 is not bet.

## Context

- **Commits** (`allsource.read_model.committed`, `MODEL_EVENT`) are written by `commit_model`
  (`apps/core/src/store_read_model.rs:322-388`) under the process-wide `read_models` mutex and held resident
  like any event. Every read-model and view answer comes from the cached `ReadModel`; on a cache miss, reads
  and writes both rebuild it through `with_model` → `restore_read_model` (`:291-304, 401-416`), which reads the
  journal with `read_model_journal` (`:260-289`, strict budget, a cloned `Vec<Event>` sorted by
  `(version, id)`). Restore checks continuity from revision 0.
- **A reset clears the model.** `ReadModel::apply` with `reset: true` clears `rows`, `versions` and `bytes` and
  sets `reset_revision` (`store_read_model.rs:176-182`); `revision`, `checkpoint` and `ready` are overwritten
  by every commit (`:212-214`). State after a reset commit therefore depends on earlier commits only through
  `revision`, which the reset commit's `expected_revision` carries. `MAX_MODEL_BYTES` (32 MiB, `:25`) bounds
  serialized row bytes, not the heap of the `Value` trees; on this tenant commit payload trees are 2.94× the
  JSON (1,296,011,420 tree bytes for 440,884,867 JSON bytes), and an `Event` decode peaks at 8.25× the text
  (`archive_budget.rs:33-40`).
- **Archive reads.** Files are listed in path order (`storage.rs:1988`); compaction sorts merged events by
  timestamp (`compaction.rs:1136`), so no file order is `(version, id)` order. Row groups are pruned by
  `entity_id` min/max statistics only (`storage.rs:1796-1807`), so a `read-model:` id passes nearly every row
  group. `visit_retained_selection` decodes the whole batch, payload included, then filters and charges only
  selected bytes (`storage_retained_entity.rs:93-95, 107-150`). `ArchiveReadLimits` has seven fields and
  `ArchiveReadBudget` only accumulates (`archive_budget.rs:15-58, 151-192`); no maintenance profile exists.
- **Strict archive slot.** `web/archive_work.rs` keeps a private static `SLOTS` pool: one active slot in
  production, 16 waiters, and a 5 s `RESPONSE_TIMEOUT` after which a waiter fails with `QueueFull`
  (`archive_work.rs:18-24, 123-150`; `apps/core/fly.toml:34-36`). Conditional appends that read the archive,
  retained, history and prefix queries take it.
- **Version manifest:** `_version_manifest.json` holds each entity's highest archived version, a max that only
  rises, and the set of covered file keys (`version_manifest.rs:32-38, 73-92`). Certified history requires the
  covered set to equal the listed files (`storage_retained_entity.rs:187-190`), so the trim never deletes a
  file.
- **Event feed** addresses archived events as `Locator::Archive { file, row }` (`store_feed.rs:388, 745`).
  `feed_payloads` reads by locator; on a miss it remaps once from a fresh key scan and reads again; on a second
  miss it drops the tenant's feed index and fails with "feed archive changed; retry" (`store_feed.rs:658-666`),
  and the rebuilt index takes a new epoch (`:97, 455-457`). A row past the end of an existing file is an
  untyped `StorageError` (`storage_feed.rs:143-146`) that `read_feed_payloads` propagates
  (`store_feed.rs:715-716`). Commits are never feed candidates (`store_feed.rs:385, 401, 496, 513`).
- **Archive rewrites.** `erasure::rewrite` (`erasure.rs:205-262`, `pub(super)`) takes the non-reentrant
  `archive_mutation_guard` and the directory guard, refuses a source over its byte limit or with more than one
  hard link (`regular_file_within`, `:150-154, 223`), checks the source unchanged by inode, device, length and
  mtime (`unchanged`, `:178-187`) plus a digest, writes `.erasure-<uuid>.pending` (`:229`), renames it over the
  original path, fsyncs the partition directory (`:249-252`), and returns without renaming when nothing was
  removed (`:238-243`). A crash leaves the temporary; only the non-crash paths remove it (`:255-260`), and boot
  cleanup removes only `.parquet.tmp` (`storage.rs:771`). It takes no expected fingerprint. `erase_parquet_file`
  passes `MAX_FILE_BYTES` = 64 MiB (`:31, 352`), refuses files declaring more than `MAX_DECODED_BYTES` =
  128 MiB (`:35, 374-376`), builds on `ErasureScope`, which refuses `.` in a tenant id that storage allows
  (`erasure.rs:64-66`, `storage.rs:1749-1775`), and writes with default `WriterProperties` apart from
  compression (`:389`). The module doc says it is offline-only (`erasure.rs:1-4`). The offline erasure
  inventory accepts only `_version_manifest.json*` and partition directories in a tenant directory and fails
  anything else (`erasure_inventory.rs:221-234`); `Derived` items are deleted by erasure apply and `Sidecar`
  items kept (`erasure_maintenance.rs:231-235`).
- **File sizes.** Archive outputs are split at `ArchiveReadLimits::default().max_file_bytes` = 32 MiB
  (`storage.rs:714-721`); `CompactionConfig`'s 128 MB target and 256 MB maximum (`compaction.rs:208-209`) are
  read only by a test (`:1551-1552`). The compaction sweep, which holds `archive_mutation_guard` for the whole
  tenant (`compaction.rs:756`), repacks every legacy file over 32 MiB into bounded `events.repacked.<id>.*`
  outputs, keeping the source as `<source>.original.<id>` and a receipt (`compaction.rs:764-797`,
  `archive_repack.rs:69-221`). A repack whose receipt is durable but whose source was not yet retired is
  pending; the next sweep resumes it by hashing its source and outputs against the receipt
  (`archive_repack.rs:206-216, 254-269`). No code retires receipts. A 32 MiB Snappy file of JSON can declare
  over 128 MiB decoded, and nothing shrinks such a file. Archive listing reads only `.parquet` files
  (`storage.rs:1973-1983`), so backups and temporaries are never hydrated. A compaction group whose inputs hold
  no events is skipped and its inputs kept (`compaction.rs:1032-1038`).
- **Entity state** `/api/v1/entities/{id}/state` returns `version` = the number of events folded
  (`store.rs:2995-3006`); the global `event_counters` projection counts events by type (`store.rs:398`).
- **Replication:** followers write their own archives from shipped WAL entries and refuse writes
  (`is_read_only`, `store.rs:755, 797-798`; `wal_receiver.rs:21-26, 448-453`); a follower caught up by
  snapshot receives the leader's current Parquet files by name, each read whole, and nothing else
  (`wal_shipper.rs:360-401`).
- **Admission:** tenant hydration passes `admit_hydration(tenant, storage)`, which sizes the whole tenant's
  archive itself (`store.rs:1984-2022`) and calls `hydration_admission::admit`.
- **Errors:** event ingest refuses commits and `read-model:` entities with
  `InvalidInput("read model journals require the read-model commit API")` (`web/read_model_api.rs:28-34`).
- **Production:** strict archive reads 805,306,368 decoded bytes and 60 s; tenant cache 2 GiB; no cold tier;
  TTL only for `system`; checkpoint every 60 s; one snapshot already decodes to 149,338,384 B
  (`apps/core/fly.toml:33, 39-49, 53-64`).
- **Measured** on Longhand's tenant: 3 models, 28,836 commits, 440.9 MB journal, 50.0 MB folded state; per model
  `a1745f5e` 224.8 MB (178.9 MB before its newest reset), `8ab9f528` 182.2 MB (150.9 MB), `3ee2d902` 33.8 MB
  (0). Only `a1745f5e` has had commits since 2026-11-24.

## Design

### Terms

- **Model entity:** `read-model:<sha256(tenant, name)>`. **Journal:** its commits in `(version, id)` order,
  deduplicated by id.
- **Archived newest reset R:** the highest-version commit with `reset: true` among the entity's archived
  commits. (Step 1's restore uses the newest reset across archive and resident set.)
- **Candidates:** archived commits with version below R, every copy of each id.
- **Fingerprint:** `(len, mtime, inode, dev)`, the facts `erasure::unchanged` compares.
- **Trim record:** `_read_model_trim.json` in the tenant's storage directory. An unparseable record reads as
  absent, as `VersionManifest::load` does (`version_manifest.rs:43-51`). Per tenant: `files`, a digest of the
  tenant's `.parquet` paths and fingerprints. Per model entity examined: `max_version_seen` (its manifest max
  when indexed) and one of
  - `floor` (R's version, id and `expected_revision`) with `complete` (every reachable file holding a candidate
    was rewritten) and `unreachable` (path, fingerprint and reason of files holding candidates the rewrite
    cannot reach; read by the `read_model_trim_unreachable_bytes` gauge and `allsource-inspect read-models`).
    An entity with a floor and no new candidates keeps its floor.
  - `floor: null`, `complete: true` when the entity has no candidates and never had a floor (no archived
    reset, or R is its first archived commit). It takes the "without a floor" path next pass.
  - `refused: reason`.

### Step 1: restore from the newest reset

`read_model_journal` keeps the highest reset version seen and drops commits below it once seen, from the
archive and the resident set; `restore_read_model` starts its fold there, seeding `revision` from that reset's
`expected_revision`, and checks continuity from there. A journal with no reset starts at
`expected_revision == 0` as today. Step 1 shortens the fold and drops most pre-reset commits as soon as a newer
reset is read; it does not shorten the read or the decode, which the strict budget still charges. Today's fold
becomes a pure exported function, `fold_journal(seed, commits)`, with `seed = (0, empty)` as today; step 2's
fold A and `--check-trim` use it.

### Step 2: trim

**Where and when.** The pass runs only where `is_read_only()` is false (the leader), as its own background
task every `ALLSOURCE_READ_MODEL_TRIM_INTERVAL_SECONDS` (default 3600), never inside `sweep_tenant`. It does not
start when a cold-tier archive is configured (`CompactionConfig.archive`, `compaction.rs:1080-1098`): the trim
drops rows without archiving them, which the brief allows only when no cold tier exists, so such a deployment
counts `read_model_trim_skipped_total{reason="cold_tier"}` and trims nothing. It visits tenants in order with
one 240 s deadline for the whole pass and keeps a cursor. A tenant cut off by the deadline stays the cursor's
next tenant and counts `read_model_trim_skipped_total{reason="deadline"}`; Acceptance 1 requires phases 1 and 2
for Longhand's tenant to fit in 120 s on the archive copy, and if they do not, a per-file index cache keyed by
fingerprint in the record comes into this design before build.

**Sharing the strict slot.** `SLOTS` moves from `web/archive_work.rs` to the store as
`EventStore::archive_slots`, and `archive_work::run` uses it unchanged. The pass takes the active slot only
through a new `archive_slots.try_maintenance()`, which never waits and acquires only when no request is waiting
(all 16 waiter permits free). It holds the slot for one unit at a time: one file in phase 1, one file's
`RowSelection` read in phase 2, one file rewrite. The folds, sorting and record writes run without the slot.
A rewrite unit first takes `archive_mutation_guard` with no wait and the file's directory guard, and only then
`try_maintenance`; if any of the three is busy it releases what it holds, leaves the file for the next pass
(its entities stay incomplete) and counts `read_model_trim_skipped_total{reason="busy"}`. The slot is therefore
never held while waiting on a guard, and a compaction sweep that starts mid-pass makes the trim yield instead of
block. A strict request that arrives during a unit waits for the unit's remainder; it fails with `QueueFull`
when that remainder plus its own work exceeds 5 s (`archive_work.rs:129, 141-145`). `--check-trim` reports each
unit's hold time on the archive copy.

**Memory admission.** A new `EventStore::admit_trim(bytes)` calls `hydration_admission::admit(Archive { bytes,
rows: 0 }, available, Costs { ratio: 1, per_event: 0, reserve })` with the reserve `Costs::from_env()` uses,
where `bytes` is phase 2's estimate for the entity: its commit JSON (held as `RawValue` text) plus two
fold-state estimates. A unit test admits a 413 MB estimate with 2 GB free. Admission is a probe, not a
reservation: a strict restore or a feed scan, which take neither the slot nor admission, can run alongside
phase 2, and the worst case is phase 2's measured peak on top of the 805 MB strict decode limit. A refused
admission skips the entity with `read_model_trim_skipped_total{reason="admission"}`.

1. **Budgets.** Two new profiles in `archive_budget.rs`, each setting all seven fields, each used for a fresh
   `ArchiveReadBudget` whose `timeout` is the pass deadline minus now (a budget measures its timeout from its
   own start and only accumulates, so a fresh one stands in for a release):
   - `maintenance_batch()`: per phase-1 batch of 256 rows; `max_uncompressed_bytes` 64 MiB (≤ 60 MiB of
     commit payload at the 240 KiB limit, plus the predicate columns, which the `ArrowPredicate` charges as it
     evaluates them, since `decoded_payload` sees only the output batch); `max_file_bytes` 256 MiB;
     `max_files` 100,000; `max_entries` 200,000 (one tenant has reached 20,359 files,
     `version_manifest.rs:6-8`); `max_compressed_bytes` and `max_rows` unbounded, since I/O streams one batch at
     a time and the deadline bounds it.
   - `maintenance_entity()`: per phase-2 entity; `max_uncompressed_bytes` 1 GiB charged cumulatively over the
     entity's commit JSON; the other fields as above.
2. **Phase 1, index.** A new reader in `storage_model_journal.rs` opens each tenant file with
   `ArrowReaderOptions::with_page_index(true)` and a parquet `RowFilter` whose `ArrowPredicate` keeps rows with
   `event_type == MODEL_EVENT` and an `entity_id` starting with `read-model:`, so payload pages with no commit
   row are skipped where the file has an offset index. For each kept row it parses the payload with `changes`
   as `IgnoredAny` and records `{entity, file, row, version, id, expected_revision, reset}`, about 64 bytes per
   commit (≈ 1.8 MB for 28,836 commits). It takes `storage.read()` only to list files; each file's fingerprint
   is taken at open and compared after the read. A file that changed or vanished mid-read skips the tenant with
   `read_model_trim_skipped_total{reason="file_changed"}`. A file over 256 MiB cannot be indexed, so its
   commits are unknown: the tenant is skipped with `read_model_trim_skipped_total{reason="index_size"}` until
   the sweep repacks the file. Phase 1 also lists `*.parquet.repair.*.json` receipts; for each receipt whose
   `source` file still exists, the source and every output are pending. Step 8 checks this again under the
   guards.
3. **Skip.** A tenant is skipped after the listing and stats, before reading any file, when its record's
   `files` digest equals a fresh one and every `read-model:` entity in the manifest has a record entry whose
   `max_version_seen` equals its manifest max and which is `complete` or `refused`. A crash, a rewrite error, a
   WAL re-flush or a compaction that merges candidates into a new file all change the digest or leave
   `complete` unset. On an active tenant the digest changes with every flush, so most passes run phase 1 over
   the tenant. Phase 2 then reads an entity only when it has no record entry, its entry is not `complete`, its
   manifest max differs from `max_version_seen`, or the index shows a candidate in a file that is not in its
   `unreachable` list with the same fingerprint. After a complete trim, leftover candidates in unchanged
   unreachable files do not bring an entity back into phase 2.
4. **Continuity**, per entity, from the sorted index, after deduplicating by id (a WAL re-flush or a pending
   repack can hold the same commit twice):
   - **With a floor:** index entries below `floor.version` are leftover candidates and are excluded from the
     folds; the floor commit must be present by id, and continuity starts there, seeding `revision` from
     `floor.expected_revision`. A floor that no longer describes the entity is dropped and the entity takes the
     "without a floor" path: the entity has no archived commits, or its manifest max is below
     `floor.version` (an offline erasure removed it and the model was recreated). A floor id absent while the
     manifest max is at or above `floor.version` refuses `missing_floor`.
   - **Without a floor:** from the first archived commit when it is a reset, seeding from its
     `expected_revision`; otherwise from `expected_revision == 0`. If that fails but continuity holds from R to
     the newest archived commit, the entity is **rebuilt**: the floor becomes R, fold A is not run, and
     `read_model_trim_rebuilt_total` counts it. This is the state a lost, unparseable or erasure-deleted record
     leaves, and the state a promoted follower holding snapshot-received trimmed files starts from; it is also a
     real gap before R that today's restore refuses. Either way step 1's restore of that model starts at a reset
     at or above R and never reads below it, so the reset invariant alone makes the trim safe.

   Every following commit's `expected_revision` equals the previous revision; two different ids at one version
   refuse.
5. **Phase 2, fold one entity at a time.** For an entity selected in step 3, the reader reads that entity's
   rows from the files phase 1 named, one file per slot unit, selecting them by row (`RowSelection`) and
   releasing the slot between files. Before reading a file it compares the
   file's fingerprint with the indexed one, and it checks each selected row's `event_id`, `entity_id` and
   `version` against its index entry; a mismatch skips the tenant as `file_changed`. It keeps each payload's
   `changes` as raw JSON (`Box<RawValue>`), orders the commits by `(version, id)` from the index, and parses each
   `changes` only when it is applied. Peak, estimated: the entity's commit JSON from the span's start (224.8 MB
   for `a1745f5e` on the first pass, about 46 MB after) plus two fold states and one parse. An entity over
   `maintenance_entity()`'s 1 GiB refuses `budget_exceeded`; such a journal also exceeds the 805 MB strict
   budget, so today's restore of that model already fails.
6. **Two folds**, pure functions: fold A is `fold_journal` from the span's start; fold B starts at R. `rows`,
   `versions`, `revision`, `reset_revision`, `checkpoint` and `ready` must be equal. A commit
   `ReadModel::apply` rejects (key over 512 bytes, row over the page bound, model over 32 MiB or 100,000 keys)
   fails fold A and refuses the entity as `apply_rejected`.

   Both folds use `apply`, so their equality checks the implementation of step 1 against today's algorithm,
   not the invariant. VERIFY's soundness is the reset invariant plus revision seeding (`apply`,
   `:176-182, 212-214`), pinned by a property test over generated journals: for any journal with a reset,
   folding from revision 0 and from its newest reset give equal state. On real data, `--check-trim` compares
   fold B with today's restore. The pass never reads the cached model and never takes `read_models`.
7. **Record before change.** Steps 4 to 6 run for every entity of the tenant first. Then the record
   is written once for the tenant: every entity that passed gets `floor := R`, `max_version_seen` and
   `complete: false`; entities with no candidates are recorded as in Terms; refused entities are recorded
   `refused: reason`, so an unchanged tenant is skipped instead of refused again. The write is a temporary file,
   fsync, rename, then fsync of the tenant directory, all before any archive file changes.
8. **Rewrite, once per file.** Each file holding candidates is rewritten once with the union of every passing
   entity's candidate ids in it. A new `erasure::rewrite_expected(path, limit, deadline, expected, transform)`
   takes both guards, then compares `expected` with `before` and refuses on a difference; `rewrite` becomes a
   call to it with no expectation. A new `trim_parquet_file(root, path, tenant, ids, expected, deadline)` in
   `persistence` checks the canonical root and the archive layout itself and compares the tenant path component
   with the tenant id as storage writes it, without `ErasureScope`. Its transform drops a row only when its
   `event_id` is in `ids`, its `event_type` is `MODEL_EVENT` and its `entity_id` has a floor above its version,
   and refuses the file if any id in `ids` fails that check. Every other row is copied unchanged, with archive
   outputs' writer properties (compression and `set_statistics_truncate_length(None)`,
   `archive_output.rs:97-100`). It reports `removed` = rows dropped. A file whose rows are all candidates
   becomes a valid zero-row file; the trim never deletes a file. After each rename the pass bumps the tenant's
   archive generation (step 9). Not rewritten, recorded in `unreachable` with its reason, and counted
   `read_model_trim_skipped_total{reason}`:
   - `on_disk` (over 64 MiB), `decoded` (over 128 MiB declared), `hard_link`;
   - `pending_repack`: the source or an output of a pending repack, which a rewrite would leave unresumable
     (`archive_repack.rs:254-269, 263-267, 368-369`). `rewrite_expected` re-lists `<name>.repair.*.json`
     receipts in the file's directory under the guards and refuses a file that is an existing receipt's source
     or one of its outputs, so a repack that went pending after phase 1 is also caught. The next sweep
     completes the repack; a later pass trims its outputs.
   - `disk`: free space on the volume below twice the file's size, since the temporary is a full second copy
     until the rename.

   When every reachable file holding an entity's candidates has been rewritten, a final atomic write (same
   fsyncs) sets `complete: true` for it and stores the `files` digest recomputed from the rewritten files' new
   fingerprints and the others' indexed ones. A pass that rewrites nothing stores the indexed digest. A file
   whose fingerprint no longer matches is left alone and its entities stay incomplete. At the start of each
   tenant, under `archive_mutation_guard` and each partition's directory guard (`archive_repack.rs:40-56`, the
   cross-process lock), the pass removes `.erasure-*.pending` temporaries left by a crashed rewrite; an
   `allsource-erase` run against a live Core then fails on the directory lock instead of losing its temporary.
9. **Feed.** `storage_feed.rs` returns a typed `PastEnd` outcome for a row past the end of an existing file
   instead of the `StorageError` string, and `read_feed_payloads` treats it as unresolved (`Ok(None)`), as it
   does a missing file. The store keeps a per-tenant archive generation that only the trim changes, seqlock
   style: it is made odd before a rename and even after it. `feed_payloads` notes the generation before each
   remap; when the re-read misses and the generation is odd or has moved, it remaps and reads again, up to 3
   times; it drops the feed index only on a miss with the generation even and unchanged (today's behaviour for
   compaction and repack). After 3 moves it fails with the retryable "feed archive changed; retry" and keeps the
   index. Each remap is a whole-tenant `scan_feed_keys` under the strict budget (`store_feed.rs:731-768`), so a
   feed read during a pass costs up to 4 scans; `--check-trim` measures one scan on Longhand's tenant.
   Positions and the epoch do not change.
10. **Retry and recovery.** A read, decode, write or rename error leaves the original in place and `complete`
    unset; the next pass runs phase 1 again and continues from the record's floor. A crash after some files were
    rewritten, a WAL re-flush of trimmed commits on boot, or candidates left in an unreachable file leave commits
    below the floor in the archive: continuity excludes them (4), they are candidates again, and restore ignores
    them. A lost record is rebuilt (4).
11. **Refusals** (decode failure, missing floor commit, broken continuity from R, duplicate version,
    `apply_rejected`, unequal folds, budget exceeded, a transform check) skip the entity, log tenant, entity and
    reason, record `refused`, and count `read_model_trim_refused_total{reason}` once per change of the entity's
    max or the tenant's digest. Skips (`file_changed`, `admission`, `busy`, `deadline`, `index_size`,
    `cold_tier`, and the unreachable reasons) and rebuilds are counted separately and are not refusals.

Lock order: phase 1 takes `storage.read()` only to list files; a rewrite unit takes the mutation guard, then
the directory guard, then the strict slot, each without waiting, and never `read_models` or `storage`; other
units take only the slot, without waiting. No unit waits while holding anything.

### Running `erasure::rewrite` online

The module doc requires writers, replicas and backup jobs to be stopped. Online use of `rewrite_expected` by
the trim is safe because:

- `archive_mutation_guard` serializes it with compaction and repack in-process (`archive_repack.rs:33-38`,
  `compaction.rs:756`, `erasure.rs:212`), and the trim runs outside `sweep_tenant`, so it never waits on a
  guard its own thread holds.
- Flush only creates new files; it never writes an existing one.
- The expected fingerprint, the before/after `unchanged` check and the digest catch any other writer
  (`erasure.rs:223-248`).
- Snapshot catch-up reads each file with one `tokio::fs::read` (`wal_shipper.rs:399`), so a rename never tears
  a transfer; a follower gets the old or the new file, and both restore the same model.

The guard is held per file for two full digests and the rewrite, up to 64 MiB on disk, which blocks compaction
and repack for that time; `--check-trim` reports the per-file rewrite time on a scratch copy. The module doc
changes in the same commit to state that `rewrite_expected` from `trim_parquet_file` is safe online and why;
erasure stays offline-only. `erasure_inventory.rs` classifies `_read_model_trim.json*` as `Kind::Sidecar`, so
offline erasure of a trimmed tenant runs and keeps the record (it holds no payload).

### Cost of a pass

Estimates, replaced by `--check-trim`'s measurements in Acceptance 1 and the tests:

- **Phase 1:** the `event_type` and `entity_id` columns of every row of every tenant file, decoded once per pass
  that is not skipped, plus one 256-row batch of commit payloads (≤ 60 MiB) and the index. Where a file has no
  offset index, payload pages with no commit row are decompressed and discarded. `--check-trim` measures
  predicate-column bytes, compressed bytes read and pages decompressed per pass. If phase 1 dominates, a
  per-file index cache keyed by fingerprint in the record is the next step; it is not in this design.
- **Phase 2:** the largest entity's commit JSON from the span's start, plus two fold states (each up to the
  32 MiB serialized-row limit × 2.94, ≈ 94 MiB; the factor is the commit-payload average, not a bound on folded
  state). First pass on this tenant: ≈ 225 + 188 MB for `a1745f5e`. Later passes read only entities selected in
  step 3: on this tenant `a1745f5e` when its max moves, about 45.9 MB of commit JSON since its newest reset;
  `8ab9f528` has had no commits since 2026-11-24 and `3ee2d902` has no candidates. Those figures are commit
  JSON, not bytes read from disk.
- **Feed reads during a pass:** up to 4 whole-tenant `scan_feed_keys` per feed read (step 9), measured once
  by `--check-trim`.

### Effect on memory

Resident commits change only when a tenant is hydrated (restart or eviction): the next hydration loads no commit
the trim removed. The figure is the tree bytes of candidates in reachable files, from `--check-trim`; up to 969
MB on this tenant if every file is reachable. Until the next hydration the resident set still holds them, and
restore ignores them.

### Behaviour that changes

- **Restore** succeeds where a commit before the model's newest reset would make today's restore refuse: a gap,
  an undecodable payload, or a commit `ReadModel::apply` rejects. When continuity from the span's start holds,
  the trim refuses undecodable and `apply_rejected` entities, so their candidates stay. When it does not, the
  entity is rebuilt from R and trimmed without fold A (step 4), which the reset invariant makes safe.
- **Certified history** of a `read-model:` entity (any selection naming one) is refused with the error event
  ingest already uses, `InvalidInput("read model journals require the read-model commit API")`. A certified
  evidence lookup by id that finds nothing, on a tenant with a trim record, answers `coverage: "partial"`
  instead of `"complete"`, because the id may be a trimmed commit.
- **Event-level reads** that select commits by name (`/api/v1/events/query` by type or entity, entity history,
  `/api/v1/entities/{id}/state` on a `read-model:` id, whose `version` counts folded events and falls after a
  trim and rehydration) return fewer commits; no caller in `apps/`, `sdks/` or `crates/` does. Unfiltered
  tenant-wide reads (the control-plane `/events/query` proxy, the Query Service's `event_controller` and replay
  analysis, `rust_core_client`) and the global `event_counters` projection see fewer events after rehydration;
  they treat events as a stream and need no change.
- **Strict archive requests** (conditional appends that read the archive, retained, history and prefix
  queries, any tenant) wait for at most the remainder of one trim unit; they fail with `QueueFull` when that
  remainder plus their own work exceeds 5 s.
- **Feed reads** during a pass remap once per generation move they observe, up to 3 times, then fail
  retryably; the epoch never changes because of the trim.
- **Cold-tier deployments** are not trimmed.
- **Repack outputs.** A trimmed output of a completed repack no longer matches its receipt, so
  `rollback_archive_repack` for that receipt refuses with "replacement fingerprint differs"
  (`archive_repack.rs:362-369`). Rollback fails closed; the trim does not touch receipts. Sources and outputs of
  pending repacks are not trimmed (step 8). The backup `<source>.original.<id>` keeps its candidate bytes on the
  volume; it is never hydrated, so it costs disk, not memory, and is out of scope.
- **File age.** The rename gives a rewritten file a new inode. For files without a repack receipt, compaction
  takes age from `metadata.created()` (`compaction.rs:852-857`), so a trimmed file groups as new and is
  compacted later than it would have been. Snapshot TTL uses the name's range and repack outputs take age from
  the receipt name; both are unchanged.
- **Small and empty files.** A snapshot that shrinks below `small_file_threshold` (10 MB,
  `compaction.rs:210, 861-866`) becomes compaction input again and is merged when grouped with files that hold
  events. A group of only zero-row files is skipped and its files kept (`compaction.rs:1032-1038`), so they are
  re-selected each sweep at the cost of reading their footers.
- **Replicas:** the pass does not run on followers, so their own files keep every commit. A follower
  bootstrapped by snapshot after a trim receives trimmed files and no record; if promoted, its first pass
  rebuilds floors (step 4). Step 1 must run on every machine before the flag is set.
- **Rollback:** after the first trim, a release without step 1 cannot restore trimmed models, so reads and
  writes of them fail on every machine holding trimmed files. Roll back only to a release with step 1, or keep
  the flag off.

## Alternatives

- **Move commits out of the resident set** (the draft): frees all commit memory but touches every ingest and
  read path. Continues as its own flow.
- **Drop the tenant's feed index after a trim:** a new epoch makes every consumer rebuild and re-commit with a
  reset, which grows the journal. Rejected for the remap and the archive generation.
- **Raise erasure's file limits for the trim:** the limits bound the rewrite's memory. Legacy files over
  32 MiB are repacked by the sweep into outputs under 64 MiB on disk; files over 128 MiB declared decoded have
  no path to reachability. A streaming rewrite with bounded memory, as repack does, would reach them; it is bet
  only if `--check-trim` shows a large unreachable share.
- **Compare against the cached model:** cloning or hashing a model of up to 32 MiB of rows under the
  process-wide `read_models` mutex stalls every tenant's reads and commits, and after a restart the cached model
  is itself built by step 1's fold. Rejected; the property test and `--check-trim` carry that check.
- **Buffer the whole tenant's journal and sort it:** 440.9 MB of JSON, ≈ 1.3 GB of trees on the first pass.
  Rejected for the two-phase index.
- **Hold the strict slot for the whole pass:** every strict request in that window fails with `QueueFull`.
  Rejected for per-unit holds that yield to waiting requests.
- **Delete files whose rows are all candidates:** certified history requires every covered file key to exist.
  Rejected; zero-row files stay.
- **Ship the record with snapshot catch-up, or refuse until an operator rebuilds it:** catch-up sends flat file
  names only, and a refusal needs an operator after every failover or erasure. Rejected for the automatic
  rebuild from R, which needs only the invariant step 1 already relies on.
- **Exempt commits from TTL:** fully expired snapshots would be rewritten every pass. Rejected; Known limit.
- **Snapshot commits:** deferred; the active model's journal since its newest reset is 45.9 MB.

## Security and privacy

No new data is stored or sent. The trim deletes only commits the tenant's own newest archived reset has made
unreachable, after continuity and the folds show it and the record is written. The record holds entity ids,
versions, event ids and file fingerprints, no payload. Certified history stops certifying what it can no
longer show.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Restore folds from the newest reset (step 1) | Core memory | yes, by redeploy, until the first trim | the model's tenant |
| Trim record `_read_model_trim.json` | Core volume | yes: a lost or unparseable record is rebuilt from R on the next pass | the model's tenant |
| Trim record kept by offline erasure (`Sidecar`) | Core volume | yes | offline erasure of the tenant |
| Trim rewrite of archive files | Core volume (no cold tier in production) | no | the model's tenant; other rows of the same file must survive |
| Zero-row files left by a trim | Core volume | yes, when merged | compaction re-selects them |
| Repack receipt no longer matches a trimmed completed output | Core volume | no: that repack's rollback refuses | operators |
| Candidate bytes kept in repack backups `.original.*` | Core volume | n/a: unchanged | disk only |
| `.erasure-*.pending` full second copy during each rewrite | Core volume | yes, at the rename | disk: up to 64 MiB per rewrite; refused below twice the file size free |
| `.erasure-*.pending` left by a crashed rewrite, removed by the next pass | Core volume | yes | disk only, up to 64 MiB each |
| Phase 1 reads the predicate columns of every file of an active tenant each pass | Core process, volume I/O | yes | ingest, flush and compaction share the I/O and CPU |
| Trim skipped on cold-tier deployments | operations | yes | none: nothing is dropped |
| New inode and birth time on rewritten files | Core volume | no | compaction grouping of that file |
| Shrunk snapshot becomes compaction input | Core volume | yes, by a later sweep | none |
| Mutation guard held per file rewrite | Core process | yes | compaction and repack wait |
| Strict archive slot held per trim unit, never while waiting | Core process | yes | strict archive requests of every tenant wait one unit's remainder; `QueueFull` when that plus their work exceeds 5 s |
| Memory admitted for phase 2 (a probe, not a reservation) | Core process | yes | cold loads see less free memory; concurrent strict restores are unreserved |
| Feed remaps, each a whole-tenant `scan_feed_keys` under `storage.read()`; up to 4 per read; retryable error after 3 moves | Core memory and I/O, API responses | yes | feed consumers of the tenant |
| Archive generation counter per tenant | Core memory | yes | feed reads |
| Certified history refusals and `partial` coverage | API responses | yes, by redeploy | clients reading model history or trimmed ids; none found |
| Fewer commits in event-level reads, lower `version` from entity state of a `read-model:` id, lower `event_counters` | API responses, Core memory | no, once trimmed | tenant-wide readers: counts fall |
| Followers bootstrapped by snapshot receive trimmed files and no record | Core replicas | no | the model's tenant on that follower; rebuilt floors if promoted |
| Rollback floor raised to step 1's release on every machine | operations | no, once trimmed | operators; every reader and writer of a trimmed model |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `DECODE({expected_revision, reset})`, then `changes` on apply | Memory | Deterministic parse of tenant JSON | no |
| `INDEX(tenant commits)` | Memory | Deterministic, budgeted I/O; file fingerprint checked after read | no |
| `LOAD(entity commits)` | Memory | Deterministic, budgeted I/O; fingerprint and row identity checked | no |
| `FOLD` A and B | Execution, pure | Deterministic function | no |
| `VERIFY(trim_preserves_model)` | Normative | Deterministic checkpoint | no |
| `WRITE(trim record)` | Execution | Deterministic action | **yes** |
| `REWRITE(archive file)` | Execution | Deterministic action | **yes** |
| `REMOVE(.erasure-*.pending)` | Execution | Deterministic action | **yes** |

Bindings: `DECODE` reads the payload as `ModelCommit` (serde, unknown fields ignored, `changes` raw) or fails.
`WRITE(trim record)` takes `{tenant, files_digest, entities: {entity: {max_version_seen, floor: null |
{version, id, expected_revision}, complete, unreachable: [{path, len, mtime, inode, dev, reason}], refused:
null | reason}}}`. `REWRITE` takes `{file, expected: {len, mtime, inode, dev}, ids}`. `REMOVE` takes a path
inside the tenant directory matching `.erasure-*.pending`.

### Taint and sinks

- **Sources:** commit payloads (client JSON), archive contents, repack receipts, the trim record.

| Sink | Cleared by | Check |
|---|---|---|
| `WRITE(trim record)` | `VERIFY(trim_preserves_model)` | no decode failure; ids deduplicated, no version under two ids; floor commit present when a floor exists; continuity from the floor, else from a first-archived reset or revision 0 with fold A equal to fold B, else (rebuild) continuity from R to the newest archived commit; no `apply` rejection; within budget; no file changed during the index or load. Soundness rests on the reset invariant, pinned by the property test |
| `REWRITE(archive file)` | the record durably written (file and tenant directory fsynced) with a floor above every dropped id, for every entity whose rows the file drops | under both guards the file's fingerprint equals the one indexed; not the source or an output of a pending repack; every row dropped has its id in `ids`, type `MODEL_EVENT`, and an entity whose floor is above its version, else the file is refused; every other row is copied unchanged |
| `REMOVE(.erasure-*.pending)` | `archive_mutation_guard` held | name matches; path inside the tenant directory; regular file |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| decode failure, missing floor commit, broken continuity from R, duplicate version, `apply_rejected`, unequal folds, budget exceeded | tenant, entity, reason, first differing field | entity recorded `refused`; `read_model_trim_refused_total{reason}`; files untouched |
| file changed or vanished during the index or load, or a row's identity differs | tenant, file | tenant skipped; `read_model_trim_skipped_total{reason="file_changed"}`; next pass |
| admission refused | tenant, entity, estimate | skipped `admission`; next pass |
| mutation guard, directory guard or slot busy at a rewrite | file | released; skipped `busy`; entities stay incomplete; next pass |
| pass deadline reached mid-tenant | tenant | skipped `deadline`; the tenant stays next in the cursor |
| a file over 256 MiB | tenant, file | tenant skipped `index_size` until the sweep repacks the file |
| cold tier configured | — | pass does not start; skipped `cold_tier` |
| free disk below twice a file's size | file | not rewritten; skipped `disk`; next pass |
| file changed between index and rewrite | file | not rewritten; entities stay incomplete; next pass |
| file over 64 MiB, over 128 MiB decoded, hard-linked, or part of a pending repack | file, fingerprint, reason | not rewritten; recorded `unreachable`; `read_model_trim_skipped_total{reason}` |
| a dropped row fails the transform's check | file, id | file refused; entities stay incomplete; `read_model_trim_refused_total{reason="transform"}` |
| rewrite error | file, error | original kept; `complete` unset; next pass continues from the floor |
| record lost or unparseable over a trimmed archive | tenant, entity | rebuilt from R; `read_model_trim_rebuilt_total` |

### ISA test matrix

| Case | Expectation |
|---|---|
| entity with a decode failure | refused; nothing dropped |
| gap in commits before R, no record | rebuilt from R; trimmed; restore unchanged |
| gap in commits after R | refused `broken_continuity`; files untouched |
| record with a floor whose commit is missing | refused `missing_floor`; files untouched |
| fold B differs from fold A (injected) | refused; files untouched |
| a pre-R commit `apply` rejects, continuity from the span's start intact | refused `apply_rejected`; files untouched; restore still succeeds |
| property: random journals with resets | fold from 0 equals fold from the newest reset |
| rows below R, continuity intact | dropped; the file loses exactly those ids (row count and id-set diff); every other row unchanged |
| two models with candidates in one file | one rewrite with both id sets; both complete; no refusal |
| commits out of `(version, id)` order across files | index sorts them; same result as in-order files |
| duplicate commit rows from a WAL re-flush | deduplicated; no refusal; every copy of a candidate dropped |
| two ids at one version | refused `duplicate_version` |
| non-commit rows with large payloads in the same files | not kept by the `RowFilter`; budget charges only commit rows and predicate columns |
| phase 2 peak on the largest model | within the measured figure from Acceptance 1 |
| a row at an indexed position has a different id in phase 2 | skipped `file_changed`; nothing dropped |
| a strict retained query issued during a pass | served once the current unit ends; the pass does not take the slot while a request waits |
| a compaction sweep starts between two trim units | the rewrite unit finds the guard busy, takes no slot, skips `busy`; a strict request issued then is served within 5 s |
| a repack goes pending after phase 1, then the trim reaches its source | `rewrite_expected` refuses under the guards; the next sweep resumes the repack |
| free disk below twice a file's size | not rewritten; skipped `disk` |
| phase 1 runs past the pass deadline | skipped `deadline`; the next pass starts at the same tenant |
| a file over 256 MiB | tenant skipped `index_size`; no refusal |
| cold tier configured | pass does not start; nothing dropped |
| entity erased offline and recreated after a trim | stale floor dropped; entity examined without a floor; no `missing_floor` |
| `admit_trim` with a 413 MB estimate and 2 GB free | admitted |
| later pass, only one model's max moved | phase 2 reads only that model |
| trimmed rows before a non-model event in the same file | the event feed returns that event at the same position after the remap |
| feed row past the end of a trimmed file | typed `PastEnd`, remapped; no error |
| a second file rewritten between the feed's remap and re-read | remaps again; same epoch; no index drop |
| a rename lands between the feed's remap and re-read, before the generation turns even | generation odd; remaps again; no index drop |
| a file whose rows are all candidates | rewritten as a valid zero-row file; hydration and the feed read it; a later sweep keeps it or merges it, never fails |
| a file over 64 MiB or 128 MiB decoded, or hard-linked | not rewritten; recorded unreachable with reason; entity complete; no refusal |
| pending repack: candidates in its source or an output | neither rewritten (`pending_repack`); the next sweep completes the repack; a later pass trims the outputs |
| completed repack output trimmed, then `rollback_archive_repack` | refuses with "replacement fingerprint differs" |
| early candidates in an unreachable file, later ones trimmed; next pass | continuity starts at the floor; no refusal |
| two passes, a new reset arriving between them | second pass continues from the floor and trims to the new reset |
| crash after rewriting one of two files, restart | `complete` unset; next pass completes from the floor; no refusal |
| crash during a rewrite | `.erasure-*.pending` removed by the next pass; original intact |
| crash after the record rename, before a rewrite | record durable (directory fsync asserted by a call-order test); next pass completes |
| WAL re-flush of trimmed commits on boot | digest changes; next pass trims them; restore unaffected |
| compaction merges untrimmed candidates into a new file | digest changes; next pass trims them |
| a file compacted away during the index | skipped `file_changed`; next pass completes |
| a file changed between index and rewrite | `rewrite_expected` refuses; next pass completes |
| `ids` names a non-commit row (injected) | file refused; nothing dropped |
| tenant id containing `.` | rewrite succeeds |
| trim record deleted or unparseable, with or without leftovers | rebuilt from R; no refusal |
| promoted follower holding snapshot-received trimmed files | first pass rebuilds floors; no refusal |
| offline erasure apply on a trimmed tenant | succeeds; the record is kept |
| model with no reset, Core view models, a refused model | recorded; an unchanged tenant is skipped; refusals counted once |
| pass after a trimming pass, nothing else changed | tenant skipped (digest stored after the rewrites) |
| pass started while a sweep holds the mutation guard | waits for the sweep to return; no deadline failure from its own thread |
| follower | the pass does not run |
| restart after a trim, then a commit on the trimmed model | succeeds without `VersionConflict` |
| trimmed archive plus an untrimmed resident copy | restore gives the same model from both |
| certified history naming a `read-model:` entity | refused with the ingest error |
| certified evidence lookup of a trimmed commit id | `coverage: "partial"` |
| commits arriving during the pass | never dropped (versions above R) |

## Testing

- **Unit:** the `RowFilter` index reader and `IgnoredAny` decode; both budget profiles and what they charge;
  the index sort and dedup; candidate selection; continuity from 0, a floor, a first-archived reset and a
  rebuild; phase 2 with raw `changes` and its identity checks; the two folds and the reset property test;
  record write, read, fsync order, unparseable record, `complete`, `refused` and the skip digest;
  `rewrite_expected`; `trim_parquet_file`'s filter, check, tenant comparison and report; pending-repack
  detection; temporary cleanup; `try_maintenance` yielding to waiters; `admit_trim`; restore's reset pruning;
  `storage_feed`'s `PastEnd`; the feed's generation-bounded remap; the erasure inventory's classification.
- **Integration (`apps/core/tests/`):** every ISA case.
- **Prototype before build:** `allsource-inspect read-models --check-trim` runs the index, continuity, phase 2
  and both folds over the archive copy, compares fold B with today's restore from revision 0, and reports per
  model: bytes and tree bytes to drop, the part in unreachable files by reason, and journal bytes against the
  805 MB strict budget; per candidate-holding file: on-disk and declared decoded size, compressed bytes read,
  pages decompressed, predicate-column and payload bytes decoded, and rewrite time on a scratch copy; per unit:
  hold time; and peak RSS per phase and wall time for the pass. Output committed under `docs/reports/data/`.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| The invariant (reset clears the model) | rock | `ReadModel::apply`, `store_read_model.rs:176-182, 212-214`; the property test |
| Step 1, restore from the newest reset | rock | — |
| Trim correctness | sand | `--check-trim` on the archive copy |
| Pass cost on a 224.8 MB journal | sand | `--check-trim` peak RSS per phase, bytes read and decoded, unit hold times |
| Share of candidates in reachable files | water | `--check-trim`'s per-file sizes and reasons |
| Feed after an in-place rewrite | sand | the feed ISA cases |
| Memory after the next hydration | sand | `--check-trim` tree bytes, then resident bytes on the archive copy |

## Acceptance

1. `allsource-inspect read-models --check-trim` on the archive copy reports all three models passing continuity
   and both folds, fold B equal to today's restore, the bytes and tree bytes to drop with the unreachable part by
   reason, per-file sizes, bytes read and rewrite times, unit hold times, one `scan_feed_keys` time, and peak
   RSS per phase, with phases 1 and 2 for the tenant inside 120 s; the output is committed and sets the
   peak-memory figure the tests assert.
2. `cargo test -p allsource-core` covers every ISA case and passes.
3. After a trim of the archive copy, each model's restored rows-and-versions hash and revision equal those
   before; `allsource-inspect read-models` reports `bytes_before_last_reset` equal to the unreachable part
   `--check-trim` reported (zero when every file is reachable); hydrating it holds fewer resident payload-tree
   bytes by at least 90% of the reachable tree bytes.
4. In production, step 1 deploys to every machine first; with the flag on after it,
   `read_model_trim_refused_total` stays at zero for Longhand's models (skips and rebuilds are counted
   separately), and after the next restart `allsource_resident_structure_bytes{structure="events"}` falls.

## Known limit

A tenant TTL shorter than a model's journal since its newest reset breaks that model's restore, today and after
this change. Only `system` has a TTL in production. Followers are not trimmed: on a follower, a model whose
journal outgrows the 805 MB strict budget fails to restore, today and after this change, because step 1 shortens
the fold but not the read; `--check-trim` reports each model's journal bytes against that budget.
