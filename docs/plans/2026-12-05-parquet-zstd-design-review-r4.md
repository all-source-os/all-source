---
design: docs/plans/2026-12-05-parquet-zstd-design.md
design-sha256: superseded
verdict: findings
---

Resolution of r3:
- r3-1 (writer scan sources, `#[path]` test files): resolved for the `ArchiveOutput` field, the call-site check and the `*_tests.rs` / `#[cfg(test)] #[path]` exclusion; the change introduced new finding 1 below.
- r3-2 (build check proves the crate, not the feature): resolved. Embedded `required-features` round-trip test plus `parquet feature "zstd"` line check.
- r3-3 (cold-tier restore path missing from inventory): resolved. `storage.rs:614` / `write_atomic_parquet` and `cold_tier.rs:144`, `cold_tier_s3.rs:198` listed; Design 3 states the decoded refusal; Testing adds the cold-tier case.
- r3-4 (calibration dominated by small tenants' footers): resolved. Per-tenant print of file, column-chunk and decoded bytes, both ratios, maximum restricted to tenants at or above a 1 MiB decoded floor; new nit 2 below on the claim made for the tenants under the floor.
- r3-5 (existing files over decoded limit unrepairable): resolved. `archive-ratios` counts them; Acceptance 1 requires zero or a designed repair path.
- r3-6 (parquet version, core_nif): resolved. Context states resolved 59.3.0 and names `apps/mcp-server-elixir/native/core_nif` (`allsource-core = { version = "0.20" ...}`, `core_nif/Cargo.toml:21`).

1. should Testing (writer scan): the rule "no `Compression::` literal remains outside `archive_compression()`" fails on correct code. Two non-test files under `apps/core/src` use flate2's `Compression`, not parquet's, and neither is a `*_tests.rs` file or inside an inline `#[cfg(test)]` module. Evidence: `apps/core/src/infrastructure/persistence/backup.rs:13` (`use flate2::{Compression, ...}`), `backup.rs:55` (`compression_level: Compression::default()`); `erasure_backup.rs:11`, `erasure_backup.rs:186` (`GzEncoder::new(Vec::new(), Compression::default())`). Same failure class as r3-1: the scan will be loosened ad hoc when built. Fix: scope the literal rule to parquet's type, e.g. match `parquet::basic::Compression::` plus bare `Compression::` only in files that import `parquet::basic::Compression`, or name `backup.rs` and `erasure_backup.rs` as flate2 exemptions in the design.

2. nit Design 6 (calibration floor): "Below the floor the per-event term (`rows × 2048`) dominates" holds only for events under ~128 bytes on disk (`bytes × 16 < rows × 2048`). For large-payload tenants under 1 MiB decoded (a few dozen skill-text events) the byte term dominates, and those tenants' own file÷decoded ratio can exceed the calibrated maximum, so the decoded term can fall below today's Snappy byte term once ZSTD shrinks `bytes`. "Admission is never more permissive for any tenant than today" (Design 6) is then not strictly true below the floor. Evidence: `hydration_admission.rs:12-27, 66-69` (`max(bytes × 16, rows × 2048)`); design line 72-78. The slack is bounded by today's byte term for a sub-1 MiB-decoded tenant, so small. Fix: restate the guarantee as "for every tenant at or above the floor", and say the most a below-floor tenant can lose is its Snappy byte term (≤ 16 × its file bytes).
