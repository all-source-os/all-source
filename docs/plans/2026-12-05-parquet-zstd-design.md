# Parquet ZSTD: design

Date: 2026-12-05. Brief: [2026-12-05-parquet-zstd-brief.md](2026-12-05-parquet-zstd-brief.md).
Review history: rounds 1–3 (r1, r2, r3) and a confirming review (r4), findings resolved below; approved
2026-12-05. Revision r5 (2026-12-05) records the production calibration, which found one existing file over
the decoded limit, adds its repair (Design 8), replaces Design 4's compaction assumption, and adds the
`storage_trim.rs` writer.

## Decision

Core writes archive files with ZSTD level 3 through one function, `archive_compression()`. Every limit that
today uses compressed bytes as a stand-in for memory gains a decoded-byte bound read from file footers, so
no limit loosens when files shrink: hydration admission, the compaction snapshot input cap, and the per-file
split in `ArchiveOutput`. The decoded-byte admission ratio is calibrated per tenant on today's Snappy
archives before it is set. Existing files over the decoded limit are repaired by the compaction sweep. The
workspace names the `snap` and `zstd` parquet features explicitly.

## Context

- **Writers** (the inventory a reviewer checks new writers against): `ArchiveOutput::new` at `storage.rs:582,
  716, 1684` (flushes and compaction snapshots, codec from `self.config.compression`, splitting) and
  `storage.rs:615` (`write_record_batch_atomic` behind `write_atomic_parquet`, non-splitting: an oversize output
  is an error, `archive_output.rs:109-113`; used by the cold tier to write restored events,
  `cold_tier.rs:144`, `cold_tier_s3.rs:198`); `archive_repack.rs:147-150` (`Compression::SNAPPY`); the direct
  `ArrowWriter` in `erasure.rs:460` (copies the source file's codec, Snappy fallback for a file with no row
  group, `erasure.rs:447-456`); the direct `ArrowWriter` in `storage_trim.rs:252`, which rewrites a file without
  its trimmed read-model commits, with the same source-codec copy and Snappy fallback (`storage_trim.rs:237-246`;
  owned by the read-model retention flow). Inside `ArchiveOutput` the writer takes its codec from the field
  `self.compression` (`archive_output.rs:97-98`), assigned only from `new`'s argument. `backup.rs` writes gzip,
  not Parquet. No cold tier is configured in production (`apps/core/fly.toml:62`). Every non-test `ParquetStorageConfig` (`store.rs:413`, `storage.rs:319`,
  `compaction.rs:1836`) uses `..default()` or a preset, which set `Compression::SNAPPY`
  (`storage.rs:127-158`). `config.rs:102-127` `CompressionType` (Lz4) is not connected to Parquet.
- **Limits that use compressed bytes as a memory proxy, calibrated on Snappy:**
  - hydration admission: `needed_bytes = max(bytes × 16, rows × 2048) + reserve`
    (`hydration_admission.rs:12-27, 66-69`), `bytes` the on-disk length (`storage.rs:1256-1286`); the ratio has
    an env override, `ALLSOURCE_RESIDENT_BYTE_RATIO` (`hydration_admission.rs:103-104`), not set in production
    (`apps/core/fly.toml`); refusals log their numbers (`store.rs:2017-2026`);
  - compaction input: `max_input_bytes_per_snapshot` 32 MiB, "≈ 512 MiB resident" (`compaction.rs:211, 957`);
  - per-file split: `ArchiveOutput` splits when on-disk bytes exceed `max_file_bytes`, 32 MiB
    (`archive_output.rs:104-117`).
- **Decoded-byte limits:** erasure refuses a file whose footer declares more than 128 MiB decoded
  (`erasure.rs:44, 444-446`) and a decoded batch whose Arrow memory exceeds the same figure (`erasure.rs:467`);
  read budgets bound `max_uncompressed_bytes` and `max_rows` (`archive_budget.rs:31-45`). Snappy files decode at
  up to 8.5× their on-disk size (Calibration below), so a 32 MiB Snappy file can already exceed 128 MiB decoded;
  ZSTD's smaller files make that more common.
