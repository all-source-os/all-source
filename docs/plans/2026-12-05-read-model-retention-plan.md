# Read-model commit retention: plan

Design: [2026-12-05-read-model-retention-design.md](2026-12-05-read-model-retention-design.md) (approved,
sha256 f1369fab3c6bbf156a17d93e2374a81226691af6ab027d43a57310a6e2e86f55). Clean review:
[2026-12-05-read-model-retention-design-review.md](2026-12-05-read-model-retention-design-review.md); its two
nits are carried into US-004, US-012 and US-013.

Branch: `feat/skill-storage-measurement` (PR #455; the Parquet ZSTD flow ships on its own PR). Every cargo build or
test runs as
`/bin/sh /Users/decebaldobrica/Projects/chronos/flow-handoff/with-build-lock.sh <cargo command>` with
`CARGO_TARGET_DIR="/Volumes/Extreme Pro/.bench-claude/retention-target"`.

### Checked during Plan

- `FeedCursor` derives `PartialEq, Eq` (`apps/core/src/store_feed.rs:126`), so `same_fold_state` can compare
  `checkpoint` directly. No story needed.
- US-001 done: `/app/data` on `allsource-core` is a real directory whose canonical path is itself
  ([output](../reports/data/2026-12-05-read-model-retention-fly-data-dir.txt)), so US-010 needs no
  canonical-root criterion.
- US-005 done: `--check-trim` on Longhand's archive copy
  ([report](../reports/data/2026-12-05-read-model-retention-check-trim.json), release build, laptop).
  - Continuity from R and the fold comparison pass: `8ab9f528` trims below version 17,446 and
    `a1745f5e` below 2,415, both folding equal from revision 0 and from R; `3ee2d902` has no reset and no
    candidates. No `version_mismatch` or `duplicate_version`.
  - Candidates: 19,860 archived rows (19,859 commits plus one archived twice), 329.8 MB of commit text,
    968.9 MB of payload trees, all in reachable files. The one unreachable file (`decoded`, 149 MB declared)
    holds none. No file is unindexed.
  - Index: 32 files, 28,837 rows, 554 ms. Rewrite: 8 files, 45–90 ms each. After the trim the next index
    reads 8,977 commits (111.1 MB) in 200 ms; one feed scan over the trimmed copy takes 82 ms.
  - Peak RSS, measured as the process maximum at each phase's end: 433 MB after the index, 700 MB after the
    index and the rewrites. The design estimated tens of MB for the index. US-012's tests assert the pass
    stays at or under these figures on this archive, and US-012 investigates the index's 433 MB (each file
    is one row group, so the reader likely decompresses whole payload column chunks) before the flag is
    turned on.

### Quality gates

#### Epic-level (once, when every story is done)
- `cargo test -p allsource-core`
- `cargo clippy -p allsource-core --all-targets -- -D warnings`
- `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml`
- the repo's pre-push gates on the final commit

#### Story-level
- Core stories: the story's own tests, by filter: `cargo test -p allsource-core <filter>`
- Tooling stories: `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml`
- Measurement stories: the committed output file exists and the numbers in the story's criteria are read from
  it

### Testing trophy

Layers: unit + integration. Every test below blocks merge. Block release: the `--check-trim` run (US-005) and
the archive-copy trim acceptance (US-013). Follow-up allowed: none.

#### Unit
- [ ] [Logic] `commit_head` reads `expected_revision` and `reset`; a payload without `reset` reads
  `reset: false` (file: `apps/core/src/store_read_model_tests.rs`)
- [ ] [Logic] property: fold from 0 and fold from the newest reset are `same_fold_state` when the fold from 0
  succeeds; when it fails only below the newest reset, the fold from R succeeds (file:
  `apps/core/tests/read_model_fold_property.rs`)
- [ ] [Logic] `same_fold_state` compares every field but `accessed`, including `bytes` (file:
  `apps/core/src/store_read_model_tests.rs`)
- [ ] [Logic] index reader: `RowFilter` keeps only commit rows; undecodable heads recorded; files over 256 MiB,
  unreadable or over budget recorded `unindexed` with reason (file:
  `apps/core/src/infrastructure/persistence/storage_model_journal_tests.rs`)
- [ ] [Logic] continuity from R: `broken_continuity`, `version_mismatch`, `duplicate_version`, `undecodable`;
  dedup by id; candidates below R include undecodable rows (file: same)
