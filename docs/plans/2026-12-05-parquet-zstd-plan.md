# Parquet ZSTD: plan

Design: [2026-12-05-parquet-zstd-design.md](2026-12-05-parquet-zstd-design.md) (approved, sha256
96c574bb7f010adadf9ec5c0b760169581d53a9c17f2dd1b61e7380fa4183871). Clean review:
[2026-12-05-parquet-zstd-design-review.md](2026-12-05-parquet-zstd-design-review.md); its nit on the
writer scan is carried into US-008.

Branch: `feat/skill-storage-measurement` (shared with the read-model retention flow; commits on top, never
amended or force-pushed). Every Rust build runs with
`CARGO_TARGET_DIR="/Volumes/Extreme Pro/.bench-claude/zstd-target"`, one build on the machine at a time.

### Quality gates

#### Epic-level (once, when every story is done)
- `cargo test -p allsource-core`
- `cargo clippy -p allsource-core --all-targets -- -D warnings`
- `cargo test -p allsource-core --no-default-features --features embedded --test embedded_zstd_build`
- the repo's pre-push gates on the final commit

#### Story-level
- Core stories: the story's own tests, by filter: `cargo test -p allsource-core <filter>`
- Tooling stories: `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml`
- Measurement stories: the committed output file exists and the numbers in the story's criteria are read
  from it

### Testing trophy

Layers: unit + integration. Every test below blocks merge.

#### Unit
- [ ] [Tooling] `archive-ratios` computes file, column-chunk and decoded bytes, both ratios, the over-limit
  count and the above-floor maximum and aggregate on a fixture archive (file:
  `tooling/allsource-inspect/src/archive_ratios_tests.rs`)
- [ ] [Logic] `archive_compression()` is `ZSTD(ZstdLevel(3))`; the three `ParquetStorageConfig`
  constructors return it (file: `apps/core/src/infrastructure/persistence/storage.rs` test module)
- [ ] [Logic] `ArchiveOutput` splits when the summed row-group `total_byte_size` would exceed
  `MAX_DECODED_BYTES_PER_FILE`; the non-splitting atomic path refuses with the decoded-limit error (file:
  `apps/core/src/infrastructure/persistence/archive_output_tests.rs`)
- [ ] [Logic] compaction candidate selection stops at `max_input_decoded_bytes_per_snapshot` with the
  compressed cap not reached (file: `apps/core/tests/bounded_compaction.rs`)
- [ ] [Logic] `needed_bytes` takes the max of the byte, decoded and per-event terms;
  `ALLSOURCE_RESIDENT_DECODED_BYTE_RATIO` overrides `decoded_ratio` (file:
  `apps/core/src/infrastructure/persistence/hydration_admission.rs` tests)
- [ ] [Logic] admission twin: a ZSTD archive of events more compressible than the calibration corpus gets
  `needed_bytes` ≥ its Snappy twin's (file: `apps/core/tests/zstd_admission_twin.rs`)
- [ ] [Scan] writer scan passes on `apps/core/src`; its self-test fixture with a nested
  `use parquet::{…, basic::Compression}` and `Compression::SNAPPY` fails the scan (file:
  `apps/core/tests/archive_writer_scan.rs`)

#### Integration
- [ ] [Flow] flush and compaction through `ParquetStorage`: every column chunk of every output file reports
  `archive_compression()` (file: `apps/core/tests/archive_zstd_codec.rs`)
- [ ] [Flow] high-ratio payloads written at the file limit with `archive_compression()` stay within
  `MAX_DECODED_BYTES_PER_FILE` and erase (file: `apps/core/tests/archive_decoded_split.rs`)
- [ ] [Flow] mixed Snappy and ZSTD files in one tenant hydrate fully (file:
  `apps/core/tests/archive_zstd_codec.rs`)
- [ ] [Flow] `local_erasure_tests.rs:266-267` asserts `archive_compression()` for a store-written file; a
  sibling case erases an explicit-Snappy file and asserts it stays Snappy (file:
  `apps/core/tests/local_erasure_tests.rs`)
- [ ] [Flow] repack output is ZSTD (file:
  `apps/core/src/infrastructure/persistence/archive_repack_tests.rs`)
- [ ] [Flow] cold-tier restore of a high-ratio batch over the decoded limit fails with the decoded-limit
  error and writes no file (file: `apps/core/tests/archive_decoded_split.rs`)
- [ ] [Build] embedded build writes a ZSTD file through `ParquetStorage` and reads it back (file:
  `apps/core/tests/embedded_zstd_build.rs`, `required-features = ["embedded"]`)

Block merge: every test above. Block release: the archive-copy acceptance run (US-009). Follow-up allowed:
none.

### Stories

Order follows the handoff: calibration first, so the constants in US-005 and US-006 are read from data, not
assumed. Edges below are the real prerequisites.

#### US-001: `allsource-inspect archive-ratios` [Tooling]
As the operator, I want per-tenant compression ratios from archive footers so that `decoded_ratio` and the
compaction decoded cap are set from measured data.