- **Builds:** `Cargo.toml:99` declares `parquet` 59.2 (resolved 59.3.0) without `default-features = false`, so
  `snap` and `zstd` come from defaults; the Dockerfile builds without `--no-default-features`
  (`apps/core/Dockerfile:170-203`); the declaration changed once, 57.3 → 59.2 (`6cdf7b17`), with the same
  features, and the published `allsource-core` 0.20.1–0.29.0 manifests declare parquet the same way, so older
  releases read ZSTD. Builds that read the archive: Core's server and embedded builds, `tooling/allsource-inspect`
  (`["arrow", "snap", "zstd"]`), and `apps/mcp-server-elixir/native/core_nif` (crates.io `allsource-core =
  "0.20"`). `tooling/archive-budget-audit` (pinned `=59.3.0`) has no codecs and reads footers only
  (`tooling/archive-budget-audit/src/lib.rs:229-253`).
- **Calibration (2026-12-05, production copy, all Snappy;
  [data](../reports/data/2026-12-05-parquet-zstd-archive-ratios.json)):** 69 tenants, 126 files, 874,294 rows,
  379,095,961 bytes on disk, 1,405,296,888 decoded. Eight tenants sit at or above the 1 MiB floor; file ÷
  decoded is 0.9203 at most, 0.1653 at least, 0.2694 in aggregate. One file declares more than 128 MiB decoded: a
  compaction snapshot of 29,568,604 bytes on disk and 149,338,384 decoded (74,868 rows, ratio 0.1980). Its
  tenant's other snapshots run 0.1183 to 0.1767, one at 121,309,602 decoded from 14,354,971 on disk: compaction
  under Snappy already writes files near or over the decoded limit, because its only output bound is 32 MiB on
  disk. Decoded bytes per row range 152 to 7,556 above the floor. `total_byte_size` counts a dictionary value
  once, so it understates a dictionary-heavy row's memory; admission, the file split and erasure all read that
  one field, so they stay consistent with each other, and the gap exists under Snappy today.
- **Repair today:** the compaction sweep repacks a file only when its on-disk size exceeds
  `ArchiveReadLimits::max_file_bytes`, 32 MiB (`compaction.rs:764-770`), and repack refuses any other source
  (`archive_repack.rs:121-123`). A file under 32 MiB on disk and over 128 MiB decoded is never repaired, and
  erasure refuses it (`erasure.rs:444-446`).

## Design

1. **Codec.** `pub fn archive_compression() -> Compression` returns ZSTD level 3. The three
   `ParquetStorageConfig` constructors, `archive_repack`, and the empty-file fallbacks of erasure and
   `storage_trim` use it; the `storage_trim` line is agreed with the retention flow, which owns that file.
   Erasure and `storage_trim` still copy a source file's codec. The `ParquetStorage` doc comment (`storage.rs:208`) says ZSTD;
   `CompressionType` gets a doc line saying it does not apply to archive files.
2. **One decoded-byte constant.** `MAX_DECODED_BYTES_PER_FILE = 128 MiB`, shared by erasure and
   `ArchiveOutput`.
3. **File split.** A splitting `ArchiveOutput` also starts a new file when the written row groups' summed
   `total_byte_size` would exceed `MAX_DECODED_BYTES_PER_FILE`. The non-splitting atomic path refuses such an
   output with an error naming the decoded limit, as it already refuses one over the on-disk limit. So every
   file the store writes can be erased.
4. **Compaction input.** Candidate selection stops adding files when either the compressed sum reaches
   `max_input_bytes_per_snapshot` or the footers' decoded sum reaches `max_input_decoded_bytes_per_snapshot`,
   equal to `MAX_DECODED_BYTES_PER_FILE`, 128 MiB, so one group's input fits one erasable output file. This
   changes Snappy selection for tenants whose files decode at more than 4× their on-disk size (the calibration
   measured 0.1183 to 0.1980 for one tenant, where a 32 MiB group becomes two or three groups); each group then
   holds less in memory than today's, never more.
