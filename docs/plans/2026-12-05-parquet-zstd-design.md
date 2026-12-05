# Parquet ZSTD: design

Date: 2026-12-05. Brief: [2026-12-05-parquet-zstd-brief.md](2026-12-05-parquet-zstd-brief.md).
Review history: rounds 1–3 (r1, r2, r3) and a confirming review (r4), findings resolved below.

## Decision

Core writes archive files with ZSTD level 3 through one function, `archive_compression()`. Every limit that
today uses compressed bytes as a stand-in for memory gains a decoded-byte bound read from file footers, so
no limit loosens when files shrink: hydration admission, the compaction snapshot input cap, and the per-file
split in `ArchiveOutput`. The decoded-byte admission ratio is calibrated per tenant on today's Snappy
archives before it is set. The workspace names the `snap` and `zstd` parquet features explicitly.

## Context

- **Writers** (the inventory a reviewer checks new writers against): `ArchiveOutput::new` at `storage.rs:581,
  715, 1683` (flushes and compaction snapshots, codec from `self.config.compression`, splitting) and
  `storage.rs:614` (`write_record_batch_atomic` behind `write_atomic_parquet`, non-splitting: an oversize output
  is an error, `archive_output.rs:109-113`; used by the cold tier to write restored events,
  `cold_tier.rs:144`, `cold_tier_s3.rs:198`); `archive_repack.rs:131` (`Compression::SNAPPY`); the direct
  `ArrowWriter` in `erasure.rs:390` (copies the source file's codec, Snappy fallback for a file with no row
  group, `erasure.rs:377-386`). Inside `ArchiveOutput` the writer takes its codec from the field
  `self.compression` (`archive_output.rs:97-98`), assigned only from `new`'s argument. `backup.rs` writes gzip,
  not Parquet. No cold tier is configured in production (`apps/core/fly.toml:62`). Every non-test `ParquetStorageConfig` (`store.rs:408`, `storage.rs:318`,
  `compaction.rs:1836`) uses `..default()` or a preset, which set `Compression::SNAPPY`
  (`storage.rs:126-157`). `config.rs:102-127` `CompressionType` (Lz4) is not connected to Parquet.
- **Limits that use compressed bytes as a memory proxy, calibrated on Snappy:**
  - hydration admission: `needed_bytes = max(bytes × 16, rows × 2048) + reserve`
    (`hydration_admission.rs:12-27, 66-69`), `bytes` the on-disk length (`storage.rs:1255-1285`); the ratio has
    an env override, `ALLSOURCE_RESIDENT_BYTE_RATIO` (`hydration_admission.rs:103-104`), not set in production
    (`apps/core/fly.toml`); refusals log their numbers (`store.rs:2007-2016`);
  - compaction input: `max_input_bytes_per_snapshot` 32 MiB, "≈ 512 MiB resident" (`compaction.rs:211, 957`);
  - per-file split: `ArchiveOutput` splits when on-disk bytes exceed `max_file_bytes`, 32 MiB
    (`archive_output.rs:104-117`).
- **Decoded-byte limits:** erasure refuses a file whose footer declares more than 128 MiB decoded
  (`erasure.rs:35, 374`); read budgets bound `max_uncompressed_bytes` and `max_rows` (`archive_budget.rs:31-45`).
  At Snappy's ~4×, a 32 MiB file stays under 128 MiB decoded; ZSTD on repetitive JSON can exceed that.
- **Builds:** `Cargo.toml:99` declares `parquet` 59.2 (resolved 59.3.0) without `default-features = false`, so
  `snap` and `zstd` come from defaults; the Dockerfile builds without `--no-default-features`
  (`apps/core/Dockerfile:170-203`); the declaration changed once, 57.3 → 59.2 (`6cdf7b17`), with the same
  features, and the published `allsource-core` 0.20.1–0.29.0 manifests declare parquet the same way, so older
  releases read ZSTD. Builds that read the archive: Core's server and embedded builds, `tooling/allsource-inspect`
  (`["arrow", "snap", "zstd"]`), and `apps/mcp-server-elixir/native/core_nif` (crates.io `allsource-core =
  "0.20"`). `tooling/archive-budget-audit` (pinned `=59.3.0`) has no codecs and reads footers only
  (`tooling/archive-budget-audit/src/lib.rs:229-253`).

## Design

