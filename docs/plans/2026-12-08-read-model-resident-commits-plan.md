# Read-model commits out of Core's resident set: plan

Design: [2026-12-08-read-model-resident-commits-design.md](2026-12-08-read-model-resident-commits-design.md)
(approved, sha256 `81874c9c67d818851fad87002788a2da07c617c329ba107857f2e537af0b250d`, epic `t-ec833f`).
Gates and layers chosen by `ritual-feedback decide` (`unit-integration`, act, 0.92).

Row names below are the design's ISA matrix rows; each is one test named `resident_commits_<row>`.

### Quality gates

#### Epic-level (once, when every story is done; CI's Core job, `.github/workflows/ci.yml:309-491`)
- `cargo fmt --check`
- `cargo clippy --locked --all-targets --all-features --profile test -- -D warnings` (in `apps/core`)
- `cargo test --locked --lib --all-features` and `cargo test --locked --tests --features embedded-phase2,embedded-sync,embedded-replicant,embedded-streaming,embedded-projections,embedded-toon,prime-recall,replication,multi-tenant,cold-tier-s3` (in `apps/core`)
- `cargo test --locked --manifest-path tooling/allsource-inspect/Cargo.toml`
- `cargo test resident_commits_` reports exactly one passing test per ISA matrix row (31)

#### Story-level
- The story's `resident_commits_<row>` tests, written first and failing, then green
- The touched module's existing tests green

### Testing trophy

#### Unit (`apps/core/src`)
- [ ] [Logic] append sequence, keyed in-flight entries, `pending_for_entity` (file: `infrastructure/persistence/storage.rs` tests)
- [ ] [Logic] `place_commit` modes and the reserved-event refusal (file: `store_commit_tests.rs`)
- [ ] [Logic] `ResidentCommits` insert-if-absent and `wal_tail` replacement (file: `store_resident_commits.rs` tests)
- [ ] [Logic] residency loaders drop commit rows before decode (file: `infrastructure/persistence/storage.rs` tests)
#### Integration (`apps/core/tests/resident_commits.rs`)
- [ ] [Flow] every ISA matrix row, `resident_commits_<row>`

Block merge: every row above. Block release: Acceptance 2 measurement on the `heap_replay` fixture. Follow-up
allowed: none.

### Stories

#### US-001: Storage append sequence and keyed in-flight flushes [Backend]
C4 (storage half). As the store, I want every queued event tagged with a store-wide sequence and every taken batch
registered in flight under its own id, so that a restore and a checkpoint can see events between the batch and a
renamed file.

- [ ] Test: unit tests for the sequence, keyed in-flight entries and `pending_for_entity` with two overlapping flushes, written first and failing
- [ ] Batches hold `(seq, Event)`; `append_event` and `batch_write` take `seq` under the batch mutex
- [ ] `flush_tenant` registers `in_flight[tenant][flush_id]` with `min_seq` in the `mem::take` critical section, removes it after rename or re-queue, notifies a condvar; `flush_failures` increments on re-queue
- [ ] `pending_for_entity(tenant, entity)` clones that entity's commits from the tenant batch and in-flight entries
- [ ] `#[cfg(test)]` hooks `FlushHooks::{after_take, after_rename}` and `fail_next_write`
- [ ] All tests green: `cargo test --lib persistence::storage`

#### US-002: Checkpoint retires the WAL only when pre-seal events are durable [Backend]
C4 `VERIFY(checkpoint_flushed)`. Blocked by US-001.

- [ ] Test: `checkpoint_pre_seal`, `checkpoint_post_seal`, `checkpoint_requeue_race`, `checkpoint_ok`, written first and failing
- [ ] `checkpoint()` reads `M` under the seal, waits on the condvar, checks in-flight `min_seq` and batch heads in one critical section, loops until the deadline, then syncs the feed log and `remove_sealed`; otherwise errors and keeps the WAL
- [ ] All tests green: `cargo test --test resident_commits checkpoint`

#### US-003: `ResidentCommits`, its ledger owner and gauge [Backend]
Terms, C8.

- [ ] Test: unit tests for insert-if-absent, charge only on new insert, `wal_tail` whole replacement, written first and failing
- [ ] `ResidentCommits { wal_tail, placed }` behind a mutex on `EventStore`; ledger owner `read_model_commits` (`Owner::COUNT` bumped); `resident_structures()` reports `read_model_commits`
- [ ] All tests green: `cargo test --lib resident_commits`

#### US-004: One placement path and the reserved-event refusal [Backend]
C1 `Primary`, C2. Blocked by US-001, US-003.

- [ ] Test: `refuse_public`, `refuse_read_only`, `primary_once`, `projections_quiet`, `pipelines_quiet`, `schema_quiet`, written first and failing
- [ ] `place_commit(&self, &Event, PlaceMode) -> Result<()>`; `ingest_internal_commit -> Result<u64, CommitError>` with `ensure_writable`, `validate_event`; `commit_model` calls it
- [ ] `ingest`, `ingest_batch`, `ingest_with_expected_version_cancellable` refuse reserved events; fork merge refusal surfaces
- [ ] Fixtures move to `commit_read_model`: `storage_trim_tests.rs:54-60`, `store_feed_trim_tests.rs:36`, `store_tie_break_tests.rs:17`
- [ ] Single-caller gate: a test asserts `ingest_internal_commit` has one caller (carried from round 2)
- [ ] All tests green: `cargo test --test resident_commits` (these rows) and the moved fixtures' modules

