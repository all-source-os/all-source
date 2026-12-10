# Parquet archive decoded limits: design

Date: 2026-12-05, revised 2026-12-09 (r10, with the r10 reviews' should-level fixes). Brief: [2026-12-05-parquet-zstd-brief.md](2026-12-05-parquet-zstd-brief.md).
Review history: rounds r1–r4 and a clean review approved the ZSTD design (sha256 96c574bb…). Revision r5 recorded
the production calibration (reviews r5a, r5b). Revisions r6 and r7 designed a repair of the one production file over
erasure's then 128 MiB limit (reviews r6a, r6b, r7a, r7b). After `ad730b33` raised erasure's limit to 256 MiB, the
owner re-scoped the design (r8, reviews r8a, r8b; r9, review r9) to keeping every file Core writes within the limits
its own rewriters enforce. Revision r10 resolves the r9 findings: erasure checks its output only when it changed the
file, the trim's output check is dropped, the peak-memory test and its command are exact, and files over the limit on
other deployments have a stated owner. Line references are to `main` at 8769c699.

## Decision

One per-file decoded limit, 256 MiB, measured as the footer's summed row-group `total_byte_size`. Every store file
Core publishes through a splitting writer, and every file erasure changes, declares at most that; a file the trim
rewrites is a row subset of one within the limit (item 5). The read-model trim
adopts erasure's limit. No file in the calibrated production archive needs repair; a file over the limit anywhere else
is reported by erasure and the trim and found by `allsource-inspect archive-ratios`. Archive files stay Snappy; ZSTD
waits for a later design (Deferred).

## Context

- **Erasure** refuses a file whose footer's summed `total_byte_size` exceeds `MAX_DECODED_BYTES`, a `usize` of
  256 MiB since `ad730b33` (`erasure.rs:47`, compared at `:447`), and a 64-row batch whose Arrow memory exceeds it
  (`:470`). `erase_parquet_file` (`erasure.rs:391`) runs `rewrite` (`:294`), whose transform is `scan_parquet`
  (`:425-426`, defined at `:430-435` with no limit parameter). `scan_parquet` closes its writer at `:495` without
  checking the output, and redaction replaces payloads with operator-supplied content (`erasure_redaction.rs:86`), so
  an erased file can declare more than its source. `rewrite_locked` runs the transform on every visited file
  (`:263`), returns without renaming when nothing was removed or redacted (`:265-267`), renames otherwise (`:277`),
  and removes the temporary on any error (`:283-284`). Erasure runs offline with Core stopped. Its end-to-end tests
  are in `apps/core/tests/local_erasure_tests.rs`.
- **Read-model trim** (online, in the maintenance pass) returns `Unreachable::OnDisk` above 64 MiB on disk and
  `Unreachable::Decoded` above `TrimLimits::default().max_decoded_bytes`, 128 MiB, by footer (`storage_trim.rs:67-75`,
  `:126-131`). `TrimLimits`' doc says its limits are "`erasure`'s by default" (`storage_trim.rs:60`); the decoded one
  no longer is. Its rewrite runs inside erasure's `rewrite_locked` (`storage_trim.rs:157-167`), reads 64-row batches
  (`:269`), refuses a batch whose Arrow memory exceeds the limit (`:274`), and writes a filtered copy of each batch
  (`:314-316`), so it holds a batch and its copy at once.
- **`allsource-inspect`** carries copies: `archive_ratios.rs:18` (`MAX_DECODED_BYTES_PER_FILE`, 128 MiB, added on this
  branch) and `read_models_check_trim.rs:40-42` (`REWRITE_MAX_DECODED_BYTES`, 128 MiB, documented as erasure's). Its
  `--check-trim` rewrites a scratch copy with its own `rewrite_without` (`read_models_check_trim.rs:278`, `:481`), not
  Core's trim, and an ignored test asserts that pass's peak against `REWRITE_PEAK_RSS`
  (`read_models_check_trim_tests.rs:346`, `:396`), measured while the production snapshot was unreachable.
- **Other 128 MiB figures are different quantities** and do not change: `archive_budget.rs:40` bounds the text one
  archive read decodes; `erasure_backup.rs:20` bounds a decompressed gzip backup.
- **Calibration** (2026-12-05, read-only copy of the production archive, all Snappy;
  [footer summary](../reports/data/2026-12-05-parquet-zstd-archive-ratios.json),
  [decoded text](../reports/data/2026-12-05-archive-decoded-limits.json)): 126 files, 874,294 rows. The largest file
  declares 149,338,384 bytes (142.4 MiB) and is 29,568,604 bytes on disk, a compaction snapshot. No file declares more
  than 256 MiB; that one declares more than 128 MiB, so the trim cannot reach it today. Among files of at least 1 MiB
  decoded, on-disk ÷ declared is 0.1105 at the lowest.
- **How a file can exceed 256 MiB:** `ArchiveOutput::stage_batch` writes a part, checks only its on-disk size against
  `max_bytes`, and halves the batch by row count until it fits (`archive_output.rs:101-118`). Production callers pass
  32 MiB on disk (`archive_budget.rs:31`; repack passes its own `max_bytes`, defaulting to the same). At 0.1105 a
  32 MiB part declares about 290 MiB.
- **`ArchiveOutput::new` callers** (`archive_output.rs:37-43`): splitting, in production: the flush
  (`storage.rs:677`), compaction snapshots (`write_atomic_parquet_parts`, `storage.rs:811`), the flat-to-tenant
  migration (`storage.rs:1819`) and repack (`archive_repack.rs:189`). Non-splitting: `write_record_batch_atomic`
  (`storage.rs:704`, `new` at `:710`) behind `write_atomic_parquet`. Its production caller is the S3 cold tier
  (`compaction.rs:240`, `:280`), which encodes each drain into a scratch directory under `std::env::temp_dir()`
  (`cold_tier_s3.rs:134-136`, `:196-198`), uploads it as the archive object (`:208-210`) and deletes the local encode
  (`:215`). The object is retained, has no declared-size bound, and is outside erasure's reach today; `LocalFsArchive`
  (`cold_tier.rs:144`) is constructed only in tests. Tests: `archive_output_tests.rs:147, 199, 241, 274, 304, 331, 463`.
- **Retention drains** archive before the snapshot write and the input deletes (`compaction.rs:1091` before `:1151`).
  A drain from one compaction group, bounded at 32 MiB on disk (`compaction.rs:211`), can declare about 290 MiB.

## Design

1. **One constant.** `pub const MAX_DECODED_BYTES_PER_FILE: u64 = 256 * 1024 * 1024` in `archive_budget.rs`, beside
   the read limits. Every sum of `total_byte_size()` (an `i64`) converts each term with `u64::try_from`, a failure being
   the refusal, as `erasure.rs:442-445` does.
   - Erasure replaces `MAX_DECODED_BYTES` with a `max_decoded_bytes: u64` parameter (item 4), compared at `:447`
     without a cast; `:470` compares `u64::try_from(batch.get_array_memory_size())` against it. The doc at
     `erasure.rs:44-46` becomes one line stating what the limit bounds.
   - `TrimLimits::default().max_decoded_bytes` becomes the constant (128 → 256 MiB).
   - `allsource-inspect` reads the constant and `TrimLimits::default()` through `allsource_core` in place of
     `MAX_DECODED_BYTES_PER_FILE`, `REWRITE_MAX_DECODED_BYTES` and `REWRITE_MAX_FILE_BYTES`, so
     `archive-ratios --decoded-limit-bytes` defaults to 256 MiB and `--check-trim`'s reachability gate
     (`read_models_check_trim.rs:426-429`) uses the trim's limits; its scratch rewrite stays its own.
2. **Splitting outputs split on declared size.** `ArchiveOutput::new` gains a `max_decoded_bytes: u64` parameter after
   `max_bytes`. After `writer.close()` (`archive_output.rs:103`), `stage_batch` sums `total_byte_size` over the
   returned metadata's row groups. When the output splits, a part over `max_decoded_bytes` is treated as one over
   `max_bytes`: halved by row count, or, for a single row, an error naming the decoded limit. Each part's figure comes
   from that part's own pages, so halving converges. The four splitting production callers pass
   `MAX_DECODED_BYTES_PER_FILE`; tests pass small values or `u64::MAX`. No new file read.
3. **Non-splitting outputs are not checked.** `write_record_batch_atomic` passes `u64::MAX`, and a non-splitting
   output ignores the decoded figure. Its production writes are S3 cold-tier objects (the local encode is deleted after
   upload), which erasure and the trim never scan and no Core path restores; a decoded refusal there would fail a fully
   expired group's drain on every pass with the same input, stalling its retention. The objects stay unbounded by
   declared size and are the cold-tier operator's, as today; splitting a drain into part-suffixed keys is Deferred.
4. **Erasure checks what it changes.** `scan_parquet` gains `max_decoded_bytes: u64`, used for its input checks and
   the output check below. It is threaded from `erase_parquet_file` through `rewrite`; the inventory's inspect call
   (`erasure_inventory.rs:314`, no output) and `erase_parquet_file`'s caller in the apply loop
   (`erasure_maintenance.rs:227`) pass `MAX_DECODED_BYTES_PER_FILE`. After `writer.close()`,
   `scan_parquet` keeps the returned metadata and, when the report shows any row removed or redacted, refuses an
   output whose summed `total_byte_size` exceeds `max_decoded_bytes`, with "erased archive exceeds decoded byte limit".
   An untouched file is never refused for its re-encode: `rewrite_locked` discards it without renaming (`:265-267`).
   The refusal comes before the rename, so `rewrite_locked` removes the temporary and leaves the source untouched.
   The preview (`erasure_maintenance.rs:144`, inspect with no output) cannot see this refusal, and the apply loop
   stops at it with earlier files already rewritten (`erasure_maintenance.rs:223-236`), as it does for any per-file
   error today; the report names the refused file.
5. **The trim does not check its output.** It writes a row subset of a file that passed its input checks, with the
   source's codec; its declared size can differ from the subset's share of the source only through the writer's
   choice of encodings. A check here could not be tested without forcing that choice, and a deterministic refusal would
   repeat every pass (`storage_trim_pass.rs:506-518`). A trimmed file that did declare over the limit would be
   refused by the next trim and by erasure, the outcome item 6 describes.
6. **Files over the limit.** No file in the calibrated production archive declares more than 256 MiB. A file over it
   on another deployment, or one written before this change, is not repaired: erasure refuses it with "archive
   exceeds decoded byte limit", the trim records it `Unreachable::Decoded`, and `allsource-inspect archive-ratios`
   lists it. No tool repairs a file declaring over 256 MiB at 32 MiB or less on disk: repack refuses sources at or
   under 32 MiB (`archive_repack.rs:162-165`) and its read budget refuses over 128 MiB of text. Such a file blocks that
   tenant's erasure until the follow-up tracked as "Repair archive files declaring over 256 MiB decoded at 32 MiB or
   less on disk" lands; its trigger is `archive-ratios` reporting any file over the limit on a deployment.
7. **Small parts.** Halving is by row count, so a batch with skewed row sizes can split into a part far below the
   limit, and a part under 10 MiB on disk is re-selected by compaction (`compaction.rs:210`, `:870`) and merged again.
   Today's on-disk split has the same property. Halving leaves parts down to about half the limit, so with uniform
   rows a part falls under 10 MiB below an on-disk ÷ declared ratio of about 10/128 ≈ 0.078; the calibrated
   archive's lowest is 0.1105. Deferred.

## Deferred

- ZSTD (codec, decoded admission term, calibrated `decoded_ratio` = 15, explicit parquet features, writer scan). ZSTD
  lowers on-disk ÷ declared, which brings item 7's small-part churn into reach; it needs compaction's 10 MiB rule to
  become decoded-aware first. The calibration data stays committed for it.
- Splitting by cumulative declared bytes instead of row count, which would bound each part from below.
- A decoded bound on compaction groups. `compact_group` decodes a whole group bounded at 32 MiB on disk, about
  290 MiB declared at 0.1105; this design leaves that memory profile as it is.
- Splitting a cold-tier drain into part-suffixed S3 keys, which would bound cold-tier objects by declared size.
- S3 cold-tier keys collide for two drains of one tenant within one second (`cold_tier_s3.rs:85-89`,
  `compaction.rs:1338`); pre-existing, tracked as a separate bug.

## Alternatives

- Keep a 128 MiB per-file limit and repair the production file (r6, r7): needs verify-before-publish, deletion of the
  original and a crash-recovery table, for a file erasure now accepts.
- Refuse non-splitting outputs over the limit (r8): stalls a cold-tier drain's retention permanently.
- Check every erasure output, changed or not (r9): an apply would abort on a file it was not erasing.
- Split on payload and metadata text as well as the footer: no admission check reads text.
- Leave the trim at 128 MiB: the production snapshot stays unreachable to read-model retention, and the trim's doc
  stays wrong.

## Security and privacy

No new data, destination or reader. The trim can reach files declaring between 128 and 256 MiB that are at most
64 MiB on disk, including the production snapshot, under the same mutation and directory guards; it removes only rows
its floors already select. Erasure refuses an erasure whose redactions would take a file over the limit, instead of
publishing a file it could not erase again; the refusal is reported and the source keeps the data until the operator
acts.

## Semantic ISA

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Splitting outputs split on declared size as well as on-disk size | Core volume | yes | tenants with highly compressible events: more, smaller files |
| Erasure refuses a changed output declaring over 256 MiB | offline erasure run | yes, source untouched | a tenant whose redactions inflate a file past the limit: that erasure fails and is reported |
| Trim rewrites files declaring up to 256 MiB | Core memory and the 240 s pass, online | yes, as today's trim | tenants holding such files; transient peak is at most the writer's buffered row group plus a 64-row batch and its filtered copy, each admitted up to 256 MiB, so about 768 MiB worst case against about 384 MiB at 128 MiB; Acceptance 1 measures it and the elapsed time |

| Sink | Cleared by | Check |
|---|---|---|
| publish a splitting archive part | `VERIFY(decoded_limit)` | the part's summed row-group `total_byte_size` ≤ `max_decoded_bytes`, else split or fail |
| rename an erasure output over its source | `VERIFY(erasure_output)` | rows were removed or redacted, and the closed output's summed `total_byte_size` ≤ `max_decoded_bytes` |
| read a file in the trim | `VERIFY(trim_decoded)` | on disk ≤ 64 MiB, footer ≤ `MAX_DECODED_BYTES_PER_FILE`, each 64-row batch's Arrow memory ≤ it |

## Testing

Each new test references the constant or a new parameter, so before the change it fails to compile; the behavioural
failure each one would show against today's logic is noted.

- **Unit, `archive_output_tests.rs`:** a splitting output with `max_decoded_bytes` small and `max_bytes` large splits a
  batch whose footer exceeds the decoded limit, and every published part's summed `total_byte_size` is within it
  (today: one part, over it). A single row over the decoded limit fails with the decoded-limit error. A non-splitting
  output with a small `max_decoded_bytes` publishes the batch whole. The existing tests pass `u64::MAX`.
- **Unit:** `TrimLimits::default().max_decoded_bytes == MAX_DECODED_BYTES_PER_FILE` (today: 128 against 256 MiB).
- **Erasure, `apps/core/tests/local_erasure_tests.rs`:** through `erase_parquet_file` with a small `max_decoded_bytes`,
  a redaction whose output exceeds it is refused, no temporary remains and the source's bytes are unchanged (today: the
  larger output is renamed over the source).
- **Trim, `storage_trim_tests.rs`:** a file built as `local_erasure_tests.rs:296-298` builds one
  (`write_atomic_parquet`, Snappy, repetitive 1 MiB payloads so it compresses well under 32 MiB on disk), declaring
  between 128 and 256 MiB, with model commits below a floor, is rewritten by `trim_parquet_file` with default limits
  (today: `Unreachable::Decoded`); the fixture asserts its declared and on-disk sizes before trimming. It runs in the
  normal suite, as the erasure fixture does.
- **`allsource-inspect`:** in `archive_ratios_tests.rs`, `archive-ratios` with default options counts a file over
  256 MiB and not one between 128 and 256 MiB (today: counts both); in `read_models_check_trim_tests.rs`,
  `--check-trim` reports a 128–256 MiB file reachable (today: rejected at `read_models_check_trim.rs:429`).

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| Declared-size split in `ArchiveOutput` | rock | — |
| Erasure output check | rock | — (the preview cannot predict it; stated in item 4) |
| One constant, trim and inspect adoption | rock | — |
| Trim memory on a 256 MiB-declared file, online | sand | Acceptance 1's measured peak |

## Acceptance

1. `cargo test -p allsource-core`, `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml` and
   `cargo clippy -p allsource-core --all-targets -- -D warnings` pass. One ignored test in `storage_trim_tests.rs`,
   compiled only with the existing `dhat-heap` feature, builds a file declaring just under 256 MiB and at most 32 MiB
   on disk (both asserted), whose rows are large enough that each 64-row batch is the bulk of it, runs
   `trim_parquet_file` on it, asserts `TrimOutcome::Rewritten`, and prints dhat's `max_bytes` peak heap and the
   elapsed time, which must be inside the 240 s pass deadline (`archive_budget.rs:53`). It runs alone in its process:
   `cargo test -p allsource-core --lib --features dhat-heap infrastructure::persistence::storage_trim::tests::trim_rewrite_peak_on_a_256_mib_declared_file -- --ignored --exact`.
   The feature installs dhat as the allocator only in `main.rs` today, so the library's test binary gains a
   `#[global_allocator]` under `#[cfg(all(test, feature = "dhat-heap"))]`. The output shows `1 passed` and the peak
   and elapsed lines; both figures are recorded in the plan.
2. Operator evidence, not reviewer-runnable, on a fresh read-only copy of the production archive:
   `allsource-inspect archive-ratios` reports zero files over the default limit, and
   `allsource-inspect read-models --check-trim` reports the 149,338,384-byte snapshot reachable. Inspect's ignored
   ceiling test is re-run on that copy and `REWRITE_PEAK_RSS` is re-derived from it. The summary is committed under
   `docs/reports/data/` without tenant names.
3. `docs/plans/2026-12-05-read-model-retention-design.md`, at every place it states the trim's or erasure's per-file
   decoded limit as 128 MiB, states 256 MiB and cites `MAX_DECODED_BYTES_PER_FILE`. `docs/runbooks/BOUNDED_ARCHIVE_REPACK.md:6` names the 128 MiB read budget and is unchanged.