1. **Codec.** `pub fn archive_compression() -> Compression` returns ZSTD level 3. The three
   `ParquetStorageConfig` constructors, `archive_repack` and erasure's empty-file fallback use it. Erasure still
   copies a source file's codec. The `ParquetStorage` doc comment (`storage.rs:207`) says ZSTD;
   `CompressionType` gets a doc line saying it does not apply to archive files.
2. **One decoded-byte constant.** `MAX_DECODED_BYTES_PER_FILE = 128 MiB`, shared by erasure and
   `ArchiveOutput`.
3. **File split.** A splitting `ArchiveOutput` also starts a new file when the written row groups' summed
   `total_byte_size` would exceed `MAX_DECODED_BYTES_PER_FILE`. The non-splitting atomic path refuses such an
   output with an error naming the decoded limit, as it already refuses one over the on-disk limit. So every
   file the store writes can be erased.
4. **Compaction input.** Candidate selection stops adding files when either the compressed sum reaches
   `max_input_bytes_per_snapshot` or the footers' decoded sum reaches `max_input_decoded_bytes_per_snapshot`,
   128 MiB. Assumption: that is about the decoded size of a 32 MiB Snappy input today (Snappy ~4×), so
   Snappy selection is unchanged; the `archive-ratios` output (item 6) confirms or corrects the figure before
   build.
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

| Sink | Cleared by | Check |
|---|---|---|
| hydration of a tenant (existing) | `VERIFY(admission)` | `needed_bytes` ≤ available; for every calibrated tenant, the decoded term ≥ today's byte term |
| erasure of a file (existing) | `VERIFY(decoded_limit)` | every store-written file's footer declares ≤ `MAX_DECODED_BYTES_PER_FILE` |

## Testing

- **Unit:** `archive_compression()` is ZSTD level 3; the constructors return it; `needed_bytes` with the
  decoded term; a ZSTD archive of events more compressible than the calibration corpus gets `needed_bytes` ≥
  its Snappy twin's; `ArchiveOutput` splits on decoded size; compaction selection stops at the decoded cap.
- **Integration:** flush and compaction through `ParquetStorage`, then every column chunk of every output
  file reports `archive_compression()`; high-ratio payloads written at the file limit with
  `archive_compression()` stay within `MAX_DECODED_BYTES_PER_FILE` and erase; mixed Snappy and ZSTD files in one
  tenant hydrate fully; `local_erasure_tests.rs:266-267` asserts `archive_compression()` for a store-written
  file, and a sibling case erases a file written with explicit Snappy and asserts it stays Snappy; repack output
  is ZSTD.
- **Writer scan:** a test reads every file under `apps/core/src` except `*_tests.rs` files and files reached
  through `#[cfg(test)] #[path = …]`, strips inline `#[cfg(test)]` modules, and asserts: every
  `ArchiveOutput::new(` call passes `archive_compression()` or `self.config.compression`; every
  `set_compression(` takes `self.compression` (inside `ArchiveOutput`), `archive_compression()`, or, in
  `erasure.rs` only, the source file's codec; no `parquet::basic::Compression::` literal, and no bare
  `Compression::` literal in a file that imports `parquet::basic::Compression`, remains outside
  `archive_compression()`. `backup.rs` and `erasure_backup.rs` use flate2's `Compression` for gzip and are out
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
| Admission calibration | sand | the committed `archive-ratios` output from the production archive |
| Hydration time | sand | the timed hydration on the archive copy |

## Acceptance

1. The `archive-ratios` output for the production archive is committed under `docs/reports/data/`,
   `decoded_ratio` matches the formula in Design 6, and the count of existing files over
   `MAX_DECODED_BYTES_PER_FILE` is zero. If it is not, those files cannot be erased today either, and a repair
   path for them is designed before this ships.
2. `cargo test -p allsource-core` passes, including the codec check on real flush and compaction output, the
   decoded split and erase test, the mixed-codec hydration test, the admission twin test, the erasure codec
   cases and the writer scan; the build check passes.
3. Hydrating the archive copy after a full repack to ZSTD loads 245,956 events, the same as before, and its
   admission `needed_bytes` is not below the Snappy archive's. The copy holds large-payload events (skill
   text, team-queue snapshots), so the decoded-byte limits are exercised.
4. After deploy, a new flush's column chunks report `ZSTD(3)`.
