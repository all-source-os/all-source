# Read-model commit retention: brief

Date: 2026-12-05. Evidence and options: [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md).

## Problem

Every read-model commit (`allsource.read_model.committed`) is an ordinary resident event. On Longhand's
tenant that is 28,836 commits, 440.9 MB of JSON and at least 1,296 MB of resident payload trees: 39% of the
tenant's payload memory and about 27% of Core's resident events. Only `restore_read_model` reads them; every
API answer comes from the folded model, which is 50.0 MB. 329.8 MB (74.8%) of the journal precedes each
model's last reset and can never affect an answer. The cost is Core's 16 GB machine ($96 of the $126/month
Fly bill), and restore of the active model replays 224.8 MB of JSON.

## Goal

Read-model commits stop costing resident memory, and history that no answer can reach stops costing disk
and restore time, with no change to the read-model or view wire contract. Done means: after a restart and a
tenant hydration, `allsource_resident_structure_bytes{structure="events"}` no longer includes any read-model
commit; every read-model and view endpoint returns the same rows, revisions, `reset_revision` and checkpoint
as before; a model evicted from the cache restores from the archive, including commits not yet flushed to
Parquet; and compaction removes a model's commits older than its newest reset.

## Approaches

1. **Commits durable but never resident, then trim before the last reset (chosen).** The commit goes
   through the WAL and storage as today but never into `events` or the index; hydration and WAL recovery
   skip it; restore reads the archive plus storage's pending batch; compaction drops rows below an entity's
   newest reset, and restore starts from that reset. Frees the 1.3 GB floor now and 74.8% of the journal on
   disk.
2. **Snapshot commits plus compaction.** Bounds journals that never reset too, but needs chunked snapshot
   events, crash atomicity across chunks, and ordering under the model lock. Deferred until a journal
   without resets grows; the active model's is 45.9 MB since its last reset.
3. **A dedicated latest-state file per model.** Removes the journal entirely but adds a second storage
   format to Core. Lost on size of change.

## Constraints

- Wire contract unchanged: `docs/contracts/latest-state/README.md` sections 3 and 4, including revisions that
  survive restarts and `409 view_reset`.
- Durability unchanged: a commit acknowledged to the client is in the WAL before the answer, and in Parquet
  before the WAL is truncated.
- OCC unchanged: `entity_versions` still tracks read-model entities, so `expected_revision` conflicts behave
  as today.
- No per-tenant compute moves into Core; this changes storage of Core's own read-model mechanism only.
- Compaction that drops rows archives first when a cold tier is configured, through the existing path.

## Unknowns

| Unknown | Tier | What moves it up |
|---|---|---|
| Restore reading storage's pending batch under the same budget and locks | sand | a test: commit, evict the model, restore before flush, compare revision and rows |
| WAL recovery buffering commits into storage without `events` | sand | a recovery test with a crash between commit and flush |
| Clients reading commits through `/api/v1/events/query` | sand | the read-cost caller table for `allsource.read_model.committed` over a week |
| Compaction knowing an entity's newest reset without parsing every commit twice | sand | a prototype over the archive copy, timed |
| `entity_snapshots` state already held for `read-model:*` entities | water | measure it on the archive copy before and after |
