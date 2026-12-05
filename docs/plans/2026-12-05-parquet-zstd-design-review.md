---
design: docs/plans/2026-12-05-parquet-zstd-design.md
design-sha256: 96c574bb7f010adadf9ec5c0b760169581d53a9c17f2dd1b61e7380fa4183871
verdict: clean
---

Resolution of r4:
- r4-1 (writer scan trips on flate2 `Compression`): resolved. Testing scopes the literal rule to `parquet::basic::Compression::` plus bare `Compression::` only in files importing parquet's type, and names `backup.rs` / `erasure_backup.rs` as flate2, out of scope. `grep -rnE "Compression|ZstdLevel" apps/core/src`: the only non-test bare `Compression::` literals in parquet-importing files are `archive_repack.rs:134` and `erasure.rs:384`, both replaced by Design 1; `storage.rs:131,143,153` are fully qualified and replaced by Design 1; `storage.rs:2188` sits inside `#[cfg(test)] mod tests` (`storage.rs:2027-2028`), stripped by the scan.
- r4-2 (calibration floor guarantee overstated): resolved. Design 6 now limits the guarantee to tenants at or above the floor and bounds a below-floor tenant's loss at its Snappy byte term (≤ 16 × file bytes); the Semantic ISA check reads "for every calibrated tenant", consistent.

1. nit Testing (writer scan): "a file that imports `parquet::basic::Compression`" must match nested use trees. Every parquet import of the type in Core is nested, never the literal path, so a substring match for `parquet::basic::Compression` finds no file and the bare-literal rule passes vacuously on exactly the files it guards. Evidence: `erasure.rs:16-20` (`use parquet::{ arrow::{...}, basic::Compression, ... }`), `archive_repack.rs:9` (`use parquet::{..., basic::Compression};`), `archive_output.rs:5` (`basic::Compression,` inside a `use parquet::{` tree). Fix: state that the import check resolves use trees (e.g. parse with `syn` and walk `UseTree`, or match `basic::Compression` within a `use parquet::` statement), and add a scan self-test: a fixture file with a nested import and `Compression::SNAPPY` must fail the scan.
