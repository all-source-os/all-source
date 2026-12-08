---
design: docs/plans/2026-12-08-read-model-resident-commits-design.md
design-sha256: 660dc9c6b5235f872d44df991196bf2b48800e2c3b0446d581ce275798ab76fb
verdict: findings
---

## Earlier findings

r2a-1 (checkpoint check not atomic with re-queue and second flush): closed. Evidence: C4 now requires the in-flight and batch-head checks in one batch-mutex critical section and runs `remove_sealed` only after that section passes (design:206-227). The argument holds: after the combined check no in-flight entry has `min_seq <= M`, so no pre-seal event can be re-queued, and no batch holds one, so none can reappear. `checkpoint_requeue_race` row present (design:493). Code cites: storage.rs:478-502 (re-queue ahead of newer events), store.rs:1742-1748 (seal guard dropped before `flush_storage` and `remove_sealed`). Current code has no in-flight registry, so this is design-only.

a-1: closed. Evidence: C1 `Replicated` row and C3 "Replicated commit" route commits before `cache_residency_gate` (design:149, 194-196); Lock order has no residency for commits (design:362-366). Current code still takes residency first at store.rs:1223, design-only.

a-2: closed. Evidence: C4 batch-head check plus combined check (design:212-227); `checkpoint_post_seal` row (design:492). Remaining gap is r2a-1, closed above.

a-3: closed. Evidence: C3 hit check on every `with_model` and `commit_model` (design:191-193); C5 refresh observes versions and removes no entry, so the hit check is the only staleness mechanism (design:257-261); `replica_cached_read` row (design:503). Current code has no version check at store_read_model.rs:579-599 (design-only). Checked: `get_entity_version` (store.rs:1303) and entity versions are never removed on tenant eviction (store.rs:2323-2400, comment at ~2385), so a writer cache hit cannot see an unresolved version after eviction.

a-4: closed. Evidence: inventory rows for projections, pipelines, geo and schema, consumer cursors (design:406-409). Checked projection checkpoints: `application/services/projection.rs:396-412` keys skips on event timestamp, not on an offset into `events`, so the projection row is accurate and no positional shift exists.

a-5: closed. Evidence: C1 `Recovery` row (design:150) and C5 boot recovery (design:250-255). Current code store.rs:625-724 pushes every recovered WAL event into `events` and appends the tail `skip(events.len()-wal_new)`, so the recovered list and the tail are the same set; the design's list-based loop keeps that property.

a-6: closed. Evidence: C7 tooling reads through `infrastructure::persistence::storage_model_journal`, which is public (`persistence/mod.rs:29` `pub mod storage_model_journal`; `infrastructure/mod.rs:19` `pub mod persistence`; `lib.rs:81` `pub mod infrastructure`), and `read_models_check_trim.rs:9-16` already imports it (design:309-312). Fixtures move to `commit_read_model`, which exists at store_read_model.rs:471. The inspector import list shows index types only; see Carried.

a-7: closed. Evidence: C2 checks the reserved predicate before `peer_resolver.accept` and skips and counts (design:177-180); `refuse_peer_sync` row (design:480).

a-8: closed. Evidence: Acceptance 2 sums every `allsource_core_ledger_owner_bytes` owner and requires `storage.pending` to return after a flush (design:546-548).

a-9: closed. Evidence: all matrix rows named `resident_commits_<row>`; Acceptance 1 uses filter `resident_commits_` and counts rows (design:474-475, 541-543). Row count is 29; each row names its case and seam. `memory_only_restore` covers the no-storage restore (design:504). Acceptance 3 counts webhooks and broadcasts (design:549-550).

a-10: closed. Evidence: r3a-7 resolved by C4; r3a-8, r3a-9, r3a-11 listed as open and out of scope (design:647). Documentation only.

a-11: closed. Evidence: Terms define writable/read-only and storage/no-storage as two axes; archive-backed is writable with storage (design:122-125); C5 table splits by both (design:234-239).

a-12: closed. Evidence: C6 step 2 states the archive visit runs under `read_models` (design:273-277); Known limits give the stall, production budget 60 s (design:571-572). Accepted as disclosed.

a-13: closed. Evidence: `VERIFY(commit_cached)` on the commit insert (design:186-188, 454). Cited store_read_model.rs:556-558 matches current code (`ingest_with_expected_version` then `models.insert`).

a-14: closed. Evidence: Context states `get_event_by_id` reads only `index` and `events` (design:90-91); C7 lists it as resident-only. store.rs:2555 matches.

a-15: closed for the bound (C4 design:209-211). Measurement not added; carried.

a-16: closed. Evidence: Confidence table marks C1-C2 sand with what moves it up (design:528-537).