- [ ] [Logic] budget profiles set all seven fields; the predicate charge is made before `build()` (file:
  `apps/core/src/infrastructure/persistence/archive_budget_maintenance_tests.rs`)
- [ ] [Logic] `rewrite_locked` with held guards, expected fingerprint, mode kept; `rewrite` unchanged for
  offline erasure (file: `apps/core/src/infrastructure/persistence/erasure_rewrite_locked_tests.rs`)
- [ ] [Logic] `trim_parquet_file`: drops exactly the ids, keeps row groups with kept rows, keeps codec, refuses
  on a non-commit id or a `removed` mismatch, refuses `pending_repack`, `layout`, `hard_link`, `disk`, and
  compares the tenant component with `.` allowed (file:
  `apps/core/src/infrastructure/persistence/storage_trim_tests.rs`)
- [ ] [Logic] trim record: atomic write with directory fsync (call-order test), unparseable reads as absent,
  digest skip, `hard_link` re-stat, `no_model` skip, temporary cleanup by exact UUID name (file: same)
- [ ] [Logic] `storage_feed` returns `PastEnd`; `feed_payloads` remaps while the generation is odd or moved,
  at most 3 times, and drops the index only on an even unchanged generation (file:
  `apps/core/src/store_feed_trim_tests.rs`)
- [ ] [Logic] `VersionManifest` derives `holds_read_model` on load, does not serialize it, and reads a manifest
  written by the previous release (file: `apps/core/src/infrastructure/persistence/version_manifest.rs`
  sibling tests)

#### Integration
- [ ] [Flow] restore from the newest reset equals today's restore; succeeds past a pre-reset gap,
  undecodable payload or `apply`-rejected commit (file: `apps/core/tests/shared_read_model.rs`)
- [ ] [Flow] certified history naming a `read-model:` entity is refused with the ingest error; an evidence
  miss on a trimmed id answers `partial` through `/api/v1/events/history?event_id=`; a compacted tenant keeps
  the existing inventory error (file: `apps/core/tests/event_history.rs`)
- [ ] [Flow] every ISA matrix row of the design not listed above, in `apps/core/tests/read_model_trim.rs`,
  including feed remaps across a rewrite, crash and re-flush recovery, repack interplay, manual compaction
  trigger, leader gating and promotion, snapshot catch-up from a trimmed leader, and restart then commit
  without `VersionConflict`

### Stories

US-002 to US-004 add read-only, unwired library code and the tool, and run `--check-trim` on the archive copy
before any story changes Core's behaviour. If US-004 shows the reachable share is small, the owner decides
whether step 2 is bet; that decision is not a bead.

#### US-001: Fly data directory is canonical [Ops check]
As the operator, I want to know whether `/app/data` on the `allsource-core` volume is a symlink so that
`rewrite_locked`'s canonical-parent check does not refuse every production rewrite.

- [ ] Ask the owner before running anything against Fly; run only after their go-ahead
- [ ] Run read-only: `fly ssh console -a allsource-core -C "readlink -f /app/data"` and
  `-C "stat -c %F /app/data"`
- [ ] Record the output in `docs/reports/data/2026-12-05-read-model-retention-fly-data-dir.txt`
- [ ] If it is a symlink: add to US-010's criteria that `trim_parquet_file` canonicalizes the storage root
  before building paths, with a test on a symlinked root

#### US-002: Fold, head and comparison exported [Core, no behaviour change]
As the trim and `--check-trim`, I want `commit_head`, `fold_journal` and `ReadModel::same_fold_state` exported
so that one implementation decides resets and compares folds everywhere.

- [ ] Test: `commit_head` and `same_fold_state` unit cases, and the two-case property test, written first and
  failing
- [ ] `restore_read_model` calls `fold_journal` with `seed = (0, empty)`; its behaviour is unchanged
  (existing `shared_read_model` tests pass)
- [ ] All tests green: `cargo test -p allsource-core read_model`

#### US-003: Index reader and continuity [Core library, unwired]
As the trim pass and `--check-trim`, I want `storage_model_journal.rs` to index a tenant's commits through a
`RowFilter` and check continuity from R, so that both share one reader.

- [ ] Test: index and continuity unit cases above, written first and failing
- [ ] `maintenance_listing()`, `maintenance_file()` and `maintenance_batch()` in `archive_budget.rs`, each
  setting all seven fields
