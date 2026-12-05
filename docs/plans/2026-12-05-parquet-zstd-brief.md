# Parquet ZSTD: brief

Date: 2026-12-05. Evidence: [text storage measurements](../reports/2026-12-05-text-storage-measurements.md).

## Problem

Core writes every Parquet archive file with Snappy (`storage.rs:131,143,153`, `archive_repack.rs:134`).
On Longhand's tenant, the same payload column measured 180.3 MB with Snappy and 57.5 MB with ZSTD level 3;
skill payloads 29.5 MB against 6.5 MB; team-queue payloads 50.4 MB against 15.6 MB. Disk, backups, archive
reads during hydration and every archive scan pay for the larger files.

## Goal

New and rewritten archive files are written with ZSTD level 3, so the archive shrinks about 3× as flushes,
compaction and repacks rewrite it, while every existing Snappy file stays readable and a rollback needs no
data change.

## Approaches

1. **One archive codec constant, ZSTD level 3, used by flush, compaction and repack (chosen).** Erasure
   keeps copying its source file's codec.
2. **A config flag defaulting to Snappy.** Lost: nothing would change until someone set it, and the
   measured ratio is the reason to change.
3. **ZSTD level 9 or 19.** Lost: level 9 gained 6% over level 3 on skill text at a much higher write cost;
   flushes run on the ingest path's timer.

## Constraints

- Readers handle each column chunk's codec, so mixed archives must read as today.
- The `parquet` crate's `zstd` feature must be enabled in every build that reads the archive, including
  older releases a rollback would run.
- No change to the Parquet schema, file names or the WAL.

## Unknowns

| Unknown | Tier | What moves it up |
|---|---|---|
| Hydration time with ZSTD files | sand | time `ensure_tenant_loaded` on the archive copy, Snappy against ZSTD rewrite |
| Flush cost on the ingest path | rock | ZSTD 3 compresses at hundreds of MB/s; flushes write at most one batch |
| Older releases reading ZSTD | rock | `parquet` default features include `zstd` in the workspace (`Cargo.toml:99`) |
