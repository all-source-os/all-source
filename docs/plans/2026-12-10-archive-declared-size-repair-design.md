# Archive declared-size repair: design

Status: parked by owner decision on 2026-12-10, after reviews [r1a](2026-12-10-archive-declared-size-repair-design-review-r1a.md)
and [r1b](2026-12-10-archive-declared-size-repair-design-review-r1b.md) found four blocking problems. The repack keeps
the original as `<source>.original.<id>`, which erasure still lists as an archive and refuses at the decoded limit
(`erasure_inventory.rs:253-254`), so this design does not unblock erasure, its purpose. Retention never reaches
repacked snapshot parts, an operator's rollback is re-repaired by the next sweep, and item 5 keeps expired events
past their TTL. No production file needs this repair. The trigger to resume: `allsource-inspect archive-ratios`
reports a file over 256 MiB on a deployment. A next revision starts from how erasure treats repair backups.

Date: 2026-12-10, r1. Follow-up named by
[2026-12-05-parquet-zstd-design.md](2026-12-05-parquet-zstd-design.md) (r10, item 6). Line references are to `main`
at 1475717f.

## Decision

An archive file that declares more than `MAX_DECODED_BYTES_PER_FILE` (256 MiB) while at most 32 MiB on disk gets
the same repair an on-disk-oversized file gets today: the compaction sweep repacks it into bounded parts and retains
the original. Repack admits such a source and stops charging an aggregate text budget that only the strict tenant
read needs. Compaction, which re-merges repack's small parts, bounds each group by declared size and treats a
snapshot declaring at least half the limit as finished, so a repaired file is not decoded whole again or rewritten
every pass.

## Context

- **The gap.** Erasure refuses a file declaring over 256 MiB ("archive exceeds decoded byte limit"), and the trim
  records it `Unreachable::Decoded`. The sweep repacks only files over `ArchiveReadLimits::default().max_file_bytes`,
  32 MiB on disk (`compaction.rs:768`). Repack refuses any other source ("source does not exceed file byte limit",
  `archive_repack.rs:164`) and charges the decoded JSON text of the whole file against the default 128 MiB budget
  (`archive_repack.rs:170-176`, `:210`). Compaction does not re-read a snapshot of at least 10 MiB on disk
  (`compaction.rs:870`). A file declaring over 256 MiB at 10–32 MiB on disk is therefore never rewritten, and it
  blocks its tenant's erasure. None exists in the production archive calibrated on 2026-12-09.
- **Where such a file can sit.** Core writes Snappy (`storage.rs:141`, `:153`, `:163`). A Snappy block's largest
  element is a copy of 64 bytes in a 3-byte tag, so a compressed page is at least 3/64 of its uncompressed bytes,
  and a file declaring over 256 MiB is over 12 MiB on disk. Every file below the 10 MiB small-file threshold
  (`compaction.rs:210`) declares under 214 MiB.
- **Repack's output.** Repack buffers 64-row batches up to `min(max_bytes / 2, 16 MiB)` of Arrow memory and stages
  each buffer as its own part (`archive_repack.rs:199-226`, `archive_output.rs:87-132`). Parts of a highly
  compressible file are far below 10 MiB on disk, so compaction selects them (`compaction.rs:535-547`).
- **Compaction's memory.** `split_into_bounded_groups` caps a group at 32 MiB on disk and 2,000 files
  (`compaction.rs:956-976`, defaults `:211-212`). `compact_group` decodes the whole group into events
  (`compaction.rs:1003-1030`) with no read budget (`storage.rs:1046-1047`). At 3/64 a 32 MiB group declares up to
  about 680 MiB; the default's comment sizes 32 MiB at about 512 MiB resident (`compaction.rs:211`) for ordinary
  ratios. `write_atomic_parquet_parts` splits its output on the declared limit (r10 item 2).