- [ ] Unindexed reasons `index_size`, `unreadable`, `budget`; `publishing` and `file_changed` skips
- [ ] Not called from any Core runtime path
- [ ] All tests green: `cargo test -p allsource-core storage_model_journal archive_budget`

#### US-004: `allsource-inspect read-models --check-trim` [Tooling]
As the operator, I want a read-only report of what the trim would do on a copy of a store so that step 2 is
bet on measured numbers.

- [ ] Test: fixture store with two models (one with candidates in a reachable file, one in an unreadable file)
  yields the expected per-model and per-file report (file:
  `tooling/allsource-inspect/src/read_models_tests.rs`)
- [ ] Reports per model: continuity verdict, `version_mismatch`/`duplicate_version` listed apart, fold from 0
  `same_fold_state` fold from R, bytes and tree bytes to drop, unreachable bytes by reason, unindexed files and
  their candidate bytes by reason (review nit 1), journal bytes against 805,306,368
- [ ] Reports per candidate-holding file: on-disk and declared decoded size, compressed bytes read, pages
  decompressed, predicate and payload bytes decoded; and the index's wall time and peak RSS
- [ ] Rewrites on a scratch copy only (never the input path): per-file rewrite time and peak RSS, then a second
  index run over the trimmed copy for the steady-state cost; one `scan_feed_keys` time
- [ ] All tests green: `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml`

#### US-005: Run `--check-trim` on Longhand's archive copy [Measurement]
As the owner, I want the report for the archive copy at
`/private/tmp/claude-501/-Users-decebaldobrica-Projects-chronos-all-source/458f5871-d4c1-42f6-82dc-727968fa95bb/scratchpad/lh-store`
so that Acceptance 1 is read from data.

- [ ] The copy is read-only to the tool; the rewrite runs on a scratch copy outside the repo; the copy is never
  committed
- [ ] Output committed at `docs/reports/data/2026-12-05-read-model-retention-check-trim.json` and indexed
- [ ] Acceptance 1 read from it: all three models pass continuity from R and the fold comparison; index inside
  120 s; reachable, unreachable and unindexed bytes stated; peak RSS figures the tests assert written into
  this plan

#### US-006: Restore from the newest reset [Core]
As a read-model client, I want restore to fold from the newest reset so that pre-reset commits cost no fold and
a broken pre-reset history no longer fails restore.

- [ ] Test: restore cases in `shared_read_model.rs` and the step-1 undecodable cases, written first and failing
- [ ] `read_model_journal` drops commits below the newest decodable reset; an undecodable head counts as not a
  reset
- [ ] All tests green: `cargo test -p allsource-core shared_read_model read_model`

#### US-007: Honest certification for read-model journals [Core]
As a client of certified history, I want `read-model:` journals refused and evidence misses answered `partial`
on tenants holding models, so that no machine certifies a trimmed absence as complete.

- [ ] Test: manifest flag cases and the `event_history.rs` integration cases, written first and failing
- [ ] `VersionManifest` via `#[serde(from = "RawManifest")]`, `holds_read_model` with
  `#[serde(skip_serializing)]`; `check_history_inventory` returns it beside `certified`
- [ ] Ships in step 1's release with US-006
- [ ] All tests green: `cargo test -p allsource-core event_history version_manifest`

#### US-008: Guards and `rewrite_locked` [Core, shared `erasure.rs`]
As the trim, I want single-attempt guards and a rewrite that runs under held guards with an expected
fingerprint and keeps the file mode, so that nothing waits while holding a guard.

- [ ] Tell the owner before editing `erasure.rs` (shared with the ZSTD flow)
- [ ] Test: `rewrite_locked` cases and unchanged offline erasure, written first and failing
- [ ] `try_archive_mutation_guard`, `try_archive_directory_guard`; `rewrite` calls `rewrite_locked`; module
  doc states the online use; `erasure_inventory.rs` classifies `_read_model_trim.json*` as `Kind::Derived`
- [ ] All tests green: `cargo test -p allsource-core erasure`

#### US-009: Feed survives in-place rewrites [Core]
As a feed consumer, I want past-end rows and shifted rows remapped across a trim so that positions and the
epoch never change because of it.

