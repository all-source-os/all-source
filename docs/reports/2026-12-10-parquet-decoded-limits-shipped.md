# Parquet archive decoded limits: what shipped

Date: 2026-12-10. Epic: t-37f407. PR: https://github.com/all-source-os/all-source/pull/465, merged as `1475717f`
on 2026-12-09 at 21:10 UTC from `9af0b3d6`. Design: [r10](../plans/2026-12-05-parquet-zstd-design.md). Plan:
[plan](../plans/2026-12-05-parquet-zstd-plan.md).

## Shipped

Every archive file Core writes through a splitting output, and every file erasure changes, declares at most 256 MiB
(`MAX_DECODED_BYTES_PER_FILE`), the limit erasure and the read-model trim both enforce. An operator can therefore
erase from, and the trim can rewrite, any file Core produces from now on; before, the trim refused files over
128 MiB declared and Core's writers bounded only on-disk size.

Evidence:

- CI run [48406070578](https://github.com/all-source-os/all-source/actions/runs/48406070578) on `1475717f`:
  Rust Quality Gates (clippy, enterprise and community unit tests, integration tests, release build, docs),
  allsource-inspect Quality Gates, Version Consistency and Tenant Isolation all `success`.
- Tests added: three declared-split tests in `archive_output_tests.rs` (`:285`, `:316`, `:339`), the trim default and
  the 128–256 MiB trim rewrite in `storage_trim_tests.rs`, two erasure tests in `local_erasure_tests.rs`
  (`erasure_whose_output_declares_over_the_decoded_limit_is_refused` and the untouched-file test, which also fails
  against a build without the removed-or-redacted gate), and two inspect tests.
- dhat peak of the trim on a file declaring 250–256 MiB: 334,489,840 bytes in 3.57 s (design estimate: about
  768 MiB).
- Production check on a read-only copy taken 2026-12-09
  ([data](data/2026-12-09-archive-decoded-limits-production.json)): 104 files, 856,169 rows, all Snappy, none over
  128 MiB declared, largest 92,181,689 bytes; Core's trim pass peaked at 174,309,376 bytes RSS with nothing refused.

## Graph

Fifteen stories under the epic. US-001 to US-009 were cut for the ZSTD design approved on 2026-12-05. US-002's
calibration stopped the flow that evening: one production file declared 149,338,384 bytes, over erasure's then
128 MiB limit. Revisions r5 to r7 designed a repair. `ad730b33` then raised erasure's limit to 256 MiB, the owner
re-scoped the design (r8 to r10), and US-002 to US-009 were archived as superseded on 2026-12-09. US-010 to US-015
were cut from r10 after its approval (17:02 UTC) and built in one commit, `7a54a5e7`. US-015 needed a fresh
production copy, which the owner authorised.

Missed edges: none inside r10's stories. Three pieces of work landed on the PR without a story, each red on `main`
after the v0.31.0 release and caught by CI: the stale `tooling/allsource-inspect/Cargo.lock`, the `allsource 0.30.0`
requirements in allsource-mcp, geo and chronis, and an unused `is_reserved` import in builds without `embedded`.

## Gates

| Gate | What it caught |
|---|---|
| Design reviews r7a–r10, each non-nit finding re-checked by a skeptic | r8: refusing non-splitting outputs would stall a cold-tier drain's retention every pass. r9: checking every erasure output would abort an apply on a file it was not erasing. r7: S3 cold-tier keys collide within one second (tracked as t-e53698) |
| A precondition assertion in the untouched-file fixture | the first fixture could not exercise the gate: a batch's Arrow memory exceeded the file's declared size, and statistics are not counted in `total_byte_size`. Reworked with a dictionary-fallback fixture |
| Mutation check of that test | it fails against a build without the removed-or-redacted gate |
| CI `cargo test --locked` on allsource-inspect, Version Consistency, the allsource-mcp gate, the chronis benchmark, clippy without `embedded` | the inherited release breakage listed under Graph |
| inspect's ignored ceiling test on the production copy | it failed its `rows_removed > 0` assertion: production is already trimmed. `REWRITE_PEAK_RSS` re-derivation waived by the owner |

Gates that could not fail on this flow: the dhat peak test is `#[ignore]`, compiled only with `dhat-heap`, and runs
in no CI job, so the 334 MB figure is a one-off measurement, not a guard. Acceptance 2 is operator evidence and runs
nowhere automatically.

## Drift

Checked by hand against `1475717f`: the four splitting `ArchiveOutput::new` callers pass the constant
(`storage.rs:682`, `:818`, `:1827`, `archive_repack.rs:189`) and the cold-tier write passes `u64::MAX`
(`storage.rs:716`); erasure takes the limit as a parameter and checks its output only when rows were removed or
redacted (`erasure.rs:432-494`), its two callers pass the constant (`erasure_inventory.rs:316`,
`erasure_maintenance.rs:232`); `TrimLimits::default()` uses it (`storage_trim.rs:72`). No sink outside the design's
Semantic ISA table.

- **r10 item 7 understated when small-part churn starts.** It assumed a part declaring the full 256 MiB and put the
  threshold at an on-disk ÷ declared ratio of 0.039. Halving by row count produces parts down to about half the
  limit, so with uniform rows a part can fall under compaction's 10 MiB small-file threshold below a ratio of about
  0.078. Production's lowest is 0.1105, so nothing churns today. Item 7 is corrected in the design in this change.
- **r10 Acceptance 2** asked for the 149,338,384-byte snapshot to be reported reachable and `REWRITE_PEAK_RSS` to be
  re-derived. The snapshot was gone from the 2026-12-09 archive, and production was already trimmed; by owner
  decision (2026-12-09) reachability was met on that day's data and the re-derivation waived. Recorded in the plan.
- **r10 item 6** named the repair of files declaring over 256 MiB at 32 MiB or less on disk as admitting repack
  sources by declared size. Designing it showed repack's small parts are re-merged by compaction, which decodes a
  group bounded only on disk, so the repair also needs compaction groups bounded by declared size: see the next
  section.
- The plan's story and trophy checkboxes were left unticked when the stories closed; ticked in this change.

## Next

- t-e53698, S3 cold-tier key collision: fixed in this change (the key carries a digest of the drained event ids).
- t-b0f34d, repair of files declaring over 256 MiB at 32 MiB or less on disk:
  [design r1](../plans/2026-12-10-archive-declared-size-repair-design.md), parked by owner decision after reviews
  r1a and r1b. Repack keeps the original under a name erasure still scans and refuses, so the repair does not unblock
  erasure; a next revision starts from how erasure treats repair backups. No production file needs it; the task stays
  open with `archive-ratios` reporting a file over 256 MiB as its trigger.
