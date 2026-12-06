# Read-model commit retention: code review

reviewed: 5e9987ecdf13553f8bff2ad86b6444b7b10f5f5b (commits 20bf17e0 60074e10 a24f1fb6 921cef71 0cf8cf98 92d3d7e0 1f864bf9 04877d59 7de648ee 8a4f53be 35d70eda 52576787 b0434837 5e9987ec, plus c2bc3736)
verdict: findings

prove-it framing: range `20bf17e0^..5e9987ec`, paths `apps/core` and `tooling/allsource-inspect`, inline (no fan-out), router: none. Standing facts: `main` has no branch protection, so nothing here blocks a merge mechanically; this review is the gate.

## Findings

### 1. blocking: Acceptance 2 is not met. Many ISA matrix rows have no test

- **Where:** `apps/core/tests/read_model_trim.rs` (19 tests), plus the unit files `storage_trim_tests.rs`, `storage_trim_record_tests.rs`, `storage_trim_pass_tests.rs`, `storage_model_journal_tests.rs`, `erasure_rewrite_locked_tests.rs`, `store_feed_trim_tests.rs`.
- **Problem:** Acceptance 2 says "`cargo test -p allsource-core` covers every ISA case". The plan's Integration bullet names this file for "every ISA matrix row of the design not listed above … including feed remaps across a rewrite, crash and re-flush recovery, repack interplay, manual compaction trigger, leader gating and promotion, snapshot catch-up from a trimmed leader". The plan's Testing trophy says every listed test blocks merge. I found no test for these design ISA rows:
  - manual `POST /api/v1/compaction/trigger` during the index or during a rewrite (`file_changed`/`busy`, nothing outside candidates dropped);
  - the trim runs on the compaction tick after `compact()`; three ticks in a row; a trim longer than the interval with `MissedTickBehavior::Delay`; restart more often than the interval. `run_read_model_trim` and the closure in `apps/core/src/main.rs` are not exercised by any test;
  - follower promoted at runtime trims from the next tick. Only `a_follower_never_starts_a_pass` exists, and it injects a closure. Nothing tests that the trim reads the same `AtomicNodeRole` that `promote_handler` writes;
  - crash after rewriting one of two files then restart; WAL re-flush of trimmed commits on boot; compaction merging untrimmed candidates into a new file; a file compacted away during the index;
  - a completed repack output trimmed, then `rollback_archive_repack` refusing with "replacement fingerprint differs"; a repack going pending after the index, exercised through the pass (the unit test `the_source_or_an_output_of_a_pending_repack_is_unreachable` covers only `trim_parquet_file`);
  - free disk recovering on an unchanged tenant after a `disk` skip (pass level);
  - an unindexed file holding a commit between R and the newest indexed commit refuses `broken_continuity`;
  - a strict retained query during a pass; restore or hydration that lists files before a rename and opens them after;
  - snapshot catch-up through `load_all_events` + `ingest_replicated`. `a_follower_bootstrapped_from_a_trimmed_leader_restores_the_same_model` copies parquet files into a fresh store, which is not the catch-up path. It also does not cover a zero-row file or the promoted follower's first full-index pass;
  - offline erasure preview and apply on a trimmed tenant (only the `Derived` classification is tested);
  - model erased offline and recreated, its max passing the old R.
- **Evidence:** `rg -n -i -e "fn [a-z_]*(trigger|promot|repack|crash|flush|rollback|hydrat|strict|snapshot|erase|recreat|two_files|unindexed|256)[a-z_]*[(]"` over `tests/read_model_trim.rs`, `storage_model_journal_tests.rs`, `storage_trim_tests.rs`, `storage_trim_pass_tests.rs`, `tests/erasure_maintenance_tests.rs` returns exit 1, no match. The 19 test names in `read_model_trim` (listed under What I ran) match none of these rows. Limit: this is a name search plus reading `read_model_trim.rs` lines 1–260 and 480–612, so a row could be covered under an unrelated name in a part I did not read.
- **Fix:** add the missing rows, or have the owner explicitly drop named rows in the plan, as was done for the dotted-tenant row. The ones that guard FR-3 and FR-4 come first: manual trigger overlap, promotion via the shared atomic, the crash and re-flush cases, and the repack interplay through the pass.

