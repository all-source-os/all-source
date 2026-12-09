---
design: docs/plans/2026-12-05-parquet-zstd-design.md
revision: r8
code: main at 8769c699
verdict: findings
---

Angle: the reader side and scope. Each finding below was re-checked against the code by an independent skeptic; the
severity is the skeptic's. Line references, calibration figures and inspect's reach into Core (`archive_budget` and
`storage_trim` are public; inspect already imports `TrimLimits`) check out.

1. should Design 3, ISA row 2: same as r8a 1. The non-splitting decoded refusal stalls a cold-tier drain's retention
   every pass, and the claim that it matches today's on-disk refusal is false. Dropping r7's drain chunking left
   nothing owning this.
2. should Deferred, Design 2: same as r8a 4. Parts declaring 256 MiB are under 10 MiB on disk below a ratio of about
   0.039 and are then re-merged and re-split each pass (`compaction.rs:845`, `:870`, `:538`).
3. should Design 2: the `ArchiveOutput::new` signature change is unnamed; it has 12 call sites (5 production, 7 test).
4. should Design 1: the constant is `u64` and erasure's is `usize`. A literal swap fails to compile at `erasure.rs:470`
   (`get_array_memory_size()` is `usize`) and leaves an unnecessary `as u64` at `:447` that clippy rejects under
   `-D warnings`. Fix: state both conversions.
5. should Acceptance 2: `read-models --check-trim` rewrites with inspect's own `rewrite_without`
   (`read_models_check_trim.rs:278`, `:481`), not Core's `trim_parquet_file` (`pub(crate)`, `storage_trim.rs:89`), and
   its `ru_maxrss` covers the index phase too. It does not measure the trim's memory. Fix: measure Core's rewrite in its
   own process, or reword.

Nits: the fixture reference (same as r8a 2); the unit tests fail to compile before the change rather than failing an
assertion; "peak memory follows the row group" is unsupported (the read side is bounded by 64-row batches and the
64 MiB on-disk cap); stale text the change must update: `erasure.rs:44-46`, `read_models_check_trim.rs:40` naming
`erasure::MAX_DECODED_BYTES`, and inspect's `REWRITE_MAX_FILE_BYTES` copy.