- **Churn.** r10 item 7 put compaction re-merging a part under 10 MiB on disk out of scope, assuming a part declares
  the full limit. Halving by row count produces parts down to about half the limit, so with uniform rows an output
  can fall under 10 MiB once on-disk ÷ declared is below 10/128 ≈ 0.078. A repaired file sits at or below
  32/256 = 0.125 by construction. The lowest ratio in the production calibration is 0.1105.

## Design

1. **One per-file decoded limit in compaction.** `CompactionConfig` gains
   `max_decoded_bytes_per_file: u64`, defaulting to `MAX_DECODED_BYTES_PER_FILE`; tests set it small. Items 2, 4 and
   5 read it. The footer figure is `declared_bytes` over the row groups, read by moving `storage_trim.rs:189`'s
   `declared_decoded_bytes` into `archive_budget.rs` as `pub(crate) fn declared_file_bytes(path)`; a footer that
   cannot be read or summed counts as `u64::MAX`, as the trim does.
2. **The sweep selects by declared size too.** For a file at most 32 MiB on disk and at least
   `small_file_threshold`, the oversized loop (`compaction.rs:764-798`) reads its footer and repacks it when it
   declares more than the limit. Files below the threshold are not read: item 4 bounds what compaction decodes from
   them, and under Snappy none can exceed the limit. A failed repair is recorded in `failed_repairs` and the error
   returned, as today.
