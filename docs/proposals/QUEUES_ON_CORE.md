# Work queues on Core, through the SDKs

Status: proposal, 2026-12-05. Evidence: [read-model commit retention](READ_MODEL_COMMIT_RETENTION.md),
[text storage measurements](../reports/2026-12-05-text-storage-measurements.md),
[infra costs status 2026-12-04](../reports/2026-12-04-infra-costs-status.md).

## Problem, measured

A work queue asks for three things an append-only log does badly: a mutable "what is open now" set, a
"give me the next item" read, and an answer to "did anything change" that costs nothing when nothing did.
Longhand's team queue built each of those on top of events, and each one became the largest cost in its
tenant.

Longhand's tenant, archive copy of 2026-12-05:

| Measure | Value |
|---|---|
| Work items | 7,557, 4.9 events each (37,036 lifecycle events, 13.8 MB of JSON) |
| Whole-queue snapshots | `team_queue.snapshot.chunk`: 1,969 chunks, 460.2 MB of JSON, 1,451 MB of resident trees; 226 generations of one team, 99.1% superseded |
| Queue's share of resident payload memory | 1,488.5 MB, 44% of the tenant; 197 KB per item |
| Items whose newest event is `enqueued` | 4,882, never claimed; 842 from September, 2,421 from October, 1,619 from November |
| Items finished | 225 `completed`, 196 `dismissed`, 697 `dead_lettered` |
| Items changed, 11-25 to 12-04 | 74, about 7 a day |
| Queue reads (`lh.team_queue`, Prometheus, 7 days to 12-04) | 93,886 requests, 185 MB: 13.4K a day for about 7 changed items |

So the queue is read about 1,800 times per changed item, stores 33 times its own lifecycle data in
snapshots nobody reads, and keeps a backlog that never expires. None of that is a property of the
event store. It comes from the shape the client gave the queue, and the SDKs give clients no other shape.

## What goes where

| Queue concern | Put it in | Not in |
|---|---|---|
| An item's history | Events on its own entity `queue:<queue>:item:<id>`, from a fixed vocabulary | One event per field change or progress tick |
| Who holds an item | An optimistic append: `claimed` with `expected_version` of the item entity. One writer wins; the rest get 409 and move on | Locks, a coordinator, or a whole-queue rewrite |
| Leases | `lease_until` in the `claimed` payload; a claimer treats an expired lease as free. No timer in Core | Heartbeat events every few seconds |
| The open set | A declarative view (latest-state contract, section 3) whose rows are the open items only: `status` with `transitions`, `delete: true` on every terminal event | Snapshot events of the whole queue |
| "Next item" | One page of the view, ordered by its key `{payload.lane}:{payload.rank}:{entity_id}` | Scanning the event log |
| "Did anything change" | `GET /api/v1/views/{view}/changes?after=<revision>&wait=20`; push once the gateway carries it | Re-reading the queue on a timer |
| Large inputs and results | A reference (entity id or content hash) in the payload; payloads capped at 4 KB | Inline documents |
| Stale work | An `expired` terminal event after `max_age`, written by any worker's sweep under OCC | Items left `enqueued` forever |
| Closed items | Retention by rule on the queue's event types once terminal and older than the window | Kept resident forever |

Event vocabulary, all under `queue.<queue>.item.`: `enqueued`, `claimed`, `released`, `completed`, `failed`,
`retry_scheduled`, `dead_lettered`, `expired`, `dismissed`. Terminal: `completed`, `dead_lettered`,
`expired`, `dismissed`. Every event carries `lane` and `rank`, which the SDK stamps from the item, so the
view key renders on every event; the contract skips an event whose key references a missing field.

The view, created once by the SDK:

```json
{
  "source": { "prefixes": ["queue.triage.item."] },
  "key": "{payload.lane}:{payload.rank}:{entity_id}",
  "ops": [
    { "on": "queue.triage.item.*", "status": { "field": "status", "from": "suffix",
      "transitions": { "enqueued": ["claimed", "expired", "dismissed"],
                       "claimed": ["released", "completed", "failed", "claimed"],
                       "released": ["claimed", "expired", "dismissed"],
                       "failed": ["retry_scheduled", "dead_lettered"],
                       "retry_scheduled": ["claimed", "expired"] } } },
    { "on": "queue.triage.item.enqueued", "set": { "enqueued_at": "timestamp", "ref": "payload.ref" } },
    { "on": "queue.triage.item.claimed", "set": { "worker": "payload.worker", "lease_until": "payload.lease_until" } },
    { "on": "queue.triage.item.completed", "delete": true },
    { "on": "queue.triage.item.dead_lettered", "delete": true },
    { "on": "queue.triage.item.expired", "delete": true },
    { "on": "queue.triage.item.dismissed", "delete": true }
  ]
}
```

