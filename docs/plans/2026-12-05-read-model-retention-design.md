# Read-model commit retention: design

Date: 2026-12-05. Brief: [2026-12-05-read-model-retention-brief.md](2026-12-05-read-model-retention-brief.md).
Evidence: [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md),
[read-model measurements](../reports/data/2026-12-05-read-model-retention-measurements.json),
[text storage measurements](../reports/data/2026-12-05-text-storage-measurements.json).
Review history: rounds 1–3 (r1a … r3b) reviewed a design that also moved commits out of the resident event
set; after round 3 the owner split it, and that change continues from
[the draft](2026-12-05-read-model-resident-commits-design-draft.md). The trim design's reviews are t1a, t1b,
t2a, t2b, t3a and t3b, resolved below.

## Decision

Two steps, shipped in order.

1. **Restore from the newest reset.** Restore folds a model's journal from its newest reset instead of from
   revision 0. Read-only; safe to roll back.
2. **Trim**, behind `ALLSOURCE_READ_MODEL_TRIM` (default off), enabled only after step 1 has run in production.
   A maintenance pass on the leader removes each model's commits older than its newest archived reset, from
   the files it can rewrite, after a continuity check and two folds over one streamed read show the removal
   cannot change the model. A per-entity trim record is written before any file changes and marked complete
   after. After the first trim, rollback is only to a release that has step 1.

Commits stay resident and are written exactly as today; no ingest path changes. On Longhand's tenant the
candidates are 329.8 MB of 440.9 MB of commit JSON (74.8% of the bytes; 19,859 of 28,836 commits). What the
first pass removes is the part of that in files the rewrite can reach, which `--check-trim` reports. If that
part is small, step 1 ships alone and step 2 is not bet.

## Context

- **Commits** (`allsource.read_model.committed`, `MODEL_EVENT`) are written by `commit_model`
  (`apps/core/src/store_read_model.rs:322-388`) under the process-wide `read_models` mutex and held resident
  like any event. Every read-model and view answer comes from the cached `ReadModel`; commits are read only by
  `read_model_journal` (`:260-289`, strict budget, a cloned `Vec<Event>`) when `restore_read_model` (`:291-304`)
  rebuilds a model missing from the cache. Restore checks continuity from revision 0.
- **A reset clears the model.** `ReadModel::apply` with `reset: true` clears `rows`, `versions` and `bytes` and
  sets `reset_revision` (`store_read_model.rs:176-182`); `revision`, `checkpoint` and `ready` are overwritten
  by every commit (`:212-214`). State after a reset commit therefore depends on earlier commits only through
  `revision`, which the reset commit's `expected_revision` carries. `MAX_MODEL_BYTES` (32 MiB, `:25`) bounds
  serialized row bytes, not the heap of the `Value` trees; on this tenant commit payload trees are 2.94× the
  JSON (1,296,011,420 tree bytes for 440,884,867 JSON bytes).
- **Archive reads.** Row groups are pruned by `entity_id` min/max statistics only (`storage.rs:1796-1807`), so a
  `read-model:` id passes nearly every row group. `visit_retained_selection` decodes the whole batch, payload
  included, then filters and charges only selected bytes (`storage_retained_entity.rs:93-95, 107-150`). No
  maintenance budget exists in `archive_budget.rs`.
- **Version manifest:** `_version_manifest.json` holds each entity's highest archived version, a max that only
  rises, and the set of covered file keys (`version_manifest.rs:32-38, 73-92`).
- **Event feed** addresses archived events as `Locator::Archive { file, row }` (`store_feed.rs:388, 745`);
  `read_feed_payloads` matches rows by event id and returns `None` on a miss or a deleted file, and
  `feed_payloads` then remaps from a fresh key scan, keeping positions and the epoch (`store_feed.rs:655-727,
  731-764`). A row past the end of an existing file is an untyped `StorageError` (`storage_feed.rs:143-146`)
  that `read_feed_payloads` propagates (`store_feed.rs:715-716`). Commits are never feed candidates
  (`store_feed.rs:385, 401, 496, 513`).
