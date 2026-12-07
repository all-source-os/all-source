# Read-model retention: red runs

Each file is the captured output of a test run that failed before the change it tests was made (`retention-red-*`),
or of a test run against a deliberate break of the code it guards (`retention-mutation-*`), which was reverted after the
run. Home-directory paths are shortened to `~`; nothing else is edited. The runs were made on macOS on 2026-12-05 and
2026-12-06, under `gtimeout -k 15 300` inside the shared build lock.

## Written first, failing before the code

| File | Story | What failed |
|---|---|---|
| `retention-red-US-003-index.txt`, `-US-003-budget.txt` | US-003 index and budgets | index reader and maintenance budget profiles before they existed |
| `retention-red-US-004.txt` | US-004 `--check-trim` | the tool's report before it existed |
| `retention-red-US-006.txt` | US-006 restore from the newest reset | restore past a gap, an undecodable payload and a rejected change below the reset |
| `retention-red-US-007-history.txt`, `-US-007-manifest.txt` | US-007 honest certification | history refusal and the evidence `partial` rule; the manifest flag |
| `retention-red-US-008-rewrite.txt`, `-US-008-inventory.txt` | US-008 guards and `rewrite_locked` | locked rewrite and the derived trim-record classification |
| `retention-red-US-009.txt` | US-009 feed across rewrites | `PastEnd` and the generation-bounded remap |
| `retention-red-US-010.txt` | US-010 `trim_parquet_file` | the rewrite and its refusals |
| `retention-red-US-011.txt`, `-US-011-cleanup-guard.txt` | US-011 trim record | record cases; cleanup leaving a temporary whose directory guard is held elsewhere |
| `retention-red-US-012-lib.txt`, `-US-012-integration.txt` | US-012 the pass | the guard-release and busy lib tests; the integration tests against a stub pass |
| `retention-red-US-013.txt` | US-013 acceptance tool | the acceptance case against a stub |
| `retention-red-R-1.txt` | review finding 3 | a `--scratch` overlapping `--storage` was accepted |
| `retention-red-R-2-promotion.txt` | review finding 1 | the promotion test against a stub method |
| `retention-red-R-4-symlink.txt` | review nit 5 | cleanup followed a symlinked partition out of the tenant |

## Shown to fail by breaking what they guard

The logs hold the test output only. The "Break" column is the builder's account of the edit made before each run, taken
from the session that made it; the panic site and any quoted line come from the log.

| File | Test | Break | Panic at |
|---|---|---|---|
| `retention-mutation-R-2-compaction-after-listing.txt` | `a_compaction_between_the_listing_and_the_index_skips_the_tenant_and_drops_nothing` | the pass's pre-index fingerprint check and `index_tenant`'s not-found check (either alone stays green) | `store_read_model_trim_tests.rs:196` |
| `retention-mutation-R-2-compaction-during-rewrite.txt` | `a_compaction_triggered_during_a_rewrite_waits_for_the_rewrite_unit` | the mutation guard and the directory flock released (either alone stays green) | `store_read_model_trim_tests.rs:247` |
| `retention-mutation-R-2-guard-after-listing.txt` | `a_guard_taken_after_the_listing_skips_the_rewrite_busy_and_the_next_pass_completes` | busy check bypassed | `store_read_model_trim_tests.rs:294` |
| `retention-mutation-R-2-crash.txt` | `a_crash_after_one_of_two_rewrites_is_completed_by_the_next_pass` | stale-temporary cleanup skipped | `store_read_model_trim_tests.rs:332`, `:349` |
| `retention-mutation-R-2-repack-completed.txt` | `a_completed_repack_output_is_trimmed_and_its_rollback_then_refuses` | every receipt treated as pending | `store_read_model_trim_tests.rs:401` |
| `retention-mutation-R-2-repack-pending.txt` | `a_pending_repack_is_left_unreachable_and_trimmed_after_it_resumes` | no receipt treated as pending | `store_read_model_trim_tests.rs:429` |
| `retention-mutation-R-3-tick-order.txt` | `a_tick_trims_the_files_its_sweep_left` | trim moved before the sweep | `store_read_model_trim_tests.rs:467` |
| `retention-mutation-R-3-three-ticks.txt` | `three_ticks_on_an_active_tenant_complete_the_trim_without_busy_skips` | the trim run on a second thread beside the sweep; whether that races is timing-dependent | `store_read_model_trim_tests.rs:494`: `tick 0: … Skipped("busy")` |
| `retention-mutation-R-3-ticker-delay.txt` | `the_compaction_ticker_delays_after_a_late_tick` | `MissedTickBehavior::Delay` removed | `store_read_model_trim_tests.rs:509` |
| `retention-mutation-R-3-strict-query-hook.txt` | `a_strict_retained_query_during_a_rewrite_is_served_as_without_the_pass` | a lock held inside the test's own hook, not product code | `store_read_model_trim_tests.rs:556` |
| `retention-mutation-R-2-promotion-shared-role.txt` | `a_follower_promoted_through_the_api_trims_from_the_next_tick` | the router given its own copy of the role | `tests/read_model_trim.rs:675` |
| `retention-mutation-R-2-digest-skip.txt` | `candidates_a_compaction_merges_into_a_new_file_are_trimmed_by_the_next_pass`, `trimmed_commits_reflushed_from_the_wal_on_boot_are_trimmed_by_the_next_pass` | `skip_tenant` ignoring the files digest | `tests/read_model_trim.rs:757` |
| `retention-mutation-R-3-disk.txt` | `free_disk_recovering_on_an_unchanged_tenant_lets_the_next_pass_rewrite` | a file skipped for disk counted as done | `tests/read_model_trim.rs:807` |
| `retention-mutation-R-3-unindexed-gap.txt` | `an_unindexed_file_holding_a_commit_above_the_reset_refuses_broken_continuity` | continuity check removed | `tests/read_model_trim.rs:826` |
| `retention-mutation-R-3-zero-row-file.txt` | `a_follower_caught_up_by_snapshot_from_a_trimmed_leader_restores_and_commits` | a fully trimmed file written without its footer | `tests/read_model_trim.rs:853` |
| `retention-mutation-R-3-erasure.txt` | `offline_erasure_of_a_trimmed_tenant_and_a_recreated_model_index_afresh` | the trim record no longer classified derived | `tests/read_model_trim.rs:932` |
| `retention-mutation-R-4-ceiling.txt` | `the_trim_pass_holds_less_than_half_the_archive_text` | the index keeping every payload it decodes | `tooling/allsource-inspect/tests/trim_memory_ceiling.rs:91`: `live heap peak 10807566 B, archive text 8192000 B` |