## SDK surface

One shape in all four SDKs, specified as a new section of the SDK contract with fixtures in
`sdks/contract/fixtures/`, so Go, Python, Rust and TypeScript are tested against the same requests. In
TypeScript:

```ts
const triage = client.queue("triage", { lanes: ["default", "urgent"], maxAge: "14d", lease: "5m" });

await triage.enqueue({ id, lane: "urgent", rank: 10, ref: "skill_run:01K…" });

for await (const job of triage.work({ worker: "w-1" })) {   // waits on view changes, claims, yields
  try {
    await job.complete({ ref: resultRef });
  } catch (error) {
    await job.fail({ reason: String(error) });              // retry_scheduled or dead_lettered by policy
  }
}

const open = await triage.list({ lane: "urgent", limit: 50 }); // view page, ETag/304
```

What the SDK does so a client cannot get the shape wrong:

- **`work()` never polls a list.** It holds `changes?wait=20` with the last revision, reads the one page
  it needs when something changed, and backs off with jitter on 429/503 and `Retry-After`.
- **`claim` is the only write a worker races on**, and it is one append with `expected_version`. A 409
  moves to the next candidate; a stale view row is harmless, because the item entity decides.
- **Payloads over 4 KB are refused client-side**, with the error naming `ref`.
- **No progress events by default.** `job.progress()` exists but coalesces to one event per item per
  minute.
- **`sweep()` runs inside `work()`** at most once per `lease` interval per worker: expired leases are
  released, items past `maxAge` expired, both as OCC appends, so two sweepers cannot double-write.
- **Every request carries `X-Allsource-Caller: queue.<name>`**, so read-cost and egress attribution see
  the queue as one caller.

## Efficiency targets

| Measure | Today (Longhand) | With the SDK queue | Factor | Depends on |
|---|---|---|---|---|
| Reads per changed item | ~1,800 | 1 per watching worker | ~1,000× with 2 workers | `work()` long-poll; push through the gateway for idle cost |
| Queue read bytes a day | 26.4 MB | long-poll idle answers ~0.7 MB per worker; push ~10–50 KB | ~40× long-poll; ~500–2,600× push | push through the gateway |
| Resident queue memory | 1,488.5 MB | items touched in a 30-day window × 5.0 KB ≈ 1–3 MB | ~500–1,500× | snapshot generations erased; retention on closed items; stale-item expiry |
| Stored bytes per item | 62.7 KB (with snapshots) | 1.8 KB JSON, ~0.6 KB in Parquet ZSTD | ~100× | snapshots stopped; Parquet ZSTD |
| Read-model journal per change | a full re-commit of every row on each of 10 rebuilds | one row write, trimmed at reset | unbounded → bounded | read-model retention, options 2–4 |

The ~1,000× is real for reads and for resident memory, and both need Core work this proposal does not
remove: push to tenants through the gateway, and the read-model retention changes, because the open-set
view is itself a read model whose commits are journaled. Without retention, every queue transition adds
journal that stays resident, the problem moved rather than removed. Storage improves about 100×, not
1,000×. The memory figure's window assumes Longhand's current rate of about 7 changed items a day.

## Migrating Longhand

1. Create the view from its existing lifecycle events: the Query Service folds the feed from position 0,
   so the open set is built from history with no data copy. Event types map one to one, except
   `records_removed` (4,775 events) and `requeued`, to be mapped with Longhand.
2. Switch workers and the board to `work()` and `list()`; stop writing `team_queue.snapshot.chunk`.
3. Expire the 4,882 never-claimed items with `sweep()` after Longhand confirms `maxAge`.
4. Erase the 226 superseded snapshot generations (retention proposal, step 4).
5. Measure: `lh.team_queue` bytes and requests a day, `allsource_resident_structure_bytes{structure="events"}`,
   read-model journal growth.

## Open

- Whether the gateway proxies Core's WebSocket stream (`/api/v1/events/stream`, durable consumer with
  `event_type_filters`) or a server-sent-events form of view changes. Today it proxies neither; this is
  what turns the read factor from ~40× into ~1,000×.
- `rank` as a string the client controls lexically (zero-padded), since view keys sort as strings.
- Fairness across lanes: `work()` reads lanes in the order given; weighted lanes are not designed here.