### 2. should-fix: the peak-RSS ceiling test never runs in any gate

- **Where:** `tooling/allsource-inspect/src/read_models_check_trim_tests.rs`, `the_trim_pass_stays_within_the_check_trim_peak_rss` and `the_trim_pass_memory_by_phase`.
- **Problem:** the ISA row "pass peak RSS on Longhand's archive copy: within the figure from Acceptance 1" is backed by a test that is `#[ignore]` unless `ALLSOURCE_TRIM_ARCHIVE_COPY` is set. No workflow sets it, so the ceiling (owner decision: 261,140,480 B index, 278,609,920 B pass) is checked only when someone runs it by hand. A regression that doubles the pass's memory would ship green.
- **Evidence:** `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml` → `test result: ok. 25 passed; 0 failed; 2 ignored`, with both ignored as "needs ALLSOURCE_TRIM_ARCHIVE_COPY, the archive copy's storage root".
- **Fix:** keep the archive-copy run as a release-blocking hand step (the plan already calls US-005/US-013 "Block release"), and add a synthetic-archive ceiling test that runs unignored, so the memory bound has a gate that executes.

### 3. should-fix: `--scratch` inside `--storage` writes the source archive

- **Where:** `tooling/allsource-inspect/src/read_models_check_trim.rs:254-259` and `:533-545` (`copy_tree`); `tooling/allsource-inspect/src/read_models_trim_acceptance.rs:84-88`.
- **Problem:** the only scratch check is "`<scratch>/<tenant>` must not exist". Nothing refuses a scratch directory that overlaps the storage root. With `--scratch <storage>/<tenant>/x`, `copy_tree(<storage>/<tenant>, <storage>/<tenant>/x/<tenant>)` creates directories inside the tree it is reading and then walks into its own copy. With `--scratch <storage>/y`, the copy and the trim pass's writes land under `--storage`. Commit a24f1fb6 says the tool works "without writing under --storage", and 5e9987ec says "The source is never written". Both claims fail for those inputs, and the input in use is a production archive copy the brief says must never be written.
- **Evidence:** code read at the lines above. `copy_tree` calls `create_dir_all(to)` and then recurses over `read_dir(from)` with no containment check. Neither caller compares `scratch.canonicalize()` with `storage.canonicalize()`. Not reproduced, because reproducing it means writing into a store.
- **Fix:** canonicalize both and refuse when either path is a prefix of the other. Add a test for each direction.

### 4. nit: the guard parameter does not prove which mutex is held

- **Where:** `storage_trim.rs:90`, `storage_trim_record.rs:195`. Both take `_mutation: &parking_lot::MutexGuard<'static, ()>`.
- **Problem:** the doc says "the caller proves it holds the archive mutation guard by passing it". Any static `parking_lot::Mutex<()>` guard type-checks, including `MUTATION_GUARD_TESTS` (`archive_repack.rs:38`). Today's two production call sites (`storage_trim_pass.rs:220-223`, `:446-450`) pass the right guard, so nothing is wrong now.
- **Fix:** a newtype returned only by `try_archive_mutation_guard` / `archive_mutation_guard`.

### 5. nit: stale-temporary cleanup follows symlinks

- **Where:** `storage_trim_record.rs:206, 214, 219` use `path.is_dir()` and `is_file()`, which follow symlinks.
- **Problem:** the design's check for both REMOVE sinks says "path in a partition directory of the tenant; regular file". A symlinked "partition" would get a `.archive-mutation.lock` created in its target, and matching temporaries there removed. Core never creates symlinks under a tenant, so this cannot happen today.
- **Fix:** use `entry.file_type()` (does not follow links) and skip symlinks.

