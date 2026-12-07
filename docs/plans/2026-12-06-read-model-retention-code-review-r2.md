# Read-model commit retention: code review, round 2

reviewed: d01f21360294143301f74db919f4663139be3a97 (`refs/heads/feat/skill-storage-measurement` on origin, read with `git ls-remote`). Follow-ups 33e32620 a0b33367 8bc05baf 3533491e 5559a490 72f2a753 a5fd5aa6 a3c8bdf5 d01f2136; base for the delta 5e9987ec.
verdict: findings

One nit remains: drift note (a) from round 1 is still open. Every other round 1 finding is resolved, and the review found no new defect.

## Round 1 findings

1. **blocking, ISA rows without a test: resolved.** I checked each row the round 1 finding named against a test at HEAD, and the dropped rows against the owner decisions in the plan (`2026-12-05-read-model-retention-plan.md:309-324`):
   - Manual compaction trigger during the index or a rewrite: `a_compaction_between_the_listing_and_the_index_skips_the_tenant_and_drops_nothing` and `a_compaction_triggered_during_a_rewrite_waits_for_the_rewrite_unit` (`store_read_model_trim_tests.rs:177, 213`). They call `CompactionManager::compact()`, not the HTTP route. That is the same code path: `trigger_compaction` (`api.rs:1416-1430`) calls `compact_now()`, which only logs and calls `compact()` (`compaction.rs:1258-1261`). The index-time `FileChanged` path is also pinned at unit level (`storage_model_journal_tests.rs:284`).
   - Trim on the tick after `compact()`, three ticks in a row, `Delay`: `a_tick_trims_the_files_its_sweep_left`, `three_ticks_on_an_active_tenant_complete_the_trim_without_busy_skips` and `the_compaction_ticker_delays_after_a_late_tick` (`:449, 476, 507`). These now run the code `main.rs` runs (`EventStore::compaction_tick` and `compaction_ticker`, `store_read_model_trim.rs:82-99`; `main.rs:336-353`). The restart row is covered by the owner's decision. Its reason holds: `a_restart_does_not_push_the_next_sweep_a_full_interval_away` exists at `compaction.rs:1439`, and the trim runs in that same tick.
   - Runtime promotion through the shared atomic: `a_follower_promoted_through_the_api_trims_from_the_next_tick` (`tests/read_model_trim.rs:616-677`) builds the real router with the `role` the trim reads and POSTs `/internal/promote`. It is gated on `replication`, and CI's `Run integration tests` step passes `--features …,replication,…` (`ci.yml:491`). It ran: 26 passed, listed below.
   - Crash after one of two rewrites, WAL re-flush on boot, compaction merging candidates: `store_read_model_trim_tests.rs:316`, `tests/read_model_trim.rs:691, 732`. The crash test panics inside `on_rename`, which `rewrite_locked` calls just before `fs::rename` (`erasure.rs:273-274`). The unwind skips the temporary's removal at `:281`, which leaves exactly the `.pending` a crash would.
   - Repack through the pass, and rollback refusing: `:383, 411`. The pending state is set up before the pass, not between the index and the rewrite. The commit message states this limit, and the guarded per-file receipt check is the same in both cases.
   - Disk recovery, unindexed `broken_continuity`, snapshot catch-up through `load_all_events` + `ingest_replicated` with a zero-row file, offline erasure plus a recreated model: `tests/read_model_trim.rs:770, 811, 837, 891`.
   - Strict retained query during a pass: `a_strict_retained_query_during_a_rewrite_is_served_as_without_the_pass` (`:519`), plus the owner's "closed by structure" decision. The reason holds: `rg -l "archive_work|ALLSOURCE_ARCHIVE_WORKERS" apps/core/src` lists only web-layer files, `store.rs` (a test-module path only, `store.rs:4092`) and `store_archive_work_tests.rs`. None of the trim's files is in that list.
   - The three restore/hydration list-before-rename rows were dropped by the owner. Their reason holds: the rewrite renames its temporary over the same path (`erasure.rs:274`). A reader that listed before the rename opens the new file at the same name. A reader that opened before the rename keeps the old inode. Both copies restore the same model, which the restore-equality and catch-up tests assert.