r2a Carried (should/nit):
- C3 hit check with unresolved version after `ArchiveIndexIncomplete`: open. Design:199-200 says only that an unresolved version never drops a model. No row or statement covers the `ArchiveIndexIncomplete` case for the hit path. Carried, not blocking (see Carried).
- C1 `placed` on read-only stores: open, disclosed for followers only (Known limits, design:565-566). Carried.
- C5 refresh eviction narrowed: closed. v6 removes refresh eviction and relies on the observed-version hit check (design:257-261).
- Known limit for replicated commits waiting on `read_models`: closed (design:566-568).
- C2 `ingest_internal_commit` single-caller gate: open, carried (design:629-630).
- Fork merge known limit: closed (design:569-570).
- nit a-15 `pending_for_entity` measurement: open, carried (design:630-631).
- nit C6 step 1 wording and uncached `restore_read_model_entity`: open, carried (design:632-633).

## New findings

1. blocking C6 step 2 (read order) and C5 refresh: on a read-only store with storage, restore reads the archive listing before `wal_tail`, but refresh moves a commit from `wal_tail` to Parquet in the opposite direction. Sequence: restore lists archive at A (commit c's file not yet renamed). Writer renames c's file (t2), then retires c's WAL segment (t3). Refresh re-reads the WAL after t3, replaces `wal_tail` without c, loads c's file, and observes v11. Restore reads `wal_tail` at B > A, finds no c, folds revision 10. Its entity version is already 11 from the earlier WAL refresh, so VERIFY(restore_complete) refuses with `StorageError("read model journal is incomplete")` and the read fails on the replica. The window is as long as the archive visit, which can run up to 60 s (Known limits). The design's own text says a commit not in the first read is in a file renamed before the archive listing (design:278-281), which covers only batch, in-flight and file. It does not cover the replica, where `wal_tail` is replaced by refresh between two reads. The ISA rows miss it: `refresh_between_reads` tests refresh's internal order (design:502), and `refresh_retired` is sequential (design:501). So the acceptance counter `restore_refused_total` (design:553-554) would catch it in production but no test does. Evidence: design:257-261 (wal_tail replaced as a whole), design:273-281 (archive then `wal_tail`), design:571-572 (60 s visit), store_read_model.rs:406-435 (current order archive then scan), storage_retained_entity.rs:90 (file list fixed at visit start). Fix: in C6 step 2 read `pending_for_entity`, then the `wal_tail` and `placed` clone, then the archive visit. Justification: wal_tail is replaced only after its segment's file was renamed, so a commit missing from a clone taken before the listing is in a file the listing sees. The writer order is unchanged because its `wal_tail` is empty. Add ISA row `restore_vs_refresh`: a deterministic hook between the `wal_tail` clone and the archive listing runs a refresh that retires the segment; expected restored, no refusal, `restore_refused_total` unchanged. The row must fail on the current C6 order.

## Carried to Plan

- C3 hit check: define the result when `get_entity_version` is unresolved after `ArchiveIndexIncomplete` (design:199-200, 269-272). Either state "skip and serve" with a counter, or add a row.
- C1 and Known limits: a read-only store with storage places boot-recovered and replicated commits in `placed` (design:131, 150, 238-239), which is never released. Its archive can serve restore (Decision, design:17-19, says only a store whose archive cannot serve restore keeps `resident_commits`), and the same commits are also in its WAL and `wal_tail`. Decide: route read-only-with-storage recovery to `wal_tail` only, or document the duplicate memory in Known limits with its ledger owner.
- `commit_model` runs `ingest_with_expected_version` under the process-wide `read_models` mutex (store_read_model.rs:556), so a size flush inside `append_event` (storage.rs:336-352) writes Parquet while every model read waits. Pre-existing. Add to Known limits with the stall bound.
- `ingest_replicated` now takes `read_models` for commits, and `wal_receiver.rs:463` and `:539` call it from the apply loop. A restore visit (up to 60 s) blocks that thread. Add the executor consequence to Known limits.
- `allsource-inspect` `cmd_read_models`: the public `storage_model_journal` index (read_models_check_trim.rs:9-16) gives candidate files and fingerprints. Confirm which public API returns commit payloads for those files; the design says only "reads commits from the archive through" that index (design:309-312). Name the function or add it to the plan.
- `ingest_internal_commit` single-caller gate (design:629-630): add the grep or test in the plan.
- `pending_for_entity` clone cost under the batch mutex: measure at the `heap_replay` fixture size (design:630-631).
- `restore_read_model_entity` (tools path, design:270-271 and step 5) is uncached and can miss a commit placed mid-read; state the outcome (tail check refusal or short result) explicitly (design:632-633).
