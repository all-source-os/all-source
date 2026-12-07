---
design: docs/plans/2026-12-05-read-model-retention-design.md
design-sha256: f1369fab3c6bbf156a17d93e2374a81226691af6ab027d43a57310a6e2e86f55
verdict: clean
---

## Prior findings
- t9a#1: resolved. Step 2 §4 Continuity replays restore's counter and checks `version == counter + 1` (`version_mismatch`). ISA rows "R's version is not R's `expected_revision + 1`" and "a version skip below R" cover it.
- t9a#2: resolved. Step 6 makes a transform failure a file-scoped `transform` skip that leaves entities incomplete and is counted once per file per digest. §9 lists `transform` among skips, and the Violations row agrees.
- t9a#3: resolved. `REMOVE(_read_model_trim.json.<uuid>.tmp)` has an instruction, a binding and a sink row. Both removals use exact prefix + UUID + suffix matching (step 6). The matrix has the crash-during-record-write row and the `.erasure-meta-<uuid>.pending` row.
- t9a#4: resolved. "Running `erasure::rewrite` online" adds the listing-then-open readers bullet and the backup bullet (embedded-only, `backup.rs:106`). The matrix has the restore and hydration rename rows.
- t9a#5: resolved. Step 6 re-stats recorded `hard_link` files in the step 3 skip. A matrix row covers it.
- t9a#6: resolved. Step 2 §2 records an over-256 MiB file as `unindexed` and indexes the rest of the tenant, with the gap/lower-R argument.
- t9a#7: resolved. The Behaviour bullet "Small and empty files" names the per-sweep `warn` line. The inventory row "Zero-row files left by a trim" does not repeat it, which is acceptable.
- t9a#8: resolved. The inventory row "A feed row past the end of a file becomes a remap…" exists.
- t9b#1: resolved. "Where and when" gates on `NodeRole::Leader` from a shared `AtomicNodeRole`. The matrix has the `ALLSOURCE_ROLE=follower`, promoted-follower and `AppState.role` rows.
- t9b#2: resolved. The pass runs on the compaction tick, so it inherits `delay_until_next_sweep` (gh#321). The "restart more often than the interval" matrix row covers it.
- t9b#3: resolved. Step 2 §2 states the skip is permanent (repack refuses over 256 MiB) and adds the `read_model_trim_unindexed_files` gauge.
- t9b#4: resolved. Step 6 says "each source row group with kept rows becomes one output row group". A matrix row covers an all-candidate group.
- t9b#5: resolved. Context "Production" and Resources say 6.2 GiB.
- t9b#6: resolved. The certified-history rule uses the manifest only (`holds_read_model`), with no resident scan.
- t10a#1: resolved. Step 6 `rewrite_locked` sets the temporary's mode to the source's. The inventory "Physical re-encoding" row and the matrix row "a rewritten file keeps the source's permission mode" cover it.
- t10a#2: resolved. Step 1 adds `ReadModel::same_fold_state` with an exhaustive destructure that includes `bytes`.
- t10a#3: resolved. "Where and when" runs the pass in the compaction `spawn_blocking` closure, awaited before the next tick, with `MissedTickBehavior::Delay`. A matrix row covers a trim longer than the interval.
- t10a#4: resolved. "Where and when" and the matrix both say "trims from the next tick".
- t10a#5: resolved. In step 6, `ids` holds only the candidate ids in this file, and the file is refused unless `removed` equals the indexed candidate rows.
- t10a#6: resolved. Step 6 orders the work as cleanup, release both guards, then listing and the skip check.
- t10a#7: resolved. Step 1 adds one `commit_head` function shared by restore and the index.
- t10b#1: resolved. Behaviour "Certified history" uses `#[serde(from = "RawManifest")]`, `skip_serializing`, and `check_history_inventory` returning the flag. Matrix rows cover the previous-release manifest and the `/api/v1/events/history?event_id=` lookup.
- t10b#2: resolved. The trim runs after `compact()` on the same tick. The matrix row "three ticks in a row" covers it.
- t10b#3: resolved. No `last_pass_at` remains, and the cadence and clamp are inherited from compaction. Terms states which tenants get records and caps them at two writes per pass. The inventory row "Record writes" covers this.
- t10b#4: resolved. In Taint and sinks, `REWRITE` is cleared by VERIFY plus the per-row check with the record-first ordering, and `WRITE` records the verdict.
- t10b#5: resolved. Context "Event feed" and Alternatives state the `ALLSOURCE_FEED_DURABLE_LOG` condition.
- t10b#6: resolved. Resources says entity and file are held as interned handles.
- t11a#1: resolved. "Where and when" creates the `AtomicNodeRole` in `main.rs` and adds `build_v1_router_with_role`.
- t11a#2: resolved. The manual trigger is named in "Where and when" and step 6. Matrix rows cover a manual trigger during the index and during a rewrite.
- t11a#3: resolved. "Where and when" sets `MissedTickBehavior::Delay`. An inventory row covers the cadence change.
- t11a#4: resolved. Context "Replication" and Behaviour "Replicas" describe the re-ingest and re-flush. The snapshot catch-up matrix row exists.
- t11a#5: resolved. The inventory row for a crashed `.erasure-<uuid>.pending` names offline erasure's temporaries.
- t11a#6: resolved. Context "Replication" states that one process owns a data directory and that production Prime runs on its own volume.
- t11a#7: resolved. The `row` field is gone from the Terms "Index entry".
- t11a#8: resolved. Step 6 adds the unreachable reason `layout`. A matrix row covers a legacy flat file.
- t11b#1: resolved. Same as t11a#1.
- t11b#2: resolved. Step 6 covers the manual trigger, the `pending_repack` check under the guards, and the trigger waiting at most one rewrite unit. Matrix rows exist.
- t11b#3: resolved. Step 3 adds the `no_model` skip from `holds_read_model`. Model-less tenants get a `files`-only record (Terms). "Cost of a pass" covers model-less tenants.
- t11b#4: resolved. Step 2 §2 names both marker writers. A matrix row covers a persistent marker.
- t11b#5: resolved. Context "File sizes and repack" and Alternatives give 32 MiB outputs and the 600,000-row and 128 MiB decoded refusals.
- t11b#6: resolved. Behaviour "Certified history" adds `#[serde(skip_serializing)]`.
- t11b#7: resolved. Step 6 `disk` names a new free-space query (`fs4::available_space`).
- t12a#1: resolved. Step 3 skips on `VersionManifest::load` and the flag before listing, with no certification. A missing or unparseable manifest means the tenant is indexed.
- t12a#2: resolved. Step 2 §2 records files as `unindexed` with reason `unreadable` or `budget`. Matrix rows cover a corrupt footer and an over-budget batch.
- t12a#3: resolved. Step 1 states the rule for undecodable `commit_head` rows. Matrix rows cover both outcomes.
- t12a#4: resolved. Step 2 §4 limits "fails today" to `broken_continuity` and `undecodable`. `--check-trim` and Acceptance 1 and 4 list `version_mismatch` and `duplicate_version` apart.
- t12a#5: resolved. Step 1 keeps `#[serde(default)]` on `reset`. A matrix row covers a payload without `reset`.
- t12a#6: resolved. The ISA property is split into two rows.
- t12a#7: resolved. Cost "Rewrite" counts one decoded 64-row batch bounded at 128 MiB.
- t12a#8: resolved. "Cost of a pass" gives a steady-state figure of about 111 MB. Acceptance 1 adds a second index run.
- t12a#9: resolved. `build_v1_router(NodeRole)` is kept as a wrapper, and its four other callers are named. An inventory row covers it.
- t12b#1: resolved. Decision step 1 and the Step 1 tail move the refusal, the `partial` rule and `holds_read_model` into step 1's release. A matrix row covers a snapshot-bootstrapped follower answering `partial`.
- t12b#2: resolved. Step 3 skips on the manifest flag before listing. Model-less tenants get a record. Behaviour says "`partial` when certified, the existing inventory error otherwise". A matrix row covers a compacted tenant.
- t12b#3: resolved. Step 1 adds an exported `ReadModel::same_fold_state` in `store_read_model.rs`.
- t12b#4: resolved. Inventory rows cover the `AtomicNodeRole` wrapper, the `RawManifest` decode on flush and resolve, and the `rewrite` refactor onto `rewrite_locked`.
- t12b#5: resolved. Alternatives cites 224.8 MB for the largest model.
- t12b#6: resolved. The matrix splits hydration into "lists before, opens after" and "opens before".
- t12b#7: resolved. Context "Replication" says production Prime runs as `allsource-prime` on its own volume.