- [ ] Test: `PastEnd` and generation-bounded remap cases, written first and failing
- [ ] Per-tenant archive generation with a guard that makes it even on drop, whatever the rename's outcome
- [ ] All tests green: `cargo test -p allsource-core store_feed feed`

#### US-010: `trim_parquet_file` [Core]
As the trim, I want a rewrite that drops only verified candidate commits and keeps every other row's values,
order, row groups, codec and mode.

- [ ] Test: transform and refusal cases, written first and failing
- [ ] Reasons `on_disk`, `decoded`, `hard_link`, `layout`, `pending_repack` (receipts re-read under the
  guards), and skips `disk` (new free-space query), `receipt_unreadable`, `transform`
- [ ] US-001's outcome applied
- [ ] All tests green: `cargo test -p allsource-core storage_trim`

The design's ISA row "tenant id containing `.` → rewrite succeeds" is dropped, not tested. `TenantId`
refuses `.` ("Only alphanumeric, hyphens, and underscores allowed"), so no event can be archived under such a
tenant, and the production archive copy holds 69 tenant directories, none with a dot (checked by the
supervising session on 2026-12-05). `trim_parquet_file` still compares the tenant path component exactly.

#### US-011: Trim record [Core]
As the trim, I want a durable bookkeeping record and a skip rule so that unchanged tenants cost a listing and
stats.

- [ ] Test: record cases, written first and failing
- [ ] Format per the design's Terms; record before change with tenant-directory fsync; digest recomputed after
  rewrites; temporary cleanup by exact UUID names under both guards
- [ ] All tests green: `cargo test -p allsource-core storage_trim`

#### US-012: The trim pass [Core, wiring]
As the operator, I want the pass to run on the compaction tick on the leader only, behind
`ALLSOURCE_READ_MODEL_TRIM`, so that commits below each model's newest archived reset leave the archive.

- [ ] Test: `apps/core/tests/read_model_trim.rs` integration rows, written first and failing
- [ ] Runs in the compaction `spawn_blocking` closure after `compact()`; ticker set to
  `MissedTickBehavior::Delay`; `AtomicNodeRole` created in `main.rs` and passed through
  `build_v1_router_with_role`, with `build_v1_router(NodeRole)` kept as a wrapper
- [ ] Cold-tier refusal, 240 s pass deadline and compaction-style cursor, `read_model_trim_*` metrics and the
  `unindexed` and `unreachable` gauges
- [ ] Violations handled per the design, with every unindexed reason handled like the over-256 MiB row and
  the leader check made before each tenant and at the next tick (review nit 2)
- [ ] All tests green: `cargo test -p allsource-core read_model_trim`

Named deviation from the design: the six metric series carry the repo's `allsource_` prefix, as every Core
series does (`metrics.rs`). Design name → shipped name:

| Design | Shipped |
|---|---|
| `read_model_trim_skipped_total{reason}` | `allsource_read_model_trim_skipped_total{reason}` |
| `read_model_trim_refused_total{reason}` | `allsource_read_model_trim_refused_total{reason}` |
| `read_model_trim_unindexed_files` | `allsource_read_model_trim_unindexed_files` |
| `read_model_trim_unreachable_bytes` | `allsource_read_model_trim_unreachable_bytes` |
| (not named) files rewritten | `allsource_read_model_trim_files_rewritten_total` |
| (not named) rows removed | `allsource_read_model_trim_rows_removed_total` |
| (not named) failures | `allsource_read_model_trim_errors_total{stage}`, `stage` one of `pass`, `tenant`, `rewrite` |

Memory on the archive copy, measured per phase (release build, laptop). US-005's ceilings (433,405,952 B
after the index, 699,596,800 B after the rewrites) were measured on the macOS system allocator; the server
binary runs `cap::Cap<mimalloc::MiMalloc>` (`apps/core/src/main.rs:10-11`), which the `allsource-inspect`
test binary now uses too.

| Allocator | After the index | After the pass | Live heap peak |
|---|---|---|---|
| macOS libmalloc | 769 MB resident | 1,300 MB peak resident | ≤ 8 MB live after each phase |
| mimalloc (as the server) | 208.9 MB peak resident | 222.9 MB peak resident | 116 MB, inside the index |

On libmalloc live bytes stay under 8 MB while resident memory climbs: freed memory the allocator keeps, not a
holder in the pass. The ceiling test passes on mimalloc with the ceilings unchanged.

