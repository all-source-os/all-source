verdict: findings
🟡 MERGE AFTER CHECK — 0 defects reproduced by reading; 1 should-level drift set and 3 outstanding hand-checks

# Code review: read-model commits out of the resident set

Range: `origin/main...feat/read-model-resident-commits` (b5d55d06, PR all-source-os/all-source#469).
Design: `docs/plans/2026-12-08-read-model-resident-commits-design.md` (v7).
Method: fresh-context read of the diff against the design; greps for every sink; no build or test run
(read-only pass; the 31 `resident_commits_*` tests were counted, not executed).

Standing facts: nothing here blocks a merge by protection; CI is advisory; no pre-push gate in this repo.

## Findings

1. should apps/core/src/store.rs:1746: checkpoint wait holds `storage.read()` for the whole
   `wait_durability_through` call (`storage.read().wait_durability_through(...)` in one statement).
   Design Lock order (line 364-365) and C4 (line 226-227) say the in-flight wait runs with no lock held.
   Evidence: store.rs:1746; `rg 'storage\.write\(\)'` in apps/core/src returns no hit, so no deadlock;
   `try_evict_tenant` uses `storage.try_write()` at store.rs:2414 and returns false for the whole wait.
   Fix: amend design Lock order to say the wait holds `storage.read()` (the condvar lives in
   `ParquetStorage`), or move the condvar out of `ParquetStorage`.

2. should apps/core/src/store.rs:1819-1821: RETIRE check runs only `if let Some(seal_seq)`, i.e. only with
   storage. A writable store with WAL and no storage keeps commits in `placed` (the only copy,
   store_commit.rs:69-72) and still retires its WAL at store.rs:1823 with no VERIFY(checkpoint_flushed).
   Design sink table (line 461) says RETIRE is cleared by VERIFY for every store. Design carried item
   (line 637-638) asks to confirm no production store has this shape; not done.
   Evidence: store.rs:1808-1824; design line 637-638. Fix: refuse `remove_sealed` when `storage.is_none()`
   and a WAL exists, or confirm the production shape (hand-check H2) and record it in the design.

3. should apps/core/src/store_read_model.rs:665-672: `next.revision != version` after a durable commit
   (WAL append done, `place_commit` already broadcast and dispatched webhooks) removes the cache entry and
   returns `StorageError`. Design C3 (line 187-189) says remove the entry and do not fail the commit.
   The caller sees a failure for a committed write; a retry with the same `expected_revision` gets
   `VersionConflict`. No ISA row covers this branch (design matrix lines 482-514).
   Evidence: store_read_model.rs:665-672; design line 187-189. Fix: remove the entry and return the
   committed meta (restore on next access); add an ISA row for the branch.

4. should apps/core/src/store_commit.rs:136: `ingest_internal_commit` calls `ensure_version_for_entity`
   again under the `read_models` mutex (store_read_model.rs:625 takes the mutex, :653 calls it). When the
   first resolve returned `ArchiveIndexIncomplete` (store_read_model.rs:470-472), this re-runs the archive
   version index I/O under the mutex, against design C6 step 1 (line 269-272, "never under the mutex").
   Evidence: store_commit.rs:136; store_read_model.rs:624-625, 653. Fix: pass the `resolved` flag into
   `ingest_internal_commit`, or fail `BeforeWal` explicitly when unresolved.

5. should apps/core/src/store.rs:1253-1254 and store_commit.rs:105-117: undeclared sink. Commits through
   `ingest_replicated` go to `replicate_commit` -> `place_commit(Replicated)` (storage append or `placed`)
   without `VERIFY(internal_commit)`. Callers: replication/wal_receiver.rs:463 and :539 (leader WAL and
   Parquet snapshot), infrastructure/wal_tail.rs:131 (replays a sibling process's WAL files, wal_tail.rs:1-7).
   Design sink table (line 454-462) lists `INGEST(commit)` only through `ingest_internal_commit`, and its
   taint sources (line 451-452) list the leader's events but not a sibling-process WAL or snapshot files.
   Evidence: `rg -n 'ingest_replicated\('` in apps/. Fix: add a row to the sink table for the replicated
   path (source trust and what checks it), and add sibling WAL and snapshot files to the taint sources.

6. should apps/core/src/infrastructure/persistence/storage.rs:273: `pub fn open_existing`. On origin/main it
   is `pub(crate) fn open_existing` (origin storage.rs line 258). Design C7 (line 313-316) says the inspector
   "needs no new `pub` item in Core". Commit body says "now public". Evidence: storage.rs:273; origin
   storage.rs:258; `tooling/allsource-inspect/src/main.rs:366`. Fix: revert to `pub(crate)` and find another
   route, or amend design C7 with the new `pub` item and its reason.

7. should apps/core/src/embedded/core.rs:433-473: peer sync counts reserved events and only logs them
   (`tracing::warn!`, :473). Design C2 (line 177-178) says they are counted "in the sync report". The
   function returns `Result<()>` (embedded/core.rs:380), so there is no report. Evidence: embedded/core.rs:380,
   :433-438, :472-474. Fix: return the count, or amend design C2.

8. should apps/core/src/store.rs:758-772: `VERIFY(recovery_flushed)` refusal branches (`buffered < wal_new`,
   `flush_storage` Err, `sync_feed_log` Err) have no ISA row. Only `resident_commits_recovery_quiet`
   (store_resident_commits_tests.rs:375) runs boot recovery, and design matrix (lines 482-514) names no
   recovery-failure row. Evidence: store_resident_commits_tests.rs fn list; design lines 482-514.
   Fix: add a `resident_commits_recovery_refused` row with the fail-write seam, or mark the branch
   unverified in the design Confidence table.

9. should apps/core/src/store.rs:1377 and store_refresh.rs:127-135: `observe_entity_version` /
   `raise_entity_version` writes entity versions from archive and WAL rows. The design's sink table
   (line 454-462) has no row for version writes. An inflated version does not corrupt data; it makes
   restore refuse (store_read_model.rs:494-508) or drops cached models (store_read_model.rs:526-531).
   Evidence: store_refresh.rs:127-135; store_read_model.rs:494-531. Fix: add a version-write row to the
   sink table with the cleared-by check (`VERIFY(restore_complete)`) and its failure mode.

10. nit apps/core/src/infrastructure/persistence/storage.rs:586-587: `#[cfg(test)]` repeated on two lines.
    Evidence: storage.rs:586-587. Fix: delete one.

11. nit apps/core/src/infrastructure/persistence/storage_without_commits.rs:23-24,36,43: column positions
    0 (event_id), 1 (event_type) are hard-coded. Only entity (2) and version (6) are tied to
    `event_codec.rs:16,25`. Evidence: storage_without_commits.rs:23-24; event_codec.rs:16,25,39-41.
    Fix: add `EVENT_ID_COLUMN` / `EVENT_TYPE_COLUMN` next to the codec constants.

12. nit apps/core/src/store_commit.rs and apps/core/src/store_read_model.rs: design Terms (line 136-137)
    say batches and in-flight entries hold `(seq, Event)`. Code keeps `first_seq` per tenant
    (storage_batches.rs:34) and plain `Vec<Event>` batches. The checks are equivalent (batches are
    append-ordered, storage_batches.rs:141-154), but the design text is wrong. Fix: amend design Terms.

13. nit apps/core/src/store_resident_commits_tests.rs:826-854: the single-caller gate matches the text
    `.ingest_internal_commit(` only. `Self::ingest_internal_commit(`, UFCS, and a call split over lines
    pass the gate. Evidence: store_resident_commits_tests.rs:839. Fix: match `ingest_internal_commit(`
    and exclude the `fn` line.

14. nit apps/core/src/store.rs:1911: doc comment says hydration uses `load_events_for_tenant`; hydration
    calls `load_events_for_tenant_without_commits` (store.rs:2203). Evidence: store.rs:1911, 2203.
    Fix: update the comment.

15. nit apps/core/src/store.rs:1018 and 1011-1014: reserved refusal in `ingest` does not bump
    `ingestion_errors_total`, unlike the `ensure_writable` refusal on the line above. Evidence: store.rs:1009-1018.
    Fix: match the existing error arm, or leave as is and note it.

## Sink-to-VERIFY table (design "Taint and sinks", line 454-462)

| Sink | Call sites (file:line) | Reached only through | VERIFY at file:line | Test (store_resident_commits_tests.rs unless noted) | Result |
|---|---|---|---|---|---|
| INGEST(commit) | store_read_model.rs:653 (`commit_model`); store_commit.rs:123 (`ingest_commit_for_test`, cfg(test)) | `ingest_internal_commit` | store_commit.rs:129-135 (`ensure_writable` :134, `validate_event` :135); caller guard store_read_model.rs:606 | `refuse_public` :220, `refuse_read_only` :243, `ingest_internal_commit_has_one_production_caller` :826 | holds for the named path; `ingest_replicated` bypasses it (finding 5) |
| NOTIFY(commit) broadcast | store_commit.rs:93 (all non-Recovery modes) | `place_commit` | store_commit.rs:82-93 (`Recovery` returns at :83) | `recovery_quiet` :375, `replicated` :398, `primary_once` :261 | holds |
| NOTIFY(commit) webhook | store_commit.rs:94-96 (`Primary` only) | `place_commit` | store_commit.rs:94-96 | `primary_once` :261 | holds |
| CACHE after restore | store_read_model.rs:479-510 (`restore_read_model`); insert store_read_model.rs:536-539 | `restore_read_model` | store_read_model.rs:494-508 (`VERIFY(restore_complete)`) | `index_incomplete` :506, `missing` :494, `rename_window` :477, `memory_only_restore` :533 | holds; `restore_read_model_entity` (store_read_model.rs:461-464) returns uncached |
| CACHE after commit | store_read_model.rs:653-674 | `ingest_internal_commit` Ok | store_read_model.rs:665-672 (`VERIFY(commit_cached)`) | `after_wal_failure` :523 (AfterWal branch only) | mismatch branch returns Err (finding 3); no test for it |
| CACHE on hit | store_read_model.rs:526-531 (`load_model`), called from :626 and :705 | `load_model` | store_read_model.rs:526-531 (`VERIFY(cache_current)`) | `replica_cached_read` :637, `replicated` :398 | holds |
| RETIRE(wal segments) | store.rs:1823 (`remove_sealed`) | `checkpoint` | store.rs:1736-1760 (`await_durable_through`), reached through store.rs:1819-1821; combined check storage_batches.rs:141-154 | `checkpoint_pre_seal` :106, `checkpoint_post_seal` :121, `checkpoint_requeue_race` :140, `checkpoint_ok` :163 | holds with storage; no check without storage (finding 2) |
| TRUNCATE(wal) | store.rs:773 (`wal.truncate`) | boot recovery | store.rs:758-772 (`buffered < wal_new`, `flush_storage`, `sync_feed_log`) | `recovery_quiet` :375 (success path only) | refusal branches untested (finding 8) |

Undeclared sinks found (drift, not in the design table):
- `ingest_replicated` commit branch -> `place_commit(Replicated)`: store.rs:1253-1254, store_commit.rs:105-117 (finding 5).
- Version writes from refresh and query: store_refresh.rs:127-135, store.rs:2959-2961 (finding 9).
- `storage.read()` held during the checkpoint wait: store.rs:1746 (finding 1).

Checked and as designed: refusal on every public write path (store.rs:855, 1018, 1167; embedded/core.rs:437;
web/read_model_api.rs:28-29 via protect_ingest); reserved events filtered on event-level archive readers
(store.rs:2965, store_history.rs:104, store_prefix_read.rs:47, store_strict_read.rs:71); residency loaders
drop commits before decode (storage_without_commits.rs:35-60) while compaction keeps the unfiltered loader
(compaction.rs:1022); deviations listed in the commit body verified: read-only recovery seeds `wal_tail`
(store.rs:696-701, store_commit.rs:69-72), test hooks named `Pause` and `fail_writes` (storage_batches.rs:167,
storage.rs:556), `fail_next_place` seam for `after_wal_failure` (store_commit.rs:76), ISA rows in
`store_resident_commits_tests.rs` (store.rs:4198). All 31 matrix rows have a fn: 29 `^fn` plus
`resident_commits_search` (:728) and `resident_commits_refuse_peer_sync` (:739).

## Hand-checks a human still owes

H1. Run `cargo test -p allsource-core resident_commits_` and confirm 31 passed, 0 failed, with the feature set
    CI uses. Not run here (read-only pass). Pass: count 31 and no failures.
H2. Confirm no production Core runs writable with WAL and without storage (finding 2). Read the Fly launch
    config for `allsource-core` (`apps/core/fly.toml`) and the env it sets (`ALLSOURCE_*` storage and WAL
    vars). Pass: every writable instance has a storage directory.
H3. Read the production consumer registry for filters on `allsource.read_model.committed` (design Known
    limits, line 565-569). Pass: no durable consumer filters on that type, or each is listed with a
    migration step.
H4. Run `allsource-inspect read-models` against the largest production tenant. It now loads the whole tenant
    archive with `load_events_for_tenant` (`tooling/allsource-inspect/src/main.rs:377`) before filtering.
    Pass: peak RSS stays under the tool's budget.
H5. Design Acceptance 2 and 4 (ledger owners before and after on the `heap_replay` fixture and production).
    Not measured here. Pass: `read_model_commits` 0 on the writer; `events.resident` falls by about the
    commit count.

Not checked: any runtime behaviour, any test result, the Parquet decode path under real files, and the
consumer and production configuration above.
