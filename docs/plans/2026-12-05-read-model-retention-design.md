# Read-model commit retention: design

Date: 2026-12-05. Brief: [2026-12-05-read-model-retention-brief.md](2026-12-05-read-model-retention-brief.md).
Evidence: [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md),
[read-model measurements](../reports/data/2026-12-05-read-model-retention-measurements.json),
[text storage measurements](../reports/data/2026-12-05-text-storage-measurements.json).
Review history: rounds 1–3 (r1a … r3b) reviewed a design that also moved commits out of the resident event
set; after round 3 the owner split it, and that change continues from
[the draft](2026-12-05-read-model-resident-commits-design-draft.md). The trim design's reviews are t1a … t12b,
resolved below. After t7 the owner chose to drop the online fold comparison: the pass checks continuity from
the newest archived reset on an index, and the fold comparison runs offline in `--check-trim` and a property
test.

## Decision

Two steps, shipped in order.

1. **Restore from the newest reset, and certify honestly.** Restore folds a model's journal from its newest
   reset instead of from revision 0. The same release adds the certified-history refusal for `read-model:`
   entities, the evidence `partial` rule and the manifest's `holds_read_model` flag (Behaviour that changes),
   all read-only and independent of the flag, so every machine that can hold trimmed data already answers for
   it honestly. Safe to roll back until the first trim.
2. **Trim**, behind `ALLSOURCE_READ_MODEL_TRIM` (default off), enabled only after step 1's release runs on every
   Core machine and `--check-trim` has passed on the archive copy. A maintenance pass on the leader indexes each
   model's archived commits without decoding their changes, checks continuity from the model's newest archived
   reset R to its newest archived commit, and removes the commits below R from the files it can rewrite. After
   the first trim, rollback is only to a release that has step 1, on every machine.

Safety rests on one invariant: a reset clears the model, so state from R onward does not depend on any commit
below R. Step 1's restore never reads below the newest reset, which is at or above R. The invariant is pinned
by a property test over generated journals and shown on real data by `--check-trim`, which folds each model
from revision 0 and from R and compares the two.

Commits stay resident and are written exactly as today; no ingest path changes. On Longhand's tenant the
candidates are 329.8 MB of 440.9 MB of commit JSON (74.8% of the bytes; 19,859 of 28,836 commits). What the
first pass removes is the part of that in files the rewrite can reach, which `--check-trim` reports. If that
part is small, step 1 ships alone and step 2 is not bet.

## Context

- **Commits** (`allsource.read_model.committed`, `MODEL_EVENT`) are written by `commit_model`
  (`apps/core/src/store_read_model.rs:322-388`) under the process-wide `read_models` mutex and held resident
  like any event. A commit's event version equals the model revision it produces
  (`ingest_with_expected_version(Some(model.revision))`, `:371-379`, `store.rs:821-838`). Every read-model and
  view answer comes from the cached `ReadModel`; on a cache miss, reads and writes both rebuild it through
  `with_model` → `restore_read_model` (`:291-304, 401-416`), which reads the journal with `read_model_journal`
  (`:260-289`, strict budget, a cloned `Vec<Event>` sorted by `(version, id)`). Restore checks continuity from
  revision 0.
- **A reset clears the model.** `ReadModel::apply` with `reset: true` clears `rows`, `versions` and `bytes` and
  sets `reset_revision` (`store_read_model.rs:176-182`); `revision`, `checkpoint` and `ready` are overwritten
  by every commit (`:212-214`); `accessed` is set to the current instant (`:215`). State after a reset commit
  therefore depends on earlier commits only through `revision`, which the reset commit's `expected_revision`
  carries. On this tenant commit payload trees are 2.94× the JSON (1,296,011,420 tree bytes for 440,884,867
  JSON bytes), and an `Event` decode peaks at 8.25× the text (`archive_budget.rs:33-40`).
- **Archive reads.** Files are listed in path order (`storage.rs:1988`); compaction sorts merged events by
  timestamp (`compaction.rs:1136`), so no file order is `(version, id)` order. Row groups are pruned by
  `entity_id` min/max statistics only (`storage.rs:1796-1807`), so a `read-model:` id passes nearly every row
  group. `ArchiveReadLimits` has seven fields and `ArchiveReadBudget` only accumulates and measures its timeout
  from its own start (`archive_budget.rs:15-58, 80-121, 151-192`).
- **Strict archive slot.** `web/archive_work.rs` keeps one active slot in production with 16 waiters and a 5 s
  deadline covering wait and work (`archive_work.rs:18-24, 123-165`; `apps/core/fly.toml:34-36`). It bounds the
  memory of strict decodes; the trim decodes no payload tree and does not take it.
- **Version manifest:** `_version_manifest.json` holds each entity's highest archived version, a max that only
  rises, and the set of covered file keys (`version_manifest.rs:32-38, 73-92`). Certified history requires the
  covered set to equal the listed files (`storage_retained_entity.rs:187-190`), so the trim never deletes a
  file.
- **Event feed** addresses archived events as `Locator::Archive { file, row }` (`store_feed.rs:388, 745`).
  `feed_payloads` reads by locator, matching rows by event id; on a miss it remaps once from a whole-tenant
  `scan_feed_keys` and reads again; on a second miss it drops the tenant's feed index and fails with "feed
  archive changed; retry" (`store_feed.rs:658-666, 722-727, 731-768`), and, unless `ALLSOURCE_FEED_DURABLE_LOG`
  names the tenant (production sets none), the rebuilt index takes a new epoch
  (`:97, 455-457`). A row past the end of an existing file is an untyped `StorageError`
  (`storage_feed.rs:143-146`) that `read_feed_payloads` propagates (`store_feed.rs:715-716`). Commits are never
  feed candidates (`store_feed.rs:385, 401, 496, 513`).
- **Archive rewrites.** `erasure::rewrite` (`erasure.rs:205-262`, `pub(super)`) takes the non-reentrant
  `archive_mutation_guard` with `try_lock_until(deadline)` (`archive_repack.rs:33-38`) and the directory guard,
  an `flock` on `.archive-mutation.lock` created on first use and retried for up to 2 s
  (`archive_repack.rs:40-56`). It refuses a source over its byte limit or with more than one hard link
  (`erasure.rs:150-154, 223`), checks the source unchanged by inode, device, length and mtime (`unchanged`,
  `:178-187`) plus a digest, writes `.erasure-<uuid>.pending` (`:229`), renames it over the original path,
  fsyncs the partition directory (`:249-252`), and returns without renaming when nothing was removed
  (`:238-243`). A crash leaves the temporary; boot cleanup removes only `.parquet.tmp` (`storage.rs:771`).
  `erase_parquet_file` passes `MAX_FILE_BYTES` = 64 MiB (`:31, 352`), refuses files declaring more than
  `MAX_DECODED_BYTES_PER_FILE` = 256 MiB (`archive_budget.rs`), streams 64-row batches, builds on `ErasureScope`,
  which refuses `.` in a tenant id that storage allows (`erasure.rs:64-66`, `storage.rs:1749-1775`), and
  writes with default `WriterProperties` apart from compression (`:389`). The module doc says it is
  offline-only, with writers, replicas and backup jobs stopped (`erasure.rs:1-4`). The offline erasure
  inventory accepts only `_version_manifest.json*` and partition directories in a tenant directory and fails
  anything else (`erasure_inventory.rs:221-234`); `Derived` items are deleted by erasure apply
  (`erasure_maintenance.rs:231-235`).
- **File sizes and repack.** Archive outputs are split at 32 MiB (`storage.rs:714-721`); `CompactionConfig`'s
  128 MB target and 256 MB maximum (`compaction.rs:208-209`) are read only by a test (`:1551-1552`). The
  compaction sweep holds `archive_mutation_guard` for a whole tenant with a 240 s deadline
  (`compaction.rs:751-756`) and repacks every legacy file over 32 MiB into bounded `events.repacked.<id>.*`
  outputs, keeping the source as `<source>.original.<id>` and a receipt `<source>.repair.<id>.json` listing
  `source` and `outputs` (`compaction.rs:764-797`, `archive_repack.rs:69-221, 301-306`). A repack is pending
  while its receipt exists and its source file still exists; the next sweep resumes it by hashing the source
  and outputs against the receipt (`archive_repack.rs:206-216, 254-269`). No code retires receipts. Completed
  outputs take their age from the receipt's `original_created_at`, looked up by output name, with no hash check
  (`compaction.rs:1264-1317`, `archive_repack.rs:201`). A 32 MiB
  Snappy file of JSON can declare over 128 MiB decoded, and nothing shrinks such a file. Archive listing reads
  only `.parquet` files (`storage.rs:1973-1983`). A compaction group whose inputs hold no events is skipped and
  its inputs kept (`compaction.rs:1032-1038`). Retention archives dropped events to a cold tier first when
  `CompactionConfig.archive` is set (`compaction.rs:1080-1098`); production sets none (`fly.toml:62`).
