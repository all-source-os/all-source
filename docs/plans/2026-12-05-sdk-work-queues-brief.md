# SDK work queues: brief

Date: 2026-12-05.

Source: `docs/proposals/QUEUES_ON_CORE.md` and `docs/proposals/READ_MODEL_COMMIT_RETENTION.md` on the
branch `feat/skill-storage-measurement` (PR #455) until it merges; read them with
`git show origin/feat/skill-storage-measurement:docs/proposals/QUEUES_ON_CORE.md`.

## Problem

Clients build work queues on Core from raw events, and the SDKs give them no other shape. Longhand's team
queue, measured on a copy of its tenant archive (2026-12-05):

- 7,557 items, 4.9 events each; 4,882 items enqueued and never claimed, 842 of them from September.
- 1,969 whole-queue snapshot chunks, 460.2 MB of JSON, 99.1% superseded generations: 33× the queue's own
  lifecycle data, and 1,488.5 MB of Core's resident memory (44% of the tenant).
- About 7 items change a day; the queue is read 13.4K times a day (`lh.team_queue`, 26.4 MB/day), about
  1,800 reads per changed item.

The cost lands on Core's RAM (16 GB machine, $96 of the $126/month Fly bill) and on gateway egress.

## Goal

A client gets a work queue from any of the four SDKs with one call, and the SDK gives it the shape Core
serves cheaply: item lifecycle events with OCC claims, an open-set declarative view whose rows are only
the open items, workers that wait on view changes instead of polling, payload references instead of
inline documents, stale-item expiry and leases in the claim payload. Done means a worker using the
TypeScript SDK can enqueue, claim, complete, fail and expire items against a local Core and Query Service,
two workers racing for one item produce exactly one claim, an idle worker makes one request per wait
window, and the Go, Python and Rust SDKs pass the same contract fixtures.

## Approaches

1. **SDK queue API over existing Core primitives (chosen).** `queue(name).enqueue / work / list / sweep`,
   specified as a new section of the SDK contract with fixtures in `sdks/contract/fixtures/`, built on
   `POST /api/v1/events` with `expected_version`, `PUT /api/v1/views/{view}`, view pages and
   `changes?wait`. No Core change needed to ship it; the efficiency it reaches is bounded by the two
   dependencies below.
2. **A Core-native queue resource** (`/api/v1/queues/...` with server-side claim and lease expiry). Fewer
   round trips, but a new stateful subsystem in Core, which `CLAUDE.md` keeps to events and opaque
   metadata. Lost on scope and on duplicating what views already do.
3. **Documentation only.** A guide telling clients the shape. Lost: Longhand already had every primitive
   and still built snapshots and polling; the shape has to be in the SDK.

## Constraints

- SDKs stay standalone HTTP clients (`CLAUDE.md`, isolation): no SDK imports from `apps/` or `crates/`.
- One wire shape for four SDKs: every request is a contract fixture all four suites consume.
- Views are folded by the Query Service and stored in Core (ADR-021); the queue view uses only the
  operations the latest-state contract lists.
- Payloads at most 4 KB; progress events coalesced to one per item per minute; every request carries
  `X-Allsource-Caller: queue.<name>`.
- No time estimates; confidence as rock, sand, water.

## Dependencies (separate flows)

- **Read-model commit retention** (Core): the open-set view is a read model, and today every commit stays
  resident forever. The SDK can ship first; the memory target needs that flow.
- **Push through the gateway:** the gateway proxies neither Core's WebSocket stream nor a server-sent form
  of view changes. Without it reads improve ~40×; with it ~1,000×.

## Unknowns

| Unknown | Tier | What moves it up |
|---|---|---|
| View key ordering with `rank` as a lexical string | sand | a fixture test paging two lanes with zero-padded ranks |
| `status` transitions covering re-claim after an expired lease | sand | a Query Service reducer test with `claimed → claimed` |
| Mapping Longhand's `records_removed` and `requeued` | water | an answer from Longhand on what each means |
| View fold lag under a burst of claims | sand | an integration test: 50 enqueues, 4 workers, count 409s and wait time |
| Whether `work()` should hold one long-poll per lane or one per queue | sand | the integration test above with two lanes |