5. **Admission.** `TenantArchiveSize` gains `decoded_bytes` (row groups' `total_byte_size`, from the footer
   `tenant_archive_size` already reads); `admit_hydration` maps it to `Archive::decoded_bytes`;
   `needed_bytes = max(bytes × ratio, decoded_bytes × decoded_ratio, rows × per_event) + reserve`;
   `decoded_ratio` has an env override, `ALLSOURCE_RESIDENT_DECODED_BYTE_RATIO`; refusals log
   `archive_decoded_bytes`.
6. **Calibration**, before `decoded_ratio` is set: a new `allsource-inspect archive-ratios` subcommand reads
   every tenant's footers and prints, per tenant: file bytes, column-chunk compressed bytes, decoded bytes
   (`total_byte_size`), both ratios to decoded, and the count of files whose footer declares more than
   `MAX_DECODED_BYTES_PER_FILE`; then the maximum and aggregate over tenants at or above a 1 MiB decoded floor.
   Below the floor the per-event term (`rows × 2048`) dominates, and file footers would inflate the ratio. It
   is run on the production volume's archive copy, and the output is committed under `docs/reports/data/`.
   `decoded_ratio = ceil(ratio × max over tenants above the floor of (file bytes ÷ decoded))`, with `ratio` the
   deployed value (16; no override in production). For every tenant at or above the floor the decoded term is then
   at least today's Snappy byte term, so admission is never more permissive for them than today. A tenant below
   the floor can lose at most its Snappy byte term (≤ 16 × its file bytes, so ≤ 16 MiB for a tenant of 1 MiB
   decoded) once ZSTD shrinks its files; its per-event term still applies.
7. **Explicit features.** `Cargo.toml:99` becomes `features = ["arrow", "async", "snap", "zstd"]`.
8. **Repair of existing files over the decoded limit.** The sweep's oversized-file repair
   (`compaction.rs:764-770`) and repack's admission check (`archive_repack.rs:121-123`) accept a file when its
   on-disk size exceeds `max_file_bytes` **or** its footer declares more than `MAX_DECODED_BYTES_PER_FILE`.
   Repack already streams through a splitting `ArchiveOutput`; with Design 3 it splits on decoded size too, and
   with Design 1 it writes `archive_compression()`. The original is retained with a receipt, and
   `allsource-repack-archive rollback` restores it. `allsource-repack-archive inspect` reports
   `exceeds_decoded_limit` beside `exceeds_file_limit`. The one existing file is repaired by the first sweep after
   deploy, with no operator step.

Existing Snappy files change only when compaction, repack or erasure rewrites them.

## Alternatives

- A config flag defaulting to Snappy: nothing changes until set.
- ZSTD level 9 or 19: 6% smaller than level 3 on skill text, at a higher write cost on the flush timer.
- Per-codec compressed-byte ratios: break on mixed archives.
- An aggregate calibration of `decoded_ratio`: makes admission more permissive for tenants that compress
  better than average. Rejected for the per-tenant maximum.

## Security and privacy

No new data, no new destination. File contents are the same events, compressed differently. Item 3 keeps
every store-written file within erasure's decoded limit, so erasure obligations stay serviceable.

## Semantic ISA

No new sink. The change alters the codec of existing archive writes and the estimates behind existing
refusals and splits.

| Side effect | System | Reversible? | Who is affected if it misfires |
|---|---|---|---|
| Archive files written with ZSTD | Core volume | yes, while every build enables `parquet/zstd` (now explicit, and checked in Acceptance); a rollback writes Snappy again and reads both | every tenant written after deploy |
| Admission gains a decoded-byte term | Core memory guard | yes, by redeploy | tenants near the limit: never more permissive than today, possibly stricter |
| Files split on decoded size too | Core volume | yes | tenants with highly compressible events: more, smaller files |
| Compaction input bounded by decoded size too | Core memory during compaction | yes | same: smaller snapshots |
| Sweep repacks files over the decoded limit | Core volume | yes: original retained, receipt-driven rollback | tenants holding such files (one file today) |

