---
design: docs/plans/2026-12-08-read-model-resident-commits-design.md
design-sha256: superseded (version 5, ff0acb3579629ff745ebfd0b3963e1827697fa52c3546e5b40562d5d749fd3cd)
verdict: findings
---

## Earlier findings

b-1: closed. Evidence: design:198-214 (`append_seq`, keyed in-flight entries, batch-head check, `VERIFY(checkpoint_flushed)`); design:454 row `checkpoint_post_seal`. Code: `store.rs:1742-1748` seals, flushes, `remove_sealed`; `storage.rs:336-348` size flush runs inside `append_event`. Checked the ordering: in-flight entry is removed only after re-queue, so the batch-head check sees a failed post-seal flush.

b-2: closed. Evidence: design:161-162 (`ingest_internal_commit` runs `ensure_writable` and `validate_event` before any lock); design:443 row `refuse_read_only`. Code: `store.rs:788` (`ensure_writable`), `store.rs:2506` (`validate_event`).

b-3: closed for the window path. Evidence: design:280-284 names `query_window_from_archive` and `load_entity_events_for_tenant`; design:462 row `window_query`. Code: `store.rs:2865` is the only caller of `load_entity_events_for_tenant`. The loader filter this relies on causes N1.

b-4: closed. Evidence: design:233-238 (buffering loop is the only storage append for recovered events); design:148 (`Recovery` row: none placed in storage when archive-backed); design:445 row `recovery_quiet` (once in Parquet). Current loop to change: `store.rs:714-724`.

b-5: open. Evidence: inventory rows now exist (design:359-377) for projections, pipelines, geo/schema and cursors. No ISA row or Acceptance check exists for any of them. Matrix design:439-464 contains no projection-count, pipeline-stat or `/api/v1/schemas` row. The finding asked for "the matching ISA case or acceptance check". Durable-consumer replay is also missing from the inventory (N2).

b-6: closed. Evidence: design:239-241 (WAL read before Parquet listing; WAL commit versions observed). Current order to change: `store_refresh.rs:72-98` (Parquet) before `:101-110` (WAL). Row `refresh_between_reads` at design:458, but its seam is blank (see b-15).

b-7: closed. Evidence: design:241-243 (whole-map replace on WAL re-read, grouped by tenant); design:457 row `refresh_retired`.

b-8: closed. Evidence: design:123-125 (writable/read-only and storage/no-storage as independent axes); design:221-226 table rows keyed by those axes.

b-9: closed. (a) design:174-176 and design:442 `refuse_peer_sync` injects the commit on the sync input. (b) design:460 `memory_only_restore` drops the cache entry rather than evicting, which is correct because `try_evict_tenant` returns false without storage (`store.rs:2323-2328`). (c) design:461 `hydration` names `rows_decoded_total`.

b-10: closed. Evidence: design:157-158 (archive work, fork merge, fixtures listed as changed callers); design:474-477 names the three fixtures and their move to `commit_read_model`. Note: `archive_work.rs:64,68` already sits behind `protect_ingest` for HTTP, so its refusal is not a behaviour change; listed under Carried to Plan.

b-11: closed. Evidence: design:283-284 (certified history keeps refusing a read-model journal; `event_history.rs:389` unchanged).

b-12: closed. Evidence: design:167-172 (`enum CommitError { BeforeWal, AfterWal }` with payloads and `From`), design:400-404 binding.

b-13: closed. Evidence: design:486 (C1-C2 tier sand, with the named rows); design:146-148 (Primary/Replicated/Recovery notification columns); design:503-505 (Acceptance 3 counts webhooks and broadcasts).

b-14: closed. Evidence: design:499-503 (Acceptance 2 sums `allsource_core_ledger_owner_bytes` over every owner on writer and replica).

b-15: open. Evidence: design:458 row `refresh_between_reads` has a blank Seam column; it needs a refresh-side barrier between the WAL read and the Parquet listing, and none is named in design:306-308. design:447 `replicated_eviction` names "barrier", which is not one of the three hooks in design:306-308. design:450 `missing` (a commit absent from every source) and design:451 `index_incomplete` (forcing `ArchiveIndexIncomplete`) name no seam. The flush rows are now closed by `FlushHooks` and `fail_next_write`.

b-16: closed. Evidence: design:312-327 adds hydration, compaction/trim/erasure, the gauge and archive restore; design:162-164 and design:312-314 show the `entity_versions` entry released before placement.

b-17: closed. Evidence: design:146 (Primary notification excludes `storage_events_total`).

b-18: closed. Evidence: design:275-277 (`get_event_by_id` resident-only); no archive claim remains.