3. **Repack admits by declared size.** `repack_locked` opens the source and reads its footer before the admission
   check, and refuses only when the source is within both `max_bytes` on disk and `max_decoded_bytes` declared
   ("source does not exceed file byte or decoded limit"). `repack_archive_file_in_sweep` and the test entry point
   take `max_decoded_bytes`; `repack_archive_file` (the operator binary) passes the constant. Its read budget keeps
   the 256 MiB compressed limit, the per-batch Arrow memory limit (`archive_repack.rs:207`) and the deadline, and
   stops charging rows and decoded text against the strict reader's aggregate figures: repack streams one 64-row
   batch at a time and its outputs are bounded per part, so those totals bound neither its memory nor its output.
   The strict reader still applies them to the tenant (`docs/runbooks/BOUNDED_ARCHIVE_REPACK.md`, "Splitting a file
   does not make an archive above an aggregate limit admissible").
4. **Compaction groups are bounded by declared size.** `select_files_for_compaction`'s candidates carry their
   footer figure (read once per candidate per pass). `split_into_bounded_groups` closes a group before a file that
   would take its summed declared size over the limit, beside the existing on-disk and file-count caps. A candidate
   over the limit alone forms a group of its own. None reaches selection in practice: item 2 runs earlier in the same
   sweep and repacks every file of at least 10 MiB over the limit, a file whose repair failed is excluded
   (`compaction.rs:841-843`), and under Snappy a file under 10 MiB cannot exceed it. So `compact_group` decodes at
   most 256 MiB declared.
5. **A snapshot declaring at least half the limit is finished.** Beside the 10 MiB rule (`compaction.rs:870`), a
   snapshot whose footer declares at least `max_decoded_bytes_per_file / 2` is not selected unless fully expired.
   Two re-selectable snapshots sum to under the limit and fit one group, so repeated passes merge them upward and
   stop. The footer is read only for snapshots under the threshold, which item 4 reads anyway.
6. **`allsource-repack-archive inspect`** reports `exceeds_decoded_limit` beside `exceeds_file_limit`.

## Deferred

- ZSTD, and splitting by cumulative declared bytes instead of row count (r10 Deferred).
- Cold-tier objects, which are outside erasure's reach (r10 item 3).

## Alternatives

- **Operator-only repair** (the binary admits declared-oversized sources; the sweep does not look). Without items 4
  and 5, the next compaction pass would decode the repaired parts as one group of up to 680 MiB declared and could
  rewrite them every pass, so items 4 and 5 are needed either way; the sweep's footer reads are the only saving.
- **Larger repack parts** (buffer to near the decoded limit). Bounds churn only for files whose ratio keeps a
  256 MiB part over 10 MiB on disk, and raises repack's buffered memory from 16 MiB to 256 MiB.
- **Raise repack's text budget to a fixed figure.** Any figure is arbitrary against a deadline-bounded stream, and a
  file over it would still have no repair.

## Security and privacy

No new data, destination or reader. Repack and compaction rewrite only rows already in the tenant's archive, under
the existing mutation and directory guards, retaining the original with a receipt. A repaired file becomes
reachable by erasure, so a pending erasure for that tenant can complete instead of failing.

## Semantic ISA

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Sweep reads footers of files of 10–32 MiB on disk | Core volume, online | yes, read-only | none; one footer read per such file per pass |
| Repack rewrites a declared-oversized file into parts, retaining the original | Core volume, online sweep or offline binary | yes, `allsource-repack-archive rollback` | tenants holding such files: more, smaller files |
| Compaction reads candidate footers and groups by declared size | Core volume, online | yes | tenants with many small files: more, smaller groups per pass |
| Compaction leaves small snapshots declaring at least half the limit alone | Core volume, online | yes | tenants with highly compressible events: such snapshots stay as separate files |

| Sink | Cleared by | Check |
|---|---|---|
| repack publishes parts and renames the source to its backup | `VERIFY(repack_admission)` | source on disk > `max_bytes` or footer declared > `max_decoded_bytes`; per-batch Arrow memory ≤ the default limit; each part's on-disk and declared size within limits (`archive_output.rs:112-113`) |
| compaction writes a snapshot and deletes its inputs | `VERIFY(group_bound)` | group's summed on-disk ≤ `max_input_bytes_per_snapshot`, files ≤ `max_input_files_per_snapshot`, summed declared ≤ `max_decoded_bytes_per_file` unless it is a single file |

| Sink | Tainted input refused | Cleared input admitted |
|---|---|---|
| repack | source within both limits refused, no receipt, bytes unchanged | source within on-disk limit, over declared limit: repacked, parts within both |
| compaction | candidates summing over the declared limit are not one group | candidates within it form one group |

## Testing

Each test names a new parameter or field, so before the change it fails to compile; the behavioural failure it would
show against today's logic is noted.

- **Repack, `archive_repack_tests.rs`:** a source within `max_bytes` on disk and over a small `max_decoded_bytes` is
  repacked; rows and versions are preserved, every part declares within the limit, the original is retained and
  rollback restores it byte-identical (today: refused). A source within both is refused with no receipt and its bytes
  unchanged. A source whose decoded text exceeds 128 MiB and whose 64-row batches are each within the per-batch limit
  is repacked (today: "uncompressed bytes" budget refusal); repetitive payloads keep it under 32 MiB on disk.
- **Compaction, `compaction.rs` tests:** with a small `max_decoded_bytes_per_file` and `small_file_threshold`, the
  sweep repacks a file within the on-disk limit and over the declared limit (today: untouched); candidates summing
  over the declared limit compact as two groups (today: one); a snapshot under the threshold declaring at least half
  the limit is not selected (today: selected), and two declaring under half are merged; a second sweep over the
  result rewrites nothing.
- **Binary:** `inspect` on a file over the decoded limit prints `"exceeds_decoded_limit":true`.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| Repack admission and budget | rock | — |
| Sweep selection by footer | rock | — |
| Declared group cap and finished-snapshot rule | sand | the convergence test (a second sweep rewrites nothing) passing on files built at ratios 0.05 and 0.11 |

## Acceptance

1. `cargo test -p allsource-core` and `cargo clippy -p allsource-core --all-targets -- -D warnings` pass, with the
   tests above.
2. `docs/runbooks/BOUNDED_ARCHIVE_REPACK.md` states that the sweep and the binary repack a file declaring over
   256 MiB, that repack charges no aggregate row or text budget, and that compaction groups are bounded by declared
   size.
3. r10's item 7 statement of when churn starts is corrected in the reflect report.
