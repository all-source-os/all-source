---
design: docs/plans/2026-12-05-parquet-zstd-design.md
revision: r7 (commit bfd99919, rebased as 530788a2)
code: main at 8769c699
verdict: findings
---

Angle: the repair path (items 6–8) traced through `archive_repack.rs`, `compaction.rs` and `storage.rs`. Each
finding below was re-checked against the code by an independent skeptic; the severity is the skeptic's.

1. blocking Context, Design 1, Acceptance: the premise is stale. `ad730b33` (2026-12-09) raised erasure's
   `MAX_DECODED_BYTES` to 256 MiB (`erasure.rs:47`, used at `:447`, `:470`); `local_erasure_tests.rs:310-313` erases a
   file between 128 and 256 MiB. The production file declares 149,338,384 bytes, so erasure accepts it today.
   Design 1 replacing erasure's constant with a 128 MiB one would refuse it again and fail that test. Fix: rebase
   Context on 256 MiB, keep erasure at 256 MiB or own the change, and restate why a repair is still needed (repack's
   and the strict read's 128 MiB text budgets, `archive_budget.rs:40`, not erasure).
2. should Design 5: S3 cold-tier keys are `archive.{tenant}.{from}-{to}.parquet` (`cold_tier_s3.rs:85-89`) at
   second precision (`compaction.rs:1338`) and `put` overwrites (`:210`). Two chunks inside one second share a key and
   the first is lost once retention drops the originals. Needs over 128 MiB of one tenant's text in one second; the
   same collision exists today for two drains in one second. Fix: a chunk index or uuid in the key, and a test with two
   chunks in one second.
3. should Recovery table row 5: "the sweep also visits receipts" names code that does not exist. The repair loop
   selects `.parquet` files by size (`compaction.rs:764-770`, listing `storage.rs:2110-2115`); receipts are read only
   by `repair_age_index` for `events.repacked.` outputs (`compaction.rs:805-808`, `:1299`); `resume_pending` is reached
   only for a source path that still exists (`archive_repack.rs:159`). Fix: name the receipt loop as new, keyed on
   `*.parquet.repair.*.json` with `verified: true`, and test a snapshot crash after step 5.
4. should Recovery table, Context: a crash between the receipt write and its rename leaves
   `<source>.repair.<id>.json.tmp`. Boot cleanup removes only `.parquet.tmp`, and `erasure_inventory` counts the name
   as an archive (contains `.parquet.`, not a `.json` extension, `erasure_inventory.rs:243-253`), so erasure refuses
   the tenant. Fix: add the state to the table and clean it at boot or exclude it in the inventory.
5. should Design 8 step 2, ISA `VERIFY(repack_equal)`: value equality per column index does not compare schemas
   (names, types, nullability, order). Output schema comes from the reader (`archive_repack.rs:188`). Fix: require
   schema equality before comparing values.
6. should Design 6: split outputs are `<prefix>.repacked-<id>.<uuid>.part-<n>.parquet` (`archive_output.rs:56-57`,
   `:89`), not `<prefix>.repacked-<id>.part-<n>`. Fix: state the real name and the `validate_receipt` form.
7. should Design 1: a legacy file's decoded size is its footer figure, which under-counts text by up to 2.03×. A
   legacy file under 128 MiB by footer and over it by text is neither repaired nor refused by erasure, and the read
   budget refuses it. None exists in the calibration. Fix: state it as a residual gap, or measure text for legacy
   files in the sweep.
8. should Design 6, 4: the decoded trigger needs the footer read before the repair loop; today the repair loop
   (`compaction.rs:764-770`) runs before candidate building (`:838-844`). Fix: state the order.
9. nit Design 8: `original_sha256` is hashed (`archive_repack.rs:233`) before the verifying read; `same_file` only
   brackets the hash. Fix: recheck `same_file` after verification, before the receipt.

Nits: item 7 needs two counters (a releasable per-window one and a per-file total), and `ArchiveReadBudget` has one;
a multi-chunk drain failing after chunk 1 re-archives chunk 1 on retry; line references moved on main (e.g. boot
cleanup is `storage.rs:848-870`).