## New findings
1. nit Acceptance 3: "`bytes_before_last_reset` equal to the unreachable part `--check-trim` reported" leaves out candidates in `unindexed` files (over 256 MiB, `unreadable`, `budget`). Those files are neither rewritten nor counted as `unreachable` (step 2 §2), so the equality fails on an archive copy that has such a file. `--check-trim`'s report (Testing) does not list unindexed files or their bytes. Evidence: design step 2 §2 (unindexed is separate from `unreachable` in step 6) and Testing "Prototype before build". Fix: have `--check-trim` report unindexed files with reason and candidate bytes, and compare Acceptance 3 against unreachable + unindexed.
2. nit Violations table: there is no row for a file recorded `unindexed` with reason `unreadable` or `budget`. Only "a file over 256 MiB" appears, although step 2 §2 and two matrix rows define the behaviour. The row "node is not the leader … re-checked at the next tenant" reads oddly for a pass that never started. Step 2 says the next tick. Fix: widen the 256 MiB row to every unindexed reason. Change the leader row's recovery to "re-checked before each tenant and at the next tick".

Checked: the design digest. All 58 findings in t9a–t12b against the current text. Code checks:
- `ReadModel` fields and their privacy, `ModelCommit`'s `#[serde(default)] reset`, `apply`'s reset clearing `rows`, `versions` and `bytes`, and the overwrite of `revision`, `checkpoint`, `ready` and `accessed` (`store_read_model.rs:98-118, 176-216`).
- `read_model_journal`'s dedup by id and its `(version, id)` sort. Restore's counter, which never reads the version (`:260-304`). A fold from R seeded with R's `expected_revision` gives the same `revision`, `reset_revision`, `bytes` and rows.
- `VersionManifest`'s shape, `load` reading an unparseable manifest as absent, and `observe` as a max (`version_manifest.rs:31-92`). `serde(from)` plus `skip_serializing` is feasible on this derive.
- `check_history_inventory` reading the manifest with its own `from_reader`, NotFound giving `Ok(false)`, and `covered` subset/equality (`storage_retained_entity.rs:157-191`). Only Timeline (entity) and Evidence (id) selections certify. Prefix reads pass `certify = false` (`:21-70`), so the refusal rule "any selection naming a `read-model:` entity" plus the evidence `partial` rule covers every certified path.
- The compaction tick: `spawn_blocking` awaited per tick, default `interval` (Burst) with the contrary comment, `delay_until_next_sweep`, and the 60..86,400 clamp (`main.rs:297-333`).
- The compaction cursor semantics (`compaction.rs:631-667`).
- In `erasure::rewrite`: guard order, the canonical-parent check, `regular_file_within`'s `nlink` refusal, `unchanged`, the double digest, the 0600 temporary, no rename when nothing was removed, the directory fsync, and temporary removal (`erasure.rs:140-262`).
- Production `ALLSOURCE_DATA_DIR=/app/data` is absolute (`apps/core/Dockerfile:234`).

Under the owner's decision, I found no path where the trim removes a row at or above R. Step 1's restore never reads below a reset at or above R.

Not checked:
- The feed code (`store_feed.rs`, `storage_feed.rs`), `archive_repack.rs`, `erasure_inventory.rs`, `wal_receiver.rs` and `wal_shipper.rs`, `api_v1.rs` role plumbing, and the `fly.toml` values. Earlier rounds verified these and the text citing them did not change materially.
- Whether `/app/data` is a symlink on the Fly volume, which `rewrite_locked`'s canonical check requires.
- Whether `FeedCursor` implements `PartialEq` for `same_fold_state`.
- The measurement JSON figures and parquet 59.3 internals.
- No build or test was run.
