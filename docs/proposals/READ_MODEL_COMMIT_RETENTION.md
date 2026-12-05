# Read-model commit retention

Status: proposal, 2026-12-05; step 0 measured the same day. Evidence: [text storage measurements](../reports/2026-12-05-text-storage-measurements.md).
Contract: [latest-state](../contracts/latest-state/README.md), [ADR-021](../adr/021-views-folded-by-query-service.md).

## Problem

Every `PUT /api/v1/read-models/{name}` commit, and every view commit Core makes itself
(`commit_core_read_model`), is ingested as an ordinary event, `allsource.read_model.committed`
(`apps/core/src/store_read_model.rs:322-388`). Nothing treats that event type differently afterwards:
hydration loads it into the resident `events` Vec, `/api/v1/events/query` returns it, and the
`entity_snapshots` projection folds it.

On Longhand's tenant (2026-12-05 archive copy):

| Measure | Value |
|---|---|
| Commits | 28,836 (the oldest in the sample is 2026-10-25) |
| Payload JSON | 440.9 MB, 15.3 KB per commit |
| Resident payload trees (floor) | 1,296.0 MB, 39% of the tenant's resident payload memory |
| Share of Core's resident events, all tenants (4.87 GB, 12-04) | about 27% |

The commits are read in one place only: `restore_read_model` replays a model's whole journal when the
model is not in the 32-entry, 64 MiB read-model cache (`store_read_model.rs:260-304`). Rows, changes and
pages are all served from the folded `ReadModel` (`rows`, `versions`, `revision`, `reset_revision`,
`checkpoint`), never from the commit events (`read_model_changes`, `:494-558`). A model's state is bounded
at 32 MiB and 100,000 keys; its journal is not bounded at all.

Two consequences follow:

1. **Memory.** The journal is held in memory twice: as commit events in `events`, and as the folded model
   in the cache. Only the second is ever read.
2. **Growth and restore cost.** The journal grows with every commit. A consumer that sees a new feed epoch
   rebuilds from position 0 and commits with `reset: true` (contract, `GET /api/v1/event-feed`), and the feed epoch
   changes on every Core restart and tenant eviction unless `ALLSOURCE_FEED_DURABLE_LOG` names the tenant
   (`store_feed.rs:34-58`). Production sets neither the variable in `apps/core/fly.toml` nor a secret of that
   name (`fly secrets list`, 2026-12-05). Each rebuild re-commits every row, and every commit before a
   reset is dead, yet stays resident and is replayed on every restore.

## Measured (step 0)

`allsource-inspect read-models` on the same archive copy replays each journal as `restore_read_model` does.
Raw output: [data/2026-12-05-read-model-retention-measurements.json](../reports/data/2026-12-05-read-model-retention-measurements.json).

| Model (entity hash prefix) | Commits | Resets | Journal | Before last reset | Folded state | Rows | Commits |
|---|---:|---:|---:|---:|---:|---:|---|
| `a1745f5e` | 6,317 | 5 | 224.8 MB | 178.9 MB | 20.4 MB | 28,174 | 11-24 → 12-05, active |
| `8ab9f528` | 21,915 | 7 | 182.2 MB | 150.9 MB | 13.4 MB | 15,255 | 10-25 → 11-24, none since |
| `3ee2d902` | 604 | 1 | 33.8 MB | 0 | 16.3 MB | 23,100 | 11-24 only, none since |
| **Total** | 28,836 | 13 | **440.9 MB** | **329.8 MB (74.8%)** | **50.0 MB (11.3%)** | 66,529 | |

- **Three quarters of the journal precedes a reset**, so nothing can ever read it. The folded state every
  API answer comes from is 11% of the journal.
- **Two of the three models stopped receiving commits on 11-24**, when the active one began. Their
  216 MB of journal belongs to models that look replaced; whether anything still reads them is not known.