- **Entity state** `/api/v1/entities/{id}/state` returns `version` = the number of events folded
  (`store.rs:2995-3006`); the global `event_counters` projection counts events by type (`store.rs:398`).
  `admit_hydration` sizes the tenant's archive (`store.rs:1984-2022`).
- **Replication:** followers write their own archives from shipped WAL entries
  (`wal_receiver.rs:21-26, 448-453`). Follower status is `NodeRole` in `AppState.role`, read from
  `ALLSOURCE_ROLE` / `ALLSOURCE_READ_ONLY`, enforced by `read_only_middleware` and switched to `Leader` at
  runtime by `promote_handler` (`main.rs:115, 393`; `web/api_v1.rs:45-65, 664-680, 754-775`).
  `EventStore::is_read_only` is a different flag, set only by Prime when it cannot take the data-dir lock
  (`store.rs:755, 3715-3718`). Compaction derives its first delay from the last recorded sweep, so a process
  restarting more often than the interval still sweeps (`main.rs:304-307`, gh#321). On snapshot catch-up the
  leader sends its current Parquet files by name, each read whole (`wal_shipper.rs:360-401`); the follower
  writes them under `follower-snapshots`, decodes every event with `ParquetStorage::load_all_events`,
  re-ingests each through `ingest_replicated` (which adopts the leader's version and appends to the follower's
  own storage when it is not read-only), and deletes the received files (`wal_receiver.rs:137, 420, 452-481`,
  `store.rs:1231-1240`). The follower's archive is therefore its own re-flush of the leader's events, and a
  trimmed leader's candidates never reach it. Fly volume snapshots are block-level. One process owns a data
  directory. Prime can open another's read-only (`store.rs:3715-3718`); production Prime runs as its own Fly app
  (`allsource-prime`) on its own volume, so no production data directory is shared.
- **Errors:** event ingest refuses commits and `read-model:` entities with
  `InvalidInput("read model journals require the read-model commit API")` (`web/read_model_api.rs:28-34`).
- **Production:** strict archive reads 805,306,368 decoded bytes (about 6.2 GiB of heap at 8.25×) and 60 s; tenant
  cache 2 GiB; no cold tier; TTL only for `system`; checkpoint every 60 s; one snapshot already decodes to
  149,338,384 B (`apps/core/fly.toml:33, 37-49, 53-64`).
- **Measured** on Longhand's tenant: 3 models, 28,836 commits, 440.9 MB journal, 50.0 MB folded state; per model
  `a1745f5e` 224.8 MB (178.9 MB before its newest reset), `8ab9f528` 182.2 MB (150.9 MB), `3ee2d902` 33.8 MB
  (0). Only `a1745f5e` has had commits since 2026-11-24.

## Design

### Terms

- **Model entity:** `read-model:<sha256(tenant, name)>`. **Journal:** its commits in `(version, id)` order,
  deduplicated by id.
- **Archived newest reset R:** the highest-version commit with `reset: true` among the entity's archived
  commits. (Step 1's restore uses the newest reset across archive and resident set, which is at or above R.)
- **Candidates:** archived commits with version below R, every copy of each id.
- **Fingerprint:** `(len, mtime, inode, dev)`, the facts `erasure::unchanged` compares.
- **Index entry:** `{entity, file, version, id, expected_revision, reset}` for one archived commit.
- **Trim record:** `_read_model_trim.json` in the tenant's storage directory; temporary
  `_read_model_trim.json.<uuid>.tmp`. It is bookkeeping only: losing it costs one full pass, never safety. An
  unparseable record reads as absent, as `VersionManifest::load` does (`version_manifest.rs:43-51`). Per
  tenant: `files`, a digest of the tenant's `.parquet` paths and fingerprints; `unindexed`, files over 256 MiB
  with their fingerprints. Every indexed tenant gets a record, a model-less one with only `files`, so an
  unchanged tenant skips at the digest; a skipped tenant's record is not rewritten; an indexed tenant costs at
  most two record writes per pass, each with two fsyncs. Per model entity: `max_version`
  (its highest indexed version), `floor` (R's version and id when it has candidates, else null), `complete`
  (every reachable file holding a candidate was rewritten, or there are none), `unreachable` (path, fingerprint
  and reason of files holding candidates the rewrite cannot reach; read by the
  `read_model_trim_unreachable_bytes` gauge and `allsource-inspect read-models`), and `refused` (a reason, or
  null).

### Step 1: restore from the newest reset

`read_model_journal` keeps the highest reset version seen and drops commits below it once seen, from the
archive and the resident set; `restore_read_model` starts its fold there, seeding `revision` from that reset's
`expected_revision`, and checks continuity from there. The fold starts at the newest reset row in journal order
(version, then id): rows ahead of it share its version, a fold from 0 would apply them before the reset clears
them, so they are skipped, but one whose head does not decode refuses the restore. A journal with no reset starts at
`expected_revision == 0` as today. Reset detection uses one new function, `commit_head(payload) ->
{expected_revision, reset}`, whose struct keeps `#[serde(default)]` on `reset` as `ModelCommit` does
(`store_read_model.rs:110-118`), and which the trim's index also uses, so both agree on which row is the newest
reset. A row `commit_head` cannot decode counts as not a reset while reading: it is dropped when its version is
below the newest decodable reset; otherwise the fold reaches it and fails closed, as today. Step 1 shortens the
fold and drops most pre-reset commits as soon as a newer reset is read; it does not shorten the read or the
decode, which the strict budget still charges. Today's fold becomes an exported function,
`fold_journal(seed, commits)`, with `seed = (0, empty)` as today. `ReadModel`'s fields `bytes`, `versions`,
`reset_revision` and `accessed` are private (`store_read_model.rs:98-108`), so a new exported
`ReadModel::same_fold_state(&self, other) -> bool` in that module compares two folds with an exhaustive
destructure, `let ReadModel { revision, checkpoint, ready, rows, bytes, versions, reset_revision, accessed: _ } =
self`. `bytes` (which decides the next `apply`'s `MAX_MODEL_BYTES` refusal and cache eviction,
`store_read_model.rs:161-168, 205-210`) is compared, and a new field fails to compile until the function decides
about it. The property test and `--check-trim` both call it.

The same release adds the certified-history and evidence rules of Behaviour that changes, and the manifest's
`holds_read_model` flag. They read existing state only, so a follower bootstrapped from a trimmed leader, or a
leader rolled back to this release, still answers honestly.

### Step 2: trim

**Where and when.** The pass is started only by the server binary, never by embedded stores (which alone
register the `entity_snapshots` projection, `store.rs:395-398, 3723-3725`, `embedded/core.rs:1075-1080`), from
`main.rs`. It runs in the compaction task's own `spawn_blocking` closure, right after `compact()` returns (or
after `should_compact()` declines), on the same tick (`main.rs:296-330`). It therefore inherits compaction's
clamped interval, its first delay derived from the last recorded sweep (gh#321), and its single-flight: the
closure is awaited before the next tick. `tokio::time::interval` defaults to `MissedTickBehavior::Burst`
(`main.rs:319`; the comment at `:324-327` says otherwise), so missed ticks would run back to back; the same
change sets `MissedTickBehavior::Delay` on that ticker, which also changes compaction's cadence after a long
tick. The tick's own sweep has released `archive_mutation_guard` by then, so the trim cannot phase-lock with
the scheduled sweep. A manual `POST /api/v1/compaction/trigger` (`web/api_v1.rs:358-359`, `web/api.rs:1416-1430`,
`compaction.rs:1257-1261`) runs `compact()` on a request worker and can overlap a pass; the guards serialize
every mutation (`archive_repack.rs:33-38`, `compaction.rs:756`), so the overlap shows as `busy` or
`file_changed` skips and the trigger request waits on the guard for at most one rewrite unit.

It runs only while the node role is `NodeRole::Leader`, read at the start of each pass and before each tenant,
so a follower never trims and a follower promoted at runtime trims from the next tick. Today the
`AtomicNodeRole` that `promote_handler` writes is created inside `build_v1_router` (`web/api_v1.rs:185-206,
769`), after the compaction task is spawned, and the closure captures only the compaction manager. New work:
`main.rs` creates the `AtomicNodeRole` before the compaction task, clones it and an `Arc<EventStore>` into the
closure, and passes it to `serve_v1` and a new `build_v1_router_with_role(Arc<AtomicNodeRole>)`, so the trim
reads the same atomic the promote handler writes. `build_v1_router(NodeRole)` stays as a wrapper that creates
its own atomic, so its other callers (the heap replay, `web/read_cost_tests.rs:1040, 1393`,
`tests/server_projection_admin_routes.rs:45`, `tests/tenant_scope_geo.rs:66`) do not change. It never runs inside
`sweep_tenant`. It does not start
when `CompactionConfig.archive` is set: the trim drops rows without archiving them, which the brief allows only
when no cold tier exists, so such a deployment counts `read_model_trim_skipped_total{reason="cold_tier"}` and
trims nothing. It visits tenants in order with one 240 s deadline for the whole pass and keeps a cursor, as
compaction does (`compaction.rs:637-667`): the next pass starts at the first tenant this pass did not finish,
so a cut-off tenant leads the next pass with the full deadline. A tenant that runs out of time after starting
the pass first counts `read_model_trim_skipped_total{reason="deadline"}` and the cursor then moves past it, so
one tenant that never fits cannot starve the rest. Acceptance 1 requires the index of Longhand's tenant to fit
in 120 s on the archive copy.

**Resources.** The pass decodes no `changes` and builds no `Event`, so it does not take the strict archive slot
or memory admission. Its memory, estimated: the index (about 64 bytes per commit with entity and file held as
interned handles, ≈ 1.8 MB for 28,836 commits), plus the parquet reader's predicate evaluation and one output batch (step 2), or one rewrite: the
reader's current 64-row batch and the writer's open row group, which the rewrite caps at the source's own row
groups (step 6), so about the largest source row group encoded and at most the file's 64 MiB. It shares CPU and
disk I/O with requests, flush and compaction. Worst case beside it is one strict decode (about 6.2 GiB) as
today; `--check-trim` measures the index's and the rewrite's peak RSS.

1. **Budgets.** Three new profiles in `archive_budget.rs`, each setting all seven fields:
   - `maintenance_listing()`: one budget per tenant for the file listing; `max_files` 100,000 and
     `max_entries` 200,000 (one tenant has reached 20,359 files, `version_manifest.rs:6-8`); `max_file_bytes`
     unbounded, since the index records files over 256 MiB as unindexed rather than failing the listing; the
     byte and row fields unbounded; `timeout` the pass deadline minus now, so a listing that starts late in
     the pass ends at the pass deadline.
   - `maintenance_file()`: a fresh budget per file, created before the reader's `build()`, which in parquet
     59.3 evaluates the `RowFilter` over every selected row group before returning
     (`parquet-59.3.0/src/arrow/arrow_reader/mod.rs:1221-1276`). It is charged up front with the predicate
     column chunks' uncompressed sizes from row-group metadata, as `resolve` charges `decoded_metadata`
     (`storage.rs:1456-1462`), and checked by the predicate on each `evaluate` call; `timeout` is the pass
     deadline minus now; `max_uncompressed_bytes` 256 MiB; `max_file_bytes` 256 MiB, a file over it recorded
     `unindexed` with reason `index_size`.
   - `maintenance_batch()`: a fresh budget per 256-row output batch for the kept rows' payload text (≤ 60 MiB
     at the 240 KiB commit limit), `max_uncompressed_bytes` 64 MiB, `timeout` the pass deadline minus now.

   Byte and row fields not named are unbounded, since I/O streams and the deadline bounds it. Without an offset
   index, payload pages holding no commit row are decompressed and charged to nothing; that is bounded by the
   largest page, an estimate `--check-trim` replaces with the largest page it decompresses.
2. **Index.** A new reader in `storage_model_journal.rs` opens each tenant file with
   `ArrowReaderOptions::with_page_index(true)` and a parquet `RowFilter` whose `ArrowPredicate` keeps rows with
   `event_type == MODEL_EVENT` and an `entity_id` starting with `read-model:`. For each kept row it takes the
   version from the `version` column, reads `expected_revision` and `reset` with step 1's `commit_head`, and
   records an index entry; a row whose `expected_revision` or `reset` cannot be decoded is recorded as undecodable at its
   version. It takes `storage.read()` only to list files; each file's fingerprint is taken at open and compared
   after the read. A file that changed or vanished mid-read skips the tenant with
   `read_model_trim_skipped_total{reason="file_changed"}`; a listing that finds an `.archive-output.*.pending`
   marker (`storage.rs:1949, 1968-1972`), written by a flush or by a repack's split output
   (`archive_output.rs:141-171`, `archive_repack.rs:131-137, 211`), skips it with `reason="publishing"`. A marker
   left by a repack that fails every sweep persists, and then every pass skips that tenant; strict readers
   already refuse it, and the skip counter is the signal. A file
   over 256 MiB is not indexed and is recorded in the tenant's `unindexed` list with its fingerprint; the
   sweep cannot repack it either (`archive_repack.rs:113-119` refuses a source over 256 MiB), so this is
   permanent until an operator acts, and the `read_model_trim_unindexed_files` gauge shows it. The rest of the
   tenant is indexed and trimmed: rows in an unindexed file can only be duplicates, candidates (left in place,
   ignored by restore), or commits at or above R the index misses. A missed commit between R and the newest
   indexed commit shows as a gap and refuses; a missed newer reset makes R lower, so less is trimmed. Neither
   drops a row restore needs. A file that cannot be indexed for any other reason (an unreadable footer, a
   missing or mistyped `event_type`, `entity_id`, `version` or `payload` column, the predicate charge over
   `maintenance_file()`, or a kept batch over `maintenance_batch()`) is treated the same way: recorded
   `unindexed` with reason `unreadable` or `budget` and its fingerprint, counted, and the rest of the tenant
   indexed, under the same argument.
3. **Skip.** A tenant is skipped before its files are listed, with
   `read_model_trim_skipped_total{reason="no_model"}`, when `VersionManifest::load` returns a manifest whose
   `holds_read_model` flag is false. Safety does not depend on this: a wrong `no_model` skip only trims less,
   and the transform never drops a row at or above R. A missing or unparseable manifest gives no answer, and the
   tenant is indexed. Otherwise a tenant is skipped after the listing and stats, before reading any file, when its record's
   `files` digest equals a fresh one and every entity in the record is `complete` or `refused`. An equal digest
   means the same files with the same fingerprints, hence the same indexed entities, which is what makes the
   skip safe. A crash, a rewrite error, a WAL re-flush or a compaction that merges candidates into a new file all
   change the digest or leave `complete` unset. On an active tenant the digest changes with every flush, so most
   passes index the tenant.
4. **Continuity**, per entity, on the index sorted by `(version, id)` after deduplicating by id (a WAL re-flush
   or a pending repack can hold the same commit twice), the pass replays restore's own counter
   (`store_read_model.rs:291-302`): seed `counter` with R's `expected_revision`; for R and each following
   archived commit, require `expected_revision == counter` and `version == counter + 1`, then advance `counter`.
   A commit that fails the first refuses `broken_continuity`, the second `version_mismatch`; two ids at one
   version refuse `duplicate_version`. Checking the version too makes the index agree with what step 1's restore
   applies, since restore counts applied commits and never reads the version. R is computed from the decodable
   rows. An undecodable row at or above R refuses the entity (`undecodable`), since continuity cannot pass
   through it and it may itself be a newer reset; an undecodable row below R is a candidate. Commits below R are
   not checked: no restore after step 1 reads them. An entity with no archived reset, or whose first archived
   commit is R, has no candidates. A failure refuses the entity. For `broken_continuity` and `undecodable`,
   step 1's restore of that model fails today and after this change, independently of the trim. For
   `version_mismatch` and `duplicate_version` restore may succeed, since it never reads the version; the trim
   refuses because its floor and step 1's drop are both by version, so such a journal stays untrimmed while
   its restore is unaffected. `--check-trim` reports these two separately, and Acceptance 4 counts them apart.
5. **Record before change.** After step 4 has run for every entity of the tenant, the record is written once:
   each entity gets `max_version`, `floor` (R, or null without candidates), `complete: false` when it has
   candidates (else `true`), and `refused`. The write is the temporary file, fsync, rename, then fsync of the
   tenant directory, all before any archive file changes.
6. **Rewrite, once per file.** Each file holding candidates of passing entities is rewritten once with the
   union of their candidate ids. New guard functions take the guards in one attempt each:
   `try_archive_mutation_guard()` (no wait) and `try_archive_directory_guard(dir)` (one `try_lock`, no retry
   loop). A rewrite unit takes the mutation guard, then the directory guard; if either is busy it releases what
   it holds, leaves the file for the next pass (its entities stay incomplete) and counts
   `read_model_trim_skipped_total{reason="busy"}`. The scheduled sweep cannot overlap the trim (it runs after it
   on the same task), so `busy` comes from a manual compaction trigger or an offline tool; nothing waits while
   holding a guard. The single `try_lock` can also report `busy` for the
   moment a spawned child shares a just-released `flock` (the case the existing guard's 2 s retry covers,
   `archive_repack.rs:40-56`); that costs one file one pass, never safety. Under the guards the unit calls a new
   `erasure::rewrite_locked(path, limit, deadline, options, on_rename, transform)`, with `options` a
   `RewriteOptions { expected, keep_mode }`, which assumes both guards are held by its caller, compares
   `expected` with the file's fingerprint and refuses on a difference, and otherwise does what `rewrite` does
   today, except that with `keep_mode` (which the trim sets) it sets the temporary's permission mode to the
   source's before the rename. `rewrite` opens the temporary with mode 0600 (`erasure.rs:229-236`) while flush and
   compaction create files with `File::create` (`archive_output.rs:96`), so without this a trimmed file would
   become unreadable to an operator or tool running as another user. `rewrite` becomes "take both guards, call
   `rewrite_locked` with no expectation" and keeps its 0600 behaviour for offline erasure. `on_rename` is called around the rename (step 7). Before calling it, the unit checks, and a
   file that fails goes into the entity's `unreachable` list with fingerprint and reason:
   - `pending_repack`: the file is the existing source or one of the outputs of a pending receipt. The unit
     reads every `*.parquet.repair.*.json` in the directory, as `repair_age_index` does
     (`compaction.rs:1295-1306`), and calls a receipt pending when its `source` file exists. A rewrite would
     leave that repack unresumable (`archive_repack.rs:254-269, 368-369`). Outputs of completed repacks are
     trimmed. The next sweep completes a pending repack, which renames its source out of the listing and so
     changes the digest; a later pass trims its outputs.
   - `on_disk` (over 64 MiB), `decoded` (over 256 MiB declared, `MAX_DECODED_BYTES_PER_FILE`), `hard_link`: properties of the file itself.
   - `layout`: a legacy flat file `<root>/events-*.parquet`, which belongs to tenant `default`
     (`storage.rs:1845-1866`) and which `trim_parquet_file`'s layout check refuses.
     Removing an extra link changes only `nlink`, not the fingerprint, so the skip check in step 3 also
     re-stats each recorded `hard_link` file and does not skip a tenant where one now has a single link.

   Two further checks are transient and skip the file like `busy`, leaving its entities incomplete and the file
   out of `unreachable`, so the next pass retries it even on an unchanged tenant:
   - `receipt_unreadable`: a `*.parquet.repair.*.json` in the directory cannot be read or parsed
     (`archive_repack.rs:58-67`); every file in that partition is skipped, since the bad receipt may name it;
   - `disk`: free space below twice the file's size (a new free-space query on the partition directory, for
     example `fs4::available_space`), since the temporary is a full second copy until the
     rename.

   Each counts `read_model_trim_skipped_total{reason}`. A new `trim_parquet_file(mutation, root, path, tenant,
   request, limits, deadline, on_rename)` in `persistence`, where `mutation` is the held `MutationGuard` (only
   its two constructors build one, so the parameter proves the guard is held) and `request` carries `ids`,
   `floors` and `expected`, checks the canonical root and archive layout itself and
   compares the tenant path component with the tenant id as storage writes it, without `ErasureScope`. Its
   transform reads one source row group at a time in 64-row batches, drops a row only when its `event_id` is in
   `ids`, its `event_type` is `MODEL_EVENT`, its `entity_id` is in `floors` and its version is below that
   floor. `ids` holds only the candidate ids the index found in this file. If any row with an id in `ids` fails
   that check, or `removed` differs from the number of indexed candidate rows in the file (every copy counted),
   the file is refused: a file-scoped `transform` skip that leaves every entity with candidates in it
   incomplete, not refused, counted once per file per digest. Every other
   row keeps its values and its order; each source row group with kept rows becomes one output row group (the
   writer flushes at each source group's end; a group with no kept rows writes none), so `entity_id` row-group
   pruning (`storage.rs:1796-1807`) is unchanged and the writer holds one row group at a time. The file is still
   physically re-encoded: it keeps the source's codec, as erasure does (`erasure.rs:376-386`), and writes
   untruncated statistics as archive outputs do (`archive_output.rs:97-100`). It reports `removed` = rows
   dropped. A file whose rows are all candidates becomes a valid zero-row file; the trim never deletes a file.

   When every reachable file holding an entity's candidates has been rewritten, a final record write (same
   fsyncs) sets `complete: true` for it and stores the `files` digest recomputed from the rewritten files' new
   fingerprints and the others' indexed ones. A pass that rewrites nothing stores the indexed digest. At the
   start of each tenant the pass takes `try_archive_mutation_guard()` and each partition's
   `try_archive_directory_guard` and removes `.erasure-<uuid>.pending` temporaries left by a crashed rewrite and
   `_read_model_trim.json.<uuid>.tmp` left by a crashed record write. Both names are matched by an exact prefix,
   a part that parses as a UUID, and the suffix, as `interrupted_temporary` does (`erasure_inventory.rs:104-114`),
   so the offline tool's `.erasure-meta-<uuid>.pending` never matches. If a guard is busy it skips the tenant as
   `busy`. The order at tenant start is: cleanup, release both guards, then listing and the skip check, so no
   guard is held while indexing. An `allsource-erase` run against a live Core then fails on the directory lock instead of losing its
   temporary.
7. **Feed.** `storage_feed.rs` returns a typed `PastEnd` outcome for a row past the end of an existing file
   instead of the `StorageError` string, and `read_feed_payloads` treats it as unresolved (`Ok(None)`), as it
   does a missing file. The store keeps a per-tenant archive generation that only the trim changes, seqlock
   style, through `on_rename`: a guard makes it odd just before the rename and even when dropped, whether the
   rename succeeded, failed or panicked. `feed_payloads` notes the generation before each remap; when the
   re-read misses and the generation is odd or has moved, it remaps and reads again, up to 3 times; it drops the
   feed index only on a miss with the generation even and unchanged (today's behaviour for compaction and
   repack). After 3 moves it fails with the retryable "feed archive changed; retry" and keeps the index. Each
   remap is a whole-tenant `scan_feed_keys` under the strict budget, so a feed read during a pass costs up to 4
   scans; `--check-trim` measures one scan on Longhand's tenant. Positions and the epoch do not change.
8. **Retry and recovery.** A read, write or rename error leaves the original in place and `complete` unset;
   the next pass indexes again. A directory fsync error after a successful rename leaves the trimmed file in
   place, which restores the same model; `complete` stays unset and the next pass indexes again. A crash after
   some files were rewritten, a WAL re-flush of trimmed commits on boot, or candidates left in an unreachable
   file leave commits below R in the archive: they are candidates again, and restore ignores them. A lost record
   makes the next pass index the tenant in full.
9. **Refusals** (an undecodable row at or above R, broken continuity, version mismatch or duplicate version
   from R) skip the entity, log tenant, entity and reason, record `refused`, and count
   `read_model_trim_refused_total{reason}` once per change of the entity's max or the tenant's digest. Skips
   (`no_model`, `file_changed`, `publishing`, `busy`, `deadline`, `cold_tier`, `receipt_unreadable`, `disk`, `transform`,
   and the unreachable and unindexed reasons) are counted separately and are not refusals.

Lock order: the index takes `storage.read()` only to list files; a rewrite unit takes the mutation guard, then
the directory guard, each in one attempt, and never `read_models`, `storage` or the strict slot.

### Running `erasure::rewrite` online

The module doc requires writers, replicas and backup jobs to be stopped. Online use of `rewrite_locked` by the
trim is safe because:

- `archive_mutation_guard` serializes it with compaction and repack in-process (`archive_repack.rs:33-38`,
  `compaction.rs:756`), the directory `flock` serializes it with offline tools, and the trim takes both in one
  attempt each, so it never waits on a guard.
- Flush only creates new files; it never writes an existing one.
- The expected fingerprint, the before/after `unchanged` check and the digest catch any other writer
  (`erasure.rs:223-248`).
- Snapshot catch-up reads each file with one `tokio::fs::read` (`wal_shipper.rs:399`), so a rename never tears
  a transfer; a follower gets the old or the new file, and both restore the same model.
- Fly volume snapshots are block-level; the rename is atomic in the filesystem, so a snapshot holds the old or
  the new file. The in-process backup path takes events, not archive files, and is embedded-only
  (`backup.rs:106`, `embedded/core.rs:890-907`), where the pass never runs.
- Readers that list a tenant's files and later open each by path (restore's `visit_retained_entity`,
  hydration, strict history reads, `scan_feed_keys`, `storage_retained_entity.rs:82-92`) can list before a
  rename and open after it. They then read the trimmed file, which holds every row the old one held except
  candidates. Restore needs only rows at or above the newest reset, which both copies hold; hydration loads no
  candidate from that file; evidence lookups already answer `partial`.

