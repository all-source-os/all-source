# Parquet archive decoded limits: design

Date: 2026-12-05. Brief: [2026-12-05-parquet-zstd-brief.md](2026-12-05-parquet-zstd-brief.md).
Review history: rounds r1–r4 and a clean review approved the ZSTD design (sha256 96c574bb…). Revision r5 recorded
the production calibration and was reviewed in r5a and r5b with blocking findings. Revision r6 narrows the scope on
the owner's decision: ZSTD waits; this design closes the erasure gap first.

## Decision

Every archive file Core writes stays within erasure's decoded limit, and the one file that exceeds it today is
repaired. `ArchiveOutput` splits on decoded size as well as on-disk size; compaction groups are bounded by decoded
input; the compaction sweep repairs any file over the decoded limit through repack, which streams under a
per-window text budget and deletes the original once the outputs are verified. Archive files stay Snappy. ZSTD
waits for a later design that makes compaction's "finished snapshot" rule decoded-aware (Deferred).

## Context

- **Erasure's limits:** a file whose footer declares more than `MAX_DECODED_BYTES`, 128 MiB, is refused
  (`erasure.rs:44, 434-446`), as is a decoded batch whose Arrow memory exceeds it (`erasure.rs:467-469`). Every
  name containing `.parquet.` in a tenant partition counts as an archive (`erasure_inventory.rs:251-252`) and is
  scanned (`erasure_inventory.rs:313`).
- **Calibration** (2026-12-05, read-only copy of the production archive, all Snappy;
  [footer summary](../reports/data/2026-12-05-parquet-zstd-archive-ratios.json),
  [decoded text](../reports/data/2026-12-05-archive-decoded-limits.json)): 126 files, 874,294 rows, 379,095,961
  bytes on disk, 1,405,296,888 decoded by footer, 1,407,421,943 bytes of payload and metadata text. One file is over
  the limit: a compaction snapshot of 29,568,604 bytes on disk, 149,338,384 decoded by footer, 145,071,611 bytes of
  text, 74,868 rows, one row group. Across files of at least 1 MiB decoded, on-disk ÷ decoded is 0.1105 at the
  lowest; text ÷ footer-decoded reaches 1.56 on a 33,181,325-byte file and 2.03 on a 5,848,804-byte one, because a
  dictionary-encoded column's footer size counts each distinct value once.
- **How files get too large:** `ArchiveOutput::stage_batch` writes one part per staged batch, then checks the part's
  on-disk size against `max_bytes` and halves the batch until it fits; a single row over the limit is an error
  (`archive_output.rs:82-128`). Only on-disk size is checked. Compaction groups are bounded by summed on-disk input,
  32 MiB (`compaction.rs:211, 953-976`); at 0.1105 that is about 290 MiB decoded.
- **Writers through `ArchiveOutput`:** flushes (`write_tenant_events`, `storage.rs:582`), compaction snapshots
  (`write_atomic_parquet_parts`, `storage.rs:716`, called at `compaction.rs:1151`), the flat-to-tenant migration
  (`migrate_flat_layout`, `storage.rs:1684`), the atomic non-splitting path used by the cold tier
  (`write_record_batch_atomic`, `storage.rs:615`, via `write_atomic_parquet` from `cold_tier.rs:144` and
  `cold_tier_s3.rs:198`), and repack (`archive_repack.rs:147-153`). Erasure
  (`erasure.rs:460`) and the read-model trim (`storage_trim.rs:252`) rewrite one file into one file with a subset of
  its rows, so their output is within the limit whenever their input is.
- **Repair today:** the sweep repairs only files over `max_file_bytes`, 32 MiB on disk (`compaction.rs:764-770`),
  and repack refuses any other source (`archive_repack.rs:121-123`). Repack charges each batch's payload and
  metadata text to one read budget for the whole file, capped at `max_uncompressed_bytes`, 128 MiB
  (`archive_repack.rs:131-137, 167`; `archive_budget.rs:40`), so the 145,071,611-byte file would be refused. Repack
  buffers at most 16 MiB of batches before staging them (`archive_repack.rs:156-182`). It keeps the original as
  `<source>.original.<id>` (`archive_repack.rs:129, 232`), and nothing removes it, so erasure keeps refusing that
  tenant after a repair.
- **Finished snapshots:** a snapshot at or over `small_file_threshold`, 10 MiB on disk, is not re-selected
  (`compaction.rs:210, 865-875`). At the lowest measured ratio, 128 MiB decoded is about 14.8 MB on disk.

## Design

1. **One decoded limit.** `MAX_DECODED_BYTES_PER_FILE = 128 MiB`, one constant used by erasure (replacing
   `erasure.rs:44`), `ArchiveOutput`, the compaction cap and the sweep. A file's decoded size is the larger of its
   footer's summed `total_byte_size` and the payload and metadata text of the batches written to it.
2. **File split.** After writing a part, `stage_batch` also compares the part's decoded size (Design 1) with
   `MAX_DECODED_BYTES_PER_FILE`; over it, a splitting output halves the batch as it does for on-disk size, and a
   non-splitting output, or a single row, fails with an error naming the decoded limit. No file is published over
   either limit.