Owner decision, 2026-12-06: the ceilings are the mimalloc run plus 25%, index 261,140,480 B
(208,912,384 × 1.25) and whole pass 278,609,920 B (222,887,936 × 1.25). They come from the
`the_trim_pass_stays_within_the_check_trim_peak_rss` run on 2026-12-06 with the test binary on
`cap::Cap<mimalloc::MiMalloc>`, release build, laptop
([log](../reports/data/2026-12-06-read-model-trim-rss-ceiling.txt)). The earlier 433 MB and 700 MB figures
were US-005's, measured on the macOS system allocator. The per-phase figures above come from
`the_trim_pass_memory_by_phase` on each allocator
([mimalloc](../reports/data/2026-12-06-read-model-trim-rss-phases-mimalloc.txt),
[libmalloc](../reports/data/2026-12-06-read-model-trim-rss-phases-libmalloc.txt)); in those two logs the
archive file names are withheld, since they carry a tenant's organisation, and each file keeps its position
and sizes. Home-directory paths are shortened to `~` in all three. The index's 116 MB live
peak is above the design's tens-of-MB estimate; what it holds is not yet measured. Not measured on Linux.

Acceptance 4 is checked against the shipped names: `allsource_read_model_trim_refused_total` stays at zero for
Longhand's models other than any `--check-trim` listed as `version_mismatch` or `duplicate_version`, and
`allsource_read_model_trim_errors_total` stays at zero, since a tenant whose pass fails refuses nothing. The design
file is not edited, since an edit sends the flow back to Spec. The Review report lists this deviation for the
owner; rejecting it is a rename.

#### US-013: Trim the archive copy [Measurement]
As the owner, I want the pass run on a scratch copy of Longhand's archive so that Acceptance 3 is read from
data.

- [ ] Each model's restored rows-and-versions hash and revision equal those before
- [ ] `allsource-inspect read-models` reports `bytes_before_last_reset` equal to the unreachable plus unindexed
  bytes US-005 reported (review nit 1)
- [ ] Hydrating the trimmed copy holds fewer resident payload-tree bytes by at least 90% of the reachable tree
  bytes
- [ ] Output committed at `docs/reports/data/2026-12-05-read-model-retention-trim-acceptance.json`

Graph: US-002 → US-003 → US-004 → US-005. US-006, US-007, US-008 and US-009 depend on US-005. US-010
depends on US-003, US-008 and US-001. US-011 depends on US-003. US-012 depends on US-006, US-007, US-009,
US-010 and US-011. US-013 depends on US-012.

### Functional requirements
- FR-1: Restore folds a model from its newest reset and gives the same model as today's restore when today's
  succeeds.
- FR-2: No machine certifies a trimmed absence as complete.
- FR-3: The trim never drops a row at or above a model's newest archived reset.
- FR-4: The trim runs only on the leader, only with the flag on, never beside the scheduled sweep, and never
  waits while holding a guard.
- FR-5: Feed positions and epoch are unchanged by a trim.

### Non-goals
- Moving commits out of the resident set (epic t-65180b).
- Streaming rewrite for files over 128 MiB declared decoded.
- Deploying, or turning the flag on in production: Acceptance 4 is the owner's action after merge.

### Code review follow-up (2026-12-06)

The code review (`2026-12-06-read-model-retention-code-review.md`) found design ISA rows without a test. Owner
decisions on the rows not given a test of their own:

- Dropped: "a restore lists files before a rename and opens them after", "hydration lists a file before a
  rename and opens it after", "hydration opens a file before a rename". Each needs a hook inside the restore
  or hydration reader between its listing and its open, code outside the trim. What they assert, that the
  old and the new copy of a file restore and hydrate the same model, is covered by the restore-before-equals-
  after tests and the snapshot catch-up test in `apps/core/tests/read_model_trim.rs`.
- Closed by structure plus a served-during-pass test: "a strict retained query during a pass". The strict
  slot is the web layer's archive-work semaphore (`infrastructure/web/archive_work.rs`,
  `ALLSOURCE_ARCHIVE_WORKERS`), which the trim code has no path to; the test shows a strict retained query is
  served unchanged during a pass.
- "Restart more often than the interval" is covered by compaction's
  `a_restart_does_not_push_the_next_sweep_a_full_interval_away`; the trim runs in the same tick.

### Open questions
- None blocking. US-001's answer may add one criterion to US-010.
