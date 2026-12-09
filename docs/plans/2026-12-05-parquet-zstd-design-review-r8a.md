---
design: docs/plans/2026-12-05-parquet-zstd-design.md
revision: r8
code: main at 8769c699
verdict: findings
---

Angle: the write path. Each finding below was re-checked against the code by an independent skeptic; the severity
is the skeptic's. Callers, the summed `total_byte_size` figure, split convergence and the flush, compaction, repack and
migration paths check out.

1. blocking Design 3, ISA row 2: the decoded refusal on the non-splitting path stalls a cold-tier drain permanently.
   The drain archives before the snapshot write and the input deletes (`compaction.rs:1091` before `:1151`); a group
   bounded at 32 MiB on disk declares about 290 MiB at 0.1105, so a fully expired group is refused on every pass with
   the same input. Today's on-disk refusal almost never fires (output ≈ input ≤ 32 MiB). "The group retries each pass,
   as for the on-disk limit today" is wrong. Fix: bound drains by decoded size, split them, or exempt the non-splitting
   path and say so.
2. blocking Testing, integration: the fixture as specified cannot pass. A plain `ArrowWriter` defaults to
   `UNCOMPRESSED` (parquet `properties.rs:36`), so a file declaring over 128 MiB is over 128 MiB on disk and the trim
   returns `Unreachable::OnDisk` at its 64 MiB cap (`storage_trim.rs:70`, `:126`). The cited builder is
   `local_erasure_tests.rs:296-298`, `write_atomic_parquet` (Snappy); line 310 is the assertion. Security's "files
   declaring between 128 and 256 MiB" also ignores the 64 MiB on-disk gate.
3. should Header invariant: erasure and trim never check their outputs. `rewrite_locked` renames at `erasure.rs:277`
   with no output check, and redaction replaces payloads with operator content (`erasure_redaction.rs:86`), so an
   erased file can declare more than its input. Fix: check the closed writer's metadata before the rename in both, or
   drop the invariant.
4. should Deferred: decoded splitting can publish parts under the 10 MiB re-selection threshold with Snappy too, not
   only ZSTD. Fix: state the ratio at which that starts, or the part-size floor the split guarantees.
5. nit Design 2: the `max_decoded_bytes` mechanism is unnamed (constructor parameter or field), and `new` has 12 call
   sites.

Nits: repack passes its own `max_bytes` parameter, not the default directly; `write_record_batch_atomic` is defined at
`storage.rs:704` (`:710` is the `new` call); a cold tier's separate root is a convention, not a check
(`cold_tier.rs:94-96`); "fails today" for the constant test is a compile failure.
