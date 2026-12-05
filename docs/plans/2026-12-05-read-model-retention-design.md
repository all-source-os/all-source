# Read-model commit retention: design

Date: 2026-12-05. Brief: [2026-12-05-read-model-retention-brief.md](2026-12-05-read-model-retention-brief.md).
Evidence: [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md),
[read-model measurements](../reports/data/2026-12-05-read-model-retention-measurements.json),
[text storage measurements](../reports/data/2026-12-05-text-storage-measurements.json).
Review history: rounds 1–3 (r1a … r3b) reviewed a design that also moved commits out of the resident event
set; after round 3 the owner split it, and that change continues from
[the draft](2026-12-05-read-model-resident-commits-design-draft.md). The trim design's reviews are t1a, t1b,
t2a and t2b, resolved below.

## Decision

Two steps, shipped in order.

1. **Restore from the newest reset.** Restore folds a model's journal from its newest reset instead of from
   revision 0. Read-only; safe to roll back.
2. **Trim**, behind `ALLSOURCE_READ_MODEL_TRIM` (default off), enabled only after step 1 has run in production.
   A maintenance pass removes each model's commits older than its newest archived reset, from the files it can
   rewrite, after a continuity check and two folds over one streamed read show the removal cannot change the
   model. A per-entity trim record is written before any file changes. After the first trim, rollback is only
   to a release that has step 1.

Commits stay resident and are written exactly as today; no ingest path changes. On Longhand's tenant the
candidates are 329.8 MB of 440.9 MB of commit JSON (74.8% of the bytes; 19,859 of 28,836 commits). What the
first pass removes is the part of that in files the rewrite can reach, which `--check-trim` reports.

## Context

- **Commits** (`allsource.read_model.committed`, `MODEL_EVENT`) are written by `commit_model`
  (`apps/core/src/store_read_model.rs:322-388`) under the process-wide `read_models` mutex and held resident
  like any event. Every read-model and view answer comes from the cached `ReadModel`; commits are read only by
  `read_model_journal` (`:260-289`, strict budget, a cloned `Vec<Event>`) when `restore_read_model` (`:291-304`)
  rebuilds a model missing from the cache. Restore checks continuity from revision 0.
- **A reset clears the model.** `ReadModel::apply` with `reset: true` clears `rows`, `versions` and `bytes` and
  sets `reset_revision` (`store_read_model.rs:176-182`). State after a reset commit depends on earlier commits
  only through `revision`, which the reset commit's `expected_revision` carries. `MAX_MODEL_BYTES` (32 MiB,
  `:25`) bounds serialized row bytes, not the heap of the `Value` trees; on this tenant trees are 2.94× the
  JSON (1,296,011,420 tree bytes for 440,884,867 JSON bytes).
- **Archive reads.** `visit_retained_selection` charges rows per row group and builds full `Event`s through
  `record_batch_to_events` before visiting (`storage_retained_entity.rs:93-95, 140-150`). No maintenance
  budget exists in `archive_budget.rs`.
- **Version manifest:** `_version_manifest.json` holds each entity's highest archived version
  (`version_manifest.rs:34, 76, 95`).
- **Event feed** addresses archived events as `Locator::Archive { file, row }` (`store_feed.rs:388, 745`);
  `read_feed_payloads` matches rows by event id and returns `None` on a miss or a deleted file, and
  `feed_payloads` then remaps from a fresh key scan, keeping positions and the epoch (`store_feed.rs:655-727,
  731-764`). A row past the end of an existing file is an error (`storage_feed.rs:143-146`, `store_feed.rs:716`).
- **Archive rewrites.** `erasure::rewrite` (`erasure.rs:205-260`, `pub(super)`) takes the mutation and
  directory guards, refuses a source over its byte limit or with more than one hard link
  (`regular_file_within`, `:150-154, 223`), checks the source unchanged, renames a temporary file over the
  original path, and returns without renaming when the report shows nothing removed (`:238-243`).
  `erase_parquet_file` passes `MAX_FILE_BYTES` = 64 MiB (`:31, 352`) and refuses files declaring more than
  `MAX_DECODED_BYTES` = 128 MiB (`:35, 374-376`). Compaction targets 128 MB files, up to 256 MB
  (`compaction.rs:208-209`).
- **Certified history** (`store_history.rs:140-162`, `web/event_history.rs:100, 118-122`) certifies coverage
  from the manifest's file keys alone (`storage_retained_entity.rs:62-68, 187-190`).
- **Errors:** event ingest refuses commits and `read-model:` entities with
  `InvalidInput("read model journals require the read-model commit API")` (`web/read_model_api.rs:28-34`).