| Sink | Cleared by | Check |
|---|---|---|
| hydration of a tenant (existing) | `VERIFY(admission)` | `needed_bytes` ≤ available; for every calibrated tenant, the decoded term ≥ today's byte term |
| erasure of a file (existing) | `VERIFY(decoded_limit)` | every store-written file's footer declares ≤ `MAX_DECODED_BYTES_PER_FILE`, files written before this change included once Design 8 has repaired them |

## Testing

- **Unit:** `archive_compression()` is ZSTD level 3; the constructors return it; `needed_bytes` with the
  decoded term; a ZSTD archive of events more compressible than the calibration corpus gets `needed_bytes` ≥
  its Snappy twin's; `ArchiveOutput` splits on decoded size; compaction selection stops at the decoded cap; the
  sweep selects a file at or under 32 MiB on disk whose footer declares more than `MAX_DECODED_BYTES_PER_FILE`,
  and skips one under both limits; repack accepts such a source.
- **Integration:** flush and compaction through `ParquetStorage`, then every column chunk of every output
  file reports `archive_compression()`; high-ratio payloads written at the file limit with
  `archive_compression()` stay within `MAX_DECODED_BYTES_PER_FILE` and erase; mixed Snappy and ZSTD files in one
  tenant hydrate fully; `local_erasure_tests.rs:266-267` asserts `archive_compression()` for a store-written
  file, and a sibling case erases a file written with explicit Snappy and asserts it stays Snappy; repack output
  is ZSTD; a fixture written with an explicit non-splitting writer, under 32 MiB on disk and over the decoded
  limit, is repaired by one sweep into files each within the limit and written with `archive_compression()`,
  every row preserved, each output erases, and rollback restores the original bytes.
- **Writer scan:** a test reads every file under `apps/core/src` except `*_tests.rs` files and files reached
  through `#[cfg(test)] #[path = …]`, strips inline `#[cfg(test)]` modules, and asserts: every
  `ArchiveOutput::new(` call passes `archive_compression()` or `self.config.compression`; every
  `set_compression(` takes `self.compression` (inside `ArchiveOutput`), `archive_compression()`, or, in
  `erasure.rs` and `storage_trim.rs` only, the source file's codec; no `parquet::basic::Compression::` literal,
  and no bare `Compression::` literal in a file that imports `parquet::basic::Compression` (resolved through
  nested `use` trees, with a self-test fixture that must fail), remains outside `archive_compression()`. `backup.rs` and `erasure_backup.rs` use flate2's `Compression` for gzip and are out
  of scope.
- **Build check:** a test with `required-features = ["embedded"]`, beside `tests/embedded_minimal_build.rs`,
  writes a ZSTD file through `ParquetStorage` and reads it back; CI runs it with
  `--no-default-features --features embedded`. `cargo tree -e features -i parquet` for Core and for
  `tooling/allsource-inspect` lists `parquet feature "zstd"`.
- **Cold-tier path:** restoring a high-ratio batch over the decoded limit through `cold_tier` fails with the
  decoded-limit error and writes no file.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| Codec change and mixed reads | rock | — |
| Decoded split and compaction cap | sand | the high-ratio write-and-erase test |
| Admission calibration | rock | — (measured: `decoded_ratio` 15) |
| Repair of existing over-limit files | sand | the sweep-repair integration test and the run on the archive copy |
| Hydration time | sand | the timed hydration on the archive copy |

## Acceptance

1. The `archive-ratios` output for the production archive is committed under `docs/reports/data/` (done
   2026-12-05) and `decoded_ratio` is 15, per Design 6. On the archive copy, one sweep built from the branch
   repairs the one file over `MAX_DECODED_BYTES_PER_FILE`; `archive-ratios` then reports zero files over it, and
   the repaired outputs erase.
2. `cargo test -p allsource-core` passes, including the codec check on real flush and compaction output, the
   decoded split and erase test, the mixed-codec hydration test, the admission twin test, the erasure codec
   cases and the writer scan; the build check passes.
3. Hydrating the archive copy after a full repack to ZSTD loads 245,956 events, the same as before, and its
   admission `needed_bytes` is not below the Snappy archive's. The copy holds large-payload events (skill
   text, team-queue snapshots), so the decoded-byte limits are exercised.
4. After deploy, a new flush's column chunks report `ZSTD(3)`.
