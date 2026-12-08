---
design: docs/plans/2026-12-08-read-model-resident-commits-design.md
design-sha256: 660dc9c6b5235f872d44df991196bf2b48800e2c3b0446d581ce275798ab76fb
verdict: findings
---

## Earlier findings

b-1: closed. Evidence: design:198-227 (keyed in-flight entries, batch-head check, `VERIFY(checkpoint_flushed)`); `store.rs:1742-1748` seals, flushes, `remove_sealed` as described.

b-2: closed. Evidence: design:162-164 (`ingest_internal_commit` runs `ensure_writable` and `validate_event` before any lock); design:481 row `refuse_read_only`.

b-3: closed. Evidence: design:297-299 names `query_window_from_archive` and its unfiltered `load_entity_events_for_tenant` call; `store.rs:2865` is the caller; design:506 row `window_query`. Callers of the archive loaders checked by grep: `store.rs:2128`, `store.rs:2865`, `storage.rs:1022,1106,1326`, `store_refresh.rs:85`, `compaction.rs:1022`. No other event-level archive reader found.

b-4: closed. Evidence: design:250-255 (buffering loop is the only storage append for recovered events); design:150 (`Recovery` row); design:483 row `recovery_quiet`.

b-5: closed. Evidence: inventory rows design:406-409 (projection counts, pipeline stats, geo/schema, durable cursors); matrix rows design:496-499 (`projections_quiet`, `pipelines_quiet`, `schema_quiet`, `consumer_replay`).

b-6: closed. Evidence: design:256-263 (WAL read before Parquet listing). Current order at `store_refresh.rs:74` (listing) before `:101-106` (WAL) is what changes; row `refresh_between_reads` design:502 now has a seam (see b-15).

b-7: closed. Evidence: design:258-259 (whole-map replace of `wal_tail`, grouped by tenant, absent tenant cleared); design:501 row `refresh_retired`.

b-8: closed. Evidence: design:124-125 (writable/read-only and storage/no-storage as independent axes); table design:234-239 keyed by both.

b-9: closed. Evidence: design:177-179, 483 row `refuse_peer_sync`; design:504 row `memory_only_restore` (drop cache entry, not evict); `store.rs:2323-2328` (`try_evict_tenant` returns false without storage, read this pass); design:505 row `hydration` names `rows_decoded_total`.

b-10: closed. Evidence: C2 design:157-160 no longer lists `archive_work`; fixtures listed design:519-521. `archive_work.rs` appears in the `ingest` caller grep only behind `protect_ingest` per Context design:49-50.

b-11: closed. Evidence: design:301-302 (certified history keeps refusing a read-model journal); `event_history.rs:389` unchanged.

b-12: closed. Evidence: design:170-175 (`CommitError { BeforeWal, AfterWal }` with `From`). Signature issue for `place_commit` remains, see Carried to Plan.

b-13: closed. Evidence: design:552-555 (Confidence tier sand with named rows); design:146-152 notification columns; design:549-552 Acceptance 3 counts webhooks and broadcasts.

b-14: closed. Evidence: design:544-548 (Acceptance 2 sums `allsource_core_ledger_owner_bytes` over every owner on writer and replica).

b-15: closed. Evidence: `refresh_between_reads` seam is `RefreshHooks::after_wal_read` (design:339, 502), which sits at the WAL-read/Parquet-listing boundary of the new refresh order (design:256). `replicated_eviction` seam is `RestoreHooks::after_lock` (design:338, 485). `missing` uses a test-only `placed` accessor (design:341-342, 488). `index_incomplete` uses a zero version-index budget (design:343-344, 489; `version_index_limits` at `store.rs:1880`). Every race and fault row now names a seam or a hook-free method.

b-16: closed. Evidence: design:312-327 of v5 kept; v6 Lock order design:346-366 adds compaction/trim/erasure and gauge.

b-17: closed. Evidence: design:146 (Primary notification excludes `storage_events_total`).

b-18: closed. Evidence: design:275-277 of v5 (`get_event_by_id` resident-only); v6 C7 design:289-295 names it. `store.rs:2555-2562` reads only index and `events`.

b-19: closed. Evidence: design:159-160 (fork merge refusal stated as intended); Known limits design:569-570.

b-20: closed. Evidence: design:305-307 (commits count toward `Lagged`; rescan reads `events_after_offset`, which holds no commits; rate bound from 520/day).

r2b-N1 (compaction and the shared loader filter): closed. Evidence: `compaction.rs:1022` calls `load_events_from_file_path` (unchanged, unfiltered). C5 design:241-249 adds two residency-only variants and says no other caller changes. Only `store.rs:2128` (`load_events_for_tenant_with_integrity`) and `store_refresh.rs:85` (`load_events_from_file_path`) are the callers of the new variants. Matrix row `compaction_keeps_commits` design:495; inventory row design:411.