### 6. nit: the trim silently never runs when compaction is off

- **Where:** `apps/core/src/main.rs:301`. The trim is spawned inside `if let Some(manager) = store.compaction_manager()`.
- **Problem:** with `ALLSOURCE_READ_MODEL_TRIM=1` and no compaction manager, no pass runs and nothing is logged, because the `read_model_trim = …` field is only logged inside that block. The design ties the trim to the compaction tick, so this matches the design. The flag being ignored is still invisible to an operator.
- **Fix:** a `warn` when the flag is set and there is no compaction manager.

### 7. nit: plan test-file names differ from the shipped files

The plan names `archive_budget_tests.rs`, `local_erasure_tests.rs` and `store_feed_tests.rs`. The tests shipped as `archive_budget_maintenance_tests.rs`, `erasure_rewrite_locked_tests.rs` and `store_feed_trim_tests.rs`. Coverage is the same; the plan checkboxes point at files that do not hold the tests. Update the plan.

## Sink-to-VERIFY

| Sink | Call sites (`rg -n`, non-test) | Reached only through | Test proving the check |
|---|---|---|---|
| WRITE trim record | `storage_trim_pass.rs:337`, `:414` → `storage_trim_record.rs:95` `write_record` → `write_record_with` (temporary `:113`, fsync `:114`, rename `:115`, directory fsync `:119`) | `:337` runs after `journal::verdicts` (`:271`) for every entity of the tenant and before the rewrite loop (`:349`), so the record precedes any archive change. `:414` runs after the loop. The design needs no clearing check; the atomic write is the check | `the_write_syncs_the_file_then_renames_then_syncs_the_directory`, `a_record_round_trips`, `an_unparseable_or_missing_record_reads_as_absent`. No test asserts record-before-rewrite ordering at pass level; it is visible only in the code order |
| REWRITE archive file | `storage_trim_pass.rs:450` `trim_parquet_file` → `storage_trim.rs:151` `rewrite_locked` → `erasure.rs:274` rename. `erasure.rs:301` (`rewrite`) is offline erasure's own path, which takes both guards | `work` (`storage_trim_pass.rs:286`) is filled only from `Outcome::Trim` (`:316-333`), which `entity_outcome` (`storage_model_journal.rs:185-231`) returns only after the duplicate-version, undecodable, continuity and version checks from R pass. Under the guards: layout and tenant (`storage_trim.rs:99-111`), hard link, size, declared size (`:119-127`), pending repack (`:137-141`), disk (`:142-145`), fingerprint (`:146` and again in `rewrite_locked`), then the per-row check (`:281-300`) and the `removed == candidate_rows` check (`:312-314`) | `a_gap_after_the_reset_is_refused_once_and_nothing_is_dropped`, `a_version_that_skips_at_the_reset_is_refused_version_mismatch`, the 16 `storage_model_journal_tests`, `an_id_that_is_not_a_candidate_commit_refuses_the_file`, `a_removed_count_that_differs_from_the_index_refuses_the_file`, `a_changed_file_is_left_for_the_next_pass`, `rewrite_locked_refuses_a_file_that_is_not_the_one_expected`, `size_and_link_limits_make_a_file_unreachable`, `the_source_or_an_output_of_a_pending_repack_is_unreachable`, `too_little_free_disk_skips_the_file`, `a_legacy_flat_file_is_unreachable`, `commits_arriving_after_the_index_are_never_dropped` |
| REMOVE `.erasure-<uuid>.pending` | `storage_trim_record.rs:215`, called only from `storage_trim_pass.rs:223` | `try_archive_mutation_guard()` held (`:220`, typed parameter, see nit 4), the partition's `try_archive_directory_guard` (`storage_trim_record.rs:207`), exact prefix + UUID + suffix (`uuid_between`, `:229-233`) | `only_exactly_named_temporaries_are_removed` (keeps `.erasure-meta-<uuid>.pending`), `a_partition_whose_directory_guard_is_held_keeps_its_temporary`, `a_crashed_rewrite_temporary_is_removed_at_tenant_start`, `a_mutation_guard_held_at_tenant_start_skips_the_tenant_busy` |
| REMOVE `_read_model_trim.json.<uuid>.tmp` | `storage_trim_record.rs:222` (cleanup, from `storage_trim_pass.rs:223`); `storage_trim_record.rs:116` (the write's own temporary after a failed rename) | Cleanup: the mutation guard plus the exact-name match, at tenant start before any record write. `:116` removes only the path this call just created | `only_exactly_named_temporaries_are_removed`. `:116` has no test |

Drift: none that changes a sink's check. Two small write paths the ISA table does not list. (a) `storage_trim_record.rs:116` removes the write's own temporary on a failed rename. It belongs to WRITE's atomicity and should be added to the table's WRITE row. (b) The `allsource-inspect` scratch rewrite (`read_models_check_trim.rs:510`) and `--trim-acceptance`'s pass run in an offline tool on a scratch copy. They are the design's prototype and acceptance tools, not runtime sinks. Finding 3 is about their containment.

## Deviations

- **`allsource_` metric prefix:** acceptable. Every Core series carries it (`metrics.rs:144-174`); the plan maps each design name to its shipped name and restates Acceptance 4 against the shipped names. The design file still has the old names. Reflect should record the mapping in the design or the report.
- **Post-restart commit is a reset at the restored revision (three tests: `read_model_trim.rs:243, 530, 553`):** acceptable. A restart starts a new feed epoch, and `commit_read_model` refuses a non-reset commit whose checkpoint epoch differs from the model's ("read model checkpoint cannot regress; rebuild with reset", `store_read_model.rs:469-475`), so a real consumer's first commit after a restart is a reset. The commit still uses `expected_revision` = the restored revision, so it tests the row's real question: no `VersionConflict` after a trimmed restore. Its limit: a reset clears the rows, so the commit itself does not exercise the restored rows. Each test compares those rows separately before committing.
- **Trim gated on the `server` feature (`store.rs` `#[cfg(feature = "server")] mod read_model_trim`):** acceptable. `server` is in `default` (`apps/core/Cargo.toml:52`), the Dockerfile builds `allsource-core` with `--features community,analytics` without `--no-default-features` (`Dockerfile:170-177`), so production binaries include it. Embedded builds cannot call it, which is what the design asks ("never by embedded stores").
- **Peak-RSS ceilings from a mimalloc run (owner decision 2026-12-06):** acceptable as an owner decision. The server runs `cap::Cap<mimalloc::MiMalloc>` (`main.rs:10-11`), and the inspect test binary now uses the same allocator, so the ceilings measure the allocator production uses. Limits: measured on macOS only, not Linux, and the test that enforces them never runs in a gate (finding 2).

## What I ran

All under `~/Projects/chronos/flow-handoff/with-build-lock.sh`, `CARGO_TARGET_DIR=/Volumes/Extreme Pro/.bench-claude/retention-target`, `gtimeout -k 15 300`:

- `cargo test -p allsource-core --test read_model_trim` → `running 19 tests` … `test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.02s`. Tests: a_pass_after_a_trimming_pass_skips_the_unchanged_tenant, a_gap_after_the_reset_is_refused_once_and_nothing_is_dropped, a_new_reset_between_passes_trims_to_it, a_pass_out_of_time_before_a_tenant_leaves_the_cursor_on_it, a_cold_tier_store_trims_nothing, a_model_without_an_archived_reset_has_no_candidates_and_is_settled, a_deleted_or_unparseable_record_costs_a_full_index_and_no_refusal, a_follower_bootstrapped_from_a_trimmed_leader_restores_the_same_model, a_pass_drops_commits_below_the_newest_reset_and_restore_is_unchanged, a_follower_never_starts_a_pass, a_file_whose_rows_are_all_candidates_stays_readable_and_compactable, a_crashed_rewrite_temporary_is_removed_at_tenant_start, a_publishing_marker_skips_the_tenant_until_it_is_gone, a_tenant_that_runs_out_of_time_after_leading_is_skipped_and_passed, a_tenant_whose_manifest_holds_no_model_is_skipped_before_listing, a_version_that_skips_at_the_reset_is_refused_version_mismatch, commits_arriving_after_the_index_are_never_dropped, the_feed_returns_the_same_event_at_the_same_position_after_a_trim, two_models_with_candidates_in_one_file_are_trimmed_by_one_rewrite.
- `cargo test -p allsource-core --lib -- storage_trim rewrite_locked trim_tests storage_model_journal archive_budget version_manifest store_read_model` → `running 68 tests` … `test result: ok. 68 passed; 0 failed; 0 ignored; 0 measured; 1885 filtered out`. The filters matched 68 tests, not zero.
- `cargo test -p allsource-core --test event_history --test shared_read_model --test read_model_fold_property --test erasure_maintenance_tests` → erasure_maintenance_tests `18 passed`; event_history `13 passed`; read_model_fold_property `2 passed` (proptest, `fold_from_zero_equals_fold_from_the_newest_reset` and `a_break_below_the_newest_reset_does_not_stop_the_fold_from_it`); shared_read_model `13 passed`; 0 failed, 0 filtered out in each.
- `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml` → `test result: ok. 25 passed; 0 failed; 2 ignored` (the two archive-copy RSS tests).
- Code reads: `storage_trim_pass.rs`, `storage_trim.rs`, `storage_trim_record.rs`, `store_read_model_trim.rs`, `storage_model_journal.rs:170-290`; diffs of `main.rs`, `erasure.rs`, `archive_repack.rs`, `Cargo.toml`, `persistence/mod.rs`, `store.rs`, `store_feed.rs`, `storage_feed.rs`; `read_models_check_trim.rs:245-285, 525-561`; `read_models_trim_acceptance.rs:84-105`; `store_read_model.rs:469-475`; `Dockerfile:168-184`.
- `rg -n` for every sink call (`write_record(`, `trim_parquet_file(`, `rewrite_locked(`, `remove_stale_temporaries(`, `remove_file`, `rename(`) over `apps/core/src` and `tooling/allsource-inspect/src`, excluding test files.

## What I did not check

- `cargo clippy -p allsource-core --all-targets -- -D warnings` and the full `cargo test -p allsource-core`. I ran only the binaries and filters above.
- Embedded builds (`embedded_core_api`, `embedded_minimal_build`, `embedded-sync` binaries) with `fs4` now non-optional.
- Mutation testing. I did not edit the worktree to confirm each test fails when its check is removed. "Can fail" rests on reading the assertions: each named test asserts a specific refusal, count or row set, not merely `is_ok`.
- The archive copy. I did not run `--check-trim`, `--trim-acceptance` or the ignored RSS tests against `lh-store`, so the committed measurement files (US-005, US-013, the RSS logs) are taken as the builder's testimony.
- `read_model_trim.rs` lines 260–480 line by line (test names only), `storage_model_journal.rs` past line 290 (the RowFilter and budget charge before `build()`), `archive_budget.rs`'s three profiles, the evidence `partial` path in `storage_retained_entity.rs` and the history refusal, `api_v1.rs`'s `build_v1_router_with_role`, and the `metrics.rs` registration. The tests for these pass; I did not audit the code.
- Linux behaviour (`ru_maxrss` units, `fs4::available_space`, `flock` semantics). Everything ran on macOS.
- `security-review`: the change takes no new external input beyond tenant JSON already accepted by the commit API.
- Anything in the zstd or payload-text flows that share the branch, apart from 7de648ee's edits to `erasure.rs` and `archive_repack.rs`.
