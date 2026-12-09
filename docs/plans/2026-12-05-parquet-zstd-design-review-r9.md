---
design: docs/plans/2026-12-05-parquet-zstd-design.md
revision: r9 (commit 80eb26bd)
code: main at 8769c699
verdict: findings
---

Two fresh reviews (r9a: the write path; r9b: the reader side and scope), recorded together. Each non-nit finding was
re-checked against the code by an independent skeptic; the severity is the skeptic's. Both reviews confirmed every
`ArchiveOutput::new` caller, the erasure and trim line references, and that the summed `total_byte_size` is the
figure erasure (`erasure.rs:442`) and the trim (`storage_trim.rs:194`) read.

1. blocking Acceptance 1 (r9a, r9b): `cargo test -p allsource-core --lib trim_rewrite_peak -- --ignored --exact` matches
   no test, since `--exact` needs the full path (`storage_trim.rs:330-332` nests the tests); it runs zero tests and
   exits 0. The acceptance must require `1 passed` and the printed figure. The peak mechanism is unnamed: Core has only
   current RSS (`memory.rs:64-80`); the only peak helper is inspect's.
2. blocking Design 4 (r9b): the output check in `scan_parquet` runs on every file an apply visits
   (`rewrite_locked:263` transforms before the no-op return at `:265-267`), so an untouched file whose re-encode
   declares over the limit aborts the apply. Fix: check only when rows were removed or redacted.
3. should Design 6 (r9a, r9b): "every part from a split declares at least about half" is false; halving is by row
   count (`archive_output.rs:115`), so skewed rows give a part of any size, which compaction re-selects under 10 MiB
   (`compaction.rs:870`).
4. should Testing, erasure (r9a, r9b): the limit parameter the erasure test needs is unnamed; `scan_parquet`
   (`erasure.rs:430-435`) takes none, and `erasure_rewrite_locked_tests.rs` drives `rewrite_locked` with its own
   transform, not `scan_parquet`.
5. should Context (r9a): production's cold tier is `S3Archive` (`compaction.rs:240`, `:280`), which encodes into a
   `temp_dir()` scratch directory (`cold_tier_s3.rs:134-136`) and deletes it after upload (`:215`); `LocalFsArchive`
   has no production constructor.
6. should Trim memory (r9b): the per-batch guard is the full limit and `filter_record_batch` copies the batch
   (`storage_trim.rs:274`, `:314`), so peak is about twice the batch on top of the writer's buffer; one synthetic
   fixture does not show the batch-dominated case.
7. should Acceptance (r9b): inspect's ignored ceiling test asserts `REWRITE_PEAK_RSS` (`read_models_check_trim_tests.rs:346`,
   `:396`) measured while the 149 MiB snapshot was unreachable; after the change that run rewrites it.
8. should Design 4, trim (r9b): no test for the trim's output refusal, and a deterministic `Skipped::Transform`
   recurs every pass (`storage_trim_pass.rs:506-518`; `storage_trim_record.rs:147-152`).
9. should Decision (r9b): nothing owns a file over 256 MiB on another deployment; the design checks one copy.

Nits: `total_byte_size()` is `i64` and the code converts with `u64::try_from`; the read-model retention design still
states the trim's 128 MiB limit; inspect's `--check-trim` rewrite copies `drop_candidates` and would not carry an output
check. Refuted: the trim fixture's source exists (`apps/core/tests/local_erasure_tests.rs:296-310`), though
`write_atomic_parquet` caps it at 32 MiB on disk.