- **Production:** strict archive reads 805,306,368 decoded bytes and 60 s; tenant cache 2 GiB; no cold tier;
  TTL only for `system`; one snapshot already decodes to 149,338,384 B (`apps/core/fly.toml:33, 39-45, 53-64`).
- **Measured** on Longhand's tenant: 3 models, 28,836 commits, 440.9 MB journal, 50.0 MB folded state; per model
  `a1745f5e` 224.8 MB (178.9 MB before its newest reset), `8ab9f528` 182.2 MB (150.9 MB), `3ee2d902` 33.8 MB
  (0). JSON parse rate 373 MB/s on the measuring laptop (`text-storage-measurements.json`,
  `memory.parse_mb_per_s`).

## Design

### Terms

- **Model entity:** `read-model:<sha256(tenant, name)>`. **Journal:** its commits in `(version, id)` order,
  deduplicated by id.
- **Archived newest reset R:** the highest-version commit with `reset: true` among the entity's archived
  commits. (Step 1's restore uses the newest reset across archive and resident set.)
- **Trim record:** per entity, in `_read_model_trim.json` in the tenant's storage directory: `floor` (a reset's
  version and `expected_revision`), `max_version_seen` (the entity's archived max at the last full pass), and
  `unreachable` (files holding candidates that the rewrite cannot reach).
- **Candidates:** archived commits with version below R.

### Step 1: restore from the newest reset

`read_model_journal` keeps the highest reset version seen and drops commits below it while reading, from the
archive and the resident set; `restore_read_model` starts its fold there, seeding `revision` from that reset's
`expected_revision`, and checks continuity from there. A journal with no reset starts at
`expected_revision == 0` as today. Restore no longer holds pre-reset commits.

### Step 2: trim

1. **New reader and budget.** `ArchiveReadLimits::maintenance()` in `archive_budget.rs`: 1 GiB decoded bytes and
   300 s per entity, no row cap. A new reader in `storage_model_journal.rs` visits one entity's commit rows in
   `(version, id)` order, reading only the entity, version, event-id and payload columns, and yields
   `{version, id, expected_revision, reset, changes}` per row without building `Event`s. It holds only
   `storage.read()`; never `read_models`.
2. **Skip.** An entity is skipped when its trim record's `max_version_seen` equals the manifest's archived max
   for the entity and its `unreachable` set is unchanged: nothing new has been archived since the last full pass.
   Otherwise the pass reads the entity in full. Steady state on this tenant: models with new commits are re-read
   each pass, about 111 MB of commit JSON in total after the first trim.
3. **Continuity**, over the archived span: from the first archived commit when it is the trim record's floor or
   any reset, seeding `revision` from its `expected_revision`, otherwise from `expected_revision == 0`; every
   following commit's `expected_revision` equals the previous revision, with no gap and no duplicate version.
4. **Two folds** over the same stream, pure functions: fold A from the span's start; fold B from R. Rows,
   versions, revision, reset_revision, checkpoint and ready must be equal. Fold A re-checks what `apply` does
   to pre-reset commits; it is not independent of fold B. The independent check is against the live model:
   the `read_models` mutex is taken only to clone the cached model's revision and a hash of rows and versions,
   then released. When the cached revision equals fold B's revision, the hashes must be equal. When the cache is
   ahead (commits during the pass, or resident commits not yet flushed), the entity is skipped with
   `read_model_trim_skipped_total{reason="cache_ahead"}` and retried next pass; when no model is cached, fold A's
   equality stands alone.
5. **Record before change.** For an entity that passes 3 and 4, the trim record is written atomically
   (temporary file, fsync, rename) with `floor := R` and `max_version_seen` before any archive file changes.
6. **Rewrite**, with a new `trim_parquet_file(root, path, tenant, ids, deadline)` in `persistence`: it reuses
   `erase_parquet_file`'s canonical-root, layout and tenant checks and `erasure::rewrite`'s guards and in-place
   rename, with a transform that drops rows whose `event_id` is in `ids`, copies every other row unchanged, and
   reports `removed` = rows dropped so `rewrite` renames. A file whose rows are all candidates becomes a valid
   zero-row Parquet file. A file the rewrite cannot reach (over 64 MiB on disk, over 128 MiB decoded, or
   hard-linked) is not rewritten: it goes into the entity's `unreachable` set and counts
   `read_model_trim_skipped_total{reason="unreachable"}`.
7. **Feed.** `read_feed_payloads` treats a row past the end of an existing file as unresolved (`Ok(None)`), as
   it does a missing file, so the existing remap runs; positions and the epoch do not change.
8. **Retry and recovery.** A read, decode, write or rename error leaves the original in place; the next pass
   continues from the record's floor. A crash after some files were rewritten, or a WAL re-flush of trimmed
   commits on boot, leaves candidates below the floor in the archive: continuity starts at the floor, they are
   candidates again, and restore ignores them.
9. **Refusals** (decode failure, broken continuity, unequal folds, budget exceeded) skip the entity, log tenant,
   entity and reason, and count `read_model_trim_refused_total{reason}`.

Lock order: the reader holds `storage.read()`; step 4 takes `read_models` only to clone a revision and a hash;
step 6 takes the mutation and directory guards and never `read_models`.

### Cost of a pass

Peak memory per entity: two fold states, each up to the 32 MiB serialized-row limit × 2.94 for trees (≈ 94 MiB),
plus one 256-row batch (≤ 60 MiB of payload at the 240 KiB commit limit): about 250 MiB for a model at the
limit. `--check-trim` measures it for the three models and Acceptance 1 uses the measured figure. Decode of the
largest journal at the measured parse rate is under a second on the measuring laptop; wall time on Core comes
from `--check-trim`.

### Effect on memory

Resident commits change only when a tenant is hydrated (restart or eviction): the next hydration loads no commit
the trim removed. The figure is the tree bytes of candidates in reachable files, from `--check-trim`; up to 969
MB on this tenant if every file is reachable. Until the next hydration the resident set still holds them, and
restore ignores them.

### Behaviour that changes

- **Restore** succeeds where a commit before the model's newest reset would make today's restore refuse: a gap,
  an undecodable payload, or a commit `ReadModel::apply` rejects (key over 512 bytes, row over the page bound,
  model over 32 MiB or 100,000 keys). Continuity (3) keeps such entities from being trimmed.
- **Certified history** of a `read-model:` entity (any selection naming one) is refused with the error event
  ingest already uses, `InvalidInput("read model journals require the read-model commit API")`. A certified
  evidence lookup by id that finds nothing, on a tenant with a trim record, answers `coverage: "partial"`
  instead of `"complete"`, because the id may be a trimmed commit.
- **Event-level reads** that select commits by name (`/api/v1/events/query` by type or entity, entity history)
  return fewer commits after a trim; no caller in `apps/`, `sdks/` or `crates/` does. Unfiltered tenant-wide
  reads (the control-plane `/events/query` proxy, the Query Service's `event_controller` and replay analysis,
  `rust_core_client`) see fewer events and smaller counts; they treat events as a stream and need no change.
- **Replicas** keep trimmed commits resident until their own next hydration; the file keeps its path.
- **Rollback:** after the first trim, a release without step 1 cannot restore trimmed models, so writes to them
  fail. Roll back only to a release with step 1, or keep the flag off.

## Alternatives

- **Move commits out of the resident set** (the draft): frees all commit memory but touches every ingest and
  read path. Continues as its own flow.
- **Drop the tenant's feed index after a trim:** a new epoch makes every consumer rebuild and re-commit with a
  reset, which grows the journal. Rejected for the remap.
- **Raise erasure's file limits for the trim:** the limits bound the rewrite's memory; unreachable files are
  recorded instead, and compaction or repack can bring them under the limits later.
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
| Trim record `_read_model_trim.json` | Core volume | partly: deleting it after a trim makes the next pass start continuity at the first archived commit, which is a reset, so it still passes; a crash-split file set then refuses (`broken_continuity`) until fixed | the model's tenant |
| Trim rewrite of archive files | Core volume (no cold tier in production) | no | the model's tenant; other rows of the same file must survive |
| Feed locators remapped after a rewrite | Core memory | yes | every feed consumer of the tenant |
| Certified history refusals and `partial` coverage | API responses | yes, by redeploy | clients reading model history or trimmed ids; none found |
| Fewer commits in event-level reads | API responses | no, once trimmed | tenant-wide readers: counts fall |
| Rollback floor raised to step 1's release | operations | no, once trimmed | operators |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `DECODE({expected_revision, reset, changes})` | Memory | Deterministic parse of tenant JSON | no |
| `STREAM(entity commits)` | Memory | Deterministic, budgeted I/O | no |
| `FOLD` A and B | Execution, pure | Deterministic function | no |
| `VERIFY(trim_preserves_model)` | Normative | Deterministic checkpoint | no |
| `WRITE(trim record)` | Execution | Deterministic action | **yes** |
| `REWRITE(archive file)` | Execution | Deterministic action | **yes** |

Bindings: `DECODE` reads the payload as `ModelCommit` (serde, unknown fields ignored) or fails. `WRITE(trim
record)` takes `{entity, floor: {version, expected_revision}, max_version_seen, unreachable: [file]}`.
`REWRITE` takes `{file, ids}`, every id a candidate of the file's tenant.

### Taint and sinks

- **Sources:** commit payloads (client JSON), archive contents, the trim record.

| Sink | Cleared by | Check |
|---|---|---|
| `WRITE(trim record)` | `VERIFY(trim_preserves_model)` | no decode failure; continuity over the archived span (from the record's floor or a first-archived reset, else revision 0); fold A equals fold B; when the cached revision equals fold B's, the cached hash equals fold B's; within budget. Fold A and B share `apply`, so the cached-model comparison is the independent check |
| `REWRITE(archive file)` | the record written for every entity whose rows the file drops | every id is an archived commit of an entity whose record's floor is above it; every other row is copied unchanged |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| decode failure, broken continuity, unequal folds, budget exceeded | tenant, entity, reason, first differing field | entity skipped; `read_model_trim_refused_total{reason}`; files untouched |
| cache ahead of the stream | tenant, entity, both revisions | skipped; `read_model_trim_skipped_total{reason="cache_ahead"}`; next pass |
| file over 64 MiB, over 128 MiB decoded, or hard-linked | file | not rewritten; recorded `unreachable`; `read_model_trim_skipped_total{reason="unreachable"}` |
| rewrite error | file, error | original kept; next pass continues from the floor |

### ISA test matrix

| Case | Expectation |
|---|---|
| entity with a decode failure | nothing dropped |
| gap in commits before R | refused; files untouched |
| fold B differs from fold A, or from the cached model at the same revision (injected) | refused; files untouched |
| a commit lands during the pass | skipped as `cache_ahead`; not a refusal |
| rows below R, continuity intact | dropped; the file loses exactly those ids (row count and id-set diff); every other row unchanged |
| trimmed rows before a non-model event in the same file | the event feed returns that event at the same position after the remap |
| a file whose rows are all candidates | rewritten as a valid zero-row file; hydration and the feed read it |
| a file over 64 MiB or 128 MiB decoded, or hard-linked | not rewritten; recorded unreachable; next pass skips it unless it changed |
| two passes, a new reset arriving between them | second pass continues from the floor and trims to the new reset |
| crash after rewriting one of two files, restart | next pass completes from the floor; no refusal |
| trim record deleted after a complete trim | next pass starts at the first archived reset; passes |
| WAL re-flush of trimmed commits on boot | restore unaffected; next pass trims them |
| nothing archived since the last pass | entity skipped without reading payloads |
| restart after a trim, then a commit on the trimmed model | succeeds without `VersionConflict` |
| trimmed archive plus an untrimmed resident copy | restore gives the same model from both |
| certified history naming a `read-model:` entity | refused with the ingest error |
| certified evidence lookup of a trimmed commit id | `coverage: "partial"` |
| commits arriving during the pass | never dropped (versions above R) |

## Testing

- **Unit:** the column reader and decode; `maintenance()` limits; candidate selection; continuity from 0, a
  floor and a first-archived reset; the two folds; the cached-revision comparison; record write, read and skip;
  `trim_parquet_file`'s filter and report; restore's reset pruning; `read_feed_payloads` on a past-end row.
- **Integration (`apps/core/tests/`):** every ISA case.
- **Prototype before build:** `allsource-inspect read-models --check-trim` runs the reader, continuity and both
  folds over the archive copy for the three models, compares fold B with today's restore from revision 0, and
  reports per model: bytes and tree bytes to drop, the part in unreachable files, peak RSS and wall time.
  Output committed under `docs/reports/data/`.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| The invariant (reset clears the model) | rock | `ReadModel::apply`, `store_read_model.rs:176-182` |
| Step 1, restore from the newest reset | rock | — |
| Trim correctness | sand | `--check-trim` on the archive copy |
| Pass cost on a 224.8 MB journal | sand | `--check-trim` peak RSS and wall time |
| Share of candidates in reachable files | water | `--check-trim`'s per-file report |
| Feed after an in-place rewrite | sand | the two feed ISA cases |
| Memory after the next hydration | sand | `--check-trim` tree bytes, then resident bytes on the archive copy |

## Acceptance

1. `allsource-inspect read-models --check-trim` on the archive copy reports all three models passing continuity
   and both folds, fold B equal to today's restore, the bytes and tree bytes to drop with the unreachable part,
   and peak RSS; the output is committed and sets the peak-memory figure the tests assert.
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
this change. Only `system` has a TTL in production.
