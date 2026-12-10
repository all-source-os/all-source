# Parquet archive decoded limits: plan

Design: [2026-12-05-parquet-zstd-design.md](2026-12-05-parquet-zstd-design.md), revision r10, approved by Decebal
Dobrica on 2026-12-09 (sha256 fd736be075b796ec6f6ea487fb9145bbc9d7e15783c70d4249daf1db457dee29). Clean review:
[2026-12-05-parquet-zstd-design-review-r10.md](2026-12-05-parquet-zstd-design-review-r10.md). The ZSTD stories of the
earlier plan (US-003 to US-009) are superseded by the re-scope; ZSTD is Deferred in the design.

Branch: `feat/archive-decoded-limits`, PR #465. Every Rust build runs through the machine's build lock, one build at a
time, each command under a 300 s cap.

### Quality gates

#### Epic-level (once, when every story is done)
- `cargo test -p allsource-core`
- `cargo clippy -p allsource-core --all-targets -- -D warnings`
- `cargo test --locked --manifest-path tooling/allsource-inspect/Cargo.toml`
- CI on the final commit

#### Story-level
- Core stories: the story's own tests by filter, `cargo test -p allsource-core <filter>`
- Tooling stories: `cargo test --locked --manifest-path tooling/allsource-inspect/Cargo.toml`

### Testing trophy

Layers: unit + integration. Every test below blocks merge. Each is seen failing (or not compiling, where it names a new
parameter) before its change.

#### Unit
- [x] `ArchiveOutput` with a small `max_decoded_bytes` and a large `max_bytes` splits a batch whose footer exceeds the
  decoded limit; every part within it (file: `apps/core/src/infrastructure/persistence/archive_output_tests.rs`)
- [x] a single row over the decoded limit fails with the decoded-limit error (same file)
- [x] a non-splitting output with a small `max_decoded_bytes` publishes the batch whole (same file)
- [x] `TrimLimits::default().max_decoded_bytes == MAX_DECODED_BYTES_PER_FILE` (file:
  `apps/core/src/infrastructure/persistence/storage_trim_tests.rs`)
- [x] `archive-ratios` with default options counts a file over 256 MiB and not one between 128 and 256 MiB (file:
  `tooling/allsource-inspect/src/archive_ratios_tests.rs`)
- [x] `--check-trim` reports a 128–256 MiB file reachable (file:
  `tooling/allsource-inspect/src/read_models_check_trim_tests.rs`)

#### Integration
- [x] `erase_parquet_file` with a small `max_decoded_bytes`: a redaction whose output exceeds it is refused, no
  temporary remains, the source's bytes are unchanged (file: `apps/core/tests/local_erasure_tests.rs`)
- [x] a Snappy file declaring 128–256 MiB, at most 32 MiB on disk, with model commits below a floor, is rewritten by
  `trim_parquet_file` with default limits (file: `apps/core/src/infrastructure/persistence/storage_trim_tests.rs`)
- [x] ignored, `dhat-heap`: `trim_rewrite_peak_on_a_256_mib_declared_file` asserts `TrimOutcome::Rewritten` and both
  sizes, prints peak heap and elapsed time (same file)

### Stories

#### US-010: one constant; erasure adopts it and checks what it changes
Design items 1 and 4.
- [x] `MAX_DECODED_BYTES_PER_FILE: u64` in `archive_budget.rs`; erasure's `MAX_DECODED_BYTES` removed
- [x] `scan_parquet` takes `max_decoded_bytes`; `:447` compares without a cast; `:470` converts with `u64::try_from`
- [x] threaded through `erase_parquet_file` and `rewrite`; `erasure_inventory.rs:314` and
  `erasure_maintenance.rs:227` pass the constant
- [x] output check after `writer.close()` only when rows were removed or redacted, "erased archive exceeds decoded
  byte limit"
- [x] the `erasure.rs:44-46` doc is one line stating what the limit bounds
- [x] the erasure integration test above

#### US-011: splitting outputs split on declared size
Design items 2 and 3.
- [x] `ArchiveOutput::new(..., max_bytes, max_decoded_bytes, split)`; `stage_batch` sums `total_byte_size` with
  `u64::try_from`
- [x] `storage.rs:677`, `:811`, `:1819` and `archive_repack.rs:189` pass the constant; `storage.rs:710` passes
  `u64::MAX`; existing tests pass `u64::MAX`
- [x] the three `archive_output_tests.rs` tests above

#### US-012: the trim adopts the limit
Design items 1 and 5, Acceptance 1.
- [x] `TrimLimits::default().max_decoded_bytes` is the constant
- [x] the trim unit and integration tests above
- [x] the ignored dhat test; the library test binary gets a `#[global_allocator]` under
  `#[cfg(all(test, feature = "dhat-heap"))]`; peak and elapsed recorded under Measurements

#### US-013: allsource-inspect adopts Core's limits
Design item 1.
- [x] `archive_ratios.rs` uses `MAX_DECODED_BYTES_PER_FILE`; `read_models_check_trim.rs` uses `TrimLimits::default()`
  in place of `REWRITE_MAX_DECODED_BYTES` and `REWRITE_MAX_FILE_BYTES`
- [x] the two inspect tests above

#### US-014: documents
Acceptance 3.
- [x] `docs/plans/2026-12-05-read-model-retention-design.md` states 256 MiB at each per-file decoded limit

#### US-015: operator evidence on the production archive copy
Acceptance 2. Needs the owner: a fresh read-only copy of the production archive.
- [x] `archive-ratios` reports zero files over the default limit
- [x] `read-models --check-trim` reports the largest file reachable (the 149,338,384-byte snapshot is no longer in
  the archive; met on today's data by owner decision, 2026-12-09)
- [x] inspect's ignored ceiling test re-run on the copy: both peaks under the ceilings, nothing refused
- [x] `REWRITE_PEAK_RSS` kept at 278,609,920 B, re-derivation waived by owner decision (2026-12-09): it needs an
  archive with rows left to trim, production is already trimmed (pass peak 174,309,376 B), and the Longhand archive
  copy the constant came from is no longer on this machine. Core's own 256 MiB-declared trim test measured
  334,489,840 B of heap (US-012)
- [x] summary committed under `docs/reports/data/` without tenant names

### Measurements

- US-012, 2026-12-09, local macOS build, `trim_rewrite_peak_on_a_256_mib_declared_file` (64 rows of 4,080 KiB,
  declaring between 250 and 256 MiB) run alone with `--features dhat-heap -- --ignored --exact --nocapture`: dhat
  `max_bytes` 334,489,840 (319 MiB) peak heap; elapsed 3.574 s, inside the 240 s pass deadline. The design's
  worst-case estimate was about 768 MiB.
- US-015, 2026-12-09, read-only copy of the production archive
  ([summary](../reports/data/2026-12-09-archive-decoded-limits-production.json)): 104 files, 856,169 rows, all
  Snappy; no file over 128 MiB by footer or by text; the largest declares 92,181,689 bytes. The 149,338,384-byte
  snapshot of 2026-12-05 is no longer in the archive, so by owner decision the reachability criterion is met on
  today's data: `--check-trim` on the tenant holding the largest file reports every file reachable. Inspect's ceiling
  test ran Core's trim pass on the copy: index peak 170,246,144 B, pass peak 174,309,376 B, both under its ceilings,
  nothing refused; it failed only its `rows_removed > 0` assertion, since production is already trimmed, so
  `REWRITE_PEAK_RSS` is not re-derived from it.
