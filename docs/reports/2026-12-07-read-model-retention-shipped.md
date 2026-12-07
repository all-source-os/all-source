# Read-model commit retention: what shipped

Date: 2026-12-07. Epic: t-fc6d4d. PR: https://github.com/all-source-os/all-source/pull/455 (one commit,
`71bea25c`, on `main` `898c7834`, merged 2026-12-07).

## Shipped

Core trims each read model's archived commits below its newest reset, so the history no restore reads stops
costing disk, hydration and strict-read budget. The pass runs on the compaction tick, only with
`ALLSOURCE_READ_MODEL_TRIM=1`, only on the leader, never with a cold tier. Restore folds from the newest reset.
Certified history refuses read-model entities.

Evidence, on a copy of Longhand's archive (`docs/reports/2026-12-06-read-model-retention-trim.html`):

- 19,860 archived commit rows removed (19,859 commits, one archived twice) from 8 files, 0 refused.
- Every model restores through `EventStore::restore_read_model_entity` with the same revision and
  rows-and-versions digest before and after.
- `bytes_before_last_reset` 329,801,446 → 0; two models that restored only under production's raised strict
  budget restore under the library defaults after the trim.
- Peak resident memory under the server allocator: 208.9 MB after the index, 222.9 MB for the pass (owner's
  ceilings 261,140,480 and 278,609,920 B).

Not yet shown: the trim on a running Core. The flag is off by default; Acceptance 4 (refusals stay at zero,
resident events fall after a restart) is the owner's check after merge.

## Graph

17 beads, all done. The 13 stories (US-001 to US-013) were in the plan from the start. Four came from the round-1
code review:

| Bead | Why it was added |
|---|---|
| R-1 | `--scratch` overlapping `--storage` was accepted (a bug) |
| R-2, R-3 | design ISA rows with no test: the plan tied stories to ISA rows, not each row to a test bead |
| R-4 | review should-fix items and nits |

R-2 and R-3 are the missed edge: a plan that lists the ISA matrix should cut one test bead per row, or name the
story test that covers it.

Work done in Ship with no bead: moving the Parquet ZSTD flow's files to their own PR (owner decision), `cargo fmt`
over the change, a rustdoc link, test isolation for the archive mutation guard (23 tests), and drift fixes A and B
below. The resident-set change was split out at design round 3 as t-65180b.

## Gates

| Gate | What it caught |
|---|---|
| `cargo clippy -p allsource-core --all-targets` (Build) | lint findings in new code; a private type in a public signature |
| `--features enterprise,analytics` | a test comparing JSON key order, which `serde_json/preserve_order` changes |
| `--features replication` | `/internal/promote` exists only with that feature; the promotion test was gated on it |
| Captured failing runs | 35, committed under `docs/reports/data/2026-12-06-read-model-retention-red-runs/` |
| Code review round 1 | 1 blocking, 2 should-fix, 4 nits → R-1 to R-4; round 2 clean but one nit |
| CI, first run in Ship (47709403868) | `cargo fmt --check` failed on this change's files |
| CI (47719022019) | `cargo doc -D warnings`: a public module doc linking a private function |
| Local `clippy --all-features` (replicating CI) | the promotion test held a std `MutexGuard` across an await; one `semicolon_if_nothing_returned` |
| CI (47724817824), full parallel lib suite | trim lib tests skipped their rewrite when another lib test held the archive mutation guard |
| `--test-threads=1` lib run | the 23 tests that took the guard without the tests' serial lock |
| Reflect drift check | drift A and B (below), fixed in #455; 12 lower items |

Three gaps behind those catches. The epic's gate list had no `cargo fmt`, no `cargo doc` and no
`--all-features` clippy, all of which CI runs. Build ran lib tests through name filters (`--lib trim`), so the
trim tests never shared a process with compaction and repack tests until CI ran the whole suite. CI never ran on
the branch until Ship, because the PR conflicted with `main` and GitHub runs no `pull_request` workflow on a
conflicted PR.

Two failures were not this change's: `main`'s fastembed 7.8.0 bump left the Prime MCP clippy and the recall-bench
build red (#455 fixed the first; `main` `46558194` now carries both fixes), and `resident_bytes_accuracy` failed
once on CI run 47731418933 and passed on its re-run with identical code.

Gates that never failed here: `allsource-inspect-quality` passed its first run, and can fail (its memory ceiling
failed against a deliberate break, `retention-mutation-R-4-ceiling.txt`). The tenant-isolation gate never failed;
whether it can fail on per-tenant storage maintenance, as opposed to per-tenant projection compute, was not
checked.

## Drift

A read-only check compared the design with the shipped code: three readers by surface, each claim re-derived by
an independent checker. 19 claims confirmed, 14 distinct.

Fixed in #455, each with a test seen failing first:

- **A.** Restore took its seed from the journal's first row, so a journal with a second commit at the newest
  reset's version and a lower id (`duplicate_version`) refused to restore where a fold from 0 succeeds. Restore
  now starts at the newest reset row in journal order.
- **B.** The trim's listing budget had its own 240 s from the listing's start, so a tenant listed late could run
  the pass past its deadline. The listing now times out at the pass deadline.

The design was updated in this change for: restore's start row (step 1); `maintenance_listing()` timing out at the
pass deadline; `maintenance_file()`'s `max_file_bytes` and the `index_size` reason; `rewrite_locked`'s
`RewriteOptions { expected, keep_mode }`; `trim_parquet_file`'s `MutationGuard`, request, limits and `on_rename`
parameters; two side-effect rows (log lines, and a brief `storage.read()` plus a process-local mutex). The approved
design's sha256 (`f1369fab…`) no longer matches the file.

Recorded, not edited into the design, by the owner's decision: on a failed rename, `write_record_with` removes
its own temporary; the design's WRITE row does not say so.

Named deviation, recorded in the plan: the metrics carry an `allsource_` prefix.

The remaining items became follow-up tasks (below): the deadline-skip count and cursor, the refusal counter's
rule, `complete` on a refused entity, journal deduplication by id, receipt reads before size and link limits, an
over-size kept batch with only a log line, and legacy flat files under a root without `default/`.

## Next

Epic t-b957e1, "Read-model retention follow-ups":

| Task | Subject |
|---|---|
| t-45063a | count a mid-pass deadline skip and move the cursor past it |
| t-a6ede7 | refusal counter rule (digest OR max change) |
| t-9cd96a | a refused entity with candidates is written `complete: true` |
| t-bb7c25 | deduplicate the journal by id |
| t-88ed94 | read repack receipts before size and hard-link limits |
| t-c31799 | an over-size kept batch leaves only a log line |
| t-02452a | legacy flat files under a root without `default/` |
| t-76d81d | investigate the `resident_bytes_accuracy` flake on Linux |
| t-d3a609 | `allsource-inspect`: fmt and clippy gates, `main`'s 7 clippy findings |
| t-a60cb0 | Performance Benchmarks: chronis native dependency fingerprints |

Also open: t-65180b (read-model commits out of the resident set), Acceptance 4 (the owner, after merge), and the
Parquet ZSTD flow on its own PR.
