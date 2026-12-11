# Core without whole-tenant lockout: design (S4 shaping)

Date: 2026-12-11. Status: **draft, not approved.** Design approval is the owner's decision.
Origin: the 2026-10-24/25 outage follow-up "Stop whole-tenant lockout", classed sand by the owner
on 2026-12-11. Parent: S4 "no full-history reads" in the
[core memory bound design](2026-11-12-core-memory-bound-design.md#direction-s2s4-and-eviction-not-approved-here).
Code references are to `origin/main` at `ddb48792`.

## Owner decisions (2026-12-11)

These answer four questions from the first draft. They are decisions on those questions only; the
design as a whole is not approved.

1. **`total_count` on the archive path: exact or refuse.** The response format does not change. A
   scan that runs out of budget returns 503 `archive_scan_incomplete` with a resume token
   ([total_count](#total_count)).
2. **Aggregates may lag.** Stats, streams, stream sizes and event types may be served from a
   per-tenant cached fold with bounded lag (S4-4).
3. **The legacy feed flag stays.** `ALLSOURCE_FEED_NARROW_INDEX=0` is kept for rollback; on a
   tenant whose hydration is refused it returns a typed per-request refusal instead of loading
   the tenant (S4-5).
4. **Sequence.** Design review first. After owner approval, lane A builds S4-0.

## Problem

On 2026-10-24 one tenant could not read for about nine hours. Core refused to hydrate it because
its archive estimate exceeded available memory:

- `admit_hydration` (`apps/core/src/store.rs:2096-2135`) takes the larger of archive bytes × 16
  and footer rows × 2,048, adds a 1 GiB reserve, and refuses when that exceeds
  `memory::available_bytes()` (`infrastructure/persistence/hydration_admission.rs:19-30,66-96`).
- The refusal is per tenant. `ensure_tenant_loaded` is the gate in front of every resident read,
  so every read of that tenant fails with `503 archive_hydration_refused`, including reads that
  need a few events.
- Only one shape routes around it: an entity-scoped event query falls back to an archive read of
  that entity (`store.rs:2808-2817`, `:2936-2989`).

The runbook records the result as a known limit: a non-entity-scoped query of a tenant whose
retained history exceeds the machine stays refused
([CORE_MEMORY_AND_COMPACTION.md, Known limits](../runbooks/CORE_MEMORY_AND_COMPACTION.md#known-limits)).
The same runbook states the invariant this design completes: "no single request allocates memory
proportional to a tenant's history".

## Invariant

> **I-L. No single request requires whole-tenant residency.** Hydration is an optimisation. When
> it is refused, every read shape is answered from a bounded or streamed archive read. A refusal
> fails one request with a typed error naming the limit it hit; it never makes a tenant
> unreadable.

Two corollaries the slices must hold:

- **I-L1.** `ArchiveHydrationRefused` never reaches a client. It is an internal signal that picks
  the archive path. The errors a client can see are the per-request budget refusals in
  [Errors](#errors).
- **I-L2.** The archive path and the resident path return the same bytes for the same request on
  the same data, within the documented behaviour changes. A differential test proves it per
  shape.

## Which read shapes need whole-tenant residency today

Hydration is reached from three places only: `query_window_scoped_ordered` (`store.rs:2800-2820`),
`read_tenant` (`store.rs:3359-3374`) and the legacy feed branch (`store_feed.rs:620-627`). Every
row below traces to one of them, or to none.

| # | Shape | Route / caller | Path to residency | On refusal today |
|---|---|---|---|---|
| 1 | Event query by `entity_id` | `GET /api/v1/events/query` (`infrastructure/web/api.rs:582-742`), `get_entity_state` (`api.rs:957`, via `entity_state_at`, `store.rs:3146-3180`), snapshot fold, GraphQL `events` with an entity (`api.rs:2117-2155`) | `query_window_scoped_ordered` | falls back to `query_window_from_archive` (`store.rs:2936`) |
| 2 | Event query by `event_type` | same route, GraphQL | `query_window_scoped_ordered`, type index (`store.rs:2857-2862`) | **503, tenant-wide** |
| 3 | Event query by `event_type_prefix` (tolerant) | same route | type-prefix index (`store.rs:2863-2866`) | **503, tenant-wide** |
| 4 | Event query by time window or payload filter only (full scan) | same route | full scan of resident events (`store.rs:2867-2870`) | **503, tenant-wide** |
| 5 | Tenant stats | `get_stats` (`api.rs:997-1004`) → `stats_for_tenant` (`store.rs:3692`) | `read_resident_tenant` → `read_tenant` | **503, tenant-wide** |
| 6 | Stream listing and stream sizes | `stream_listing` (`api.rs:1205-1243`) → `list_streams_for_tenant` (`store.rs:3314`), `stream_sizes` (`store.rs:3415-3500`) | `read_tenant` | **503, tenant-wide** |
| 7 | Event types | `list_event_types` (`api.rs:1293-1312`) → `list_event_types_for_tenant` (`store.rs:3651`) | `read_resident_tenant` | **503, tenant-wide** |
| 8 | Event feed, legacy mode | `ALLSOURCE_FEED_NARROW_INDEX=0` (`store_feed.rs:107-115`, `:620-627`) | `ensure_tenant_loaded_with_integrity(tenant, true)` | **503, tenant-wide** |

Shapes that already avoid residency:

| Shape | Path | Bound today |
|---|---|---|
| Event feed, narrow index (default) and durable feed log | `ensure_narrow_feed` (`store_feed.rs:508`), `build_durable_feed` (`:405-506`), `scan_feed_keys` (`storage_feed.rs:32`) | No payloads resident. The index holds id, interned type and entity, and a file/row locator per event: O(events) memory, not measured. The key scan runs under the strict budget, so a tenant past it is refused. |
| Read-model commit and restore | `store_read_model.rs:421-470,606-616` | feed head plus `visit_retained_entity` under the strict budget |
| Views (definitions, rows, changes) | `store_view.rs:460,596` | feed head only; rows are folded by the Query Service (ADR-021) |
| Strict retained entity (`integrity=retained-entity-v1`) | `retained_query.rs:13`, `store_strict_read.rs:37`, archive work pool (`archive_work.rs:73-90`) | strict budget, ≤ 1,001 events, 2 MiB encoded |
| Strict retained prefix (`integrity=retained-prefix-v1`) | `api.rs:627-636,709-711`, `store_prefix_read.rs:14` | strict budget; rows and decoded bytes are counted cumulatively, so a large tenant is refused per request |
| Event history | `store_history.rs:36-173` | strict budget and response budget |
| Conditional append | `prepare_http_append` (`store.rs:2071`), `ensure_version_for_entity` (`:2011-2048`) | per-entity version manifest; never hydrates |
| Core projections (`GET /api/v1/projections`) | global engine projections fed at ingest | not a per-tenant read; per-tenant projection compute lives in the Query Service over the feed (CLAUDE.md) |

Unscoped reads that never hydrate. They read only what is resident, across tenants, and so are
silently partial for a cold tenant. They cannot lock a tenant out, so I-L does not cover them;
whether they belong in this design is open ([Open questions](#open-questions-for-the-owner)):
`list_entities` (`api.rs:744-766`), `detect_duplicates` (`api.rs:841-865`), `sync_pull_handler`
(`api.rs:2328-2359`), analytics (`application/services/analytics.rs:220,328,423,439`), replay
(`application/services/replay.rs:186`), GraphQL without `tenant_id`.

## Per shape: the archive path, its bound and what changes

Bounds use the existing numbers: `ArchiveReadLimits::default()` (`archive_budget.rs:30-45`:
4 s, 50,000 files, 32 MiB per file, 256 MiB compressed, 128 MiB decoded text) and the measured
8.25× decode heap factor recorded beside it. Reads use batch size 256
(`storage_retained_entity.rs:122-125`). `MAX_QUERY_PAGE` is 10,000 (`api.rs:65`).

**Streamed scan.** Rows 2–4 share one mechanism, the generalisation of
`visit_retained_prefix` (`storage_retained_entity.rs:39`):

- Visit the tenant's files, newest month partition first for `order=desc`, oldest first for asc
  (partition directories are named by flush time, `storage.rs:653`, so they order record time only approximately and serve as a pruning hint, not an ordering guarantee).
- Skip row groups by column statistics: `event_type` for rows 2–3 (`row_group_may_hold_entity`,
  `storage.rs:1936`, is the pattern), `timestamp` min/max for row 4 and for `since`/`until` on all
  rows.
- Decode surviving row groups 256 rows at a time, apply `apply_filters` (the resident predicate,
  as the entity fallback already does) and keep the best `offset + limit` matches in a bounded
  heap ordered by `compare_query_order`.
- Merge events still only in memory (storage pending, WAL-recovered) exactly as the entity
  fallback does today.

| # | Shape | Archive path | Memory bound | What changes |
|---|---|---|---|---|
| 1 | entity | exists (`storage.rs:1126`) | today **unbounded by budget**: `load_entity_events_for_tenant` takes no `ArchiveReadBudget` and collects the entity's whole history into a `Vec`. Proposed: one batch + `offset + limit` events, budget-checked | none for normal entities; a very large entity gets a typed refusal instead of an unbounded allocation |
| 2 | `event_type` | streamed scan, type statistics | one decoded batch (256 rows × 8.25 × row text) + `offset + limit` ≤ 10,000 retained events + the response | latency grows with files whose stats admit the type, not with the page. `total_count` becomes exact only when the scan completes inside budget; see [total_count](#total_count) |
| 3 | prefix (tolerant) | streamed scan, prefix as a range on type statistics | same as 2 | same as 2 |
| 4 | time window / payload filter | streamed scan, timestamp statistics; a payload filter alone admits every row group | same as 2 | a payload-filter-only query over a large tenant is the shape most likely to hit the I/O budget; it gets a resumable refusal, not a 503 for the tenant |
| 5 | stats | fold over narrow columns (`event_type`, `entity_id`, `timestamp`) without payloads, or over the durable feed log records | O(distinct entity ids + distinct types), not O(events) | first call costs a full narrow scan; the result is a per-tenant cached fold (owner decision 2), refolded when `cache_generation` moves or when it is older than a fixed refresh interval, so its lag behind ingest is bounded by that interval. The Plan names the interval |
| 6 | streams / stream sizes | same fold; sizes need per-event byte length, which is a column-chunk statistic, not a decode | O(distinct entity ids) | same as 5; `complete: false` keeps its meaning (`store.rs:4119`) |
| 7 | event types | same fold | O(distinct types) | same as 5 |
| 8 | legacy feed | the `ALLSOURCE_FEED_NARROW_INDEX=0` branch stays for rollback (owner decision 3); when hydration is refused it returns `archive_scan_refused` for that request | none beyond today's warm path | with the flag set, a tenant that fits behaves as today; a tenant that does not fit gets a per-request refusal instead of a tenant-wide 503 |

### total_count

The resident path reports an exact pre-window `total_count` (`store.rs:2885-2887`). A streamed scan
can count without retaining (O(1) memory per match) but its time still grows with history.

**Exact or refused** (owner decision 1). The scan counts every match. If the I/O or time budget
runs out, it refuses with `archive_scan_incomplete` and a resume token; the next attempt continues
from the token. When it succeeds, the response bytes equal the resident path's. The response
format does not change, so no SDK changes. A lower-bound `total_count` with a new flag was
considered and not chosen.

### Budget semantics for scans

The strict limits count rows and decoded bytes cumulatively (`budget.rows`, `budget.compressed`,
`storage_retained_entity.rs:100-114`), which is right for a read that retains what it decodes and
wrong for a streamed scan, whose peak is one batch. `version_index_limits` (`store.rs:1964-1970`)
already makes that distinction for the version fold: it lifts `max_rows` and
`max_uncompressed_bytes` and keeps compressed bytes as the I/O bound. Streamed scans use the same
rule: the memory bound is per batch plus the retained window; the cumulative bound is compressed
bytes and time.

### Errors

| Error | When | Status |
|---|---|---|
| `archive_scan_incomplete` | a streamed scan ran out of I/O or time budget; carries `stopped_by`, `resume` (file path and row of the last visited batch, opaque to clients) | 503 + `Retry-After: 1`, matching `archive_index_incomplete` |
| `archive_scan_refused` | the request cannot be bounded (an entity whose history alone exceeds the per-request event cap), or the legacy feed flag is set and hydration was refused | 422 for an unbounded entity; 503 + `Retry-After: 30` for the legacy feed, matching today's hydration refusal |
| `archive_hydration_refused` | internal only after S4-1; never serialised | none |

## Slices

Each slice ships alone, keeps I5 (output unchanged) for every request it does not touch, and adds
one scenario to the S1 heap_replay harness (`apps/core/examples/heap_replay.rs`,
`tooling/core-heap-replay/`).

**The reproduction, shared by every slice: the `lockout` scenario.** The fixture's largest tenant
is pinned at Longhand's 201,785 events (`tooling/core-heap-replay/shape.toml`). The scenario
injects an available-memory value below that tenant's admission estimate and above every other
tenant's, which is the 2026-10-24 shape: one large tenant, a machine that cannot hold it. It then
runs the replay set for the large tenant with each shape in the inventory, and records status and
peak live heap. Gates: `lockout_no_tenant_503` (no request returns `archive_hydration_refused`),
`lockout_peak_bounded` (peak live heap during the large tenant's requests stays under a ceiling
frozen from the slice's first run), and `lockout_differential` (archive-path response bytes equal
the resident-path bytes from the `main` scenario for the same request, per I-L2).

| Slice | Content | Test that reproduces 2026-10-24 | Tier | What moves it up |
|---|---|---|---|---|
| **S4-0** | Memory-probe seam. `memory::available_bytes()` returns `None` off Linux (`observability/memory.rs:27-30`), so admission admits everything on the darwin harness host and the outage cannot be reproduced there. Add an injectable probe on `EventStoreConfig`, unset in production, and the `lockout` scenario with its gates, expected to **fail** on main for rows 2–8. Built by lane A, which owns the admission code, after owner approval (owner decision 4). | the scenario itself: on main it records 503 for shapes 2–7 and passes for shape 1 | rock | lane A's choice of where the seam sits |
| **S4-1** | Typed refusal and negative cache. `ArchiveHydrationRefused` becomes internal; each hydrating caller picks its archive path or returns a per-request error. Cache a refusal per tenant until its archive size or available memory moves, because each refused request today re-opens every footer (`storage.rs:1382-1400`, ~0.2 ms per file by the runbook). | `lockout` asserts no `archive_hydration_refused` body; a counter shows one footer walk per refusal-cache window, not one per request | rock | S4-0 merged |
| **S4-2** | Entity fallback under budget. `load_entity_events_for_tenant` takes an `ArchiveReadBudget`, streams batches and keeps only the window. | `lockout` with an entity holding 50,000 events: peak under ceiling; today's path allocates the whole entity | rock | none; the code path exists and has a test (`query_window_cost_does_not_grow_with_entity_history`, `store.rs:7324`) to extend |
| **S4-3** | Streamed scan for rows 2–4 (type, prefix, time window, payload filter) under per-batch budget semantics, with exact-or-refused `total_count` and the resume token. | `lockout` for each of the three selectors returns 200 or `archive_scan_incomplete` whose resume reaches 200, `lockout_differential` passes, peak under ceiling | sand | measuring how many row groups statistics prune on the fixture (compaction sorts by timestamp, `compaction.rs:1136`, so timestamp pruning is expected to work and type pruning is not known) |
| **S4-4** | Aggregates without residency for rows 5–7: one narrow-column or feed-log fold, cached per tenant with bounded lag. | `lockout` for stats, streams, stream sizes and event types returns 200 with the same body as `main` once the fold is fresh; a test pins that the lag never exceeds the refresh interval | sand | the refresh interval chosen in the Plan; whether stream byte sizes can come from column-chunk statistics or need a decode of the payload column's lengths |
| **S4-5** | Keep the legacy feed branch (row 8) for rollback and make a refused hydration on it a typed per-request refusal. | `lockout` with `ALLSOURCE_FEED_NARROW_INDEX=0` returns `archive_scan_refused` for the large tenant and today's bytes for the others | rock | none |
| **S4-6** | Feed index memory. The narrow index is O(events) for the tenant. Measure its bytes per event on the fixture through the S1 ledger's `feed_index` owner, then decide whether it needs paging. | `lockout` reports `allsource_core_ledger_owner_bytes{owner="feed_index"}` for the large tenant | water | the measurement; its output is a classification of this slice |

Order: S4-0, then S4-1. S4-2 to S4-5 are independent of each other after S4-1. S4-6 can run any
time after S4-0.

**End-to-end check for the whole set.** With S4-0 to S4-5 in, a tenant whose admission estimate
exceeds available memory answers every shape in the inventory through the real v1 router (the
legacy feed flag, when set, refuses per request), and the `lockout` scenario shows it with zero
`archive_hydration_refused` responses. That is the job a
human could not do on 2026-10-24.

## Not changed

- Hydration and the warm path stay. A tenant that fits is served exactly as today; the archive
  path runs only when admission refuses.
- Admission arithmetic, the eviction policy and the S1 digests (`eviction_policy_unchanged`).
  S4-1 changes what admission's callers do with a refusal, not admission itself.
- Ingest and conditional append.
- The Query Service, views and read-models.

## Alternatives rejected

- **Hydrate after evicting other tenants.** `admit_hydration` already rejects this
  (`store.rs:2090-2095`): it trades warm tenants for a load that may still not fit, and freed
  pages may not return to the kernel.
- **Raise the machine.** It moves the line; Known limits says so. Customer tenants keep events
  forever (`subscription.go`, `RetentionDays: -1`), so the line is crossed again.
- **Partial hydration (load the newest N events).** Every resident index then answers wrongly for
  older events with no signal; a short answer looks like a complete one.
- **Route large tenants to the strict `integrity=` protocols only.** Those protocols refuse on
  cumulative budgets and require client changes; the tolerant shapes are what clients call.

## Security and privacy

- Every archive path takes the tenant from the request's enforced tenant, as
  `query_window_from_archive` does (`store.rs:2944-2951`), and applies `ReadScope`.
- The resume token is opaque and is validated against the tenant it was issued for; it carries a
  file path and row, which must not let one tenant name another tenant's files.
- No event content enters the repo; the harness fixture is synthetic.

## Open questions for the owner

- **Which request shapes failed on 2026-10-24 is not established.** The inventory shows shapes
  2–7 fail tenant-wide. The outage logs would show which ones the client called, and so which
  slice closes the outage class first. The production logs were not read for this design.
- **The scope of reads with no tenant is undecided.** `list_entities`, `detect_duplicates`,
  `sync_pull`, analytics and replay (and GraphQL without a tenant) read only resident events,
  across tenants, and are partial for a cold tenant. This design does not cover them; whether
  they join it or get their own design is the owner's call.

## Confidence

| Piece | Tier | What moves it up |
|---|---|---|
| Inventory of hydrating shapes | rock | built from the three callers of `ensure_tenant_loaded*`; a reviewer re-running the caller grep |
| Streamed scan bound (one batch + window) | sand | S4-3's peak measurement in `lockout` |
| Statistics pruning on real archives | water | one run of the scan over the fixture with a pruned-row-group counter |
| Aggregates from narrow columns | sand | S4-4's differential test |
| Feed index size | water | S4-6's ledger reading |