- **Archive rewrites.** `erasure::rewrite` (`erasure.rs:205-260`, `pub(super)`) takes the mutation and
  directory guards, refuses a source over its byte limit or with more than one hard link
  (`regular_file_within`, `:150-154, 223`), checks the source unchanged by inode, device, length and mtime
  (`unchanged`, `:178-187`) plus a digest, renames a temporary file over the original path, and returns without
  renaming when the report shows nothing removed (`:238-243`). `erase_parquet_file` passes `MAX_FILE_BYTES` =
  64 MiB (`:31, 352`) and refuses files declaring more than `MAX_DECODED_BYTES` = 128 MiB (`:35, 374-376`). The
  module doc says it is offline-only (`erasure.rs:1-4`).
- **File sizes.** Compaction targets 128 MB files, up to 256 MB (`compaction.rs:208-209`). The same sweep then
  repacks every file over `ArchiveReadLimits::default().max_file_bytes` = 32 MiB into bounded
  `events.repacked.<id>.*` outputs, keeping the source as `<source>.original.<id>` and a receipt
  (`compaction.rs:764-797`, `archive_repack.rs:69-221`). No code retires receipts. Archive listing reads only
  `.parquet` files (`storage.rs:1973-1983`), so backups are never hydrated.
- **Replication:** followers write their own archives from shipped WAL entries and refuse writes
  (`wal_receiver.rs:21-26, 448-453`, `store.rs:797-798`).
- **Certified history** (`store_history.rs:140-162`, `web/event_history.rs:100, 118-122`) certifies coverage
  from the manifest's file keys alone (`storage_retained_entity.rs:62-68, 187-190`).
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
- **Trim record:** `_read_model_trim.json` in the tenant's storage directory. Per tenant: `files`, a digest of
  `(path, len, mtime, inode)` over the tenant's `.parquet` files at the end of the last pass. Per entity:
  `floor` (a reset's version, id and `expected_revision`), `max_version_seen` (the entity's manifest max when
  read), `complete` (every reachable file holding a candidate was rewritten), and `unreachable` (`path, len,
  mtime, inode` of files holding candidates that the rewrite cannot reach).
- **Candidates:** archived commits with version below R.

### Step 1: restore from the newest reset

`read_model_journal` keeps the highest reset version seen and drops commits below it while reading, from the
archive and the resident set; `restore_read_model` starts its fold there, seeding `revision` from that reset's
`expected_revision`, and checks continuity from there. A journal with no reset starts at
`expected_revision == 0` as today. Restore no longer holds pre-reset commits. Today's fold from revision 0 stays
as a pure function, `fold_journal_from_start`, used by step 2's fold A and by `--check-trim`.

### Step 2: trim

The pass runs on the leader only, one tenant at a time, after the compaction sweep. Followers keep full
journals; step 1 bounds their restore.

1. **New reader and budget.** `ArchiveReadLimits::maintenance()` in `archive_budget.rs`: 1 GiB decoded bytes
   and 240 s per tenant pass (the compaction sweep's deadline), no row cap. The budget charges the decoded
   bytes of every column it decodes: `entity_id` and `event_type` for every row, and `event_id`, `version` and
   `payload` for matching rows only. A new reader in `storage_model_journal.rs` reads each tenant file with a
   parquet `RowFilter` whose `ArrowPredicate` keeps rows with `event_type == MODEL_EVENT` and an `entity_id`
   starting with `read-model:`, so the payload column is decoded only for commit rows. One pass serves every
   model of the tenant and yields `{entity, file, version, id, expected_revision, reset, changes}` per row
   without building `Event`s. It takes `storage.read()` only to list files; each file is read without it, with
   its `(len, mtime, inode)` taken at open and compared after the read. A file that changed or vanished
   mid-read skips the tenant with `read_model_trim_skipped_total{reason="file_changed"}`; the next pass retries.
2. **Skip.** A tenant is skipped without decoding when its record's `files` digest equals a fresh one (a
   directory listing and one `stat` per file), every `read-model:` entity in the manifest has a record with
   `complete` set, and each entity's manifest max equals its `max_version_seen`. A crash, a rewrite error, a
   WAL re-flush or a compaction that merges candidates into a new file all change the digest or leave
   `complete` unset, so the tenant is read again. On an active tenant the digest changes with every flush, so
   most passes read the tenant: after the first trim, about 111 MB of commit JSON (all three models' commits
   since their newest reset: 45.9 + 31.3 + 33.8 MB) plus candidates left in unreachable files.