3. **Compaction input.** `split_into_bounded_groups` closes a group when the next file would take its summed
   decoded size over `MAX_DECODED_BYTES_PER_FILE`, as well as at the existing on-disk and file-count bounds.
   `FileInfo` carries each candidate's footer decoded size, read with the footer compaction already opens. A single
   candidate over the cap stays its own group, as one over the byte cap does today.
4. **Sweep repair.** The sweep's repair loop and repack's admission check accept a file whose on-disk size exceeds
   `max_file_bytes` **or** whose footer declares more than `MAX_DECODED_BYTES_PER_FILE`. `allsource-repack-archive
   inspect` reports `exceeds_decoded_limit`.
5. **Repack budget.** Repack charges decoded text per staged window, not per file: each window of at most 16 MiB is
   checked against `max_uncompressed_bytes` and released when staged. The file's rows stay bounded by `max_rows`
   and its on-disk input by `max_compressed_bytes`. Memory is bounded by the window, as today.
6. **Verified deletion of the original.** After the outputs are published, repack re-opens each output, re-reads
   it, and compares the total row count and the multiset of `event_id` values with the original's, read in the same
   pass that produced the outputs. On a match it records `verified: true` in the receipt, fsyncs the receipt and the
   directory, then deletes the original and fsyncs the directory. On a mismatch it rolls back as today and the
   original stays. A resume (`archive_repack.rs:254-315`) treats a receipt with `verified: true` and no original as
   complete; rollback is possible only before deletion.

## Deferred

ZSTD (the former Designs 1, 5, 6 and 7: codec, decoded admission term, calibrated `decoded_ratio` = 15, explicit
parquet features, writer scan). ZSTD would write 128 MiB-decoded snapshots of about 5–8 MB, below the 10 MiB
"finished" threshold, so compaction would re-select them every pass. It resumes after a design that makes that rule
decoded-aware. The calibration data stays committed for it.

## Alternatives

- Keep the original and teach erasure to skip retained originals: leaves unerasable data on the volume.
- Raise the repack budget to fit this file: the next larger file fails the same way; the per-window charge is the
  memory-honest bound.
- An operator-run repair: the sweep already repairs oversized files without one.

## Security and privacy

No new data or destination. Deleting a verified original removes a second copy of the tenant's events; the outputs
hold the same rows. After this change, erasure can reach every store-written file, the repaired one included.

## Semantic ISA

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Files split on decoded size too | Core volume | yes | tenants with highly compressible events: more, smaller files |
| Compaction groups bounded by decoded size | Core memory and volume | yes | same tenants: smaller groups, more snapshots, each holding less in memory |
| Cold-tier restore refuses a batch over the decoded limit | Core restore | yes | none today: no cold tier is configured (`apps/core/fly.toml:62`) |
| Sweep repacks files over the decoded limit | Core volume | yes until the original is deleted | tenants holding such files: one file today |
| Repack deletes a verified original | Core volume | **no** | that tenant, if verification passes on wrong data |

| Sink | Cleared by | Check |
|---|---|---|
| publish an archive file | `VERIFY(decoded_limit)` | the part's on-disk size ≤ `max_bytes` and decoded size (Design 1) ≤ `MAX_DECODED_BYTES_PER_FILE`, else split or fail |
| delete a repack original | `VERIFY(repack_outputs)` | every output re-read from disk; total rows and `event_id` multiset equal the original's; receipt with `verified: true` fsynced first |
| erasure of a file (existing) | existing `erasure.rs:434-469` checks | every store-written file passes them after the sweep has run once |

## Testing

All limits in the tests are parameters, so fixtures stay small: `ArchiveOutput`, the compaction grouping, the sweep
and repack take the decoded limit and window as arguments, with the production values as defaults (as repack's
`max_bytes` already is, `archive_repack.rs:90`).

- **Unit:** a part over the decoded limit by footer, and one over it only by text (dictionary-encoded fixture),
  each split; a single over-limit row fails with the decoded-limit error; the non-splitting path refuses with it.
  Grouping closes at the decoded cap with the byte cap not reached; a single over-cap file is its own group. The
  sweep selects a file under the byte limit and over the decoded limit, and skips one under both. Repack accepts
  such a source. The per-window charge admits a file whose total text exceeds the budget while each window fits,
  and refuses a single window over it.
- **Integration:** a fixture written by a non-splitting writer, under the on-disk limit and over the decoded limit,
  is repaired by one sweep into files each within both limits, with the same rows and `event_id`s; the original is
  deleted; erasure then succeeds on the tenant. A forced mismatch (an output altered before verification) rolls
  back and keeps the original. A crash between `verified: true` and the deletion resumes to completion. A cold-tier
  restore of an over-limit batch fails with the decoded-limit error and writes no file.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| Decoded split and grouping | rock | — |
| Per-window repack budget | sand | the repair integration test on a fixture over the old whole-file budget |
| Verified deletion and resume | sand | the mismatch and crash-resume tests |

## Acceptance

1. `cargo test -p allsource-core` passes, including the split, grouping, sweep, repack budget, verified-deletion,
   mismatch, resume and cold-tier tests above.
2. Operator evidence, not reviewer-runnable: on a copy of the production archive, one sweep built from this branch
   repairs the one file over the limit; `allsource-inspect archive-text` then reports no file over 128 MiB of text
   and `archive-ratios` none over 128 MiB by footer; no `.original.` file remains; the tenant's row count is
   unchanged at 246,542. The output is committed under `docs/reports/data/` without tenant names.