b-19: closed. Evidence: design:157-158 (fork merge refusal stated as intended).

b-20: closed. Evidence: design:286-289 (commits count toward `Lagged`; rescan reads `events_after_offset`, which holds no commits; rate bound stated from the 520/day measurement).

## New findings

1. blocking C5 loader filter (design:228-232) vs compaction: the filter applies to `load_events_from_file_path`, and it returns only `(entity, version, id)` for dropped rows. Compaction reads candidates through that loader (`compaction.rs:1021-1029`), rewrites the events into a snapshot (`compaction.rs:1040-1054`), and deletes the originals at the end of the happy path. The commit payloads would be dropped and the originals deleted, so commits are lost from the archive and any model restore is refused or short. Compaction appears nowhere in the design's Testing list, and the ISA matrix has no row for it, so `cargo test -p allsource-core` can pass with the defect present. Evidence: `compaction.rs:1021-1029`, `compaction.rs:1040-1054`, design:228-232. Fix: give compaction a loader that keeps `MODEL_EVENT` rows (or a flag on the loader), state that in C5, and add an ISA row: compact a tenant holding commits; commit ids and count are equal before and after, and a model restore after compaction equals the pre-compaction model.

2. blocking C7 / Side-effect inventory (design:278, 295-296, 373): durable consumers stop receiving commits on replay and poll. `websocket.rs:150` replays `events_after_offset(cursor, filters, usize::MAX)` on connect for a durable consumer, and `api.rs:2504` serves the consumer read the same way. A consumer whose filter matches `allsource.read_model.committed` skips those commits after reconnect or poll. The Unchanged paragraph says subscribers keep their stream, and the inventory row covers only the cursor shift. No ISA row or Decision sentence covers it. Evidence: `apps/core/src/infrastructure/web/websocket.rs:150`, `apps/core/src/infrastructure/web/api.rs:2504`, design:295-296. Fix: decide and state whether durable consumer replay carries commits (a reader that keeps `MODEL_EVENT` rows for consumers whose filter names it) or stops; add the inventory row and an ISA row (a durable consumer filtered on `MODEL_EVENT` gets, or does not get, commits after reconnect, with the result stated).

3. blocking C7 tooling (design:291-293, 478-479): `visit_retained_prefix` is `pub(crate)` (`apps/core/src/infrastructure/persistence/storage_retained_entity.rs:39`). `tooling/allsource-inspect` depends on `allsource-core` as an external path crate (`tooling/allsource-inspect/Cargo.toml:14`), so it cannot call the function as written. The tooling change does not build. Fix: name a public reader in C7 (for example an `EmbeddedCore` or `EventStore` method that returns commit rows by tenant and entity, or by prefix) and list it in the interfaces.

## Carried to Plan

- `place_commit` has no stated signature or return type. State `-> Result<(), AllSourceError>` and that every error after the WAL append maps to `CommitError::AfterWal`.
- The loader filter (design:228-232) changes the return type of `load_events_for_tenant`, `load_events_from_file_path` and `load_entity_events_for_tenant`. Write the new signatures; `store.rs:2128`, `store_refresh.rs:85`, `compaction.rs:1022` and `storage.rs:1326` all change.
- Acceptance 1 (design:497) says "one passing test per row" but does not state the count. Require the count to equal 24 (the matrix rows) and say unit tests may not use the `resident_commits_` prefix, or the equality check breaks.
- The Decision says "one function places a commit", but `refresh_from_disk` writes `wal_tail` directly (design:239-246). Say that `wal_tail` is a refresh-owned view and not a placement.
- Read-only stores with storage send `Replicated` commits to `placed`, which is never released (design:129-131, 225). A follower that receives replicated commits therefore grows with commit traffic. Acceptance 2 measures the replica through refresh only. Add the replicated-follower case to Acceptance 2 or to Known limits.
- A writable store with a WAL and no storage is not covered: checkpoint (`store.rs:1726-1757`) retires sealed segments, and `placed` is then the only copy. Confirm whether that configuration exists in production; if it does, C4 needs a row.
- `archive_work.rs:64,68` already sits behind `protect_ingest` for HTTP appends, so C2 listing it as a changed caller (design:157) is inaccurate. Remove it or say the refusal is already in force.
- The r3a-8, r3a-9 and r3a-11 rows (design:574) remain open and out of scope; the design says so, and this review did not re-check them.
- Limits: I did not run `cargo test`. Race rows were checked by reading the code, not by reproducing an interleaving. The compaction test list (N1) was checked by grep on `load_events_for_tenant` callers, not by reading each test body for `MODEL_EVENT` rows.
