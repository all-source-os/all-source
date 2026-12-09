---
design: docs/plans/2026-12-05-parquet-zstd-design.md
revision: r7 (commit bfd99919, rebased as 530788a2)
code: main at 8769c699
verdict: findings
---

Angle: the write side and bounds (items 1–5, 7), Testing, Semantic ISA and Acceptance, and whether the r6a/r6b
blocking findings are resolved. Each finding below was re-checked against the code by an independent skeptic; the
severity is the skeptic's.

r6 resolution: resolved in r7 are slice text, resume and receipt states, value-by-value verification, verify before
publish, the receipt's serde default, the repack per-file text cap and the replication window. Not resolved: the
cold-tier failure path (r6a 5, r6b 6), the compaction memory bound (r6a 6), the repair-age rule for snapshots
(r6b 9) and the mismatch seam (r6a 15).

1. blocking Design 5: chunks are bounded on text only, but the drain is written by the non-splitting
   `write_record_batch_atomic` (`storage.rs:704-711`, via `cold_tier.rs:144`), which refuses over 32 MiB on disk, and
   the footer's decoded size also counts `event_id`, `event_type`, `entity_id`, `timestamp` and `version`. A chunk
   within 128 MiB of text can still be refused, so the group fails every pass with its originals kept. "The cold tier
   never meets an over-limit batch" does not hold. Fix: bound chunks on the written file's on-disk and decoded size
   (or let the drain split), and test through the real target.
2. blocking Design 5: S3 keys collide at second precision (`cold_tier_s3.rs:78-95`, `compaction.rs:1334-1338`), so
   a second chunk in the same second overwrites the first and both chunks' originals are deleted. Same as r7a 2;
   the skeptics differ on severity (should there, blocking here) because the trigger needs over 128 MiB of one
   tenant's text in one second.
3. blocking Acceptance 1: `store_read_model_trim_tests.rs:409-440` completes a repack and expects rollback to fail
   with "replacement fingerprint differs" and the backup to exist. Design step 6 deletes the backup and makes rollback
   refuse with "original deleted after verification", so `cargo test -p allsource-core` cannot pass while the design
   leaves that file to another flow. Fix: list it as a changed test.
4. should Context, Design 1: erasure's limit is 256 MiB on main (`erasure.rs:47`), not 128 MiB; same as r7a 1.
5. should Design 1–2: erasure and the read-model trim rewrite files with a plain `ArrowWriter` (`erasure.rs:463`,
   `storage_trim.rs:263`) and would drop `allsource.text_bytes`; erasure reads only footer sizes (`erasure.rs:442-447`).
   Fix: say whether rewrites carry the key and whether erasure reads it.
6. should Design 1: legacy files measured by footer only can hold more than 128 MiB of text unrepaired; same as
   r7a 7 (r6a 7 not addressed in text).
7. should Design 6: output names carry a uuid segment (`archive_output.rs:55-57`); and the repair-age filter
   (`compaction.rs:806`) still matches only `events.repacked.`, so repaired snapshots get no repair age.
8. should Design 7: one cumulative counter (`archive_budget.rs:95`, `:191-199`) cannot be both released per window
   and capped per file; repack still builds limits with the 128 MiB default (`archive_repack.rs:173-177`). Fix: name
   two counters.
9. should Design 7: a source over `MAX_REPACK_SOURCE_TEXT_BYTES` is found only by reading it (`archive_repack.rs:209`),
   and a failed repair sets `first_error` (`compaction.rs:784-788`), so the tenant's sweep errs every tick after
   reading up to 512 MiB. Fix: a persisted refusal that is not retried every tick.
10. should Design 4: compaction groups have no resident or decoded memory bound stated (`compact_group` decodes the
    whole group, `compaction.rs:980-1030`); Confidence still rates grouping rock.
11. should Design 4: "marked failed for the pass, as a failed repair does" sets `first_error`
    (`compaction.rs:784-788`), which contradicts "does not block the tenant". Fix: say a footer error is logged and
    skipped without `first_error`.
12. should Testing: the fixture "written by a non-splitting writer, over the decoded limit" cannot be made by that
    writer under r7; no test for a deadline during verification; no corruption injection point for the mismatch test;
    `ArchiveOutput::new` and `sweep_tenant` take no decoded-limit parameter; no per-event text measure for drain
    chunking (`Event.payload` is `serde_json::Value`).
13. should Acceptance 2: one sweep may not finish the repair inside the 240 s deadline (`compaction.rs:752`), which
    the design itself rates sand.
14. should Context: the `allsource-inspect` subcommands and constant exist only on this branch, not on main.
15. should Confidence: drain chunking is sand, not rock, given 1 and 2.

Nits: line references moved on main (`decoded_text_bytes` is `storage.rs:48-65`, `write_tenant_events` `:649`);
the Deferred "about 4.8 MB" is a projection from one tenant's 3.1× ratio, not a measurement.
