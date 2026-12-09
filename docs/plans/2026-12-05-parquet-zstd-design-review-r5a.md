---
design: docs/plans/2026-12-05-parquet-zstd-design.md
design-sha256: b8a8a93ee6b7b1c611227904680b76a09c78ac347fa8ecc3458f9dba6a2e1d6e
verdict: findings
---

Paths are relative to repo root /Users/decebaldobrica/Projects/chronos/all-source-wt-zstd. Prefixes: `core/` = apps/core/src/infrastructure/persistence/.

1. blocking Design 8 (repair): repair cannot succeed on the over-limit file. Repair budget is the default read budget with only `max_file_bytes` overridden, so `max_uncompressed_bytes` stays 128 MiB, and `decoded_payload(decoded_text_bytes(batch))` charges cumulatively across the whole file. Evidence: archive_repack.rs:131-135 (`..Default::default()`), :167; archive_budget.rs:40 (128 MiB), :191-199, :224-232 (`charge` is a running total); storage.rs:44-56 (`decoded_text_bytes` = payload + metadata string bytes only). Schema storage.rs:2093-2103 has event_id, event_type, entity_id, version, timestamp besides text. Production file declares 149,338,384 (design:57-58). Text needs ~140 MB by estimate (about 7-10 MB of non-text columns at ~100-130 B/row over 74,868 rows), above 134,217,728, so budget refuses. Sweep records failed_repairs (compaction.rs:781-789) and the file is never repaired. Acceptance 1 and the design:146-161 repair test cannot pass as written. Fix: give repair its own decoded budget tied to MAX_DECODED_BYTES_PER_FILE (or the footer's declared size, capped), state it in Design 8, and add a repair test that asserts success on a fixture with `decoded_text_bytes` above 128 MiB.

2. blocking Design 8 / Security / Semantic ISA: retained original makes erasure fail for its tenant. Repack renames the source to `<source>.original.<id>` (archive_repack.rs:232), which is kept. Inventory classifies any name containing `.parquet.` as Archive (erasure_inventory.rs:251-252), so the original is in scope for erasure. Archive items go through scan_parquet (erasure_maintenance.rs:227, erasure_inventory.rs:313), which refuses declared > 128 MiB (erasure.rs:444-446). Erasure for that tenant errors while the original exists. Design:110 keeps the original, design:127 says erasure stays serviceable, and VERIFY(decoded_limit) at design:145 is false for it. Fix: delete the original after the repaired outputs are hashed and verified (receipt keeps hashes; rollback then unavailable, state that), or make erasure treat a receipt-verified original as Derived. Add an ISA row and a test: erasure of a tenant holding a retained original succeeds.

3. blocking Semantic ISA, Sinks table (design:142-145): VERIFY is not deterministic. `for every calibrated tenant, the decoded term >= today's byte term` needs per-tenant data that is withheld (docs/reports/data/2026-12-05-parquet-zstd-archive-ratios.json:3 "per-tenant rows are withheld because tenant ids are customer emails"). `VERIFY(decoded_limit)` names no test. Fix: VERIFY(admission) = named unit test asserting decoded_ratio >= ceil(16 x max_file_to_decoded) on the committed summary (JSON:19, 22: 0.9203478622286326 -> 15). VERIFY(decoded_limit) = named integration test plus writer-scan assertion, with the test name in the table.

4. blocking Semantic ISA: side effects visible in code and missing from the inventory.
   a. Cold-tier restore now refuses. write_record_batch_atomic has a non-splitting path that errors over the decoded limit (archive_output.rs:109-113 pattern extended; storage.rs:615-621; cold_tier.rs:144; cold_tier_s3.rs:198). New refusal path not in the table (design:131 says "No new sink"). Testing (design:174-175) covers it, the inventory does not.
   b. Read budgets loosen. Reads charge compressed bytes (256 MiB, archive_budget.rs:32, :164-172) and per-file on-disk size (32 MiB, archive_budget.rs:31, :156-162) at storage.rs:971, :1450, storage_feed.rs:41, :59, storage_retained_entity.rs:102, :198-199. ZSTD admits more files per read before the decoded budget stops it. Decision (design:13-14) says "no limit loosens", which is false for these. Decoded budget still bounds memory, so fix the claim and add the row.

5. should Context (design:33-40, Decision design:13-14): compaction.rs:1836 is inside inline `mod tests` (starts compaction.rs:1402), yet cited as non-test ParquetStorageConfig. Fix: drop it from the list.

6. should Context writer inventory (design:20-23): storage.rs:582 is write_tenant_events (flush, :554), :716 is write_atomic_parquet_parts (compaction), :1684 is migrate_flat_layout (:1625, one-shot migration), not "flushes and compaction snapshots". Fix: label each call site correctly.

7. should Context writer inventory: tooling writers omitted and not marked out of scope. tooling/allsource-inspect/src/read_models_check_trim.rs:471-478 builds ArrowWriter (`*.parquet.check-trim` beside the archive file) with source codec; text_storage.rs:123 writes Parquet for measurement. Fix: list them, or state the writer scan and inventory cover apps/core/src only.

8. should Context limits (design:41-45): production strict read budget is 768 MiB decoded, not 128 MiB. apps/core/fly.toml:44 `ALLSOURCE_STRICT_ARCHIVE_MAX_DECODED_BYTES = "805306368"`; store.rs:3810-3838. Fix: list it as a decoded-byte limit and state whether Design 8 or the decoded split affects it.

9. should Calibration (design:54-63): figures for the single over-limit file and its tenant (29,568,604; 149,338,384; 74,868 rows; 0.1183-0.1767; 121,309,602 / 14,354,971) are not in the committed data. JSON has summary only (JSON:2-3, 4-28). Fix: commit per-file (tenant-free) rows, or cite where the figures come from.

10. should Decision/Design 5 (design:14, 144): "never more permissive for calibrated tenants" holds only while Snappy sb/d <= 15/16 = 0.9375. Corpus max is 0.9203 (JSON:19), a 1.9% margin. Tenants outside the measured corpus can be less guarded. Fix: state the bound, or use decoded_ratio = 16 (= byte_ratio) so the decoded term dominates the byte term for any ratio <= 1, and recompute.

11. should Decision wording (design:14) vs Design 6 (design:99): "calibrated per tenant" but decoded_ratio is one global max over tenants (JSON:19, 22). Fix: say "global maximum over tenants above the floor".

12. should Design 4 (design:82-87): the cited cap is not in "candidate selection". Grouping is split_into_bounded_groups (compaction.rs:956-976), which uses file.size only. FileInfo has no decoded field (compaction.rs:860-864). Rationale "one group's input fits one erasable output file" is moot because compact_group writes with split=true (compaction.rs:716-722; design item 3). Fix: name split_into_bounded_groups, add decoded to FileInfo (footer read per candidate, cost stated), and restate the rationale as memory only.

13. should Testing unit (design:151-153, 162-163): tests that need >128 MiB decoded fixtures cannot run in unit time. Fix: take the limit as a parameter (as repack_with_limit does, archive_repack.rs:90), test with a small limit, keep one large test.

14. should Testing writer scan (design:162-169): scan asserts set_compression( arguments only, so a WriterProperties::builder() with no set_compression passes. Parquet default is UNCOMPRESSED (parquet-59.3.0 src/file/properties.rs:36). Fix: scan asserts every WriterProperties::builder() in non-test code chains set_compression(archive_compression() | self.compression | source codec).

15. should Testing build check (design:170-173, Design 7): cannot fail. Cargo.toml:99 has no default-features=false, parquet 59.3.0 defaults include snap and zstd (registry parquet-59.3.0/Cargo.toml:62-64), so `cargo tree -e features -i parquet` shows zstd on the current tree. Fix: assert the explicit features in Cargo.toml with a check that fails before the change, or drop the claim that the build check proves Design 7.

16. should Semantic ISA (design:136-140): missing rows. (a) ZSTD level 3 CPU and memory on the flush and compaction write path, unmeasured, not in table. (b) Compaction passes produce more groups and can pause on the 240 s budget (compaction.rs:916-924, 632-647), so the "first sweep after deploy" repair (design:111-112) can slip past a tenant cursor. (c) Growth of retained `.original.<id>` copies (archive_repack.rs:129, :232) on Core volume.

17. should Acceptance (design:189-199): Acceptance 1 and 3 need the production archive copy, which is not in the repo and cannot be run by a reviewer. Fix: keep a runnable fixture-level equivalent in Testing and mark the production run as a manual step with its output path.

18. should Status (design:4-5): header says "approved 2026-12-05" while r5 (Design 4, Design 8, storage_trim writer) is unapproved. CLAUDE.md: approval only on user instruction. Fix: mark r5 unapproved until the user approves.

19. nit Design 2 (design:76-77): tooling duplicates the constant (allsource-inspect archive_ratios::MAX_DECODED_BYTES_PER_FILE, main.rs:188). Fix: note the duplicate and where it must stay in sync, or add a test.

20. nit Design 6 (design:93): `allsource-inspect archive-ratios` described as new; already implemented (tooling/allsource-inspect/src/main.rs:179-210, archive_ratios.rs). Fix: update status.

21. nit Design 5 (design:88-89, hydration_admission.rs:41-44, test helper :134-136): adding `decoded_bytes` to `Archive` breaks the `bytes()` test helper. Fix: name the helper update.

22. nit Alternatives (design:119): "6% smaller than level 3 on skill text" has no citation. Fix: cite the measurement.

23. nit core/archive_repack.rs:resume_pending (:275) re-validates resumed outputs on on-disk size only. Fix: add decoded check when Design 8 lands.
