---
design: docs/plans/2026-12-08-read-model-resident-commits-design.md
design-sha256: superseded (version 5, ff0acb3579629ff745ebfd0b3963e1827697fa52c3546e5b40562d5d749fd3cd)
verdict: findings
---

## Earlier findings

a-1: closed. Evidence: C1 `Replicated` row (design:147) and C3 "Replicated commit" (design:191-193) route commits before `cache_residency_gate`; Lock order (design:315-316) has no residency; `replicated_eviction` row (design:447). Current code still takes residency first at store.rs:1223, so the fix is design-only until implemented.

a-2: closed for the post-seal flush hole. Evidence: C4 batch-head check (design:210-214); `checkpoint_post_seal` row (design:454). The check still has a gap, see N1, so the checkpoint text is not yet sound.

a-3: closed. Evidence: C3 hit check on every `with_model` and `commit_model` (design:187-190); C5 refresh removes touched model entries before residency (design:243-245); `replica_cached_read` row (design:459). Current code has no version check at store_read_model.rs:579-599, so this is design-only.

a-4: closed. Evidence: inventory rows for projections, pipelines, geo and schema, consumer cursors (design:370-373, 373). Cited code store.rs:905/645/2488, pipeline.rs:265-305, schema_evolution.rs:295-313 is unchanged by the design, so the rows stay accurate.

a-5: closed. Evidence: C1 `Recovery` row (design:148) and C5 boot recovery (design:233-238) make the buffering loop the only storage append for recovered commits. Current code at store.rs:713-724 still uses the `events` tail; the design replaces it.

a-6: closed. Evidence: C7 tooling (design:291-293) uses `visit_retained_prefix` with `MODEL_EVENT`, which exists at storage_retained_entity.rs:39; Testing fixtures (design:474-476) move to `commit_read_model`, which exists at store_read_model.rs:471. Tooling row `allsource-inspect` is in the inventory (design:376).

a-7: closed. Evidence: C2 peer sync checks the reserved predicate before `peer_resolver.accept` and skips and counts (design:174-177); `refuse_peer_sync` row (design:442). Predicate is type or `read-model:` prefix in both places.

a-8: closed. Evidence: Acceptance 2 sums all `allsource_core_ledger_owner_bytes` owners and requires `storage.pending` to return after a flush (design:499-503).

a-9: closed. Evidence: every matrix row is named `resident_commits_<row>` and Acceptance 1 runs filter `resident_commits_` with a count (design:436-437, 497-498). `memory_only_restore` now restores a non-cached commit on a store without storage (design:460). Webhook and broadcast counts are in Acceptance 3 (design:504-505).

a-10: closed. Evidence: r3a-8/9/11 are "Open, not addressed here" with the pointer to erasure.rs:259-272,298 (design:574). r3a-7 is resolved by C4 (design:573). Erasure lines were not re-read by this review.

a-11: closed. Evidence: Terms define writable/read-only and storage/no-storage as two axes; archive-backed is writable with storage (design:123-125); C5 table rows for read-only stores (design:225-226).

a-12: closed. Evidence: C6 step 2 states the archive visit runs under `read_models` (design:258-260); Known limits (design:517-518) carries the stall. Remaining cost is listed under Carried to Plan.

a-13: closed. Evidence: `VERIFY(commit_cached)` on `commit_model` insert (design:183-186, 416); cited store_read_model.rs:556-558 matches current code.

a-14: closed. Evidence: Context (design:90) states `get_event_by_id` reads only `index` and `events`; C7 (design:276-277) lists it as resident-only with no archive clause. Cited store.rs:2555-2562 matches.

a-15: closed for the bound, measurement not added. Evidence: C4 bound "at most `batch_size` plus the in-flight entries' events" and per-tenant walk (design:203-205). No measurement row exists for `pending_for_entity` under the batch mutex. Moved to Carried to Plan.

a-16: closed. Evidence: Confidence table marks C1–C2 sand (design:486).

## New findings

1. blocking C4 / Lock order / Taint `RETIRE`: checkpoint's in-flight check and batch-head check are not one critical section with `remove_sealed`, so a pre-seal event can be retired while its flush is still in flight. Sequence: a timeout flush F1 takes pre-seal events E; F1 fails and re-queues E into the batch, removing its in-flight entry; the checkpoint wakes from the condvar but does not yet hold the batch mutex; size flush F2 (after the seal, on the ingest path) takes E into a new in-flight entry; the checkpoint's batch-head check now sees only newer events and passes; `remove_sealed` runs; F2 fails and re-queues E; E is in memory only and the WAL copy is gone. The design text separates the in-flight wait (design:208-212, "holding no other lock") from the batch check (design:210-212, "under the batch mutex"), and `remove_sealed` runs after the batch mutex is released (design:212, 323-324). Evidence: design:206-214, 323-324; storage.rs:478-502 (re-queue ahead of newer events, in-flight entry removed on re-queue per design:200-202); store.rs:1742-1748 (seal guard dropped at block end, `flush_storage` and `remove_sealed` run after it). Fix: make the final check and `remove_sealed` one batch-mutex critical section: under the batch mutex, require no in-flight entry with `min_seq ≤ M` and no batch head with `seq ≤ M`, then `remove_sealed` before releasing it; if the check fails, wait on the condvar and re-check. Add ISA row `checkpoint_requeue_race`: pre-seal flush fails and re-queues, a second size flush takes the events before the checkpoint's check; expected WAL kept and the commit recovered after a crash. Use `FlushHooks` plus `fail_next_write`.

## Carried to Plan

- should C3 `with_model` hit check: `get_entity_version` returns `u64` and 0 for unresolved (store.rs:1303). Define the hit-check result when the version is unresolved after `ArchiveIndexIncomplete` (design:264-269 skips only the restore tail check). Add a row or state "skip and serve" explicitly.
- should C1 `Replicated` / `placed`: a read-only store with storage places every replicated commit in `placed`, which is "never released" (design:131). That is unbounded replica memory, the state the Alternatives entry "Replica keeps every commit it loads" rejects (design:343). Decide: route to `wal_tail` only, or release `placed` once the commit is observed in Parquet. Update Terms and C5 table.
- should C5 refresh: any newly loaded Parquet file containing a commit of model X evicts X (design:243-245), so most active models are evicted on each refresh that loads a flushed file. Each eviction forces a restore under the process-wide `read_models` mutex with the strict archive visit (Known limits, design:517-518). Narrow eviction to models whose observed version is above the cached revision, or measure restore count per refresh under the fixture.
- should Known limits: a replicated commit apply (`ingest_replicated`, which `wal_tail.rs:143` calls) now takes `read_models`, so it waits behind any restore's archive visit (up to the strict budget). Add to Known limits with the follower-lag consequence.
- should C2 `VERIFY(internal_commit)`: `ingest_internal_commit` is `pub(super)` (design:160), which does not restrict callers to `commit_model`. Add a gate (grep or test asserting one caller) to make the sink's clearing deterministic.
- should C7 behaviour change: a fork created before deploy that holds commits fails to merge with `InvalidInput` (design:157-158 "as intended"). Add it to Known limits with the operator action.
- nit a-15 follow-up: measure `pending_for_entity` clone cost under the batch mutex at the `heap_replay` fixture size and record it in Acceptance 2.
- nit C6 step 1 wording: "resolve before the mutex" and "restore takes no archive guard" (design:252-254, 327) are correct; keep the Lock order line for `restore_read_model_entity` (tools path, no mutex, design:270) explicit that its result is uncached and may be one commit short of a commit placed mid-read.