The mutation guard is held per file for two full digests and the rewrite, up to 64 MiB on disk, which blocks
compaction and repack for that time; `--check-trim` reports the per-file rewrite time on a scratch copy. The
module doc changes in the same commit to state that `rewrite_locked` from `trim_parquet_file` is safe online and
why; erasure stays offline-only. `erasure_inventory.rs` classifies `_read_model_trim.json*` as `Kind::Derived`,
so offline erasure of a tenant runs and deletes the record with the manifest; the next pass indexes the tenant
in full.

### Cost of a pass

Estimates, replaced by `--check-trim`'s measurements in Acceptance 1:

- **Index:** the `event_type` and `entity_id` columns of every row of every tenant file, decoded once per pass
  that is not skipped, plus the payload text of commit rows parsed without `changes` (440.9 MB on the first
  pass on this tenant, streamed one batch at a time). Where a file has no offset index, payload pages with no
  commit row are decompressed and discarded. `--check-trim` measures predicate-column bytes, compressed bytes
  read, pages decompressed and wall time. If the index does not fit in 120 s for Longhand, a per-file index
  cache keyed by fingerprint in the record comes into this design before build. Steady state: an active
  tenant's digest changes with every flush, so each hourly pass reads the predicate columns of every file again
  and parses every remaining commit head, about 111 MB of commit text on this tenant after the first trim,
  growing with the journal; `--check-trim` runs the index a second time over the trimmed scratch copy to
  measure it. Model-less tenants are skipped from the manifest flag or, failing that, at the digest once they
  have a record; their first index reads their predicate columns once.
