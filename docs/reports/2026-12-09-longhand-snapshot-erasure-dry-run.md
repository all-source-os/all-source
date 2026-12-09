# Longhand snapshot erasure: dry run (2026-12-09)

Phase 0 of the [Longhand queue transition](../guides/LONGHAND_QUEUE_TRANSITION.md), run on a copy of the
production archive. Tracker: t-7e00c0. Procedure: [scoped erasure](2026-11-13-scoped-erasure.md).

## Result

- **Erasing Longhand's legacy team-queue snapshots cuts the tenant's resident payload trees by 60%**, from
  2,400,938,019 B to 949,782,593 B (floor, Core's `json_heap_bytes` estimator). Payload JSON falls from
  830.2 MB to 370.0 MB, and the tenant's archive on disk from 160,540 KiB to 106,360 KiB.
- **The scope is 2,184 events in 227 entities**, all `team-queue:snapshot:*`: 1,969
  `team_queue.snapshot.chunk` and 215 `team_queue.snapshot.manifest`, written 2026-08-07 to 2026-10-23.
  `allsource-erase preview` matched exactly 2,184 records, so those entities hold no other event types.
- **Stock `allsource-erase` refuses this archive.** One file, the 2026-04 compaction snapshot
  (29,568,604 B on disk), declares more than erasure's 128 MiB decoded limit. With the limit at 256 MiB
  the run completed; this branch makes that the limit.
- **Only the `team_queue` namespace changed**: 39,005 events before, 36,821 after. Every other
  namespace's event count and payload bytes are identical.

## Method

| Step | Detail |
|---|---|
| Copy | `fly ssh sftp get -R` of `/app/data/storage/onboard-control-plane-at-technical-leaders-com` (164,366,038 B, 24 Parquet files) and `/app/data/wal` (two empty segments), 2026-12-08 ~23:00Z, while Core was running |
| Filesystem | An APFS sparse image. On exFAT, macOS writes `._*` AppleDouble files beside each file and `allsource-erase` refuses them as unknown copies |
| Scope | `allsource-inspect events --event-type-prefix team_queue.snapshot --keys` listed the entity ids; the manifest names those 227 ids, the copy's `wal_dir` and `storage_dir`, `backup_dir: null` and no external copies |
| Preview | 16 files, 231,465 records, 2,184 matches, inventory `fa9d4898…` |
| Apply | `phase: verified`, 0 matches, 229,281 records (231,465 − 2,184), `local_copies_verified: true` |
| After | `allsource-inspect` reopens the store with 229,247 events (231,431 − 2,184) and finds no `team_queue.snapshot.*` event |
| Memory | `allsource-inspect text-storage` on the untouched copy and on the erased copy |

Tools were built from `main` at `2e2f6032`; the run used `allsource-erase` with the decoded limit raised
to 256 MiB, which is the change on this branch.

## Production run

Not done. It needs:

1. A deployed Core image that ships `/app/allsource-erase` with the 256 MiB limit; earlier images ship
   no `allsource-erase`. The procedure is [Offline erasure on Fly](../runbooks/OFFLINE_ERASURE.md).
2. The owner's go-ahead for a stop window: every tenant is unavailable while Core is stopped.
3. A Fly volume snapshot of `allsource_data` first, as the rollback.
4. `allsource-erase preview`, then `apply <inventory> --writers-stopped`, against `/app/data/wal` and
   `/app/data/storage`, with `backup_dir: null` (the volume has no backup directory).
5. Core restarted, then `allsource_resident_structure_bytes{structure="events"}` compared with the value
   before the stop.

## Limits

- The copy was taken from a running Core; compaction or a checkpoint could have changed files during the
  copy. The production preview reinspects the live files and binds apply to them.
- Resident figures are a floor from Core's estimator, not allocator bytes.
- Preview counts 34 more records than the store opens (231,465 against 231,431); the difference is the
  same before and after, and is not explained here.
- Peak memory of the rewrite on the Fly machine is not measured. Erasure buffers a whole row group, so it
  scales with the largest file's decoded size, about 145 MB of text for the 2026-04 snapshot.