- [ ] Test: fixture archive with two tenants (one above, one below the 1 MiB decoded floor) yields the
  expected per-tenant rows, over-limit count, maximum and aggregate (file:
  `tooling/allsource-inspect/src/archive_ratios_tests.rs`), written first and failing
- [ ] Subcommand `archive-ratios <storage dir>` prints per tenant: file bytes, column-chunk compressed bytes,
  decoded bytes (`total_byte_size`), file÷decoded and compressed÷decoded, count of files over
  `MAX_DECODED_BYTES_PER_FILE` (128 MiB); then maximum and aggregate over tenants at or above the floor; JSON
  and table output
- [ ] Reads footers only; opens no column data
- [ ] All tests green: `cargo test --manifest-path tooling/allsource-inspect/Cargo.toml`

#### US-002: Calibrate on the production archive copy [Measurement]
As the operator, I want the ratio table from today's Snappy archive committed so that the design's
calibration and Acceptance 1 are evidence, not assumption. Blocked by US-001.

- [ ] Copy taken with `fly ssh sftp get -a allsource-core -R /app/data/storage <scratch dir>` into a
  directory outside the repo; the copy is never committed
- [ ] `archive-ratios` JSON committed as `docs/reports/data/2026-12-05-parquet-zstd-archive-ratios.json` and
  indexed
- [ ] `decoded_ratio = ceil(16 × max above-floor file÷decoded)` recorded in this plan's Calibration result
- [ ] Count of files over `MAX_DECODED_BYTES_PER_FILE` recorded; if non-zero, the flow stops for a repair
  design (design Acceptance 1)
- [ ] The 128 MiB compaction decoded cap compared with the decoded size of a 32 MiB Snappy input from the
  table; confirmed or corrected value recorded

#### US-003: `archive_compression()` [Backend]
As a tenant, I want new and rewritten archive files written with ZSTD level 3 so that the archive is smaller.

- [ ] Test: `archive_compression()` is ZSTD level 3 and the constructors return it, written first and failing
- [ ] Test: flush and compaction output column chunks report `archive_compression()`; mixed-codec tenant
  hydrates fully (file: `apps/core/tests/archive_zstd_codec.rs`)
- [ ] Test: repack output is ZSTD
- [ ] Test: `local_erasure_tests.rs:266-267` asserts `archive_compression()`; explicit-Snappy sibling stays
  Snappy
- [ ] The three `ParquetStorageConfig` constructors (`storage.rs:126-157`), `archive_repack.rs:131-134` and
  erasure's empty-file fallback (`erasure.rs:377-386`) use `archive_compression()`; erasure still copies a
  source file's codec. `erasure.rs` is shared with the retention flow: announced before editing
- [ ] `ParquetStorage` doc comment says ZSTD; `CompressionType` has a doc line that it does not apply to
  archive files
- [ ] All tests green: `cargo test -p allsource-core archive_zstd_codec local_erasure archive_repack`

#### US-004: Decoded-byte file split [Backend]
As a tenant, I want every store-written file to stay within erasure's decoded limit so that erasure stays
serviceable after files shrink. Blocked by US-003.

- [ ] Test: `ArchiveOutput` splits on summed `total_byte_size`; atomic path refuses with the decoded-limit
  error, written first and failing
- [ ] Test: high-ratio payloads at the file limit stay within `MAX_DECODED_BYTES_PER_FILE` and erase;
  cold-tier restore over the limit errors and writes no file (file: `apps/core/tests/archive_decoded_split.rs`)
- [ ] `MAX_DECODED_BYTES_PER_FILE = 128 MiB` is one constant used by erasure (`erasure.rs:35, 374`) and
  `ArchiveOutput`
- [ ] All tests green: `cargo test -p allsource-core archive_output archive_decoded_split erasure`

#### US-005: Compaction decoded input cap [Backend]
As the operator, I want compaction input bounded by decoded bytes so that a snapshot's memory stays bounded
when files shrink. Blocked by US-002.

- [ ] Test: selection stops at the decoded cap before the compressed cap, written first and failing
- [ ] `max_input_decoded_bytes_per_snapshot` set to the value US-002 recorded
- [ ] All tests green: `cargo test -p allsource-core --test bounded_compaction`

#### US-006: Decoded admission term [Backend]
As the operator, I want hydration admission to count decoded bytes so that no tenant at or above the floor
is admitted more permissively than today. Blocked by US-002.

- [ ] Test: `needed_bytes` with the decoded term; env override; admission twin (file:
  `apps/core/tests/zstd_admission_twin.rs`), written first and failing
- [ ] `TenantArchiveSize.decoded_bytes` from the footer `tenant_archive_size` reads; `admit_hydration` maps
  it to `Archive::decoded_bytes` (`store.rs` admission mapping)
- [ ] `decoded_ratio` default equals US-002's value; `ALLSOURCE_RESIDENT_DECODED_BYTE_RATIO` overrides it
- [ ] Refusal log carries `archive_decoded_bytes`
- [ ] All tests green: `cargo test -p allsource-core hydration_admission zstd_admission_twin resident_bytes`