- **Rewrite:** per file, two SHA-256 passes and one source row group at a time in 64-row batches, under the
  mutation guard; memory about one encoded output row group (at most the file's 64 MiB on disk) plus one
  decoded 64-row input batch, which `scan_parquet` bounds at `MAX_DECODED_BYTES_PER_FILE`, 256 MiB.
- **Feed reads during a pass:** up to 4 whole-tenant `scan_feed_keys` per feed read (step 7).

### Effect on memory

Resident commits change only when a tenant is hydrated (restart or eviction): the next hydration loads no commit
the trim removed. The figure is the tree bytes of candidates in reachable files, from `--check-trim`; up to 969
MB on this tenant if every file is reachable. Until the next hydration the resident set still holds them, and
restore ignores them. A trimmed archive also measures smaller to `admit_hydration`, which then admits the
tenant against less memory.

### Behaviour that changes

- **Restore** succeeds where a commit before the model's newest reset would make today's restore refuse: a gap,
  an undecodable payload, or a commit `ReadModel::apply` rejects. The trim removes such commits when they are
  below R and continuity from R holds.
- **Certified history** of a `read-model:` entity (any selection naming one) is refused with the error event
  ingest already uses, `InvalidInput("read model journals require the read-model commit API")`. A certified
  evidence lookup by id that finds nothing answers `coverage: "partial"` instead of `"complete"` when the
  tenant's version manifest holds any `read-model:` entity, because the id may be a trimmed commit. The rule
  does not depend on the trim record, the flag or file contents: a trim never removes R, so R stays in a
  covered file and its entity in the manifest, on the leader and on a follower bootstrapped by snapshot. These
  rules ship with step 1, so every machine allowed to hold trimmed data runs them. Certification already
  requires the manifest's covered set to equal the listed files, and nothing removes a merged input's key from
  `covered` (`storage_retained_entity.rs:172-190`, `version_manifest.rs:73-92`), so a tenant compaction or
  repack has touched, or one with no manifest, already gets the existing "Retained history inventory
  unavailable" error rather than any certified answer. The rule is therefore: `partial` when certified, the
  existing inventory error otherwise. Only an erasure that removes the model entirely removes the entity, and
  then the ids are erased, not trimmed.
  The manifest's entities are a `HashMap` (`version_manifest.rs:34`), so the check is new work: a
  `holds_read_model` flag on `VersionManifest`, derived inside deserialization (`#[serde(from = "RawManifest")]`
  computing it from the entity keys), marked `#[serde(skip_serializing)]` so the on-disk format does not
  change, and kept by `observe`, so manifests written by earlier releases carry it too. Certification reads the manifest with its own `serde_json::from_reader` in `check_history_inventory`
  (`storage_retained_entity.rs:172-190`), not through `VersionManifest::load`, so `check_history_inventory`
  returns the flag beside the certified bool and the evidence path applies the rule from it.
- **Event-level reads** that select commits by name (`/api/v1/events/query` by type or entity, entity history,
  `/api/v1/entities/{id}/state` on a `read-model:` id, whose `version` counts folded events and falls after a
  trim and rehydration) return fewer commits; no caller in `apps/`, `sdks/` or `crates/` does. Unfiltered
  tenant-wide reads (the control-plane `/events/query` proxy, the Query Service's `event_controller` and replay
  analysis, `rust_core_client`) and the global `event_counters` projection see fewer events after rehydration;
  they treat events as a stream and need no change.
- **Feed reads** during a pass remap once per generation move they observe, up to 3 times, then fail
  retryably; the epoch never changes because of the trim.
- **Cold-tier deployments** are not trimmed.
- **Repack outputs.** A trimmed output of a completed repack no longer matches its receipt, so
  `rollback_archive_repack` for that receipt refuses with "replacement fingerprint differs"
  (`archive_repack.rs:362-369`). Rollback fails closed; the trim does not touch receipts. Sources and outputs of
  pending repacks are not trimmed. The backup `<source>.original.<id>` keeps its candidate bytes on the volume;
  it is never hydrated, so it costs disk, not memory, and is out of scope.
- **File age.** The rename gives a rewritten file a new inode. For files without a repack receipt, compaction
  takes age from `metadata.created()` (`compaction.rs:852-857`), so a trimmed file groups as new and is
  compacted later than it would have been. Snapshot TTL uses the name's range and repack outputs take age from
  the receipt's `original_created_at`; both are unchanged.
- **Small and empty files.** A snapshot that shrinks below `small_file_threshold` (10 MB,
  `compaction.rs:210, 861-866`) becomes compaction input again and is merged when grouped with files that hold
  events. A group of only zero-row files is skipped and its files kept (`compaction.rs:1032-1038`), so they are
  re-selected each sweep at the cost of reading their footers and one `warn` log, "candidate files had no
  readable events; skipping snapshot", per sweep.
- **Replicas:** the pass does not run on followers, so their own files keep every commit they received. A
  follower bootstrapped by snapshot after a trim re-ingests the leader's trimmed events and re-flushes its own
  archive, with no record; if promoted, its first pass indexes every tenant in full. Step 1 must run on every
  machine before the flag is set.
- **Rollback:** after the first trim, a release without step 1 cannot restore trimmed models, so reads and
  writes of them fail on every machine holding trimmed files. Roll back only to a release with step 1, or keep
  the flag off.

## Alternatives

- **Move commits out of the resident set** (the draft): frees all commit memory but touches every ingest and
  read path. Continues as its own flow.
- **Fold each model online and compare with today's restore before trimming:** loads each model's journal
  (up to 224.8 MB of commit JSON for the largest model here, plus two fold states), and needs the strict slot and memory admission, all to re-check an
  invariant the property test pins and `--check-trim` shows on real data. Dropped by the owner after t7.
- **Compare against the cached model:** cloning or hashing a model of up to 32 MiB of rows under the
  process-wide `read_models` mutex stalls every tenant's reads and commits. Rejected.
- **Drop the tenant's feed index after a trim:** a new epoch makes every consumer rebuild and re-commit with a
  reset, which grows the journal (unless the durable feed log names the tenant, which production does not).
  Rejected for the remap and the archive generation.
- **Raise erasure's file limits for the trim:** the limits bound the rewrite's memory. Legacy files over
  32 MiB are repacked by the sweep into outputs of at most 32 MiB (`archive_repack.rs:71, 131-135`), but repack
  also refuses a source over 256 MiB on disk, 600,000 rows or 128 MiB of decoded text
  (`archive_repack.rs:113-129, 151`; `archive_budget.rs:40, 44`), and files over 256 MiB declared decoded (`MAX_DECODED_BYTES_PER_FILE`) have
  no path to reachability. A streaming rewrite with bounded memory, as repack does, would reach them; it is bet
  only if `--check-trim` shows a large unreachable share.
- **Delete files whose rows are all candidates:** certified history requires every covered file key to exist.
  Rejected; zero-row files stay.
- **Exempt commits from TTL:** fully expired snapshots would be rewritten every pass. Rejected; Known limit.
- **Snapshot commits:** deferred; the active model's journal since its newest reset is 45.9 MB.

## Security and privacy

No new data is stored or sent. The trim deletes only commits the tenant's own newest archived reset has made
unreachable. The record holds entity ids, versions, event ids and file fingerprints, no payload. Certified
history stops certifying what it can no longer show.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Restore folds from the newest reset (step 1) | Core memory | yes, by redeploy, until the first trim | the model's tenant |
| Trim record `_read_model_trim.json` and its temporary; a crashed temporary removed at the next tenant start | Core volume | yes: losing it costs one full index | the model's tenant |
| Trim record deleted by offline erasure (`Derived`) | Core volume | yes | none: next pass indexes in full |
| Trim rewrite of archive files | Core volume (no cold tier in production) | no | the model's tenant; other rows of the same file must survive |
| Physical re-encoding of a rewritten file's other rows: same values, order, codec and row-group boundaries (groups with kept rows); new pages, dictionaries and untruncated statistics; the source's permission mode kept | Core volume | no | readers of that file; pruning and access unchanged |
| Record writes: at most two per indexed tenant with read models per pass, each with two fsyncs | Core volume | yes | none |
| Trim runs in the compaction task's tick after the sweep, lengthening that tick | Core process | yes | the next compaction tick waits for the trim (single-flight) |
| Compaction ticker set to `MissedTickBehavior::Delay` | Core process | yes, by redeploy | compaction: a late tick no longer triggers back-to-back sweeps |
| `AtomicNodeRole` created in `main.rs` and passed to `serve_v1` and `build_v1_router_with_role`; `build_v1_router(NodeRole)` kept as a wrapper | Core process | yes | role reads and `promote_handler` share one atomic; other callers unchanged |
| `VersionManifest` decoded through `RawManifest` on every load, including each flush (`storage.rs:1418`) and resolve (`storage.rs:1355`) | Core process | yes | manifest readers; on-disk format unchanged |
| `erasure::rewrite` refactored onto `rewrite_locked` | offline erasure (`allsource-erase`) | yes | offline erasure; behaviour asserted unchanged by its existing tests |
| Zero-row files left by a trim | Core volume | yes, when merged | compaction re-selects them |
| `.archive-mutation.lock` created in each partition directory the pass visits | Core volume | yes, by deleting | none; listing and the erasure inventory ignore it |
| Repack receipt no longer matches a trimmed completed output | Core volume | no: that repack's rollback refuses | operators |
| Candidate bytes kept in repack backups `.original.*` | Core volume | n/a: unchanged | disk only |
| `.erasure-*.pending` full second copy during each rewrite | Core volume | yes, at the rename | disk: up to 64 MiB per rewrite; refused below twice the file size free |
| `.erasure-<uuid>.pending` left by a crashed rewrite, the trim's or an offline erasure's, removed by the next pass | Core volume | yes | disk only, up to 64 MiB each; the erasure inventory already treats them as derived |
| New inode and birth time on rewritten files | Core volume | no | compaction grouping of that file |
| Shrunk snapshot becomes compaction input | Core volume | yes, by a later sweep | none |
| Mutation guard held per file rewrite | Core process | yes | compaction and repack wait, including a manual `POST /api/v1/compaction/trigger` request, for at most one rewrite unit |
| Index reads the predicate columns of every file of an active tenant each pass | Core process, volume I/O | yes | ingest, flush, compaction and strict requests share CPU and I/O |
| Feed remaps, each a whole-tenant `scan_feed_keys` under `storage.read()`; up to 4 per read; retryable error after 3 moves | Core memory and I/O, API responses | yes | feed consumers of the tenant |
| A feed row past the end of a file becomes a remap instead of an immediate error, on every feed read; a miss after the remap with the generation even and unchanged drops the index as for compaction | Core memory, API responses | yes, by redeploy | feed consumers of any tenant; no non-trim path reaches the drop |
| Files over 256 MiB left unindexed, with a gauge | Core volume, `/metrics` | yes | operators: such a tenant keeps those files' candidates |
| Archive generation counter per tenant | Core memory | yes | feed reads |
| New `read_model_trim_*` metric series | `/metrics` | yes | metrics consumers |
| Log lines: a warning per failed tenant, refused model and failed rewrite; an info line per pass that rewrote or refused | logs | yes | log consumers |
| `storage.read()` taken briefly at pass start to read the storage directory; a process-local mutex in `main.rs` holding the pass state across ticks | Core process | yes | none: no lock is held while waiting on another |
| Trim skipped on cold-tier deployments | operations | yes | none: nothing is dropped |
| Certified history refusals and `partial` coverage | API responses | yes, by redeploy | clients reading model history or trimmed ids; none found |
| Fewer commits in event-level reads, lower `version` from entity state of a `read-model:` id, lower `event_counters`, smaller archive size for `admit_hydration` | API responses, Core memory | no, once trimmed | tenant-wide readers: counts fall; hydration admits more |
| Followers bootstrapped by snapshot receive trimmed files and no record | Core replicas | no | the model's tenant on that follower |
| Rollback floor raised to step 1's release on every machine | operations | no, once trimmed | operators; every reader and writer of a trimmed model |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `DECODE({expected_revision, reset})` with `changes` ignored | Memory | Deterministic parse of tenant JSON | no |
| `INDEX(tenant commits)` | Memory | Deterministic, budgeted I/O; file fingerprint checked after read | no |
| `VERIFY(continuity_from_R)` | Normative | Deterministic checkpoint on the index | no |
| `WRITE(trim record)` | Execution | Deterministic action | **yes** |
| `REWRITE(archive file)` | Execution | Deterministic action | **yes** |
| `REMOVE(.erasure-<uuid>.pending)` | Execution | Deterministic action | **yes** |
| `REMOVE(_read_model_trim.json.<uuid>.tmp)` | Execution | Deterministic action | **yes** |

Bindings: `DECODE` is `commit_head`, shared with step 1; it reads the payload as `ModelCommit` with `changes` as `IgnoredAny` (serde, unknown fields
ignored) or fails. `WRITE(trim record)` takes `{tenant, files_digest, entities: {entity: {max_version, floor:
null | {version, id}, complete, unreachable: [{path, len, mtime, inode, dev, reason}], refused: null |
reason}}}`. `REWRITE` takes `{file, expected: {len, mtime, inode, dev}, ids, floors: {entity: version}}`.
`REMOVE(.erasure-<uuid>.pending)` takes a path in a partition directory of the tenant whose name is the prefix
`.erasure-`, a UUID and `.pending`. `REMOVE(_read_model_trim.json.<uuid>.tmp)` takes a path in the tenant
directory whose name is `_read_model_trim.json.`, a UUID and `.tmp`.

### Taint and sinks

- **Sources:** commit payloads (client JSON), archive contents, repack receipts, the trim record.

| Sink | Cleared by | Check |
|---|---|---|
| `WRITE(trim record)` | none needed: it records the verdict of `VERIFY(continuity_from_R)`, pass or refusal, and is bookkeeping | written atomically (temporary, fsync, rename, directory fsync) |
| `REWRITE(archive file)` | `VERIFY(continuity_from_R)` for each entity whose rows the file drops, plus the transform's per-row check; ordering requirement: the record is durably written first | continuity: from R, `expected_revision == counter` and `version == counter + 1`, no undecodable row and no version under two ids at or above R, no file changed during the index. Under both guards: the file's fingerprint equals the one indexed; not the source or an output of a pending repack; every row dropped has its id in `ids`, type `MODEL_EVENT`, and a version below its entity's floor, and `removed` equals the indexed candidate rows, else the file is refused; every other row is copied unchanged, the file mode kept. The per-row check alone makes the drop safe: no row at or above R can be removed. Soundness of dropping below R: the reset invariant, pinned by the property test and shown on real data by `--check-trim` |
| `REMOVE(.erasure-<uuid>.pending)` | `archive_mutation_guard` and the partition's directory guard held | prefix, UUID parse and suffix match; path in a partition directory of the tenant; regular file |
| `REMOVE(_read_model_trim.json.<uuid>.tmp)` | `archive_mutation_guard` held; no record write in flight (the pass is the only writer and is at tenant start) | prefix, UUID parse and suffix match; path in the tenant directory; regular file |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| undecodable row at or above R, broken continuity, version mismatch or duplicate version from R | tenant, entity, reason, version | entity recorded `refused`; `read_model_trim_refused_total{reason}`; files untouched |
| node is not the leader | — | pass or tenant not started; re-checked at the next tenant |
| a flush is publishing during the listing | tenant | skipped `publishing`; next pass |
| a repack receipt in the partition is unreadable | file, receipt | partition's files skipped `receipt_unreadable`; entities stay incomplete; next pass |
| file changed or vanished during the index | tenant, file | tenant skipped; `read_model_trim_skipped_total{reason="file_changed"}`; next pass |
| mutation or directory guard busy | file or tenant | released; skipped `busy`; entities stay incomplete; next pass |
| pass deadline reached mid-tenant | tenant | skipped `deadline`; cursor moves past it |
| a file over 256 MiB | tenant, file | file recorded `unindexed`; gauge; the rest of the tenant indexed and trimmed |
| cold tier configured | — | pass does not start; skipped `cold_tier` |
| file changed between index and rewrite | file | `rewrite_locked` refuses; entities stay incomplete; next pass |
| file over 64 MiB, over 256 MiB decoded, hard-linked, or part of a pending repack | file, fingerprint, reason | not rewritten; recorded `unreachable`; `read_model_trim_skipped_total{reason}` |
| too little free disk | file | not rewritten; skipped `disk`; not recorded unreachable; entities stay incomplete; next pass |
| a dropped row fails the transform's check | file, id | file not rewritten; every entity with candidates in it stays incomplete, not refused; `read_model_trim_skipped_total{reason="transform"}` once per file per digest |
| rename error, or a write or fsync error before it | file, error | original kept; generation made even; `complete` unset; next pass |
| directory fsync error after the rename | file, error | trimmed file in place (same model restored); generation made even; `complete` unset; next pass |

### ISA test matrix

| Case | Expectation |
|---|---|
| property: random journals with resets, fold from 0 succeeds | `same_fold_state` of fold from 0 and fold from the newest reset (exhaustive, including `bytes`, `accessed` excluded) |
| property: fold from 0 fails only below the newest reset (gap, undecodable or `apply`-rejected commit) | fold from the newest reset succeeds |
| step 1: an undecodable row below the newest decodable reset | dropped; restore succeeds |
| step 1: an undecodable row above the newest decodable reset | restore fails closed, as today |
| a commit payload without a `reset` key | `commit_head` reads `reset: false`; not undecodable |
| `version_mismatch` or `duplicate_version` where restore succeeds | refused; untrimmed; restore unaffected; reported separately by `--check-trim` |
| a file with an unreadable footer or a legacy schema | recorded `unindexed` (`unreadable`); rest of the tenant trimmed |
| a kept batch over `maintenance_batch()` | file recorded `unindexed` (`budget`); rest of the tenant trimmed |
| a rewritten file | keeps the source's permission mode |
| `removed` differs from the indexed candidate rows in the file (injected) | skipped `transform`; entities incomplete |
| `commit_head` and restore disagree on a reset (injected decode difference) | impossible by construction: one function |
| commits below R with a gap, an undecodable payload or an `apply`-rejected change; continuity from R intact | trimmed; restore unchanged |
| gap after R | refused `broken_continuity`; files untouched |
| two ids at one version at or above R | refused `duplicate_version` |
| a row with undecodable `expected_revision` or `reset` at or above R, including above the last decodable reset | refused `undecodable`; files untouched |
| a row with undecodable indexed fields below R | a candidate; trimmed |
| a flush publishing during the listing | skipped `publishing`; next pass |
| an unreadable repack receipt in a partition | that partition's files skipped `receipt_unreadable`; retried next pass |
| free disk recovers on an unchanged tenant after a `disk` skip | next pass rewrites the file |
| a source with several row groups | output keeps the same row-group boundaries and codec; writer peak about one row group |
| embedded store | the pass never starts; `entity_snapshots` unaffected |
| model with no archived reset, or whose first archived commit is R | no candidates; recorded complete |
| rows below R | dropped; the file loses exactly those ids (row count and id-set diff); every other row unchanged |
| two models with candidates in one file | one rewrite with both id sets; both complete |
| commits out of `(version, id)` order across files | index sorts them; same result as in-order files |
| duplicate commit rows from a WAL re-flush | deduplicated; every copy of a candidate dropped; no refusal |
| non-commit rows with large payloads in the same files | not kept by the `RowFilter`; budget charges only commit rows and predicate columns |
| pass peak RSS on Longhand's archive copy | within the figure from Acceptance 1 |
| a strict retained query during a pass | served as without the pass; the pass takes no strict slot |
| the trim runs on the compaction tick | starts only after the tick's `compact()` returns |
| three ticks in a row on an active tenant, no manual trigger | the trim completes the tenant; no `busy` from the scheduled sweep |
| manual compaction trigger during the index | `file_changed` or `busy`; nothing outside candidates dropped; next pass completes |
| manual compaction trigger during a rewrite | the trigger waits for the unit; or the unit finds the guard busy and skips; next pass completes |
| a tenant whose manifest loads with `holds_read_model` false | skipped `no_model` before listing |
| a tenant without models and no manifest | indexed once; record with `files` only; skipped at the digest while unchanged |
| a persistent `.archive-output.*.pending` marker from a failing repack | skipped `publishing` each pass; counter rises |
| a legacy flat file holding candidates | not rewritten; recorded unreachable `layout` |
| an offline tool holds a directory guard at a rewrite | the unit skips `busy`; nothing waits |
| a guard busy at a tenant's start | cleanup skips the tenant `busy` |
| a trim longer than the interval | with `MissedTickBehavior::Delay` the next tick waits a full interval; passes never overlap |
| a rewrite unit with both guards held | `rewrite_locked` runs without taking either guard again |
| a repack goes pending after the index, then the trim reaches its source or output | refused `pending_repack` under the guards; the next sweep resumes the repack |
| completed repack output holds candidates | trimmed; `rollback_archive_repack` then refuses with "replacement fingerprint differs" |
| free disk below twice a file's size | not rewritten; skipped `disk` |
| tenant B runs out the deadline before A is reached | next pass starts at A with the full deadline; no `deadline` skip for A |
| tenant A runs out the deadline after leading a pass | A skipped `deadline`; cursor moves past A; B visited next pass |
| a file over 256 MiB | recorded `unindexed`; gauge set; the rest trimmed; no refusal |
| an unindexed file holds a commit between R and the newest indexed commit | gap; refused `broken_continuity`; nothing dropped |
| R's version is not R's `expected_revision + 1` | refused `version_mismatch` |
| a version skip below R | trimmed; continuity is not checked below R |
| `ALLSOURCE_ROLE=follower` with the flag set | the pass never starts |
| follower promoted at runtime mid-interval | trims from the next tick |
| restart more often than the interval | first delay is compaction's, derived from the last recorded sweep; the trim still runs |
| a restore lists files before a rename and opens them after | same model restored |
| hydration lists a file before a rename and opens it after | no candidate from that file; every row at or above R present |
| hydration opens a file before a rename | that file's candidates loaded; same model restored |
| the extra link of a `hard_link` file removed, tenant otherwise unchanged | not skipped; next pass rewrites the file |
| crash during a record write | `_read_model_trim.json.<uuid>.tmp` removed at the next tenant start; record intact or absent |
| a file named `.erasure-meta-<uuid>.pending` in a partition | not removed |
| a source row group whose rows are all candidates | no output row group for it; the others keep their boundaries |
| cold tier configured | pass does not start; nothing dropped |
| trimmed rows before a non-model event in the same file | the event feed returns that event at the same position after the remap |
| feed row past the end of a trimmed file | typed `PastEnd`, remapped; no error |
| a second file rewritten between the feed's remap and re-read | remaps again; same epoch; no index drop |
| a rename lands between the feed's remap and re-read | generation odd or moved; remaps again; no index drop |
| rename fails after the generation turns odd | generation even again; feed reads succeed |
| a file whose rows are all candidates | rewritten as a valid zero-row file; hydration and the feed read it; a later sweep keeps it or merges it, never fails |
| a file over 64 MiB or 256 MiB decoded, or hard-linked | not rewritten; recorded unreachable with reason; no refusal |
| early candidates in an unreachable file, later ones trimmed; next pass | candidates below R ignored by continuity; no refusal |
| two passes, a new reset arriving between them | second pass trims to the new reset |
| crash after rewriting one of two files, restart | `complete` unset; next pass completes; no refusal |
| crash during a rewrite | `.erasure-*.pending` removed by the next pass; original intact |
| crash after the record rename, before a rewrite | record durable (directory fsync asserted by a call-order test); next pass completes |
| WAL re-flush of trimmed commits on boot | digest changes; next pass trims them; restore unaffected |
| compaction merges untrimmed candidates into a new file | digest changes; next pass trims them |
| a file compacted away during the index | skipped `file_changed`; next pass completes |
| a file changed between index and rewrite | `rewrite_locked` refuses; next pass completes |
| `ids` names a non-commit row or a version at or above the floor (injected) | file refused; nothing dropped |
| tenant id containing `.` | rewrite succeeds |
| trim record deleted, unparseable, or removed by offline erasure | next pass indexes in full; no refusal |
| model erased offline and recreated, its max passing the old R | indexed afresh; no refusal |
| snapshot catch-up from a trimmed leader, including a zero-row file | `load_all_events` succeeds; the follower restores the same model; after promotion its first pass indexes in full, and a commit succeeds without `VersionConflict` |
| offline erasure preview and apply on a trimmed tenant | succeed; the record is classified derived |
| refused model on an unchanged tenant | tenant skipped; refusal counted once |
| pass after a trimming pass, nothing else changed | tenant skipped (digest stored after the rewrites) |
| follower (`AppState.role` is `Follower`) | the pass does not run |
| restart after a trim, then a commit on the trimmed model | succeeds without `VersionConflict` |
| trimmed archive plus an untrimmed resident copy | restore gives the same model from both |
| certified history naming a `read-model:` entity | refused with the ingest error |
| certified evidence lookup of a trimmed commit id | `coverage: "partial"` |
| the same lookup after the trim record is deleted or unparseable, and after offline erasure of the record | `coverage: "partial"` |
| the same lookup on a follower running step 1's release, bootstrapped by snapshot from a trimmed leader | `coverage: "partial"` (its re-flushed manifest holds the model entity) |
| the same lookup on a compacted tenant whose `covered` lists a merged input | the existing "Retained history inventory unavailable" error, as today |
| a manifest written by the previous release, an inactive model, then an evidence miss on a trimmed id through `/api/v1/events/history?event_id=` | `coverage: "partial"` |
| evidence miss on a tenant with no `read-model:` entity | `coverage: "complete"` as today |
| commits arriving during the pass | never dropped (versions above R) |

## Testing

- **Unit:** the `RowFilter` index reader and `IgnoredAny` decode, with undecodable rows; the three budget
  profiles and what they charge, including the predicate charge before `build()`; the per-row-group rewrite;
  the `publishing`, `receipt_unreadable` and `disk` skips; the evidence `partial` rule;
  the index sort and dedup; candidate selection; continuity from R; the reset property test over
  `fold_journal`; record write, read, fsync order, unparseable record, `complete`, `refused` and the skip
  digest; `try_archive_mutation_guard` and `try_archive_directory_guard`; `rewrite_locked` with held guards and
  an expected fingerprint; `trim_parquet_file`'s filter, check, tenant comparison and report; pending-repack
  detection from receipts; temporary cleanup; the generation guard on success, failure and panic; restore's
  reset pruning; `storage_feed`'s `PastEnd`; the feed's generation-bounded remap; the erasure inventory's
  classification.
- **Integration (`apps/core/tests/`):** every ISA case.
- **Prototype before build:** `allsource-inspect read-models --check-trim` runs the index and continuity over
  the archive copy, folds each model with `fold_journal` from revision 0 and from R and compares them, and
  reports per model: bytes and tree bytes to drop, the part in unreachable files by reason, and journal bytes
  against the 805 MB strict budget; per candidate-holding file: on-disk and declared decoded size, compressed
  bytes read, pages decompressed, predicate-column and payload bytes decoded, and rewrite time and peak RSS on a
  scratch copy; one `scan_feed_keys` time; and peak RSS and wall time for the index. Output committed under
  `docs/reports/data/`.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| The invariant (reset clears the model) | rock | `ReadModel::apply`, `store_read_model.rs:176-182, 212-214`; the property test; `--check-trim`'s fold comparison |
| Step 1, restore from the newest reset | rock | — |
| Trim correctness | sand | `--check-trim` on the archive copy, then the ISA tests |
| Pass cost on a 440.9 MB journal | sand | `--check-trim` index wall time, bytes read and decoded, peak RSS |
| Share of candidates in reachable files | water | `--check-trim`'s per-file sizes and reasons |
| Feed after an in-place rewrite | sand | the feed ISA cases |
| Memory after the next hydration | sand | `--check-trim` tree bytes, then resident bytes on the archive copy |

## Acceptance

1. `allsource-inspect read-models --check-trim` on the archive copy reports all three models passing continuity
   from R, fold from 0 equal to fold from R, the bytes and tree bytes to drop with the unreachable part by
   reason, per-file sizes, bytes read, rewrite times and rewrite peak RSS, one `scan_feed_keys` time, and the
   index's wall time and peak RSS, with the index inside 120 s, plus a second index run over the trimmed scratch
   copy for the steady-state cost, and any `version_mismatch` or `duplicate_version` models listed separately;
   the output is committed and sets the peak-memory figure the tests assert.
2. `cargo test -p allsource-core` covers every ISA case and passes.
3. After a trim of the archive copy, each model's restored rows-and-versions hash and revision equal those
   before; `allsource-inspect read-models` reports `bytes_before_last_reset` equal to the unreachable part
   `--check-trim` reported (zero when every file is reachable); hydrating it holds fewer resident payload-tree
   bytes by at least 90% of the reachable tree bytes.
4. In production, step 1's release deploys to every machine first; with the flag on after it,
   `read_model_trim_refused_total` stays at zero for Longhand's models other than any `--check-trim` listed as
   `version_mismatch` or `duplicate_version` (skips are counted separately), and after
   the next restart `allsource_resident_structure_bytes{structure="events"}` falls.

## Known limit

A tenant TTL shorter than a model's journal since its newest reset breaks that model's restore, today and after
this change. Only `system` has a TTL in production. Followers are not trimmed: on a follower, a model whose
journal outgrows the 805 MB strict budget fails to restore, today and after this change, because step 1 shortens
the fold but not the read; `--check-trim` reports each model's journal bytes against that budget.