2. **should-fix, peak-RSS ceiling ran in no gate: resolved.** `tooling/allsource-inspect/tests/trim_memory_ceiling.rs` has no feature gate. Its one `#[ignore]` is the child half, which the parent test runs through `current_exe() --ignored --exact build_the_ceiling_archive` (`:66-71`). If that filter matched nothing, the archive would be empty and `assert_eq!(report.files_rewritten, FILES - 1)` (`:89`) would fail, so the test cannot pass with nothing run. The new job runs it, and the Quality Gate requires that job (see Sink-to-VERIFY item 5 below). The archive-copy ceilings with the owner's absolute figures remain a hand step that blocks release, as round 1 proposed.
3. **should-fix, `--scratch` overlapping `--storage`: resolved.** `refuse_overlap` (`read_models_check_trim.rs:536-547`) resolves both paths through symlinks, then refuses if either path is inside the other. Both tools call it before any read or write (`:120-122`, `read_models_trim_acceptance.rs:86`). Tests exist for both directions in both tools. Each asserts that the source bytes and listing are unchanged, or that the scratch was not created, so it would fail if the guard were absent and `copy_tree` ran. A scratch path through a missing `..` component makes `resolve` fail (`file_name()` is `None`), so that case is refused, not admitted. I found this by reading the code; I did not run it.
4. **nit, guard parameter type: resolved.** `MutationGuard` (`archive_repack.rs:50-52`) has a private field, and only `archive_mutation_guard` and `try_archive_mutation_guard` (`:54-64`) construct it. `trim_parquet_file` (`storage_trim.rs:89-90`) and `remove_stale_temporaries` (`storage_trim_record.rs:194-195`) take `&MutationGuard`. `MUTATION_GUARD_TESTS` now appears only as a test serializer (`rg -n MUTATION_GUARD_TESTS apps/core/src`), and nothing that would build a `MutationGuard` from it.
5. **nit, cleanup followed symlinks: resolved.** `entry.file_type()` replaces `is_dir`/`is_file` (`storage_trim_record.rs:205-225`). `cleanup_follows_no_symlink_out_of_the_tenant` can fail on both halves. With the old code, the symlinked partition's `.erasure-*.pending` would be removed, and the symlinked record temporary would be unlinked and appear in `cleanup.removed`, which the test asserts is empty.
6. **nit, silent no-op without compaction: resolved.** `main.rs:301-307` warns when `ALLSOURCE_READ_MODEL_TRIM` is set and `compaction_manager()` is `None`.
7. **nit, plan test-file names: resolved.** The plan now names `archive_budget_maintenance_tests.rs`, `erasure_rewrite_locked_tests.rs` and `store_feed_trim_tests.rs` (plan lines 69, 71, 80). `rg` finds none of the old names.
- **Drift note (a), the WRITE sink's own temporary removal: not resolved.** The design's WRITE row (`2026-12-05-read-model-retention-design.md:587`) still does not mention that `write_record_with` removes the temporary it just created when the rename fails (`storage_trim_record.rs:115-117`). No test covers that path (`rg -n "fn rename|rename_fail" storage_trim_record_tests.rs` finds only the fake's `rename` at `:83` and the success-order test at `:94`). It is New finding 1.

## New findings

1. **nit: the design's WRITE row omits a removal the code performs.** `apps/core/src/infrastructure/persistence/storage_trim_record.rs:115-117` runs `let _ = std::fs::remove_file(&temporary)` after a failed rename. The design's WRITE row (`design.md:587`) lists the check as "temporary, fsync, rename, directory fsync" and has no removal. The removal is safe: the path is a fresh `Uuid::new_v4()` name this call created at `:108`. But the method counts a filesystem effect the design does not list as drift. Evidence: the read above, and `rg -n -i -e "own temporary" -e "failed rename" -e drift` over the plan and design returned exit 1. Fix: add "a failed rename removes this call's own temporary" to the WRITE row's Check column, and a `RecordWrite` fake whose `rename` fails, asserting that the temporary is gone and the old record is unchanged. Editing the approved design makes the flow read `drift`. Whether to do it now or record it at Reflect, as round 1 suggested, is the owner's call.

prove-it found no other defect. Attacks tried and dropped are listed under What I ran.

## Sink-to-VERIFY

Call sites from `rg -n -e "write_record\(" -e "trim_parquet_file\(" -e "rewrite_locked\(" -e "remove_stale_temporaries\(" -e "trim_read_models_on_tick\(" -e "compaction_tick\(" -e "trim_read_models\(" -e "run_pass\(" apps/core/src tooling/allsource-inspect/src -g '!*_tests.rs'` at HEAD.

| Sink | Call sites (non-test) | The check | Test |
|---|---|---|---|
| WRITE trim record | `storage_trim_pass.rs:337`, `:414` → `storage_trim_record.rs:95` → `write_record_with` (`:113` temporary, `:114` fsync, `:115` rename, `:119` directory fsync; `:116` removes own temporary on a failed rename, see New finding 1) | `:337` runs after `journal::verdicts` (`:271`) and before the rewrite loop (`:349`). `:414` runs after the loop. Unchanged since round 1 | `the_write_syncs_the_file_then_renames_then_syncs_the_directory`, `a_record_round_trips`, `an_unparseable_or_missing_record_reads_as_absent` (ran: 36-test lib filter). `:116` has no test |
| REWRITE archive file | `storage_trim_pass.rs:450` `trim_parquet_file` → `storage_trim.rs:151` `rewrite_locked` → `erasure.rs:274` rename. `erasure.rs:301` is offline erasure's own path. Entry points: `run_pass` from `store_read_model_trim.rs:38` (`trim_read_models`), reached from `trim_read_models_on_tick` (`:63-74`) ← `compaction_tick` (`:82-90`) ← `main.rs:347`. `read_models_trim_acceptance.rs:96` runs it on a scratch copy only after `refuse_overlap` (`:86`) | `work` is filled only from `Outcome::Trim` (`storage_trim_pass.rs:316-333`). `rewrite` takes `try_archive_mutation_guard()` (`:446`) and passes `&MutationGuard` (`:451`), now enforced by the type (`storage_trim.rs:90`). The per-file checks under the guards and the per-row and `removed == candidate_rows` checks are unchanged since round 1. The leader check reads `role.load()` before each tenant (`store_read_model_trim.rs:68`) | Round 1's list, plus the compaction-after-listing, compaction-during-rewrite, guard-after-listing, crash, repack, re-flush, merge, disk, unindexed-gap, catch-up, erasure, promotion and tick tests above (ran: 26 + 10) |
| REMOVE `.erasure-<uuid>.pending` | `storage_trim_record.rs:221`, called only from `storage_trim_pass.rs:223` | `&MutationGuard` held (`:220-223`, typed), the partition's `try_archive_directory_guard` (`storage_trim_record.rs:211`), `kind.is_dir()` and `inner_kind.is_file()` from `file_type()` (no symlinks followed), and `uuid_between(".erasure-", ".pending")` | `only_exactly_named_temporaries_are_removed`, `a_partition_whose_directory_guard_is_held_keeps_its_temporary`, `cleanup_follows_no_symlink_out_of_the_tenant`, `a_crashed_rewrite_temporary_is_removed_at_tenant_start`, `a_crash_after_one_of_two_rewrites_is_completed_by_the_next_pass` |
| REMOVE `_read_model_trim.json.<uuid>.tmp` | `storage_trim_record.rs:226` (cleanup, from `storage_trim_pass.rs:223`); `:116` (write's own temporary) | Cleanup: `&MutationGuard`, `kind.is_file()` from `file_type()`, exact prefix + UUID + suffix, at tenant start before any record write. `:116`: the path this call just created | `only_exactly_named_temporaries_are_removed`, `cleanup_follows_no_symlink_out_of_the_tenant`. `:116` has none |

The signature changes are the guard type and `pub` → `pub(crate)` on `trim_parquet_file` and `remove_stale_temporaries`. They narrowed each sink's reach and bypassed no check. Moving the tick into `store_read_model_trim.rs` put no call site outside the chain above. `main.rs` now calls only `compaction_tick`.

**CI job (item 5):** `allsource-inspect-quality` (`ci.yml:796-821`) runs `timeout -k 15 285 cargo test --locked --manifest-path tooling/allsource-inspect/Cargo.toml` with no filter, `--ignored` or feature flag, so it runs `tests/trim_memory_ceiling.rs`. It is in `quality-gate.needs` (`ci.yml:1088`). Its `check_job` line (`:1139`) uses the same condition as the job's `if:`. `check_job` fails a required job that was `skipped` or `cancelled` (`:1102-1118`). The filter key `allsource-inspect` (`:212-214`) covers `tooling/allsource-inspect/**` and `apps/core/**`, which matches the `allsource-mcp` precedent. `actionlint .github/workflows/ci.yml` exited 0 with no output.

## What I ran

All cargo runs used `with-build-lock.sh`, `CARGO_TARGET_DIR=/Volumes/Extreme Pro/.bench-claude/retention-target` and `gtimeout -k 15 300`, one at a time. None was killed. The disk had 93 GiB free.

- `cargo test -p allsource-core --features replication --test read_model_trim`: compiled in 2m 27s, `running 26 tests` … `test result: ok. 26 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.57s`. This includes `a_follower_promoted_through_the_api_trims_from_the_next_tick` and the 7 tests a5fd5aa6 and 5559a490 added.
- `cargo test -p allsource-core --lib -- store_read_model_trim storage_trim archive_repack`: `36 passed; 1928 filtered out`. This includes `cleanup_follows_no_symlink_out_of_the_tenant` and the archive_repack tests after the `MutationGuard` change. The `store_read_model_trim` filter matched nothing, because the module path is `store::read_model_trim`, so I ran the next command.
- `cargo test -p allsource-core --lib -- read_model_trim::tests`: `running 10 tests` … `10 passed; 0 failed; 1954 filtered out`. These are all the `store_read_model_trim_tests.rs` tests.
- `cargo test --locked --manifest-path tooling/allsource-inspect/Cargo.toml`: unit tests `31 passed; 0 failed; 2 ignored` (the two archive-copy tests). `tests/trim_memory_ceiling.rs` printed the child run `build_the_ceiling_archive ... ok` and then `the_trim_pass_holds_less_than_half_the_archive_text ... ok`, `1 passed; 0 failed; 1 ignored`.
- `actionlint .github/workflows/ci.yml`: exit 0, no output.
- `git ls-remote origin refs/heads/feat/skill-storage-measurement` → `d01f2136…`, equal to HEAD.
- Code reads: the full diff `5e9987ec..d01f2136` for `main.rs`, `store_read_model_trim.rs`, `archive_repack.rs`, `storage_trim.rs`, `storage_trim_record.rs`, `ci.yml`, `read_models_check_trim.rs` and `read_models_trim_acceptance.rs`; all of `store_read_model_trim_tests.rs`, `trim_memory_ceiling.rs`, and `tests/read_model_trim.rs:612-945`; `storage_trim_pass.rs:205-494`; `erasure.rs:255-284`; `storage_trim_record.rs:93-120`; `api.rs:1416-1430`; `compaction.rs:603, 1258`; `ci.yml:150-215, 440-495, 760-821, 1085-1145`; the test diffs of 33e32620 and d01f2136.

**Spot-check of "seen red" claims (item 4).** I read each assertion against the code it guards. I did not mutate the tree.
- `a_compaction_triggered_during_a_rewrite_waits_for_the_rewrite_unit`: `on_rename`'s guard tuple drops inside `rewrite_locked`'s closure (`erasure.rs:273-278`) while `rewrite` still holds the mutation guard (`storage_trim_pass.rs:446-465`). So `released` is set before the compaction can take the guard, and `waited == false` can come only from a compaction that ran inside the unit. Limit: the compaction thread gets 200 ms to reach its lock. On a slow runner it could start after the release and pass with a broken guard. It can pass when it should fail, but it cannot fail when the code is correct.
- `a_guard_taken_after_the_listing_skips_the_rewrite_busy_and_the_next_pass_completes`: the holder takes `archive_mutation_guard` in the listing guard's drop. `rewrite`'s `try_archive_mutation_guard()` at `storage_trim_pass.rs:446` is the only thing that reports `busy` and returns `Left`. With that check bypassed, the file would be rewritten and `archived == [1,2,3,4]` would fail. Consistent with the commit message.
- `the_trim_pass_holds_less_than_half_the_archive_text`: the bound is 4,096,000 B. The commit message reports a broken-index peak of 10,807,566 B. The measurement is `GLOBAL.max_allocated() - before` under `cap::Cap<MiMalloc>`. The child process builds the archive, so the build's allocations do not count.
- `a_follower_promoted_through_the_api_trims_from_the_next_tick`: it passes `role.clone()` to the router. `AtomicNodeRole::clone` must share the atomic for the second tick to see `Leader`. The commit message says a non-shared copy turned it red. I took this as testimony and did not read `AtomicNodeRole`'s `Clone`.

**prove-it** (`/prove-it 5e9987ec..d01f2136`, scoped to the retention paths) · 6 lenses, inline · size: inline · router: none

Verdict: 🟡 MERGE AFTER CHECK, 1 thing nobody tested:
  1. The new CI job has never run on GitHub, so whether a cold compile of `allsource-core` (`embedded`) plus `allsource-inspect` fits the 285 s step cap is unmeasured. Here the run was warm (2.96 s).

Standing facts: `main` has no branch protection, so a red run does not block a merge, and no hook is committed.

Claims: "refuse an overlapping scratch" HOLDS. "tests cover the named ISA rows" HOLDS. "the tick's code runs under test" HOLDS. "the trim's memory is gated in CI" HOLDS structurally; its runtime is the hand-check. "MutationGuard proves the lock" HOLDS. "file_type does not follow symlinks" HOLDS. "warn when compaction is off" HOLDS. 72f2a753's "key order is build-specific" is UNVERIFIABLE HERE: I did not run `--features enterprise,analytics`. Unclaimed hunks: none. The `archive_ratios.rs` 2-line hunk belongs to the zstd flow and is out of scope.

Probes over the diff:
- G5 (`#[allow` / `#[ignore`): one `#[ignore]`, the child half, run by its parent. That shape is sanctioned.
- G7 (`let _ =`): two hits, both in tests (`wait.recv()`, `sent.send`).
- P8 (env var): `ALLSOURCE_READ_MODEL_TRIM` moved within `main.rs` and was not new.
- R2 (tracker ids): none.
- G1: `ci.yml` has additions only, so nothing loosened.
- G2: the per-function `#[cfg(feature = "replication")]` is covered by `ci.yml:491`.
- R3: I read every added comment and found none that narrates the fix.

Considered and dropped:
- `the_compaction_ticker_delays_after_a_late_tick` asserts the configured `MissedTickBehavior`, not an observed delay. Dropped: removing `Delay` turns it red (tokio's default is `Burst`), which is what the row asks for.
- The new job runs no clippy or fmt for `allsource-inspect`, unlike `allsource-mcp-quality`. Dropped: outside the round 1 finding and this flow's claims.
- The `dtolnay/rust-toolchain@nightly` action does not override the pinned toolchain: `cargo` runs from the repo root, where `rust-toolchain.toml` applies, as in the other jobs.

Hand-check (outstanding):
```
1. ci-inspect · the first allsource-inspect-quality run passes within its caps
   why    the job has never run; local build was warm
   run    gh run list --workflow ci.yml --branch feat/skill-storage-measurement --limit 1
   then   open the run, job "allsource-inspect Quality Gates"
   read   GitHub Actions log for steps "Compile tests" and "Run tests"
   pass   "Run tests" prints "the_trim_pass_holds_less_than_half_the_archive_text ... ok" and neither step hits timeout (exit 124)
   caveat the first run on a cold rust-cache is the slowest; a timeout there is a cache miss before it is a code fault
```

SELF-AUDIT · the sink, guard, CI and `refuse_overlap` citations re-read at HEAD with one `rg -n` pass before writing; one corrected (`.pending` removal is at `storage_trim_record.rs:221`, not `:219`) · 0 findings dropped · "only", "none" and "never" bounded to the `rg` commands quoted beside them.

## What I did not check

- Mutation testing: I did not edit the worktree to make any test go red. Item 4 rests on reading assertions against the code and on the commit messages' red-first testimony.
- `cargo clippy -p allsource-core --all-targets -D warnings`, the full `cargo test -p allsource-core`, and the production feature set (`--features enterprise,analytics`) that 72f2a753 reports. 72f2a753's serde key-order claim and its "nothing hashes serialized JSON" audit are testimony.
- The archive copy (`lh-store`): I did not run the ignored ceiling tests, `--check-trim` or `--trim-acceptance` against it.
- A cold compile of the new CI job, and any GitHub run of it (the hand-check above).
- `AtomicNodeRole`'s `Clone` implementation, which the promotion test depends on.
- Linux behaviour (`file_type` on other filesystems, `flock`, mimalloc stats); everything ran on macOS.
- `security-review`: the follow-ups add no external input. The scratch guard narrows a local CLI.
- The zstd and payload-text commits on the branch (`0a71dda8`, `4e873672`, and the `archive_ratios.rs` hunk).