r2b-N2 (durable consumer replay and poll): closed as a stated decision. Evidence: `web/websocket.rs:150` and `web/api.rs:2504` both call `events_after_offset` (confirmed). Design:314-318 states replay and poll stop returning commits, live WebSocket keeps them; inventory design:410; matrix row `consumer_replay` design:499; Known limits design:562-564. The production filter check is a deploy precondition not in Acceptance; see Carried to Plan.

r2b-N3 (inspector cannot reach a `pub(crate)` reader): open. Evidence: design:309-312 names the public `storage_model_journal` index as the source of commits. That index returns `IndexEntry` (`storage_model_journal.rs:51-59`: entity, file, version, id, head, payload_bytes), not `Event`. It has no payload. `cmd_read_models` needs `Vec<EventView>` (`tooling/allsource-inspect/src/main.rs:329-338`; `read_models.rs:56`). `read_models_check_trim.rs:364,408,474,495` decodes Parquet itself with `ParquetRecordBatchReaderBuilder`, so the index alone does not supply commit payloads. The design's "needs no new pub item" claim therefore does not hold as written. A public reader already exists and the design does not name it: `storage::ParquetStorage::load_events_for_tenant` (`persistence/mod.rs:27` `pub mod storage`; `storage.rs:1326` `pub fn`, unfiltered). The tool can filter `event_type == MODEL_EVENT` itself. Fix: name that call in C7 and in the interfaces, and drop the index sentence.

## New findings

None blocking beyond r2b-N3 above.

## Carried to Plan

- `place_commit` signature (design:142) still reads `-> Result<()>`. State `-> Result<(), AllSourceError>` and that every error after the WAL append maps to `CommitError::AfterWal` (design:166-167).
- Hydration wording: Context design:78-79 says hydration decodes through `load_events_for_tenant` (`storage.rs:1326`); C5 design:243-244 and `store.rs:2128` use `load_events_for_tenant_with_integrity`. Name one path in Context and C5.
- Acceptance 2 (design:544-548) measures a replica through refresh only. A read-only follower fed by `ingest_replicated` keeps every replicated commit in `placed` (design:565-566). Add that case to Acceptance 2 or keep it as a stated limit with the measured figure.
- Acceptance 4 (design:553-555) requires `restore_refused_total` to stay 0. Refresh replaces `wal_tail` (design:257-259) before it observes versions (design:197-198, `store_refresh.rs:113-120`). A replica restore that reads the archive before a refresh and `wal_tail` after it can see the commit missing from both. The tail check then refuses the restore (design:282-286). Nothing short is cached, but the counter can move. Say the refusal is expected and retryable, or exclude it from Acceptance 4.
- C6 step 3 "Why nothing is missed" (design:278-281) argues only for the writer. Add the replica case above.
- `equal_answers` (design:508) covers writer and replica. Decision (design:15-16) claims storage-less stores too. Add a storage-less store, and `get_event_by_id` (design:291-295, 275 of v5).
- `query_window_from_archive` (design:297-299): state that the `MODEL_EVENT` filter runs before pagination and before any `total`/count. `store.rs:2723` is the paginated caller.
- Checkpoint seal scope: design:212 says "while holding the seal", design:215 says "holding no other lock", design:359 orders the seal as released before flush. State explicitly that the `durability_gate` guard is dropped after `M` is read (current code drops it at `store.rs:1745`).
- `flush()` returns `Ok` when every batch is empty (Context design:66-67). It does not see in-flight entries (C4 design:204-208). A public `flush()` can return `Ok` while a pre-seal event is still in flight. State whether `flush()` waits for in-flight entries.
- Durable consumer production check (design:316-318, 562-564) is a deploy precondition. Add it to Acceptance or to the deploy runbook as a required step.
- Writable store with WAL and without storage (checkpoint would retire the only copy in `placed`, design:73, 132): carried from r2b, still no matrix row. Confirmed in Carried to Plan (design:630-631) only.
- `ingest_replicated` commit branch (design:152-153) and `observe_feed_head` (`store_feed.rs:262-265`): feed already skips `MODEL_EVENT`, so feed positions are unaffected. State this in C1 so the implementer does not call it for commits.
- Limits of this review: `cargo test` not run. Race rows checked by reading the code, not by reproducing an interleaving. ISA sections for the checkpoint and restore interleavings were checked against the code paths named, not against test bodies, which do not exist yet.