- **13 resets:** 3 are model creations (each model's first commit: 10-25, and two on 11-24), 10 are
  rebuilds, on 10-26, 11-01, 11-06, 11-09, 11-15 (2), 11-25, 11-26, 11-27 and 11-30. Three fall on days Core
  restarted (11-06 from ca700c6e; 11-25 and 11-26 from Prometheus). 11-27 and 11-30 had no restart in
  Prometheus, so an eviction or the client caused them. The five before 11-23 predate Prometheus
  retention and are not matched.
- **No-op changes are 4.9%** (26,671 of 541,014; 20.4 MB). Dropping them is not worth the change to
  `changes` output, so it leaves the plan.
- Even without resets the active model's journal since its last reset is 45.9 MB for 20.4 MB of state:
  rows change about ten times each in eleven days. Option 4 matters for it.
- Restoring the active model today replays 6,317 commits, 224.8 MB of JSON. After option 3 it replays the
  commits since its last reset, 45.9 MB.

### The same shape in Longhand's own data

`team_queue.snapshot.chunk` is the tenant's largest event type: 1,969 chunks, 460.2 MB of JSON, 1.45 GB of
resident trees (floor), 43% of the tenant's resident payload memory. Longhand writes each snapshot as a new
entity, `team-queue:snapshot:<org>:<team>:<generation>`. There is one team with 226 generations; the newest
(18 chunks) was written on 2026-10-23, two days before the first read-model commit. **1,951 of the 1,969
chunks (99.1%) belong to superseded generations**, about 456 MB of JSON by the average chunk size.

Core cannot tell that a tenant's generation is superseded; Longhand can. The generic engine capability is
a per-tenant retention rule held as data: an event type, an entity prefix, and "keep the newest N
generations", applied by the same compaction drop path as option 3. Until then the scoped offline erasure
can remove the superseded generations once Longhand confirms they are unused.

Together, superseded read-model journal and superseded team-queue snapshots are about 785 MB of the tenant's
1.15 GB of payload JSON (68%), and roughly 2.4 GB of its 3.35 GB of resident trees by the same proportion.

## Options

| # | Change | Frees | Bounds growth | Tier |
|---|---|---|---|---|
| 1 | Turn on the durable feed log for tenants with read models | nothing now | restart- and eviction-driven rebuilds | `sand` |
| 2 | Keep commits out of `events`: durable in WAL and Parquet, never resident | ~1.3 GB (floor) on this tenant at once | no | `sand` |
| 3 | Drop commits older than a model's last reset | 329.8 MB of 440.9 MB of journal | yes, for models that reset | `rock` |
| 4 | Snapshot commits: fold the model into chunked snapshot events, drop commits before the snapshot | the rest | yes, for every model | `sand` |
| 5 | A dedicated latest-state file per model instead of an event journal | all of it | yes | `water`; only if 2–4 fall short |

### 1. Durable feed log

Config only: `ALLSOURCE_FEED_DURABLE_LOG` keeps the named tenants' feed epoch and positions across restarts,
so consumers stop rebuilding after every deploy. It does not free anything already stored. To learn before
enabling: its disk cost and boot cost for a tenant of 246K events, and whether eviction still changes the
epoch with the log on.

### 2. Commits durable but not resident

- `commit_model` ingests the commit through the WAL and storage as today, but does not push it into
  `events` or the index, and charges nothing to `events_resident`.
- Hydration skips `MODEL_EVENT` when it fills `events` for a tenant.
- `restore_read_model` already reads the journal from the archive (`visit_retained_entity`). It must also
  see commits written since the last Parquet flush: keep those in a small per-model pending list that the
  flush clears, or read storage's pending batch.
- `/api/v1/events/query` stops returning `allsource.read_model.committed`; the feed already excludes it
  (`store_feed.rs:401, 513`). The commits are internal; whether any client reads them that way is to be
  checked before the change, through the read-cost caller table.
- `entity_snapshots` stops folding `read-model:*` entities.

This is the change that pays for the Core downsize: it removes the largest single resident structure on
the largest tenant without touching the wire contract. The pattern exists already:
`compact_entity_tokens` (`store.rs:1547-1618`) releases an entity's events from memory while the WAL and
Parquet keep them, and `release_folded` (ca700c6e) does it for system events after a checkpoint.
`compact_entity_tokens` rebuilds the whole index under the write lock, so the commit path must avoid
`events` entirely rather than remove from it afterwards.

### 3. Trim history before the last reset

A reset commit clears `rows` and `versions` and sets `reset_revision` (`ReadModel::apply`, `:176-217`).
Nothing before it affects any answer, except the revision counter, which the reset commit's
`expected_revision` already carries. So:

- `restore_read_model` starts from the newest reset commit, seeding `revision` from its
  `expected_revision`, instead of requiring the journal from revision 0.
- Archive compaction drops `MODEL_EVENT` rows of an entity whose version is below that entity's newest
  reset, through the existing drop path in `compact_group` (41002b65).

The restore check ("read model journal is incomplete") then applies from the reset onward. Revisions stay
monotonic, so `changes?after=` cursors and the 409 `view_reset` answer behave as today.

### 4. Snapshot commits

For models that rarely reset, after N commits or when the journal exceeds a multiple of the model's bytes,
Core writes the folded model (`rows`, `versions`, `revision`, `reset_revision`, `checkpoint`, `ready`) as
`allsource.read_model.snapshot` events in chunks under the 240 KiB commit limit, sharing one snapshot id and
a chunk count. Restore starts from the newest complete snapshot. Commits below it are dropped as in 3. The
open points are chunk atomicity across a crash and the order of snapshot and commit under the model lock.

## Recommended order

1. **Option 2**, for memory now: the whole 1.30 GB (floor) of commits leaves the resident set, and the
   wire contract does not change. Validate with the `heap_replay` fixture plus a commit-heavy model, and
   `allsource_resident_structure_bytes{structure="events"}` after deploy.
2. **Option 3**: drops 329.8 MB (74.8%) of the journal on disk and cuts the active model's restore from
   224.8 MB to 45.9 MB of replay.
3. **Option 1**: before enabling, match the 10 rebuild dates against restarts and evictions from Core's
   logs; 3 of the 10 coincide with known restarts.
4. **Superseded team-queue snapshots**: Longhand confirms generations before 2026-10-23 are unused, then
   erase them; the per-tenant generation-retention rule follows as data, not as a Longhand-specific
   code path.
5. **Option 4**, for the active model's churn since its last reset (45.9 MB journal for 20.4 MB state).
6. Ask Longhand whether the two models idle since 11-24 are still read; if not, they can be deleted.

## Not decided here

- Whether `events/query` should keep serving commits from the archive for audit; nothing found depends on
  it.
- Retention for `team_queue.*`, the other 44%, which is tenant data rather than Core's own.