#### US-005: Replicated and recovered commits [Backend]
C1 `Replicated`/`Recovery`, C5 boot recovery. Blocked by US-004.

- [ ] Test: `replicated`, `replicated_eviction`, `recovery_quiet`, written first and failing
- [ ] `ingest_replicated` branches commits before `cache_residency_gate`: `read_models` → place → observe version → drop cache entry
- [ ] Recovery collects one list; commits to `place_commit(Recovery)`; the buffering loop iterates the list and is the only storage append; `buffered == wal_new` unchanged
- [ ] All tests green: `cargo test --test resident_commits` (these rows)

#### US-006: Restore, tail check and cache coherence [Backend]
C3, C6. Blocked by US-001, US-003, US-004.

- [ ] Test: `overlap_flush`, `rename_window`, `missing`, `index_incomplete`, `after_wal_failure`, `memory_only_restore`, written first and failing
- [ ] Version resolved before `read_models`; journal order pending → `wal_tail` + `placed` → archive; no `cache_residency_gate`; `RestoreHooks::{after_lock, after_resident_read}`
- [ ] Tail check with `restore_refused_total` and `tail_check_skipped_total`; cache-hit version check (`VERIFY(cache_current)`); `VERIFY(commit_cached)`; `AfterWal` drops the cache entry
- [ ] Hit check serves the cached model when the entity version is unresolved (carried from round 3)
- [ ] All tests green: `cargo test --test resident_commits` (these rows), `cargo test --lib read_model`

#### US-007: Hydration and refresh without commits [Backend]
C5. Blocked by US-003, US-006.

- [ ] Test: `hydration`, `refresh_idempotent`, `refresh_retired`, `refresh_between_reads`, `restore_vs_refresh`, `replica_cached_read`, `compaction_keeps_commits`, written first and failing
- [ ] `load_events_for_tenant_without_commits`, `load_events_from_file_path_without_commits` drop commit rows before decode and return `(entity, version, id)`; hydration and refresh use them; compaction and `load_entity_events_for_tenant` unchanged
- [ ] Refresh reads the WAL before listing Parquet, observes commit versions, replaces `wal_tail`; `RefreshHooks::after_wal_read`
- [ ] All tests green: `cargo test --test resident_commits` (these rows), `cargo test --lib compaction`

#### US-008: Event-level reads, search, peer sync, consumers [Backend]
C7. Blocked by US-004, US-007.

- [ ] Test: `window_query`, `search`, `refuse_peer_sync`, `consumer_replay`, `equal_answers` (writer, replica and a store without storage), written first and failing
- [ ] `MODEL_EVENT` filter in `query_window_from_archive`, strict, prefix and non-certified history reads; `EventSearch` skips commits without counting them
- [ ] Peer sync checks the reserved predicate before `peer_resolver.accept` and counts skips
- [ ] All tests green: `cargo test --test resident_commits` (these rows), `cargo test --test event_history`, `cargo test --test shared_read_model_sync`

#### US-009: Inspector reads commits from the archive [Backend]
C7 tooling. Blocked by US-008.

- [ ] Test: `cmd_read_models` over a store whose commits are only in the archive reports them, written first and failing
- [ ] `cmd_read_models` reads `ParquetStorage::load_events_for_tenant` per tenant and keeps `MODEL_EVENT` rows
- [ ] All tests green: `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml`

#### US-010: Acceptance measurement and carried checks [Measurement]
Acceptance 2, carried items. Blocked by US-007, US-008.

- [ ] `heap_replay` fixture with a commit-heavy model: sum of ledger owners falls by at least the commits' `resident_bytes` on writer and replica; `read_model_commits` 0 on the writer, WAL tail on the replica; `storage.pending` back after a flush; read-model answers equal; `pending_for_entity` clone cost recorded
- [ ] Production configuration read from `apps/core/fly.toml`: Core runs writable with storage, so no store there is writable with a WAL and without storage
- [ ] Results committed under `docs/reports/data/` and indexed

### Functional requirements
- FR-1: No store pushes a commit into `events` or its indexes.
- FR-2: Only `commit_model` writes commits; every public ingest path and peer sync refuses reserved events.
- FR-3: Restore never caches a model short of its resolved entity version; a cached model behind it is restored.
- FR-4: The checkpoint never retires a WAL segment while an event appended before its seal is in a batch or in flight.
- FR-5: Commits are notified exactly as today per path: webhooks on primary only, broadcast on primary and replicated.
- FR-6: Compaction keeps every commit row.

### Non-goals
- Trim and erasure changes (r3a-8, r3a-9, r3a-11).
- Replicating read models between embedded peers.
- Deploying; the deploy and the production durable-consumer check are the owner's.

### Open questions
- None blocking. Production durable consumers' filters are read before deploy, outside this PR.
