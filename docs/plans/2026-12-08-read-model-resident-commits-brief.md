# Read-model commits out of Core's resident set: brief

Date: 2026-12-08. Starts from the
[design draft](2026-12-05-read-model-resident-commits-design-draft.md) split from the
[read-model retention design](2026-12-05-read-model-retention-design.md) and its open findings
(reviews r3a, r3b). Measurement:
[2026-12-08-resident-commits-prod-measurement.json](../reports/data/2026-12-08-resident-commits-prod-measurement.json).

## Problem

Core keeps every read-model commit (`allsource.read_model.committed`) in its resident event set
(`events`, the id/entity/type indexes). Nothing reads commits from there except a read-model
restore after a cache miss; read-model and view answers come from the cached `ReadModel`. The
cost lands on the owner's Fly bill: Core moved to 12 GB on 2026-12-08 with about 3 GB to spare
over the 7-day resident peak, and a further step down needs memory freed.

Measured in production on 2026-12-08 (Fly Prometheus, read-only):

- The trim pass rewrites archive files and never releases events already resident, so the
  running process kept every trimmed commit: `events` stayed flat from the 13:55Z pass to
  20:20Z. Core rehydrates lazily, so a drop after a restart proves nothing by itself; the day's
  three restarts compared stage for stage (measurement file, `restart_comparison`): the two
  before the pass each climbed back to the pre-restart count (about 303.4k) and ledger
  `events.resident` (7.26 GB) within 18 minutes. The first hydration after the pass, at the
  20:23Z downsize, sits at 284.8k and 5.28 GB 7–22 minutes later: 19,833 fewer entries (19,860
  trimmed, 27 net ingest) and 1.98 GB less, 100 KB per commit. Longhand's tenant is hydrated:
  its pre-trim commits alone would put an unhydrated count at or below 275.8k. The settled
  level is 22 minutes old and needs a re-read after a full day.
- Today: 284,786 resident events, ledger `events.resident` 5.28 GB, process RSS 6.43 GB,
  17 minutes after the restart with every tenant rehydrated.
- Commits still resident: about 10,500 (8,977 since each model's newest reset in the 2026-12-06
  archive copy, plus about 3,664 a week). No gauge splits `events` by type, so their bytes are
  bounded, not read: 0.79–1.05 GB, 15–20% of `events.resident`.
- Between restarts every new commit stays resident, pre-reset or not: 0.27–0.37 GB a week.

## Goal

A read-model commit costs Core memory only while it is in the storage batch and the broadcast
ring. Event-level answers are the same on a writer and its replicas, read-model and view
endpoints answer as today, and a gauge shows what commits cost so the effect is read, not
bounded.

## Approaches

1. **Commits never enter the resident set (chosen).** The draft's Phase A with the r3 findings
   resolved: one placement path for commits on every ingest path, restore reads storage's batch
   and in-flight files and then the archive, and a deduplicated `resident_commits` map only on
   stores whose archive cannot serve restore. Frees the 0.79–1.05 GB now and stops the weekly
   growth. Largest change: every ingest path, recovery, flush and restore.
2. **Release commits on trim.** After each trim pass, drop the trimmed commit ids from `events`
   and rebuild the indexes. Stops the pre-reset growth between restarts, leaves the 9–11k
   since-reset commits resident, and pays an index rebuild under the `events` write lock per
   pass, which the draft already rejected for the same reason.
3. **Measure first.** Ship only a per-type resident gauge and decide later. Cheap, but the
   bounds above already show a non-zero, growing share; the gauge goes into approach 1 as its
   acceptance instrument instead.

## Constraints

- Core is the database: WAL and Parquet durability unchanged, no new store.
- A commit's WAL append, version bump and storage append stay as today; no new external side
  effect (no webhook or broadcast on recovery or on followers, r3a-2, r3b-3).
- Restore never caches a model short of its entity version (A7), and stays inside the strict
  archive budget production runs with (805,306,368 decoded bytes, 60 s).
- Replicas and storage-less stores give the same event-level answers as a writer.
- The ingest hot path takes no new process-wide lock.

## Unknowns

| Unknown | Tier | What moves it up |
|---|---|---|
| Exact resident bytes of commits today | sand | a per-type resident gauge (in the design's acceptance) |
| Flush/restore completeness with concurrent flushes (r3a-1, r3a-7) | sand | a design that serialises or keys in-flight batches, and the concurrent-flush tests |
| Whether event search runs in production (r3b-2) | sand | read the running machine's env; the design filters commits either way |
| Replica memory with a shared archive (r3b-5) | sand | WAL-tail-only `resident_commits`, and a replica test over a refreshed WAL |
| RSS effect after deploy | water | the gauge plus `allsource_process_resident_bytes` for a week after deploy |