3. **Continuity**, per entity, over the archived commits:
   - **With a record:** commits below `floor.version` are dropped from the stream (they are leftover
     candidates); the floor commit must be present by id, and continuity starts there, seeding `revision`
     from `floor.expected_revision`.
   - **Without a record:** from the first archived commit when it is a reset, seeding `revision` from its
     `expected_revision`; otherwise from `expected_revision == 0`.

   Every following commit's `expected_revision` equals the previous revision, with no gap and no duplicate
   version.
4. **Two folds** over the same stream, pure functions: fold A is `fold_journal_from_start` from the span's
   start; fold B starts at R. `rows`, `versions`, `revision`, `reset_revision`, `checkpoint` and `ready` must be
   equal. A commit `ReadModel::apply` rejects (key over 512 bytes, row over the page bound, model over 32 MiB or
   100,000 keys) fails fold A and refuses the entity as `apply_rejected`.

   Both folds use `apply`, so their equality checks the implementation of step 1 against today's algorithm,
   not the invariant. VERIFY's soundness is the reset invariant plus revision seeding (Context, `apply`
   `:176-182, 212-214`), pinned by a property test over generated journals: for any journal with a reset,
   folding from revision 0 and from its newest reset give equal state. On real data, `--check-trim` compares
   fold B with today's restore. The pass never reads the cached model and never takes `read_models`.
5. **Record before change.** For an entity that passes 3 and 4, the trim record is written atomically
   (temporary file, fsync, rename) with `floor := R`, `max_version_seen` and `complete: false` before any
   archive file changes.
6. **Rewrite**, with a new `trim_parquet_file(root, path, tenant, ids, expected, deadline)` in `persistence`:
   it reuses `erase_parquet_file`'s canonical-root, layout and tenant checks and `erasure::rewrite`'s guards,
   checks and in-place rename, with a transform that drops rows whose `event_id` is in `ids`, copies every other
   row unchanged, and reports `removed` = rows dropped so `rewrite` renames. `expected` is the file's
   `(len, mtime, inode)` from step 1; a file that no longer matches is left alone and the entity stays
   incomplete. A file whose rows are all candidates becomes a valid zero-row Parquet file. A file the rewrite
   cannot reach (over 64 MiB on disk, over 128 MiB decoded, or hard-linked) is not rewritten: it goes into
   the entity's `unreachable` set with its fingerprint and counts
   `read_model_trim_skipped_total{reason="unreachable"}`. When every reachable file holding the entity's
   candidates has been rewritten, a second atomic write sets `complete: true`; after all entities of the
   tenant, the record's `files` digest is recomputed and written.
7. **Feed.** `storage_feed.rs` returns a typed `PastEnd` outcome for a row past the end of an existing file
   instead of the `StorageError` string, and `read_feed_payloads` treats it as unresolved (`Ok(None)`), as it
   does a missing file, so the existing remap runs; positions and the epoch do not change. No trimmed id is
   ever looked up, since commits are never feed candidates.
8. **Retry and recovery.** A read, decode, write or rename error leaves the original in place and `complete`
   unset; the next pass reads the tenant again and continues from the record's floor. A crash after some files
   were rewritten, a WAL re-flush of trimmed commits on boot, or candidates left in an unreachable file leave
   commits below the floor in the archive: continuity drops them (3), they are candidates again, and restore
   ignores them.
9. **Refusals** (decode failure, missing floor commit, broken continuity, `apply_rejected`, unequal folds,
   budget exceeded) skip the entity, log tenant, entity and reason, and count
   `read_model_trim_refused_total{reason}`. Skips (`file_changed`, `unreachable`) are counted separately and
   are not refusals.

Lock order: the reader takes `storage.read()` only to list files; step 6 takes the mutation and directory
guards per file and never `read_models` or `storage`.

### Running `erasure::rewrite` online

The module doc requires writers, replicas and backup jobs to be stopped. Online use is safe here because:

- `archive_mutation_guard` serializes `rewrite` with compaction and repack in-process
  (`archive_repack.rs:33-38`, `compaction.rs:756`, `erasure.rs:212`).
- Flush only creates new files; it never writes an existing one.
- The before/after `unchanged` check plus the digest catch any other writer (`erasure.rs:223-248`).
- Snapshot catch-up reads each file with one `tokio::fs::read` (`wal_shipper.rs:398`), so a rename never tears
  a transfer; a follower either gets the old or the new file, and both restore the same model.

The guard is held per file for two full digests and the rewrite, up to 64 MiB on disk, which blocks compaction
and repack for that time; `--check-trim` reports the per-file rewrite time on the archive copy. The module doc
changes in the same commit to state that `trim_parquet_file` is safe online and why; erasure stays
offline-only.