#### US-007: Explicit parquet features [Build]
As the operator, I want the workspace to name `snap` and `zstd` so that no build reads ZSTD files by
accident of defaults.

- [ ] `Cargo.toml:99` parquet line: `features = ["arrow", "async", "snap", "zstd"]`
- [ ] `cargo tree -e features -i parquet -p allsource-core` and the same for
  `tooling/allsource-inspect` list `parquet feature "zstd"`; output pasted in the commit body
- [ ] All tests green: `cargo test -p allsource-core archive_zstd_codec`

#### US-008: Writer scan and embedded build check [Integration]
As a reviewer, I want a test that fails when a new archive writer bypasses `archive_compression()` so that
the codec cannot regress silently. Blocked by US-003 and US-007.

- [ ] Test: scan self-test fixture with nested `use parquet::{…, basic::Compression}` and
  `Compression::SNAPPY` fails the scan, written first and failing
- [ ] Scan resolves `use` trees (parsed with `syn`, walking `UseTree`), skips `*_tests.rs`, files reached
  through `#[cfg(test)] #[path = …]` and inline `#[cfg(test)]` modules, and applies the three rules from the
  design's Testing section; `backup.rs` and `erasure_backup.rs` (flate2) out of scope
- [ ] `apps/core/tests/embedded_zstd_build.rs` with `required-features = ["embedded"]` writes and reads back
  a ZSTD file through `ParquetStorage`
- [ ] All tests green: `cargo test -p allsource-core --test archive_writer_scan` and
  `cargo test -p allsource-core --no-default-features --features embedded --test embedded_zstd_build`

#### US-009: Archive-copy acceptance run [Measurement]
As the operator, I want the archive copy repacked to ZSTD and hydrated so that design Acceptance 3 is
evidence. Blocked by US-002 through US-008.

- [ ] A second scratch copy of US-002's copy repacked with `allsource-repack-archive` built from the branch
- [ ] Hydration of the Snappy copy and of the ZSTD copy each load 245,956 events
- [ ] The ZSTD copy's admission `needed_bytes` is not below the Snappy copy's
- [ ] Both numbers, the file-size totals and the commands committed as
  `docs/reports/data/2026-12-05-parquet-zstd-acceptance.json` and indexed

### Calibration result

Measured on 2026-12-05 from a read-only copy of the production archive (69 tenants, 126 files, 874,294 rows,
379,095,961 bytes on disk, 1,405,296,888 decoded, all Snappy):
[2026-12-05-parquet-zstd-archive-ratios.json](../reports/data/2026-12-05-parquet-zstd-archive-ratios.json).
Summary only; per-tenant rows are withheld because tenant ids are customer emails.

| Figure | Value |
|---|---|
| Tenants at or above the 1 MiB decoded floor | 8 |
| file ÷ decoded: max, min, aggregate | 0.9203, 0.1653, 0.2694 |
| `decoded_ratio = ceil(16 × max)` | 15 |
| Files over `MAX_DECODED_BYTES_PER_FILE` | **1** |
| Decoded bytes per row, tenants above the floor | 152 to 7,556 |

**The flow stopped here (design Acceptance 1).** One existing file already declares more than 128 MiB decoded,
so it cannot be erased today either. The owner narrowed the flow: design r6 closes the erasure gap (decoded
limits, repair of that file, verified deletion of repack originals) and defers ZSTD. The stories below are
superseded and are replaced by a new plan once r6 is approved; US-001 and the calibration stand.

The 128 MiB compaction decoded cap is not confirmed. Design item 4 assumed it matches a 32 MiB Snappy input at
about 4×; at the minimum ratio, 0.1653, a 32 MiB input decodes to about 194 MiB, so the cap would bind under
Snappy for that tenant. The revised design sets the cap.

### Functional requirements
- FR-1: New and rewritten archive files are written with ZSTD level 3 through `archive_compression()`.
- FR-2: Existing Snappy files stay readable; a tenant with both codecs hydrates fully.
- FR-3: No store-written file declares more than `MAX_DECODED_BYTES_PER_FILE` decoded bytes.
- FR-4: Compaction input stops at either the compressed or the decoded cap.
- FR-5: For every tenant at or above the 1 MiB decoded floor, admission is never more permissive than today.
- FR-6: Every build that reads the archive enables `parquet/zstd` explicitly.

### Non-goals
- Re-encoding existing Snappy files outside compaction, repack or erasure.
- A codec config flag; ZSTD levels other than 3.
- Wiring `CompressionType` (Lz4) to Parquet.

### External actions (not beads)
- Design Acceptance 4, a post-deploy flush reporting `ZSTD(3)`: needs a deploy, which this flow does not do.
  Recorded in `docs/manual-and-external-actions.md`.

### Open questions
- The repair path for existing files over the decoded limit, and the compaction decoded cap: both go to a
  revised design (see Calibration result).