### Cost of a pass

Peak memory per entity, estimated: two fold states, each up to the 32 MiB serialized-row limit × 2.94 for trees
(≈ 94 MiB; the 2.94 factor is the commit-payload average, not a bound on folded state), plus one 256-row batch
of commit payloads (≤ 60 MiB at the 240 KiB commit limit, since the `RowFilter` keeps non-commit payloads out).
`--check-trim` measures peak RSS, wall time, and rows and bytes decoded per file and per entity; Acceptance 1
and the tests use the measured figures.

### Effect on memory

Resident commits change only when a tenant is hydrated (restart or eviction): the next hydration loads no commit
the trim removed. The figure is the tree bytes of candidates in reachable files, from `--check-trim`; up to 969
MB on this tenant if every file is reachable. Until the next hydration the resident set still holds them, and
restore ignores them.

### Behaviour that changes

- **Restore** succeeds where a commit before the model's newest reset would make today's restore refuse: a gap,
  an undecodable payload, or a commit `ReadModel::apply` rejects. The trim refuses such entities (step 3's
  continuity, step 4's `apply_rejected`), so their candidates stay.
- **Certified history** of a `read-model:` entity (any selection naming one) is refused with the error event
  ingest already uses, `InvalidInput("read model journals require the read-model commit API")`. A certified
  evidence lookup by id that finds nothing, on a tenant with a trim record, answers `coverage: "partial"`
  instead of `"complete"`, because the id may be a trimmed commit.
- **Event-level reads** that select commits by name (`/api/v1/events/query` by type or entity, entity history)
  return fewer commits after a trim; no caller in `apps/`, `sdks/` or `crates/` does. Unfiltered tenant-wide
  reads (the control-plane `/events/query` proxy, the Query Service's `event_controller` and replay analysis,
  `rust_core_client`) see fewer events and smaller counts; they treat events as a stream and need no change.
- **Repack outputs.** A trimmed `events.repacked.<id>.*` file no longer matches its receipt, so
  `rollback_archive_repack` for that receipt refuses with "replacement fingerprint differs"
  (`archive_repack.rs:362-368`). Rollback fails closed; the trim does not touch receipts. The backup
  `<source>.original.<id>` keeps its candidate bytes on the volume; it is never hydrated, so it costs disk, not
  memory, and is out of scope.
- **File age.** The rename gives a rewritten file a new inode. For files without a repack receipt, compaction
  takes age from `metadata.created()` (`compaction.rs:852-857`), so a trimmed file groups as new and is
  compacted later than it would have been. Snapshot TTL uses the name's range, not the file's age, and is
  unchanged. Repack outputs take age from the receipt name and are unchanged.
- **Snapshots** that shrink below `small_file_threshold` (10 MB, `compaction.rs:210, 861-866`) become
  compaction input again and are merged by a later sweep.
- **Replicas** keep their own files, untrimmed; the pass does not run on them.
- **Rollback:** after the first trim, a release without step 1 cannot restore trimmed models, so writes to them
  fail. Roll back only to a release with step 1, or keep the flag off.

## Alternatives

- **Move commits out of the resident set** (the draft): frees all commit memory but touches every ingest and
  read path. Continues as its own flow.
- **Drop the tenant's feed index after a trim:** a new epoch makes every consumer rebuild and re-commit with a
  reset, which grows the journal. Rejected for the remap.
- **Raise erasure's file limits for the trim:** the limits bound the rewrite's memory. Files over 32 MiB are
  repacked by the sweep into bounded outputs the trim can reach; files over 128 MiB decoded have no mechanism
  in this design. A streaming rewrite with bounded memory, as repack does, is the one that would reach them;
  it is bet only if `--check-trim` shows a large unreachable share.
- **Compare against the cached model:** cloning or hashing a model of up to 32 MiB of rows under the
  process-wide `read_models` mutex stalls every tenant's reads and commits, and after a restart the cached
  model is itself built by step 1's fold. Rejected; the property test and `--check-trim` carry that check.
- **Exempt commits from TTL:** fully expired snapshots would be rewritten every pass. Rejected; Known limit.
- **Snapshot commits:** deferred; the active model's journal since its newest reset is 45.9 MB.

## Security and privacy

No new data is stored or sent. The trim deletes only commits the tenant's own newest archived reset has made
unreachable, after continuity and the folds show it and the record is written. Certified history stops
certifying what it can no longer show.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Restore folds from the newest reset (step 1) | Core memory | yes, by redeploy, until the first trim | the model's tenant |
| Trim record `_read_model_trim.json` | Core volume | partly: deleting it makes the next pass start continuity at the first archived commit; after a complete trim that is a reset and passes; a crash-split file set then refuses (`broken_continuity`) until fixed | the model's tenant |
| Trim rewrite of archive files | Core volume (no cold tier in production) | no | the model's tenant; other rows of the same file must survive |
| Repack receipt no longer matches a trimmed output | Core volume | no: that repack's rollback refuses | operators |
| Candidate bytes kept in repack backups `.original.*` | Core volume | n/a: unchanged | disk only |
| New inode and birth time on rewritten files | Core volume | no | compaction grouping of that file |
| Shrunk snapshot becomes compaction input | Core volume | yes, by the next sweep | none |
| Mutation guard held per file rewrite | Core process | yes | compaction and repack wait |
| Feed locators remapped after a rewrite | Core memory | yes | every feed consumer of the tenant |
| Certified history refusals and `partial` coverage | API responses | yes, by redeploy | clients reading model history or trimmed ids; none found |
| Fewer commits in event-level reads | API responses | no, once trimmed | tenant-wide readers: counts fall |
| Rollback floor raised to step 1's release | operations | no, once trimmed | operators |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `DECODE({expected_revision, reset, changes})` | Memory | Deterministic parse of tenant JSON | no |
| `STREAM(tenant commits)` | Memory | Deterministic, budgeted I/O; file fingerprint checked after read | no |
| `FOLD` A and B | Execution, pure | Deterministic function | no |
| `VERIFY(trim_preserves_model)` | Normative | Deterministic checkpoint | no |
| `WRITE(trim record)` | Execution | Deterministic action | **yes** |
| `REWRITE(archive file)` | Execution | Deterministic action | **yes** |

Bindings: `DECODE` reads the payload as `ModelCommit` (serde, unknown fields ignored) or fails. `WRITE(trim
record)` takes `{tenant, files_digest, entities: {entity: {floor: {version, id, expected_revision},
max_version_seen, complete, unreachable: [{path, len, mtime, inode}]}}}`. `REWRITE` takes `{file, expected:
{len, mtime, inode}, ids}`, every id a candidate of the file's tenant.

### Taint and sinks

- **Sources:** commit payloads (client JSON), archive contents, the trim record.

| Sink | Cleared by | Check |
|---|---|---|
| `WRITE(trim record)` | `VERIFY(trim_preserves_model)` | no decode failure; floor commit present when a record exists; continuity from the floor, else from a first-archived reset, else revision 0; no `apply` rejection; fold A equals fold B; within budget; no file changed during the read. Soundness rests on the reset invariant, pinned by the property test |
| `REWRITE(archive file)` | the record written with `floor` above every dropped id, for every entity whose rows the file drops | the file's fingerprint equals the one read; every id is an archived commit of an entity whose record's floor is above it; every other row is copied unchanged |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| decode failure, missing floor commit, broken continuity, `apply_rejected`, unequal folds, budget exceeded | tenant, entity, reason, first differing field | entity skipped; `read_model_trim_refused_total{reason}`; files untouched |
| file changed or vanished during the read | tenant, file | tenant skipped; `read_model_trim_skipped_total{reason="file_changed"}`; next pass |
| file changed between read and rewrite | file | not rewritten; entity stays incomplete; next pass |
| file over 64 MiB, over 128 MiB decoded, or hard-linked | file and fingerprint | not rewritten; recorded `unreachable`; `read_model_trim_skipped_total{reason="unreachable"}` |
| rewrite error | file, error | original kept; `complete` unset; next pass continues from the floor |

### ISA test matrix

| Case | Expectation |
|---|---|
| entity with a decode failure | nothing dropped |
| gap in commits before R, no record | refused; files untouched |
| record exists but its floor commit is missing | refused `missing_floor`; files untouched |
| fold B differs from fold A (injected) | refused; files untouched |
| a pre-R commit `apply` rejects | refused `apply_rejected`; files untouched; restore still succeeds |
| property: random journals with resets | fold from 0 equals fold from the newest reset |
| rows below R, continuity intact | dropped; the file loses exactly those ids (row count and id-set diff); every other row unchanged |
| non-commit rows with large payloads in the same files | not decoded (budget charges only `entity_id` and `event_type` for them) |
| trimmed rows before a non-model event in the same file | the event feed returns that event at the same position after the remap |
| feed row past the end of a trimmed file | typed `PastEnd`, remapped; no error |
| a file whose rows are all candidates | rewritten as a valid zero-row file; hydration and the feed read it |
| a file over 64 MiB or 128 MiB decoded, or hard-linked | not rewritten; recorded unreachable with fingerprint; entity complete; no refusal |
| early candidates in an unreachable file, later ones trimmed; next pass | continuity starts at the floor; no refusal |
| two passes, a new reset arriving between them | second pass continues from the floor and trims to the new reset |
| crash after rewriting one of two files, restart | `complete` unset; next pass reads, completes from the floor; no refusal |
| WAL re-flush of trimmed commits on boot | digest changes; next pass trims them; restore unaffected |
| compaction merges untrimmed candidates into a new file | digest changes; next pass trims them |
| a file compacted away during the read | skipped `file_changed`; next pass completes |
| a file changed between read and rewrite | not rewritten; next pass completes |
| trim record deleted after a complete trim | next pass starts at the first archived reset; passes |
| nothing changed since the last complete pass | tenant skipped without decoding |
| trimmed repack output, then `rollback_archive_repack` | refuses with "replacement fingerprint differs" |
| follower | the pass does not run |
| restart after a trim, then a commit on the trimmed model | succeeds without `VersionConflict` |
| trimmed archive plus an untrimmed resident copy | restore gives the same model from both |
| certified history naming a `read-model:` entity | refused with the ingest error |
| certified evidence lookup of a trimmed commit id | `coverage: "partial"` |
| commits arriving during the pass | never dropped (versions above R) |

## Testing

- **Unit:** the `RowFilter` reader and decode; `maintenance()` limits and what they charge; candidate selection;
  continuity from 0, a floor and a first-archived reset; the two folds and the reset property test; record
  write, read, `complete` and the skip digest; `trim_parquet_file`'s filter, fingerprint check and report;
  restore's reset pruning; `storage_feed`'s `PastEnd`.
- **Integration (`apps/core/tests/`):** every ISA case.
- **Prototype before build:** `allsource-inspect read-models --check-trim` runs the reader, continuity and both
  folds over the archive copy, compares fold B with today's restore from revision 0, and reports per model:
  bytes and tree bytes to drop, and the part in unreachable files; per candidate-holding file: on-disk and
  declared decoded size, rows and bytes decoded, and rewrite time on a scratch copy; and peak RSS and wall time
  for the pass. Output committed under `docs/reports/data/`.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| The invariant (reset clears the model) | rock | `ReadModel::apply`, `store_read_model.rs:176-182, 212-214`; the property test |
| Step 1, restore from the newest reset | rock | — |
| Trim correctness | sand | `--check-trim` on the archive copy |
| Pass cost on a 224.8 MB journal | sand | `--check-trim` peak RSS, bytes decoded, wall time |
| Share of candidates in reachable files | water | `--check-trim`'s per-file sizes |
| Feed after an in-place rewrite | sand | the feed ISA cases |
| Memory after the next hydration | sand | `--check-trim` tree bytes, then resident bytes on the archive copy |

## Acceptance

1. `allsource-inspect read-models --check-trim` on the archive copy reports all three models passing continuity
   and both folds, fold B equal to today's restore, the bytes and tree bytes to drop with the unreachable part,
   per-file sizes and rewrite times, bytes decoded, and peak RSS; the output is committed and sets the
   peak-memory figure the tests assert.
2. `cargo test -p allsource-core` covers every ISA case and passes.
3. After a trim of the archive copy, each model's restored rows-and-versions hash and revision equal those
   before; `allsource-inspect read-models` reports `bytes_before_last_reset` equal to the unreachable part
   `--check-trim` reported (zero when every file is reachable); hydrating it holds fewer resident payload-tree
   bytes by at least 90% of the reachable tree bytes.
4. In production, step 1 deploys first; with the flag on after it, `read_model_trim_refused_total` stays at
   zero for Longhand's models (skips are counted separately), and after the next restart
   `allsource_resident_structure_bytes{structure="events"}` falls.

## Known limit

A tenant TTL shorter than a model's journal since its newest reset breaks that model's restore, today and after
this change. Only `system` has a TTL in production. Followers keep full journals.
