# SDK work queues: design

Date: 2026-12-05. Brief: [2026-12-05-sdk-work-queues-brief.md](2026-12-05-sdk-work-queues-brief.md).
Proposal and evidence, on branch `feat/skill-storage-measurement` (PR #455) until it merges:
`docs/proposals/QUEUES_ON_CORE.md`, `docs/proposals/READ_MODEL_COMMIT_RETENTION.md`,
`docs/reports/2026-12-05-text-storage-measurements.md`.

## Decision

Each of the four SDKs gains `queue(name, options)`, a work queue built only from routes Core and the Query
Service already serve. An item is one entity, `queue:<name>:item:<ulid>`, written by a closed vocabulary of
lifecycle events, and every write is an append with `expected_version`, so the item entity is the only
arbiter of who holds it. The open set is a declarative view, `queue_<name>`, whose rows are the open items
only and which carries each item's entity version (`seq`) so a worker can claim from a row with one request.
`work()` claims from view pages and waits on `changes?wait=20` instead of polling; leases, retry times and
expiry are timestamps in event payloads, compared by the SDK, with no timer anywhere on the server.
Reading the fold code changed the proposal's view in two places: the queue needs one small, opt-in addition
to the `status` operation (`initial` and `on_reject`) so that a late or foreign event cannot resurrect a
closed item, and progress reports move to their own entity so they never advance the item's version. That
addition is folded by the Query Service and validated by Core, and both deploy before the first SDK release.
A view's read model keeps a version entry for every row it ever deleted, so a queue view would stop folding
after 100,000 items over its life; Core gains a generic, atomic `prune` read-model commit that drops those
entries, the Query Service folder sends it when Core's reported key count says to, and rows carry `ref`
only, never `data`. Delivery is at least once. The SDK wire shape is pinned
by new contract fixtures that all four suites consume.

## Context

### What exists

| Piece | Where | What it gives the queue |
|---|---|---|
| Conditional append | `POST /api/v1/events` routes to `ingest_event_v1` (`apps/core/src/infrastructure/web/api_v1.rs:312`, handler `api.rs:368-403`), which also runs per-tenant schema enforcement and waits for the replication ACK; `archive_work.rs:54-71` (`append`), `apps/core/src/store.rs:790-854` | Before the lock, a conditional append resolves the entity's archived versions and can answer `503 archive_index_incomplete` or `503 archive_hydration_refused` with `Retry-After`, having appended nothing (`store.rs:805-811`, `error.rs:188-224`). `expected_version` checked and the WAL appended under one DashMap entry lock (`store.rs:821-847`). A mismatch is `VersionConflict`, answered as `409 {"error":"version_conflict","expected_version","current_version"}` (`apps/core/src/error.rs:177-183`). The new version is returned in the ingest response (`api.rs:280`). |
| Version counter | `apps/core/src/store.rs:203-206`, `:1281-1283`, `:1317-1324` | `entity_versions` is keyed by the bare entity id, not by tenant. See "Findings" below. |
| View definitions and validation | `apps/core/src/store_view.rs:135-145` (name), `:178-201` (key template), `:203-229` (value expressions), `:280-319` (`status`), `:30-31` (64 views per tenant, 8 KiB per definition), `:56-59` (views off unless `ALLSOURCE_VIEWS=1`) | Core validates and stores; it never applies a reducer. |
| View routes | `apps/core/src/infrastructure/web/view_api.rs:136-287` | define, get, delete, list, one row, pages, changes. |
| View row ordering | `apps/core/src/store_read_model.rs:103` (`rows: BTreeMap<String, Value>`), `:466-468` and `:597-599` (page by `range(prefix..)` while `starts_with(prefix)`) | Pages are in byte-lexical key order within a prefix. |
| The fold | `apps/query-service/lib/query_service_ex/views/reducer.ex` (pure reducer), `view_folder.ex:251-256` (loads the row by key, calls `Reducer.fold/3`, emits `rejected_transition` telemetry) | Applied by the Query Service per tenant, per ADR-021 and CLAUDE.md "Per-tenant read-model compute lives in the Query Service". |
| Contract | `docs/contracts/latest-state/README.md` section 4 (views, `status`, `delete`, pages, `changes?after&wait`, `409 view_reset`), section 4 "SDK surface" (`sync`) | The queue reuses these routes unchanged. |
| Fixtures | `sdks/contract/README.md`, `sdks/contract/fixtures/*.json` (24 files) | One request/response per file; every suite enumerates the directory and fails on a fixture no runner consumes (`sdks/typescript/test/contract-fixtures.test.ts:50`, `:424`). |
| Caller attribution | `docs/contracts/read-cost.md:16-31`; gateway `apps/control-plane/query_egress.go:42-120` | `X-Allsource-Caller` must match `^[a-z][a-z0-9_.]{0,63}$`. The gateway attributes event-query responses only, and keeps at most 64 caller labels per tenant. |
| Read-model caps | `apps/core/src/store_read_model.rs:25` (32 MiB), `:183-187` (a key's version entry is added on first write and kept after deletion), `:207-210` (fail past 32 MiB or 100,000 keys), `:177-181` (only `reset` clears versions), `:58-63` (`ModelMeta` exposes no key count) | Without pruning a queue view fails every commit after 100,000 items over its life, and no writer can see it coming. |
| Query Service folding | `apps/query-service/lib/query_service_ex/views/view_catalog.ex:3-6` (each node starts a folder per view), `view_folder.ex:372-397` (commit conflicts resolved by CAS) | More than one node can fold one view; the commit CAS is their only coordination. |
| Long-poll budget | gateway `apps/control-plane/egress_guard.go:42` (`newLongPollLane(64, 8)`), `:55-64` | At most 8 held `changes` requests per tenant and 64 per gateway; the ninth gets `429` with `Retry-After`. |
| Metering | gateway `apps/control-plane/internal/infrastructure/x402/quota_gate.go:246`, `:412-413`; `internal/application/usecases/billing/calculate_overage.go:201` | Every appended event counts toward the tenant's `events_used`, overage and any x402 charge; past the quota an append answers `429 {"error":"quota_exceeded"}`. |

### Each SDK today

| SDK | Views and sync | Conditional append | Caller header |
|---|---|---|---|
| TypeScript | `sdks/typescript/src/client.ts:372-392` (define/get/delete/list), `:418-447` (pages), `:453-467` (changes with long-poll timeout), `:476-` (`sync`), `:690` (`Retry-After`); types in `src/types.ts:387`, `:455`, `:520-545` | **Missing**: `IngestEventInput` (`types.ts:56-68`) has no `expected_version`. The 409 parser exists (`client.ts:105`) | **Missing** |
| Rust | `sdks/rust/src/latest.rs:856` (`define_view`), `:929` (`sync`), `:52` and `:1110` (`Retry-After`) | Present: `types.rs:73` (`with_expected_version`), 409 parsing `client.rs:442-449` | Present but static: `ClientConfig::caller: Option<&'static str>` (`client.rs:78-103`); per-request override only on `QueryEventsParams` |
| Go | `sdks/go/views.go:82` (`DefineView`), `:370` (`Sync`); `latest_state.go` | **Missing**: `IngestValidTime` (`allsource.go:384-406`) sends no `expected_version`; 409 fields parsed (`allsource.go:294-304`, `types.go:43-50`) | **Missing** |
| Python | `sdks/python-client/src/allsource_client/client.py:301` (`define_view`), `:357` (`sync`); wire in `_protocol.py:394`; async twin `async_client.py` | **Missing**: `ingest_request` (`_protocol.py:190-203`) sends no `expected_version`; 409 fields parsed (`_protocol.py:122`) | **Missing** |

So three SDKs need a conditional append and three need a caller header before a queue can exist in them;
Rust needs a per-request caller.

### Findings from the fold and validator code

These answer the brief's open questions from the code, not from the proposal.

1. **A late event after a terminal delete resurrects the row.** After `delete`, the row is `nil`. On the
   next event for that key, `status` reads `current = nil` (`reducer.ex:294-295`), and
   `transition_allowed?(_, nil, _)` is `true` (`reducer.ex:350`): an unset status accepts any first value.
   Independently, every `set` starts from `row || %{}` (`reducer.ex:314`), so even an event whose status is
   rejected creates a row from its `set` fields. Either path brings back a closed item as an open row.
2. **A `delete` op runs even when the same event's status transition was rejected.** Matching ops are
   reduced in definition order (`reducer.ex:48`); a rejected status only returns the old row and counts
   the rejection (`reducer.ex:302-304`); the next op, `delete: true`, then sets the row to `nil`
   (`reducer.ex:236`). Core refuses an op object carrying more than one operation
   (`store_view.rs:331-339`), so `status` and `delete` are always separate objects.
3. **`claimed → claimed` is accepted whatever `transitions` says.** A status value equal to the current one
   short-circuits before the transition check (`reducer.ex:298-299`), is not counted as rejected, and the
   following `set` ops update `worker` and `lease_until`. Listing `"claimed"` under `claimed` in the
   proposal's table is dead text. Re-claim after an expired lease needs no `released` event.
4. **Lexical rank across lanes.** Rows sort byte-lexically (`store_read_model.rs:103`). With key
   `{lane}:{rank}:{entity_id}`, one unprefixed page interleaves lanes alphabetically by lane name, which is
   not priority. Paging per lane with `prefix=<lane>:` is correct only if a lane name cannot contain `:` and
   no lane name followed by `:` is a prefix of another (guaranteed by forbidding `:`). Integer ranks render
   unpadded (`reducer.ex:171`), so `"10" < "9"`; rank must be sent as a fixed-width zero-padded string.
   Within one rank, order is by entity id, so FIFO holds only for time-ordered ids (ULID).
5. **Queue name budget.** View names are `[a-z0-9_-]{1,48}` (`store_view.rs:135-145`). Event types allow
   only lowercase, digits, `.` and `_`, at most 128 bytes (`apps/core/src/domain/value_objects/event_type.rs:144-154`).
   Callers are `^[a-z][a-z0-9_.]{0,63}$` (`read-cost.md:16`). The view `queue_<name>` leaves 42
   characters; `-` is legal in view names but not in event types or callers. The queue name is therefore
   `^[a-z][a-z0-9_]{0,41}$`.
6. **The proposal's view cannot be claimed from in one request.** Claiming needs the item entity's current
   version. Value expressions are `payload.<path>`, `entity_id`, `event_type`, `timestamp`,
   `day:timestamp` or a literal (`store_view.rs:203-229`); the event's `version` is not among them, and the
   row's `version` in a page is the model revision (contract section 4), not the entity version. The SDK
   stamps the version each append will produce into the payload as `seq`, and the view copies it.
7. **The OCC counter is not tenant-scoped.** `entity_versions` is keyed by entity id alone
   (`store.rs:203-206`, `:823`). Two tenants writing the same entity id share one counter: one can make the
   other's conditional writes fail, and a 409 body's `current_version` reveals another tenant's write count.
   The entity-state `version` is a different number, counted from the tenant's own fold (contract section
   2). The same counter also leaks through `GET /api/v1/events/query?entity_id=…` as `entity_version`
   (`api.rs:724-727`, `store.rs:1281-1283`); the SDK ignores that field and reads only each event's own
   `version`. The queue works around this (Design, "Entity ids") and records the Core fix as a dependency.
8. **Progress on the item entity would break claims.** Any append to the item entity advances its version.
   If progress events lived there outside the view's source, the row's `seq` would go stale and the item
   would become unclaimable after its lease expired; inside the source, `progress` would become a status.
   Progress gets its own entity.
9. **Views are off by default** (`store_view.rs:56-59`) and `apps/core/fly.toml` does not set
   `ALLSOURCE_VIEWS`. With the flag off, every view route answers `404 {"error":"views_disabled"}`
   (`view_api.rs:59-63`, `:73-77`, `:90-96`), which a client must not read as "view missing". Assumption:
   production enables it through a Fly secret; not checked, since this design runs nothing. Before release,
   `fly secrets list -a allsource-core` settles it; if it is off, enabling it is a dependency.
10. **A view's read model never forgets a deleted key.** `ReadModel::apply` adds a `versions` entry the first
    time a key is written and keeps it when the row is deleted; only a `reset` commit clears `versions`
    (`store_read_model.rs:177-187`). Every commit fails once a model holds more than 100,000 keys or 32 MiB
    (`:207-210`, `:25`). Each item is its own row key, so a queue view stops folding after 100,000 items
    over its life, open or not, and a rebuild replays every deletion and refills the tombstones. Rows
    carrying `data` of up to 4 KB would reach 32 MiB near 7,500 open items.

## Design

### Queue API surface

One shape in all four SDKs, with each language's naming. TypeScript is canonical; the others follow it
field for field.

| Concept | TypeScript | Rust | Go | Python |
|---|---|---|---|---|
| Open | `client.queue(name, opts)` | `client.queue(name, QueueOptions)` | `client.Queue(name, QueueOptions)` | `client.queue(name, **opts)` (sync and async clients) |
| Enqueue | `q.enqueue({lane?, rank?, ref?, data?})` → `{id, version}` | `q.enqueue(NewItem)` | `q.Enqueue(ctx, NewItem)` | `q.enqueue(...)` |
| Work | `for await (const job of q.work({worker, signal}))` | `q.work(WorkOptions)` returning a `Stream<Item = Result<Job>>` | `q.Work(ctx, WorkOptions, func(*Job) error)` | `for job in q.work(worker=...)` / `async for` |
| List | `q.list({lane, after?, limit?, ifNoneMatch?})` → page or `NotModified` | `q.list(ListOptions)` | `q.List(ctx, ListOptions)` | `q.list(...)` |
| Sweep | `q.sweep({now?})` → `{expired}` | `q.sweep()` | `q.Sweep(ctx)` | `q.sweep()` |
| Dismiss | `q.dismiss(item, {reason?})` | `q.dismiss(&item, …)` | `q.Dismiss(ctx, item, …)` | `q.dismiss(item, …)` |
| Job | `job.data()`, `job.complete({ref?, data?})`, `job.fail({reason, retry?})`, `job.release()`, `job.extend({lease?})`, `job.progress(data)` | same names, snake case | `Data`, `Complete`, `Fail`, `Release`, `Extend`, `Progress` | snake case |
| Migrate | `q.migrateView({expectedGeneration})` | `q.migrate_view(u64)` | `q.MigrateView(ctx, int64)` | `q.migrate_view(expected_generation)` |

`job.data()` returns the item's `data` from its `enqueued` event, read lazily with one request
(`GET /api/v1/events/query?entity_id=<entity>&event_type=queue.<name>.item.enqueued&limit=1`) and cached on
the job; rows never carry `data` (Findings 10).

Delivery is at least once. A handler that outlives its lease can run while a second worker handles the same
item; `expected_version` lets only one of them commit a result. While a handler runs, `work()` calls
`job.extend()` every `lease / 2`, so a live handler keeps its lease unless its process stalls or loses
Core.

Options, all optional except the name: `lanes` (ordered list, default `["default"]`), `lease` (default
5 minutes), `maxAge` (default 14 days), `maxAttempts` (default 5), `retryBackoff` (base delay, doubled per
attempt, default 30 seconds, capped at `lease`), `clockSkew` (default 5 seconds), `defineView` (default
`true`), `pageLimit` (rows per `work()` page, default 20), `maxPagesPerScan` (pages read per lane per scan,
default 5). Defaults are configuration values copied from the proposal, not forecasts.

Durations are each language's native type: TypeScript milliseconds (`number`), Rust `std::time::Duration`,
Go `time.Duration`, Python `datetime.timedelta`. On the wire every duration has become a timestamp, so the
unit never reaches a request.

Test seams, the same five in every SDK, set through the options and defaulting to the real thing:

| Seam | TypeScript | Rust | Go | Python | Default |
|---|---|---|---|---|---|
| Clock | `clock: () => Date` | `clock: Arc<dyn Fn() -> SystemTime>` | `Clock func() time.Time` | `clock: Callable[[], datetime]` | system clock, UTC |
| Sleep | `sleep: (ms) => Promise<void>` | `sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()>>` | `Sleep func(context.Context, time.Duration) error` | `sleep: Callable[[timedelta], None]`; async `Callable[[timedelta], Awaitable[None]]` | real sleep |
| Item ids | `newId: () => string` | `new_id: Arc<dyn Fn() -> String>` | `NewID func() string` | `new_id: Callable[[], str]` | monotonic ULID (below) |
| Start offset | `startOffset: (n) => number` | `start_offset: Arc<dyn Fn(usize) -> usize>` | `StartOffset func(n int) int` | `start_offset: Callable[[int], int]` | `floor(random() * min(n, 4))` |
| Random | `random: () => number` | `random: Arc<dyn Fn() -> f64>` | `Random func() float64` | `random: Callable[[], float]` | a float in `[0, 1)` from the source below |

The fixture runner sets all five: clock from the fixture's `"now"`, sleep recorded instead of slept, ids from
the fixture's `"ids"` in order, start offset `0`, random `0`. A value returned by `newId` that is not 26
Crockford base32 characters is refused with `InvalidQueueInput { field: "id" }`.

Default ids are monotonic ULIDs: 48 bits of milliseconds from the clock seam and 80 random bits, and within
one millisecond the random part of the previous id plus one, so ids from one process sort in creation order.
Randomness: TypeScript `crypto.getRandomValues` (Node 18 and later), Rust the `getrandom` crate, Go
`crypto/rand`, Python `secrets.token_bytes`. In Rust the queue module sits behind a `queue` feature that
enables `getrandom` and the optional `futures-util` dependency (`sdks/rust/Cargo.toml:17-41`), so builds
without it are unchanged.

Input rules, enforced client-side before any request:

- `name`: `^[a-z][a-z0-9_]{0,41}$` (Findings 5).
- `lane`: `^[a-z0-9_]{1,32}$`, and listed in `lanes`.
- `rank`: integer `0..=999_999_999`, default `500_000_000`, sent as a 9-digit zero-padded string. Lower
  ranks are served first.
- `worker`: `^[A-Za-z0-9_.-]{1,64}$`.
- `ref`: string, at most 256 bytes, opaque to the SDK (an entity id or content hash).
- `data`: JSON object; the whole event payload, measured as in "4 KB payload cap", at most 4,096 bytes.
- Absent optional fields (`ref`, `data`, `reason`) are omitted from the payload, never sent as `null`.

Return values and arguments that reach the wire:

- `enqueue` returns `{ id, version }`: `id` is the 26-character ULID (not the entity id), `version` is `1`.
- `dismiss(row)` takes a row returned by `list()`; it needs the row's `lane`, `rank` and `seq` to render the
  key and the condition. An id alone is refused with `InvalidQueueInput { field: "item" }`.
- `job.extend({ lease? })` writes `attempt` equal to the job's current attempt (extending is not a new
  attempt). An explicit call within `lease / 2` of the job's last extend or claim is a no-op, so a job
  appends at most one extend per half lease.
- `list()` default `limit` is 50, maximum 500; `work()` pages with `pageLimit`.

### Event vocabulary and entity ids

Entity: `queue:<name>:item:<id>`, where `<id>` is a ULID the SDK generates. The SDK does not accept
caller-chosen item ids in this version: because the OCC counter is shared across tenants (Findings 7), a
guessable id would let another tenant block an item by writing to the same entity id, and would make
`expected_version: 0` dedupe report false duplicates. Callers correlate through `ref` or `data`.
Assumption: 80 random bits per ULID make a cross-tenant collision negligible.

Event types, all `queue.<name>.item.<state>`:

| Event | Written by | `expected_version` | Payload (closed) |
|---|---|---|---|
| `enqueued` | `enqueue` | `0` | `lane, rank, seq: 1, expires_at, ref?, data?` |
| `claimed` | `work` (claim), `job.extend` | row `seq`, or the job's version | `lane, rank, seq, worker, lease_until, attempt` |
| `released` | `job.release` | job version | `lane, rank, seq` |
| `completed` | `job.complete` | job version | `lane, rank, seq, ref?, data?` |
| `retry_scheduled` | `job.fail` while `attempt < maxAttempts` and `retry !== false` | job version | `lane, rank, seq, not_before, reason` |
| `dead_lettered` | `job.fail` otherwise | job version | `lane, rank, seq, reason` |
| `expired` | `sweep` | row `seq` | `lane, rank, seq, reason: "max_age"` |
| `dismissed` | `dismiss` | row `seq` | `lane, rank, seq, reason?` |

Terminal: `completed`, `dead_lettered`, `expired`, `dismissed`. An item never reopens; re-enqueueing is a
new item.

`seq` is the version the append produces: `expected_version + 1`, which is exactly what Core assigns on
success (`store.rs:827-846`). `lane` and `rank` are copied onto every event from the row or the job, so the
key renders on every event and the delete lands on the row the item occupies; they are immutable per item.
Timestamps in payloads are RFC 3339 UTC with milliseconds (`2026-12-05T10:00:00.000Z`).

The proposal's separate `failed` state is dropped: `fail()` writes one event, `retry_scheduled` or
`dead_lettered`, so a failure is one atomic append rather than two with a window between them.

Progress: one entity per queue, `queue:<name>:progress`, event `queue.<name>.progress.reported`, payload
`{item, seq_at_report, data}` at most 4,096 bytes, where `item` is the 26-character id, appended without
`expected_version`. It is outside the view's source prefix and never touches the item's version (Findings 8).
One entity per queue, not per item, so progress adds no Core entity-version entry per item (Semantic ISA,
"as Core residency").

### The view definition

`queue_<name>`, created by the SDK. For queue `triage`:

```json
{
  "source": { "prefixes": ["queue.triage.item."] },
  "key": "{payload.lane}:{payload.rank}:{entity_id}",
  "ops": [
    { "on": "queue.triage.item.", "status": {
        "field": "status", "from": "suffix",
        "initial": ["enqueued"], "on_reject": "skip_event",
        "transitions": {
          "enqueued":        ["claimed", "expired", "dismissed"],
          "claimed":         ["released", "completed", "retry_scheduled", "dead_lettered", "expired", "dismissed"],
          "released":        ["claimed", "expired", "dismissed"],
          "retry_scheduled": ["claimed", "expired", "dismissed"] } } },
    { "on": "queue.triage.item.", "set": { "seq": "payload.seq", "updated_at": "timestamp" } },
    { "on": "queue.triage.item.enqueued", "set": {
        "lane": "payload.lane", "rank": "payload.rank", "ref": "payload.ref",
        "enqueued_at": "timestamp", "expires_at": "payload.expires_at", "attempts": { "literal": 0 } } },
    { "on": "queue.triage.item.claimed", "set": {
        "worker": "payload.worker", "lease_until": "payload.lease_until", "attempts": "payload.attempt" } },
    { "on": "queue.triage.item.released", "unset": ["worker", "lease_until"] },
    { "on": "queue.triage.item.retry_scheduled", "set": { "not_before": "payload.not_before", "last_error": "payload.reason" } },
    { "on": "queue.triage.item.retry_scheduled", "unset": ["worker", "lease_until"] },
    { "on": "queue.triage.item.completed", "delete": true },
    { "on": "queue.triage.item.dead_lettered", "delete": true },
    { "on": "queue.triage.item.expired", "delete": true },
    { "on": "queue.triage.item.dismissed", "delete": true }
  ]
}
```

Differences from the proposal's definition, each from the Findings: `seq` added (6); `lane`, `rank` and
`expires_at` kept on the row so claim, sweep and dismiss can stamp them; `claimed → claimed` removed (3);
`claimed → expired` added so an abandoned claimed item past `maxAge` can expire; `failed` removed;
`released` and `retry_scheduled` clear the holder; `initial` and `on_reject` added (1, 2); `data` stays off
the row (10), so an open row is a few hundred bytes. The definition is
about 1.6 KB, under the 8 KiB cap (`store_view.rs:31`). Each queue uses one of the tenant's 64 views
(`store_view.rs:30`).

Inputs are validated before any request, so a refused input sends nothing, not even view info. Then the
first `work()` or `enqueue()` on a client calls `GET /api/v1/views/queue_<name>` (once per client per queue) and
branches on the answer:

- `404 {"error":"view_not_found"}` and `defineView: true`: `PUT` the definition.
- `404 {"error":"view_not_found"}` and `defineView: false`: raise `ViewNotDefined`; never `PUT`.
- `404 {"error":"views_disabled"}`: raise `ViewsDisabled`; never `PUT` (Findings 9).
- `200` with a definition structurally equal to the SDK's: proceed, no `PUT`.
- `200` with a definition that differs: raise `QueueDefinitionMismatch` and do not `PUT`: a redefinition
  bumps `generation` and rebuilds the rows, and two SDK versions alternating definitions would rebuild
  forever.

"Equal" is JSON structural equality: objects compare key-order-insensitively, arrays in order, numbers by
value. Core stores the definition as a parsed `Value` and serves it with keys sorted (`Cargo.toml:107`,
`serde_json` without `preserve_order`; `store_view.rs:527` compares `Value`s), so a string comparison would
mismatch on every start.

`q.migrateView({ expectedGeneration })` is the only path that replaces a stored definition. The caller
passes the `generation` it read (from `QueueDefinitionMismatch.stored_generation` or `GET` view info); the
SDK re-reads view info, refuses with `QueueDefinitionMismatch` if the generation moved, and otherwise `PUT`s
the SDK's own generated definition. It never runs implicitly, never runs inside `work()`, and never sends a
definition the caller supplied. Core's `PUT` has no generation precondition, so two callers migrating at
once can both write; both write the same body, and an identical re-`PUT` is a no-op
(`store_view.rs:527-528`), so the worst case is one rebuild.

#### The fold change: `status.initial` and `status.on_reject`

The queue needs "a row exists only for an item whose first folded event is `enqueued`, and an event the
state machine rejects changes nothing". The fold cannot express either (Findings 1, 2). The smallest change,
opt-in so existing views fold byte-identically:

| Field | Rule |
|---|---|
| `initial` | Optional array of at most 32 states of at most 128 bytes. When the row is absent, the event's status value must be in `initial`; otherwise the status is rejected. A missing status value on an absent row is also rejected when `initial` is present. |
| `on_reject` | `"apply_rest"` (default, today's behaviour) or `"skip_event"`. With `"skip_event"`, a rejected status makes the whole event a no-op for this row: the reducer returns the row as it was before the event and `{:skip, :rejected_transition}`, so no change is committed, and the rejection is counted as today. |

Where it lands:

- **Query Service** `reducer.ex`: in `fold/3` (`:45-54`), reduce ops with `reduce_while`; `operate("status", …)`
  (`:293-309`) returns a halt marker when the transition is rejected and `on_reject` is `"skip_event"`.
  The `initial` check goes in `operate("status", …)` itself, when the row is `nil` and before
  `transition_allowed?` is called, because `transition_allowed?(nil, _, _)` (`:349`) answers `true` before
  looking at anything when `transitions` is absent. The `:missing` branch (`:306-307`), where the event
  yields no status value, also rejects when the row is `nil` and `initial` is present. The
  `{:ok, ^current}` short-circuit (`:298-299`) cannot fire for an absent row. `view_folder.ex:261-273`
  already handles `{:skip, _}`. Under `skip_event` the folder emits both `rejected_transition`
  (`view_folder.ex:255-256`) and `skipped` (`:270-272`) for one event; the queue's health reads
  `rejected_transition` only.
- **Core** `store_view.rs:282`: `only_keys(status, &["field", "from", "transitions", "initial", "on_reject"], …)`
  plus bounds for the two fields. Validation only; Core still applies no reducer, so the
  `tenant-isolation-check` gate is unaffected.
- **Contract** `docs/contracts/latest-state/README.md` section 4, the `status` row of the operations
  table.

The SDK does not depend on this change for safety under its own writes: every SDK append is conditional and
a terminal event advances the version, so a stale SDK writer gets `409` before it can resurrect anything.
The change protects the open set against writers that bypass the SDK (a raw `POST /api/v1/events` without
`expected_version`) and against a future retention rule that drops part of an item's history.

Its limit: an `enqueued` event is in `initial`, so a tenant writer that forges `queue.<name>.item.enqueued`
on a closed item's entity reopens its row, `seq` included if the forger sets one. The item entity still
refuses every claim from that row (its real version is higher), and `dismiss()` clears it through its
recovery read ("`sweep()`" below). Event-write rights inside a tenant are trusted at this level.

#### The prune commit: bounding a view's tombstones

Findings 10 makes every read model that deletes rows a finite resource. The fix is one generic, atomic
read-model operation in Core, with no queue, view or tenant name in it, and a trigger in the Query Service
folder:

- **Core, the commit.** `ModelCommit` (`store_read_model.rs:111-118`) gains `prune: bool` (default `false`).
  A prune commit carries no `changes`, keeps `checkpoint` and `ready` as they are, and is CAS-checked on
  `expected_revision` like any commit. `ReadModel::apply` (`:176-217`) applies it under the model lock in one
  step: drop every `versions` entry whose key has no row, subtract their bytes, set `reset_revision` to the
  new revision. No row changes. A `changes?after` cursor older than the prune gets `409 view_reset` and the
  reader re-reads the rows, which the SDK already does (contract section 4). Restore replays a prune commit
  from the journal like any other, so it is deterministic. A commit with both `prune` and `changes`, or
  both `prune` and `reset`, is refused `400`.
- **Core, the counts.** `ModelMeta` (`:58-63`) gains `keys` (`versions.len()`) and `rows` (`rows.len()`),
  returned on every commit answer, so a writer can see its tombstones (`keys - rows`). A read-model page
  already uses `rows` for its row map, so it carries the same counts as `keys` and `row_count`.
- **Query Service, the trigger.** After every commit the view folder reads `keys` and `rows` from the
  answer. When `keys - rows` passes `ALLSOURCE_VIEW_PRUNE_TOMBSTONES` (default 20,000), it sends one prune
  commit at the revision it just committed. A `409` on the prune means another node committed first; the
  folder drops the prune and re-checks the counts on its next commit. The check runs during a rebuild too,
  so a rebuild of a view with more than 100,000 lifetime deletions prunes before it reaches the cap.
- **Why one commit.** Several Query Service nodes may fold the same view, coordinating only through the
  commit CAS (`view_folder.ex:372-397`). A prune is one CAS-guarded commit that changes no row, so a sibling
  fold either lands before it (the prune then conflicts and is retried later) or after it (it folds against
  unchanged rows). No open item can be lost in between.

The prune is storage maintenance of the read model, not projection compute: Core folds nothing and holds no
per-tenant state it did not hold before, so the `tenant-isolation-check` boundary (CLAUDE.md) is respected.
The read-model commit retention flow trims the commit journal; the prune trims the key index. They touch the
same file (`store_read_model.rs`) and are recorded as coordinated, not dependent.

Remaining caps after pruning: 100,000 open rows and 32 MiB of open rows per view. With `data` off the row an
open item is a few hundred bytes, so the key cap binds first.

**Rollout order.** The SDK's definition carries `initial` and `on_reject` from its first release, Core
refuses unknown `status` keys today (`store_view.rs:282`), and a queue without the prune stops folding after
100,000 lifetime items. So the order is fixed: the Core validator change, the Core prune commit and counts,
the Query Service reducer change and the Query Service prune trigger all ship in this flow's PR (the owner
asked for one draft PR for this flow) and are deployed to `allsource-core` and `allsource-query` before any
SDK release is published. Until the validator is deployed the SDK's `PUT` would answer `400 invalid_view`,
which the SDK raises unchanged. This departs from the brief's "no Core change needed to ship it": the Core
changes are validation and read-model storage maintenance, with no reducer and no per-tenant state. No SDK
version ever sends the definition without the fields, so no installed queue has to migrate between two SDK
definitions.

### Claim with `expected_version` and 409 handling

1. Read one page of the first lane: `GET /api/v1/views/queue_<name>/entities?prefix=<lane>:&limit=<pageLimit>`
   (`limit=20` by default).
2. **Claimable** rows, decided by the SDK with its own clock `now`: `status` in `enqueued`, `released` or
   `retry_scheduled` with `not_before` absent or `<= now`; or `status = claimed` with
   `lease_until + clockSkew < now`. Rows with `expires_at <= now` are skipped (sweep expires them).
3. A claimable row of any status whose `attempts >= maxAttempts` is not claimed: the SDK appends
   `dead_lettered` with `expected_version = row.seq`, `seq = row.seq + 1`, `lane` and `rank` from the row,
   `reason: "max_attempts"`. This is how an item whose handler crashes every time, or is released every
   time, leaves the queue. Every other claimable row: append `claimed` with
   `expected_version = row.seq`, `seq = row.seq + 1`, `lease_until = now + lease`,
   `attempt = row.attempts + 1` (for a re-claim of an expired lease, the attempt counts too).
4. `200`: the job holds `version = seq` (or the response's `version` when present; a mismatch between the
   two is logged at warning level and the response wins). Yield the job.
5. `409 version_conflict`: someone else wrote the item, or the row is stale. Move to the next claimable
   row. A stale row is harmless: the item entity decides. The SDK does not retry with `current_version`
   from the 409 body, because a different version means the state it reasoned about is gone, and because
   that number may count another tenant's writes (Findings 7).
6. Page exhausted with no claim: if the page's `next` is set and fewer than `maxPagesPerScan` pages of this
   lane were read in this scan, read the next page with `after=<next>`; otherwise go to the next lane in
   `lanes` order. All lanes exhausted: wait (below). Held and backing-off rows sort at a lane's head, so
   without following `next` twenty of them would hide every claimable row behind them.

To spread racing workers, each worker starts at `startOffset(n)` among the first `min(n, 4)` claimable rows
of a page and wraps; the default is uniform random, fixtures inject `0`. Assumption: this keeps 409s per
claim low under four workers; the integration test measures it.

**No client retry on any queue request.** Every request a queue makes, reads and appends alike, goes out
once through each SDK's transport with every built-in retry path off. The queue's own rules below and the
wait loop's backoff (through the sleep and random seams) are the only retries. Per SDK, the paths turned
off for queue requests:

| SDK | Retry paths bypassed | How |
|---|---|---|
| TypeScript | `maxRetries` (default 3, `client.ts:50-51`, `:641-647`, `:708-724`); the circuit breaker, which counts every non-accepted non-2xx answer, `409` included (`client.ts:632`, `:678-700`) | a per-request option: retries 0, breaker not consulted and not fed |
| Rust | `is_retryable` retries (`client.rs:382`); `rides_through_restart`, which resends on connect errors and `503 not_ready`/`core_unavailable` regardless of `max_retries` (`client.rs:57-59`, `:369-381`); the cached `pending_rate_limit` gate (`client.rs:345-347`); the circuit breaker, acquired before every call and fed server and HTTP errors (`client.rs:348-354`, `:394-397`) | a per-request flag on the internal send: no retries, no ride-through, gate and breaker neither consulted nor fed |
| Go | transport retry when `WithRetry` is set (`allsource.go:139-218`); the circuit breaker, which refuses with `ErrCircuitOpen` and counts status ≥500, 408, 429 and transport errors (`allsource.go:134-137`, `:179-191`) | a per-request option: retries 0, breaker neither consulted nor fed |
| Python | none today | none needed |

Unit tests per SDK: twenty consecutive `409` answers to claims, and ten consecutive `503` or no-answer
refusals, each leave the next queue request sent, with no breaker or gate refusing it.

**Answers to an append, classified in this order.** Only answers a source file shows were given before
anything was appended count as refusals; every other failure may follow a durable append, because
`ingest_post_wal` runs after the WAL append and version bump and can still fail (`store.rs:840-851`,
`:859-899`), and the conditional-append worker deadline answers `503` with "conditional append outcome may be
uncertain" (`archive_work.rs:161-164`).

1. `200`: success.
2. `409 version_conflict`: as in the claim procedure, or `LeaseLost` for a job write.
3. `402` (x402 payment required, `x402/quota_gate.go:410-417`, `x402/middleware.go:52`, `:86`) or
   `429 {"error":"quota_exceeded"}`: the tenant's quota is spent and nothing was appended. Raise
   `QuotaExceeded { status }`; never resend. Inside `work()` the loop stops claiming and returns the error.
4. A definite refusal, named by its `error` code: `503` with `archive_index_incomplete`,
   `archive_hydration_refused` (`error.rs:188-224`), `archive_budget_exceeded` (`error.rs:236`) or
   `not_ready` (`boot_gate.rs:53-58`, answered before any handler runs); or a `429` whose `error` is not
   `quota_exceeded` (the gateway's rate limit, refused before forwarding). Nothing was appended. Sleep
   `Retry-After` (rule below), else backoff, and resend the identical conditional append;
   `expected_version` makes the resend safe. At most 3 sends in all, then raise the SDK's existing error for
   that status.
5. `422` with `error.code == "schema_violation"` (`error.rs:257-275`; strict schema enforcement,
   `api.rs:298`): raise `EventRejected { detail }`; never resend.
6. Any other `4xx` (`400` invalid input, `401`, `403`, `404`): raise the SDK's existing error unchanged;
   never resend.
7. Everything else: no answer (connection error, timeout), any `5xx` not named in class 4 (including `500`
   and every other `503` body), `502`, `504`: the outcome is ambiguous; apply the rule below.

**Ambiguous outcome.** The SDK cannot know whether Core appended. It resolves it with one read, made at most
once per ambiguous append. Through the gateway that read reaches the tenant's home Core, the instance that
took the append (`apps/control-plane/delegation.go:121-133`, `:710`). An SDK pointed at the Query Service
instead would be routed to a follower that may lag the append, so the read always carries
`X-Consistency: strong` (`apps/query-service/lib/query_service_ex_web/plugs/consistency_routing.ex:5-7`,
`:19-21`):
`GET /api/v1/events/query?entity_id=<entity>&event_type=<the type sent>&limit=5&order=desc`.

- The append succeeded if any returned event has `version` equal to the `seq` the SDK sent and, for
  `claimed`, `payload.worker` equal to this worker and `payload.lease_until` equal to the value sent. A later
  write by someone else (a fast claim after an ambiguous enqueue) does not hide it, because the match is on
  `version == seq` within the sent event type, not on the newest event.
- For `enqueue`, any `enqueued` event on the entity is this enqueue: the id is a ULID this process made. If
  none is returned, nothing was appended: the SDK sends the identical append once more, and if that is
  ambiguous too it raises `OutcomeUnknown`, never `AlreadyEnqueued`.
- Otherwise the SDK proceeds as on `409`.
- If the read itself fails, the operation raises `OutcomeUnknown { id }` and, inside `work()`, the item is
  left for its lease or a sweep.

Fixtures `queue_claim_ambiguous`, `queue_complete_500` and `queue_enqueue_ambiguous_claimed` pin the read.
The SDK ignores the response's `entity_version` (Findings 7).

**Answers to a read.** A queue's reads (view info, pages, `changes`, the ambiguous-outcome and recovery
reads, `job.data()`) are themselves metered: `GET /api/v1/events/query` counts against the tenant's query
quota (`delegation.go:292-302`, `x402/quota_gate.go:248`). A `402`, or a `429 quota_exceeded`, on a read
raises `QuotaExceeded` and stops `work()`. `503 query_meter_unavailable` (`delegation.go:294`) and the other
class-4 refusals are retried by the wait loop's backoff inside `work()` and raised outside it.

**Progress** is the exception to all of this: `progress.reported` is unconditional and carries no `seq`, so a
progress send with no answer, or any non-`200` answer, is dropped. It is never resent and never raised.

### Leases in the claim payload

A lease is `lease_until` on the `claimed` event. No timer in Core. While the handler runs, `work()` calls
`job.extend()` every `lease / 2`; it appends another `claimed` with the job's version, and Findings 3 makes
this a same-state update that the fold accepts. If the lease already lapsed and another worker re-claimed,
`extend`, `complete`, `fail` and `release` all get `409` and raise `LeaseLost`; the caller's work result is
discarded by design. Assumption: worker clocks agree within `clockSkew`; a worker whose clock runs fast
re-claims early by at most the skew.

### The `work()` wait loop

```
lastSweep ← the time work() started
loop
  scan lanes in order (claim procedure above); on a claim, yield the job and rescan after it settles
  revision ← the minimum page.revision over every lane page read in this scan
  if now - lastSweep is at least `lease`: run sweep(); lastSweep ← now
  due ← earliest of (lease_until + clockSkew, not_before, expires_at) that is later than now, over scanned
        rows, excluding rows already attempted in this scan and rows with expires_at at or before now
  wait ← clamp(ceil(seconds until due), 1, 20), or 20 when nothing is due
  GET /api/v1/views/queue_<name>/changes?after=<revision>&wait=<wait>&limit=100
    200, changes non-empty  → revision ← response.revision; rescan
    200, empty, caught_up   → revision ← response.revision; if due passed, rescan; else wait again
    409 view_reset          → drop revision; rescan from pages (contract section 4)
    402, 429 quota_exceeded → raise QuotaExceeded; work() ends
    429 / 503 (other)       → sleep Retry-After if present, else backoff; repeat the identical request
    other 4xx               → raise unchanged; work() ends
    network error, other 5xx → backoff; repeat
```

One sweep rule: `lastSweep` starts when `work()` starts, so no sweep runs in a worker's first `lease`, and
then at most one per `lease`. An expired row seen earlier simply waits for that sweep; it never shortens
`wait` (below).

`due` counts only future times. A time already in the past, from a row the worker cannot claim (an expired
row awaiting sweep, a lost claim race, a drifted `seq`), would otherwise pin `wait` at 1 and turn every
worker into a one-second poll. Fixture `queue_wait_due_past` asserts `wait=20` for such a scan.

Taking the minimum revision means a change committed between two lane-page reads is delivered by the next
`changes` call rather than skipped; at worst a change is seen twice, which costs one rescan.

Startup costs one `GET` of view info and one page per lane before the first `changes` call.

- **One long-poll per queue per client, not per lane or per worker.** `changes` is per view
  (`view_api.rs:252`), and every lane is in one view, so one held request covers all lanes. Every `work()`
  loop on the same queue through one client shares that request through one watcher; each loop scans when
  it fires. Two clients in one process hold one request each, since they may carry different keys or
  tenants. The gateway allows 8 held long-polls per tenant (Context, "Long-poll budget"), so a tenant can run
  8 worker clients per queue (one per process in the usual case), or fewer across several queues and `sync`
  callers, before the ninth gets
  `429` and falls to backoff. This settles the brief's open question.
- An idle worker with nothing due makes one request per 20-second window. Time-driven events (a lease
  lapsing, a retry coming due, an item aging out) produce no view change, so the loop shortens its wait to
  the earliest such time it saw.
- Backoff: full jitter, `floor(random() * min(20000, 250 * 2^n))` milliseconds for the n-th consecutive
  failure (n from 0), reset on a success; `random` is the seam, so fixtures (random 0) see no jitter.
- `Retry-After` overrides backoff. One parse rule for queue use in all four SDKs: an integer number of
  seconds, or an HTTP date taken relative to the clock seam; capped at 60 s; anything else is ignored and
  backoff applies. The existing helpers differ (Python accepts fractions and caps at 60 s,
  `_protocol.py:132-162`; Go accepts integers only and has no cap, `allsource.go:340-356`; TypeScript
  `honouringRetryAfter`, `client.ts:559`; Rust `latest.rs:52`), so each SDK's queue module carries the rule
  above rather than reusing them. Errors raised after the last send use each SDK's existing types: TypeScript
  `AllSourceError` with `isRateLimited()` for `429` and its status for `503` (`types.ts:450`, `:495`); Rust
  `Error::RateLimited` for `429` and `Error::Api { status: 503, .. }` (`error.rs:63`, `:108`); Go `*APIError`
  with `IsRateLimited()` / `IsServerError()` (`types.go:36`, `:83`, `:86`); Python `RateLimitedError`
  (`types.py:104`) for `429` and `503` alike.
- The client's HTTP timeout for the held request is `wait + grace`, as `viewChanges` already does
  (`client.ts:462-464`).
- Cancellation (`signal`, `ctx`, dropping the stream) ends the loop after the in-flight request; a job
  already yielded stays claimed until its lease lapses.

### `sweep()`

Pages every lane (`prefix=<lane>:`, `limit=500`) and, for each row with `expires_at <= now` that is not
held (`status != claimed`, or its lease has lapsed by `clockSkew`), appends `expired` with
`expected_version = row.seq`. A 409 normally means another sweeper or a claimer got there first; it is
skipped, except in the one recovery case below. Two sweepers therefore cannot double-write. Leases need no sweep: a claimer takes over a lapsed
lease directly. `work()` calls `sweep()` at most once per `lease` interval per worker; callers may also run
it on their own schedule. `maxAge` is stamped into `expires_at` at enqueue, so changing `maxAge` later
affects only new items.

**Recovery from a drifted `seq`.** A writer that bypasses the SDK can append to an item without `seq`; the
entity version moves while the row keeps its old `seq` (a `set` from a missing value keeps the field,
`reducer.ex:313-321`), so every claim, expiry and dismissal of that item would get `409` forever. On a `409`
`sweep()` and `dismiss()` make one recovery read with the ambiguous-outcome header but no type filter,
`GET /api/v1/events/query?entity_id=<entity>&limit=3&order=desc`, take the highest `version` among the
events returned (two racing appends can carry timestamps out of version order, `api.rs:377-394`), and retry
at most once with `expected_version` = that event's `version` and `seq` = that plus one,
taking `lane` and `rank` from the row. When they retry differs, because a `409` after an SDK write means a
live worker:

- `sweep()` retries only if the newest event is in the queue vocabulary, not terminal, has **no** `seq`
  (so no SDK wrote it), and is not a `claimed` whose `lease_until + clockSkew` is still later than now.
  A newest event written by an SDK claim or extend is a live worker, and the sweep skips the item.
- `dismiss()` retries if the newest event is in the queue vocabulary and not terminal, whoever wrote it:
  dismissal is the caller's explicit decision, and it is how a forged or drifted row is cleared.

A second `409` is final: `sweep` skips the item and `dismiss` raises `ItemNotOpen`. `work()` never does this
recovery for a claim. Fixture `queue_sweep_recover` pins the read and the retry; `queue_sweep_live_claim`
pins the skip.

### 4 KB payload cap

The measure is defined once, so all four SDKs refuse the same payloads: the `payload` object serialized as
compact JSON (no whitespace between tokens), UTF-8, with no HTML escaping and no `\u` escaping of non-ASCII
characters (Go `json.Encoder` with `SetEscapeHTML(false)`; Python `json.dumps(…, separators=(",", ":"),
ensure_ascii=False)`), measured in bytes. Each SDK sends exactly the bytes it measured, so the measure and the
wire agree. That needs a raw-body path in each transport, because today's paths re-serialize:

| SDK | Today | Queue path |
|---|---|---|
| Go | `doOnce` re-marshals with `json.Marshal`, which escapes `<`, `>`, `&` (`allsource.go:234-241`) | a `[]byte` body sent unchanged; the Encoder's trailing newline trimmed before measuring |
| TypeScript | `send` calls `JSON.stringify(body)` (`client.ts:668`) | a pre-serialized string body, passed through |
| Rust | `reqwest` `.json(body)` (`client.rs:280`, `:296`) | `.body(Vec<u8>)` with `Content-Type: application/json` |
| Python | httpx `json=` (`client.py:122`) | `content=` with the measured bytes |

The appended envelope (`event_type`, `entity_id`, `expected_version`, `payload`) is serialized the same way;
only the `payload` object is measured.

Over 4,096 bytes is refused before any request with `PayloadTooLarge { bytes, limit: 4096 }`, message:
`queue payload is <n> bytes, over the 4096-byte limit; store the document elsewhere and pass its id as ref`.
The cap applies to `enqueue`, `complete`, `fail`, `dismiss` and `progress`. `reason` is first cut to the
longest prefix of whole UTF-8 characters that is at most 1,024 bytes, then the cap applies. No request is
sent on refusal. Fixture `queue_payload_boundary` pins a payload of exactly 4,096 bytes containing `<`, `&`
and multibyte characters, which every SDK must send; it uses the new `body_bytes` fixture field, compared
byte for byte.

### Progress coalescing

`job.progress(data)` keeps the latest value in memory and sends at most one `progress.reported` per item per
60 seconds: the first call sends immediately, later calls inside the window replace the pending value, and
the pending value is sent when the window ends if the job is still held. `complete`, `fail` and `release`
discard any pending value. The event is not conditional and carries `seq_at_report`, the job's version
when it was sent, so a reader can tell which attempt it belongs to.

### `X-Allsource-Caller`

Every request a queue makes, including view definition, pages, changes, appends and progress, carries
`X-Allsource-Caller: queue.<name>` (at most 48 characters, inside the `^[a-z][a-z0-9_.]{0,63}$` rule).
A client-level caller is overridden by the queue's for queue requests. Rust needs a per-request override
beyond `QueryEventsParams::caller` (`client.rs:95-103`), because the queue's caller is built at runtime and
`ClientConfig::caller` is `&'static str`. The gateway today attributes only event-query responses
(`query_egress.go:42-50`), so view and append requests carry the header without being counted by it; that
attribution is a dependency. The gateway keeps at most 64 caller labels per tenant before folding the rest
into `other` (`query_egress.go:42-45`, `:53`, `:108-110`); once view and append attribution lands, each
queue spends one of them.

### Errors

| Error | Raised when | Retried by the SDK? |
|---|---|---|
| `InvalidQueueInput { field }` | an input breaks a rule above | no |
| `PayloadTooLarge { bytes, limit }` | payload over 4,096 bytes; message names `ref` | no |
| `AlreadyEnqueued { id }` | `enqueue` gets `409` (only on an entity-id collision, since ids are ULIDs); never from an ambiguous outcome | no |
| `QueueDefinitionMismatch { stored_generation }` | stored view differs structurally from the SDK's, or moved under `migrateView` | no |
| `ViewsDisabled` | view info answers `404 views_disabled` | no |
| `ViewNotDefined` | view info answers `404 view_not_found` and `defineView` is `false` | no |
| `LeaseLost { id }` | a job write gets `409`, or the ambiguous-outcome read shows another writer | no |
| `ItemNotOpen { id }` | `dismiss` gets `409` after its one recovery retry, or the row is gone | no |
| `OutcomeUnknown { id }` | an append is still ambiguous after the rule above (read failed, or an enqueue resend was ambiguous too) | no |
| `QuotaExceeded { status }` | any request answers `402` or `429 quota_exceeded` | no; `work()` ends |
| `EventRejected { detail }` | an append answers `422 schema_violation` | no |
| existing `4xx` types | any other `4xx` | no |
| existing `429` / `503` types (wait loop section) | a class-4 refusal still answered after 3 sends, or a read refused outside `work()` | appends up to 3 sends on a named refusal; reads inside `work()` by its backoff |

### New contract fixtures

All under `sdks/contract/fixtures/`, queue `triage`, lanes `["urgent", "default"]`, every request with
`"headers": {"X-Allsource-Caller": "queue.triage"}`. Additions to the fixture format in
`sdks/contract/README.md`, all optional so the existing 24 files stay valid as they are:

- `"now"` (RFC 3339): the runner sets it as the queue's clock seam. An exchange may carry its own `"now"`:
  the runner moves the clock to it before serving that exchange's response, so a fixture can let time pass
  between two calls (`queue_extend`, `queue_progress_coalesced`). The recording sleep also moves the clock
  forward by the duration it was asked to sleep, then returns at once.
- Ending a call: once the response of the last exchange is served, the runner cancels the call (abort
  signal, context, or dropping the stream) before the SDK can send again, and any further request fails the
  test. Handlers in fixtures return at once, so auto-extend (first due `lease / 2` after a claim) never fires
  unless a fixture moves the clock that far.
- `"ids"` (array of 26-character ULIDs): fed in order to the queue's id seam.
- `"request": null, "response": null`: a call the SDK must refuse without sending anything; the description
  names the typed error.
- `"exchanges"`: an ordered array of `{request, response}` pairs. A file has either `request`/`response` or
  `exchanges`. Every queue fixture whose call needs earlier state (a claimed job, a known revision, a page
  already read) is an `exchanges` file holding the whole sequence from a fresh `queue(...)` object onwards:
  the view-info `GET`, every lane page `work()` reads (both `urgent` and `default`), then the call under
  test. There is no test-only `Job` constructor; a job exists only after the fixture's own claim. Every
  `after` value in a file comes from a `revision` answered earlier in the same file.
- `"body_bytes"` (string, on a request): the exact body bytes, compared byte for byte instead of as JSON
  (contract rule 4 stays JSON equality everywhere else).

`request.query` values are decoded (`"prefix": "urgent:"`, not `urgent%3A`); runners compare decoded
values, as the TypeScript runner already does (`contract-fixtures.test.ts:101-103`).

The loaders change to accept these, and each suite's change is named so the four builders add the same thing:

| Suite | Today | Change |
|---|---|---|
| Rust `sdks/rust/tests/contract_fixtures.rs:27-31`, `:99-100`; stubs with wiremock, matched by matchers, not order (`:21-24`, `:70-79`) | `request: FixtureRequest` is required, so one null file panics `load_all` | `Option<FixtureRequest>`, `Option<FixtureResponse>`, plus `now`, `ids`, `exchanges`, `body_bytes`; a custom wiremock `Respond` that serves `exchanges[i]` by call count, checks the request against exchange `i`, and fails on any call past the last |
| Python `sdks/python-client/tests/test_contract_fixtures.py:54`, `:299`, `:351-356` (drives the sync client only) | indexes `fx["request"]["headers"]` | branch on `fx["request"] is None` and on `"exchanges"`; read `body_bytes`; parametrize every `queue_*` driver over the sync and async clients |
| Go `sdks/go/contract_fixtures_test.go:24-39` | zero-value struct, tolerates null | add the four fields and a null check |
| TypeScript `sdks/typescript/test/contract-fixtures.test.ts:71-80` | serves exactly the listed requests, rejects any other ("unexpected request") | branch on null and on `exchanges`; serve the exchanges in order, still rejecting any request not listed |

A null-request runner asserts the stub transport recorded zero requests. A sleep the SDK asks for is recorded
by the sleep seam and asserted (`queue_wait_unavailable` asserts one recorded sleep of at least 2 s), so no
suite sleeps for real.

Two openings recur and are abbreviated. "View" is view-info `GET /api/v1/views/queue_triage` answering `200`
with the SDK's definition. "Start" is View, then `GET …/entities` with `prefix: "urgent:"`, `limit: "20"`,
then, when `urgent` yields no claim, the same for `prefix: "default:"`. "Single" files hold one
`request`/`response`; "ex" files hold `exchanges`; "null" files send nothing. Every view and enqueue
fixture is driven by `enqueue(...)` with default options unless it says otherwise.

| File | Shape | Pins |
|---|---|---|
| `queue_view_define.json` | ex | `enqueue`: `GET` → `404 view_not_found` → `PUT /api/v1/views/queue_triage` with the definition above → the enqueue `POST` → `200` |
| `queue_views_disabled.json` | single | `enqueue`: `GET` → `404 views_disabled` → `ViewsDisabled`; no `PUT`, no `POST` |
| `queue_view_get_existing.json` | ex | `enqueue`: `GET` → `200` with the same definition, keys in sorted order → the enqueue `POST` (no mismatch, no `PUT`) |
| `queue_view_mismatch.json` | single | `enqueue`: `GET` → `200` with a different definition → `QueueDefinitionMismatch`; no `PUT`, no `POST` |
| `queue_view_missing_no_define.json` | single | `enqueue` with `defineView: false`: `GET` → `404 view_not_found` → `ViewNotDefined`; no `PUT`, no `POST` |
| `queue_view_migrate.json` | ex | `migrateView({expectedGeneration: 3})`: `GET` → `generation` 3 → `PUT` of the SDK's definition |
| `queue_view_migrate_moved.json` | single | `migrateView({expectedGeneration: 3})`: `GET` → `generation` 4 → `QueueDefinitionMismatch`, no `PUT` |
| `queue_name_invalid.json` | null | `queue("Triage-1")` → `InvalidQueueInput { field: "name" }` |
| `queue_enqueue.json` | ex | View → `POST /api/v1/events`, `expected_version: 0`, `seq: 1`, padded rank, `expires_at` = `now` + 14 d, id from `"ids"` |
| `queue_enqueue_too_large.json` | null | 4,097-byte payload → `PayloadTooLarge`, message contains `ref` (validated before the view-info `GET`) |
| `queue_payload_boundary.json` | ex, `body_bytes` | View → the append, exactly 4,096 bytes by the measure, with `<`, `&` and multibyte characters, sent byte for byte |
| `queue_enqueue_archive_503.json` | ex | View → append → `503 {"error":"archive_index_incomplete"}`, `Retry-After: 1` → one recorded sleep of 1 s → identical append → `200` |
| `queue_enqueue_quota_exceeded.json` | ex | View → append → `429 {"error":"quota_exceeded"}` → `QuotaExceeded`; nothing resent |
| `queue_enqueue_payment_required.json` | ex | View → append → `402` → `QuotaExceeded { status: 402 }`; nothing resent |
| `queue_enqueue_ambiguous_absent.json` | ex | View → append → `503` without a JSON body → strong read (`entity_id`, `event_type: "queue.triage.item.enqueued"`, `limit: "5"`, `order: "desc"`) returns no events → identical append → `200` |
| `queue_enqueue_ambiguous_claimed.json` | ex | View → append → no answer → strong read returns the `enqueued` at version 1 (a claim at version 2 exists but is not of the sent type) → success, nothing resent |
| `queue_list_lane.json` | single | `list({lane: "urgent"})`: `GET …/entities`, `prefix: "urgent:"`, `limit: "50"`; typed rows with `seq`, `status`, no `data` |
| `queue_list_not_modified.json` | single | same with `If-None-Match` → `304` → `NotModified` |
| `queue_job_data.json` | ex | Start, claim, then `job.data()`: `GET /api/v1/events/query`, `entity_id`, `event_type: "queue.triage.item.enqueued"`, `limit: "1"` |
| `queue_claim.json` | ex | Start (one `enqueued` row, `seq` 1) → `claimed`, `expected_version: 1`, `seq: 2`, `lease_until` = `now` + 5 min, `attempt: 1` |
| `queue_claim_conflict.json` | ex | Start (two rows) → claim on row 1 answers `409` → claim on row 2 → `200`; nothing raised |
| `queue_claim_ambiguous.json` | ex | Start → claim answers `503` with no body → `GET /api/v1/events/query`, `entity_id`, `event_type: "queue.triage.item.claimed"`, `limit: "5"`, `order: "desc"`, header `X-Consistency: strong`, shows this worker's `claimed` at the sent `seq` → job yielded, no second append |
| `queue_claim_expired_lease.json` | ex | Start (one `claimed` row, `lease_until` older than `now - clockSkew`, `attempts` 1) → claim with `attempt: 2` |
| `queue_claim_exhausted.json` | ex | Start (one `claimed` row, lapsed, `attempts` 5) → `dead_lettered`, `reason: "max_attempts"`; no claim |
| `queue_work_page_2.json` | ex | view info, `urgent` page 1 of 20 held rows with `next`, page 2 (`after` = that `next`) with one claimable row → claim |
| `queue_complete.json` | ex | Start, claim → `completed`, `expected_version` = job version, `ref` |
| `queue_complete_lease_lost.json` | ex | Start, claim → `completed` answers `409` → `LeaseLost` |
| `queue_complete_500.json` | ex | Start, claim → `completed` answers `500 {"error":"storage error"}` → strong read with `event_type: "queue.triage.item.completed"` shows it at the sent `seq` → success, nothing resent |
| `queue_complete_archive_503.json` | ex | Start, claim → `completed` answers `503 {"error":"archive_hydration_refused"}`, `Retry-After: 30` → one recorded sleep of 30 s → identical append → `200` |
| `queue_fail_retry.json` | ex | Start, claim → `retry_scheduled`, `not_before` = `now` + 30 s × 2^(attempt−1), `reason` |
| `queue_fail_dead_letter.json` | ex | Start (row `attempts` 4), claim (`attempt: 5`) → `fail` → `dead_lettered` |
| `queue_release.json` | ex | Start, claim → `released` with the job version |
| `queue_extend.json` | ex | Start, claim; the exchange after the claim carries `now` = claim time + `lease / 2` + 1 s → explicit `job.extend()`: `claimed` with the job version, new `lease_until`, same `attempt` |
| `queue_dismiss.json` | ex | `list({lane: "urgent"})` page → `dismiss(row)`: `dismissed` with row `seq` |
| `queue_sweep_expire.json` | ex | `sweep()`: pages of both lanes (`limit: "500"`), one aged row → `expired` with row `seq`, `reason: "max_age"` |
| `queue_sweep_recover.json` | ex | `sweep()`: pages, `expired` answers `409`; strong read (`entity_id`, `limit: "3"`, `order: "desc"`) shows a non-terminal event at version 4 with no `seq` → `expired` with `expected_version: 4`, `seq: 5` → `200` |
| `queue_sweep_live_claim.json` | ex | `sweep()`: pages, `expired` answers `409`; strong read shows an SDK `claimed` with `seq` and a `lease_until` after `now` → no retry |
| `queue_wait_idle.json` | ex | Start, `default` page (both answer `revision` 7, no claimable rows) → `changes`, `after: "7"`, `wait: "20"`, `limit: "100"` → empty, `caught_up`, `revision` 7 → the identical `changes` request again |
| `queue_wait_changed.json` | ex | as idle, but `changes` returns one upsert → SDK re-reads both lane pages |
| `queue_wait_unavailable.json` | ex | as idle, `changes` answers `503` with `Retry-After: 2` → one recorded sleep of 2 s, then the identical request |
| `queue_wait_due.json` | ex | Start with a row whose `lease_until + clockSkew` is 7.2 s after `now` → `changes` with `wait: "8"` |
| `queue_wait_due_past.json` | ex | View; `urgent` page with an expired row and one claimable row; the claim on it answers `409`; `default` page empty; all pages `revision` 9 → `changes`, `after: "9"`, `wait: "20"` (no sweep: `work()` started less than `lease` ago) |
| `queue_wait_payment_required.json` | ex | as idle, `changes` answers `402` → `QuotaExceeded { status: 402 }`; `work()` ends; nothing further sent |
| `queue_wait_reset.json` | ex | as idle, `changes` answers `409 view_reset` → SDK re-reads both lane pages and uses their `revision` |
| `queue_progress.json` | ex | Start, claim → `POST` on `queue:triage:progress`, `queue.triage.progress.reported`, payload `{item, seq_at_report, data}`, no `expected_version` |
| `queue_progress_coalesced.json` | ex | Start, claim, progress sent; a second `progress` with the clock 30 s later sends nothing; the exchange after it carries `now` 61 s after the first send and serves the pending value's `POST` |

That is 46 fixtures. The README gains a "work scenario", derivable from the fixtures alone like the existing
sync scenario: `queue_view_define` → `queue_claim_conflict` (start offset 0) → `queue_complete` →
`queue_wait_idle`. Every fixture that writes an item id carries `"ids"`; every fixture whose request depends
on time carries `"now"`; every `work()` fixture pins the `default` lane page whenever `urgent` yields no
claim.

## Alternatives rejected

| Alternative | Why not |
|---|---|
| Core-native queue resource (`/api/v1/queues`, server-side claim and lease expiry) | A new stateful subsystem in Core, which CLAUDE.md keeps to events and opaque metadata, and a second implementation of what views already do. Out of scope by the brief. |
| Documentation only | Longhand had every primitive and still built snapshots and polling; the shape has to be in the SDK. |
| Read entity state before each claim to learn the version | Two requests per claim, and the entity-state `version` is the tenant's fold count, which differs from the OCC counter when entity ids collide across tenants (Findings 7). `seq` in the payload gives the right number in one request. |
| Add `version` as a view value expression | Needs Core validator, reducer and contract changes for something the SDK can stamp itself; kept as a fallback if raw writers turn out to be common. |
| A `failed` state followed by `retry_scheduled` or `dead_lettered` | Two appends with a window between them where a crash leaves the item in `failed` with no rule to leave it. |
| `released` written by the sweeper when a lease lapses | An extra append per lapse; a claimer can take a lapsed lease directly (Findings 3). |
| Progress events on the item entity | They advance the version the row's `seq` tracks (Findings 8). |
| One long-poll per lane | `changes` is per view; per-lane holds multiply idle requests by the lane count. |
| Caller-chosen item ids with `expected_version: 0` dedupe | Unsafe while the OCC counter is shared across tenants; returns once that is fixed. |
| Making `initial`/`on_reject` the fold's default behaviour | Changes the output of every existing view on its next rebuild. Opt-in keeps them byte-identical. |

## Security and privacy

- **What is stored.** Item payloads (`ref`, `data` up to 4 KB, `reason` up to 1 KB, worker ids) are stored
  durably as events in Core (WAL and Parquet); while the item is open its row holds `ref`, worker and times,
  never `data`. Terminal items
  leave the view; their events remain until a retention rule removes them (dependency). The SDK never
  dereferences `ref`, so documents behind it stay where the caller put them.
- **What leaves the machine.** Only requests to the configured AllSource base URL, with the existing
  `Authorization` handling. The queue name goes into `X-Allsource-Caller` and from there into tenant-scoped
  metrics labels; a queue name must not contain personal data, and the SDK README says so.
- **Permissions.** Defining the view needs `projections:write`; workers need event write and
  `projections:read`. A worker key without `projections:write` sets `defineView: false`.
- **Cross-tenant OCC counter** (Findings 7). Today a tenant that writes to entity id
  `queue:<name>:item:<id>` shares the version counter with any other tenant using the same id, and a `409`
  body discloses the other tenant's count. The SDK makes ids unguessable (ULID), never retries from a 409's
  `current_version`, and never surfaces it. The underlying defect is in Core and is recorded as a
  dependency; it affects every OCC user, not only queues.
- **Untrusted rows.** Anyone in the tenant with event-write rights can append `queue.<name>.item.*`
  events. View rows are therefore hints; every decision that writes is guarded by `expected_version` on the
  item entity. `initial`/`on_reject` stop a late or foreign non-`enqueued` event from reopening a closed
  item; a forged `enqueued` still reopens its row, which no claim can take and `dismiss()` clears ("The fold
  change", its limit).
- **Cost.** Every append is metered against the tenant's event quota and can be billed as overage or x402
  (Context, "Metering"). The SDK bounds a job to one claim, at most one extend per `lease / 2`, at most one
  progress event a minute and one terminal event, and stops claiming on `QuotaExceeded`.
- **Worker handler output is untrusted.** Results and reasons come from caller code (possibly an LLM
  agent); the SDK validates shape and size and stores them, never executes or renders them.

## Testing

Builders write these later; this design writes none of them.

- **Contract fixtures, all four SDKs.** Each suite already enumerates `fixtures/` and fails on an
  unconsumed file: TypeScript `sdks/typescript/test/contract-fixtures.test.ts`, Rust
  `sdks/rust/tests/contract_fixtures.rs`, Go `sdks/go/contract_fixtures_test.go`, Python
  `sdks/python-client/tests/test_contract_fixtures.py` (sync and async clients). Each gains the loader
  change in "New contract fixtures", runners for the `queue_*` files, the five seams set from `"now"`,
  `"ids"`, a recording sleep, start offset 0 and random 0, and an assertion that null-request fixtures send
  nothing.
- **Unit tests per SDK** for what fixtures cannot reach: no client retry on queue requests (a stub that fails
  once records one request, not two); twenty consecutive claim `409`s leave the next request sent; the
  `reason` cut at a UTF-8 boundary; progress coalescing and auto-extend over a scripted clock; `work()`
  never calls `migrateView`; sweep makes no retry when the newest event is terminal or foreign, and no third
  request after a second `409`; an ambiguous claim whose read shows another worker's claim makes no second
  append.
- **Core prune tests**, beside the existing `store_read_model.rs` tests: a prune commit drops exactly the
  version entries without a row and changes no row; it sets `reset_revision`, so a `changes?after` cursor
  from before it gets `view_reset`; its bytes and key counts drop; a stale `expected_revision` is a `409`; a
  prune with `changes` or with `reset` is `400`; restoring a journal that contains a prune yields the same
  model; `keys` and `rows` appear in `ModelMeta` on commit answers and pages.
- **Query Service prune trigger tests**, `view_folder_test.exs`: a commit answer whose `keys - rows`
  passes the threshold makes the folder send one prune at that revision; a `409` on the prune is dropped and
  re-checked on the next commit; the check also runs during a rebuild; under the threshold nothing is sent.
- **Query Service reducer tests**, `apps/query-service/test/query_service_ex/views/reducer_test.exs`:
  pin today's behaviour (late event after delete creates a row without `initial`; delete runs after a
  rejected status under `apply_rest`; `claimed → claimed` is accepted and not counted); then the new rules
  (absent row plus `claimed` with `initial: ["enqueued"]` is skipped and counted; absent row, `initial` set
  and no `transitions` still rejects a state outside `initial`; absent row with no status value and `initial`
  set is rejected through the `:missing` branch; `completed` after `enqueued` under `skip_event` leaves the
  row; an existing view without the new fields folds identically).
  `view_folder_test.exs` gains one case that a skipped event commits no change.
- **Core validator test** for `initial` and `on_reject` bounds and unknown values, beside the existing
  `store_view.rs` tests.
- **End to end**, TypeScript against a local Core (`ALLSOURCE_VIEWS=1`) and Query Service, in
  `sdks/typescript/test/` beside `integration.test.ts`: enqueue, claim, complete, fail to retry and to
  dead letter, sweep expiry; two workers racing for one item (exactly one `200`, every other claim a
  `409`, at least one; a stale row can earn the loser more than one); 50 enqueues and
  4 workers (every item completed once, count of 409s and fold lag recorded); an idle worker's request
  count over 60 seconds; two lanes under one long-poll; four `work()` loops through one client share one held
  `changes` request; more than `pageLimit` held rows ahead of a claimable one; a handler that crashes every
  time ends `dead_lettered` with `max_attempts`; enqueue and complete items past the prune threshold (set
  low for the test) while two workers fold and claim, and check `list()` still shows exactly the open items
  after the prune and that the view's `keys` equals its `rows`. Go, Python
  and Rust prove parity through the
  fixtures; their existing integration suites (`sdks/go/integration_test.go`, `sdks/rust/tests/integration.rs`)
  may add a smoke test.
- **Isolation gate**: no SDK file imports from `apps/` or `crates/`.

## Confidence

| Piece | Tier | Why | What moves it up |
|---|---|---|---|
| Event vocabulary, entity ids, `seq` stamping | rock | Every rule traced to `store.rs:821-847` and the reducer | — |
| Claim via `expected_version`, 409 handling | rock | Core's check and WAL append are one critical section | — |
| View definition under the current fold | rock | Read against `reducer.ex` and `store_view.rs` line by line | — |
| `initial` / `on_reject` fold change | sand | Small, but touches the reducer's control flow and the Core validator, and both deploy before any SDK release (Rollout order) | Reducer tests above green, and a rebuild of an existing view producing identical rows |
| Ambiguous-outcome read and `seq` recovery | sand | Relies on `events/query` returning each event's OCC `version` (`event_dto.rs:132`) and on the gateway reading the tenant's home Core (`delegation.go:121-133`); not exercised against a lost response yet | e2e with a transport that drops one claim response |
| Answer classes for appends (definite refusal vs ambiguous) | sand | Only refusals named by `error` code count as "nothing appended" (`error.rs:188-236`, `boot_gate.rs:53-58`); everything else is read back. The gateway's rate-limit `429` is assumed answered before forwarding | a gateway test that its rate-limit `429` on `POST /api/v1/events` never reaches Core |
| Core prune commit and counts | rock | One field on `ModelCommit`, one branch in `ReadModel::apply`, two fields on `ModelMeta`, all under the existing model lock and CAS (`store_read_model.rs:58-63`, `:111-118`, `:176-217`) | — |
| Query Service prune trigger | sand | A new check after each commit in the view folder; its interplay with rebuilds and sibling nodes is reasoned, not run | the prune trigger tests and the e2e past a lowered threshold with two workers |
| Per-tenant long-poll budget | rock | 8 per tenant, 64 per gateway, read from `egress_guard.go:42`; one held request per client per queue | — |
| Lexical rank and per-lane paging | sand | Ordering is clear from `BTreeMap`; following `next` up to `maxPagesPerScan` is new | `queue_work_page_2` plus the e2e held-rows case |
| `work()` wait loop, backoff, due-time shortening | sand | Long-poll and `Retry-After` exist in all four SDKs; the claim-on-change interplay and fold lag under bursts are unmeasured | e2e: 50 enqueues, 4 workers, 409 count and wait time; idle request count |
| Lease semantics with client clocks | sand | Depends on worker clock agreement | e2e with a skewed clock; a decision on `clockSkew` default from it |
| `sweep()` under OCC | rock | One conditional append per aged row | — |
| Payload cap, progress coalescing, caller header | rock | Client-side only, with a raw-body path named per SDK | — |
| Retry bypass per SDK | sand | Every retry path is named per SDK, but Rust's restart ride-through and pending gate and TypeScript's breaker each need a per-request switch that does not exist yet | the unit tests above in all four SDKs |
| Conditional append and caller header in TS, Go, Python; per-request caller in Rust | rock | Wire shape exists in Core and in Rust | — |
| Longhand mapping of `records_removed` and `requeued` | water | Not a deliverable here; meaning unknown | An answer from Longhand |
| Efficiency targets (~40× reads now, ~1,000× with push) | sand | Depend on push through the gateway and read-model retention, both outside this flow | Those flows landing, then the proposal's step-5 measurements |

## Dependencies (outside this flow)

- Read-model commit retention in Core (`READ_MODEL_COMMIT_RETENTION.md`): the open-set view is a read model
  whose commits are journaled and resident. This flow ships without it; the memory target needs that flow.
  This flow's prune bounds the view's key index, not its commit journal; both edit
  `store_read_model.rs`, so the two flows coordinate on that file.
- Parquet ZSTD codec: the storage factor.
- Push through the gateway: the read factor beyond long-poll.
- Tenant-scoped OCC counter in Core (Findings 7); then caller-chosen ids and enqueue dedupe.
- Gateway caller attribution for view and append routes.
- `ALLSOURCE_VIEWS` enabled on `allsource-core` (Findings 9; checked before release with `fly secrets list`).
- Go's ingest ack gains a `Version` field (`allsource.go:359-364` has none today); part of this flow, listed
  so the Go builder does it.

## Assumptions

1. Production has views enabled through a secret (Findings 9).
2. ULIDs make cross-tenant entity-id collisions negligible.
3. Worker clocks agree within `clockSkew`.
4. Feed order matches version order for appends that depend on each other: a writer learns version `n`
   only from a response sent after event `n` was ingested, so its `n+1` follows `n` in the feed.
5. Random start among four candidates keeps claim conflicts low; measured, not proven.
6. Each SDK can carry a per-request header and a per-request retry count of zero without a breaking change
   to its public client type.
7. Among the three newest events by `(timestamp, version)`, the highest `version` is the entity's newest:
   two appends to one item can take timestamps out of version order only when they race, and a race of more
   than three is not expected. The SDK sends no client timestamp.
8. The Query Service's commit client can carry `prune` and read `keys` and `rows` from the commit answer
   (`rust_core_client.ex:790-809` returns only the revision today; it is extended in this flow).
9. The gateway's rate-limit `429` on `POST /api/v1/events` is answered before forwarding to Core, so nothing
   was appended (Confidence names the test that settles it).

## Acceptance

A reviewer can run each of these once the work lands.

1. `ls sdks/contract/fixtures/queue_*.json` lists the 46 files in the fixtures table, and every request in
   them (top-level or inside `exchanges`) has `"X-Allsource-Caller": "queue.triage"` in its headers.
2. All four fixture suites pass: `npm --prefix sdks/typescript test -- contract-fixtures`,
   `cargo test --manifest-path sdks/rust/Cargo.toml --test contract_fixtures`,
   `go -C sdks/go test -run Contract ./...`,
   `python -m pytest sdks/python-client/tests/test_contract_fixtures.py`. Deleting one `queue_*` runner in
   any suite makes that suite fail (each names the unconsumed fixture in its own words).
3. `mix test test/query_service_ex/views/reducer_test.exs` in `apps/query-service` passes, including the
   cases that pin resurrection without `initial` and its absence with it.
4. The Core validator accepts the new fields and refuses a bad value. Start a local Core with views on and
   auth off (`apps/core/README.md:120`, `:185`), under the machine's shared build lock:
   `ALLSOURCE_VIEWS=1 AUTH_DISABLED=true /bin/sh /Users/decebaldobrica/Projects/chronos/flow-handoff/with-build-lock.sh cargo run --manifest-path apps/core/Cargo.toml --bin allsource-core`.
   Then:
   `curl -s -o /dev/null -w "%{http_code}" -X PUT localhost:3900/api/v1/views/q_check -H "Content-Type: application/json" -d '{"source":{"prefixes":["q.check."]},"key":"{entity_id}","ops":[{"on":"q.check.","status":{"field":"status","from":"suffix","initial":["open"],"on_reject":"skip_event"}}]}'`
   prints `200`; the same with `"on_reject":"other"` prints `400` and the body carries `invalid_view`.
   On the same Core, `cargo test --manifest-path apps/core/Cargo.toml --lib store_read_model` (under the
   build lock) passes the prune tests.
5. The TypeScript e2e test passes against local Core and Query Service: two workers racing for one item
   produce exactly one successful claim, and every other claim answers `409`; 50 items with 4 workers
   are each completed exactly once; an idle `work()` (one lane, default `lease`, nothing due) issues at most 4 requests in the 60
   seconds after its first `changes` call, startup requests excluded; an item enqueued with a short `maxAge`
   is gone from `list()` after `sweep()` and its entity has an `expired` event; after crossing a lowered
   prune threshold, `list()` returns exactly the open items and the view's `keys` equals its `rows`.
6. `q.enqueue({ data })` with a 4,097-byte payload throws `PayloadTooLarge` whose message contains `ref`,
   and the stub transport records zero requests (fixture `queue_enqueue_too_large`).
7. `grep -rnE "(apps|crates)/" sdks/typescript/src sdks/rust/src sdks/go sdks/python-client/src` shows no
   import or module path into `apps/` or `crates/`.
8. `docs/contracts/latest-state/README.md` documents `initial` and `on_reject`, the read-model commit's
   `prune` flag and the `keys`/`rows` counts, and `sdks/contract/README.md`
   documents `"now"`, `"ids"`, `"exchanges"`, `"body_bytes"`, decoded query values, null-request fixtures
   and the work scenario.
9. `mix test test/query_service_ex/views/view_folder_test.exs` in `apps/query-service` passes, including the
   prune trigger cases.
10. Before any SDK release: `allsource-core` and `allsource-query` run the revision that carries the
    validator, the prune and the reducer changes (`fly releases -a allsource-core` and
    `-a allsource-query` show it), and `fly secrets list -a allsource-core` shows `ALLSOURCE_VIEWS`.

## Semantic ISA

Mode: DESIGN. The agent is the SDK queue client acting for a caller's worker process. The caller's handler,
which may be an LLM agent, is the proposal generator; the queue module is the kernel that admits or refuses
each write.

### Scope

- **Agent:** a worker loop that turns caller intent (enqueue, finish a job) and view rows into appends.
- **Environment:** Core's event ingest, the view routes through the gateway, the local clock, process memory.
- **Harms, ranked:** (1) two workers both committing a result for one item (OCC prevents it; two handlers
  running at once is possible and accepted under at-least-once delivery); (2) a closed item reopened; (3) an
  unbounded or oversized write (snapshot-scale payloads, progress storms); (4) a view redefinition that
  rebuilds a tenant's queue repeatedly; (5) a request storm against the gateway on errors or on a stale
  due time; (6) leaking another tenant's version counts; (7) spending the tenant's event quota or bill on
  queue churn (claims, extends, progress, sweeps); (8) a view that stops folding at the read-model caps.

### Side-effect inventory

| Capability | System | Reversible? | Affected if it misfires |
|---|---|---|---|
| Define the queue view | Core `PUT /api/v1/views/{view}` | Yes, by redefinition, at the cost of a full rebuild | every worker and board on the queue |
| Replace the queue view (`migrateView`) | Core `PUT /api/v1/views/{view}` over a stored definition | Partly: the old definition can be put back, but each `PUT` bumps `generation` and rebuilds every row, and cursors get `409 view_reset` | every worker and board on the queue; the tenant's Query Service fold |
| Append `enqueued` | Core ingest | No (append-only); a wrong item can be dismissed | the tenant's queue and storage |
| Append `claimed` (claim or extend) | Core ingest | Yes, by `released` or lease lapse | other workers |
| Append `released` | Core ingest | Yes, by a new claim | the worker that released |
| Append `completed`, `dead_lettered`, `dismissed`, `expired` | Core ingest | No: terminal, item never reopens | the item's submitter |
| Append `retry_scheduled` | Core ingest | Yes, the item is claimable after `not_before` | the item's submitter |
| Append `progress.reported` | Core ingest | No; harmless content | storage, readers of progress |
| Every append above, as cost | gateway quota and billing: `events_used`, overage, x402 | No: metered and billed once accepted | the tenant's bill; every other writer once the quota runs out |
| Every append above, as fold work | Query Service commit to the view's read model (journaled, resident) and one key per item | Bounded: the prune drops keys of closed items; the journal is not reclaimed here (dependency) | the tenant's Query Service fold and Core memory |
| Every append above, as Core residency | Core: the event in the resident set and its index entries, plus one `entity_versions` entry per item entity, charged and never evicted (`store.rs:203-206`, `:822-823`, `:864-904`); progress adds one entity per queue, not per item | No, until the read-model and event retention dependencies land | Core's resident memory, the cost the brief exists to cut |
| Every queue read, as cost | gateway query meter: `queries_used` against `queries_quota` (`delegation.go:292-302`, `x402/quota_gate.go:248`) | No: metered once answered | the tenant's bill and query quota |
| Take a view slot | Core view registry, one of 64 per tenant (`store_view.rs:30`) | Only by an operator's `DELETE /api/v1/views/{view}`; the SDK has no delete | the tenant's other views |
| Take a caller label | gateway attribution, one of 64 per tenant (`query_egress.go:42-45`) | Ages out with the gateway's label window | the tenant's other callers' attribution |
| Hold a long-poll slot | gateway, one of 8 per tenant and 64 per gateway (`egress_guard.go:42`) | Yes, released when the request ends | the tenant's other long-pollers (`sync`, other queues) |
| Prune a view | Core: one `prune` read-model commit, sent by the Query Service folder | Effectively yes: no row changes; the dropped version entries belonged to deleted rows; every older cursor gets one `409 view_reset` | every reader of the view |
| Read view info, pages, changes | gateway, Core | n/a (read) | gateway egress |
| Read an item's newest event (ambiguous outcome, `seq` recovery) and an item's `data` | Core `GET /api/v1/events/query` | n/a (read) | gateway egress |
| Log and count | local logger and metrics (version mismatch on claim, dropped rows, violations) | n/a (local) | the operator's logs |
| Sleep / backoff | local | n/a | the worker's latency |

### Instruction set

| Instruction | Core | Governance property | Sink? | Replaces capability |
|---|---|---|---|---|
| `HANDLE(job)` (caller's worker code) | Cognitive | Probabilistic output | no | — |
| `LOAD(view_info)` | Memory | Deterministic I/O | no | read view info |
| `LOAD(lane_page)` | Memory | Deterministic I/O | no | read pages |
| `LOAD(changes_wait)` | Memory | Deterministic I/O | no | read changes |
| `LOAD(latest_event)` | Memory | Deterministic I/O | no | read an item's newest event and its `data` |
| `LOG` | Memory | Deterministic local write | no | log and count |
| `READ_CLOCK` | Memory | Deterministic I/O (value is recorded, then passed in) | no | — |
| `VERIFY(view_definition)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(item_input)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(claimable)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(job_held)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(expirable)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(progress_window)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(migration)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(recovered_version)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(append_answer)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(prune)` | Normative | Deterministic checkpoint (Query Service) | no | — |
| `VERIFY(changes_wait)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(read_budget)` | Normative | Deterministic checkpoint | no | — |
| `STORE(view_definition)` | Execution | Deterministic action | **yes** | define the queue view |
| `MIGRATE(view_definition)` | Execution | Deterministic action, rebuilds rows | **yes** | replace the queue view |
| `APPEND(enqueued)` | Execution | Deterministic action | **yes** | append `enqueued` |
| `APPEND(claimed)` | Execution | Deterministic action | **yes** | append `claimed` |
| `APPEND(released)` | Execution | Deterministic action | **yes** | append `released` |
| `APPEND(retry_scheduled)` | Execution | Deterministic action | **yes** | append `retry_scheduled` |
| `APPEND(terminal)` (`completed`, `dead_lettered`, `dismissed`, `expired`) | Execution | Terminal action | **yes** | terminal appends |
| `APPEND(progress)` | Execution | Deterministic action | **yes** | append `progress.reported` |
| `HOLD(changes_wait)` | Execution | Deterministic action, one per client per queue | **yes** | hold a long-poll slot |
| `PRUNE(view)` (Query Service, applied by Core) | Execution | Deterministic action, generic over read models | **yes** | prune a view |
| `BACKOFF` | Meta-cognitive | Deterministic control flow | no | sleep / backoff |

Every inventory row maps to one instruction. The rows that are properties of other instructions map to
them: "as cost", "as fold work" and "as Core residency" to every `APPEND`; "every queue read, as cost" to
every `LOAD` and `HOLD`, bounded by `VERIFY(read_budget)`; "take a view slot" to `STORE(view_definition)`;
"take a caller label" to every request instruction, since the header rides on each. There is no instruction
to delete the view or to append an event type outside the vocabulary; a call for either is refused as
outside the set.

### Bindings

All schemas are closed (`additionalProperties: false`). Shared definitions:
`lane = ^[a-z0-9_]{1,32}$`, `rank = ^[0-9]{9}$`, `seq = integer ≥ 1`, `ts = RFC 3339 UTC with milliseconds`,
`entity = ^queue:[a-z][a-z0-9_]{0,41}:item:[0-9A-HJKMNP-TV-Z]{26}$`.

```json
[
  { "instruction": "APPEND(enqueued)",
    "input_schema": { "type": "object", "additionalProperties": false,
      "required": ["entity_id", "expected_version", "payload"],
      "properties": {
        "entity_id": { "$ref": "#entity" }, "expected_version": { "const": 0 },
        "payload": { "type": "object", "additionalProperties": false,
          "required": ["lane", "rank", "seq", "expires_at"],
          "properties": { "lane": { "$ref": "#lane" }, "rank": { "$ref": "#rank" }, "seq": { "const": 1 },
            "expires_at": { "$ref": "#ts" }, "ref": { "type": "string", "maxLength": 256 },
            "data": { "type": "object" } } } } },
    "output_schema": { "oneOf": [ { "required": ["id", "version"] }, { "error": "AlreadyEnqueued | PayloadTooLarge | InvalidQueueInput" } ] } },
  { "instruction": "APPEND(claimed)",
    "input_schema": { "type": "object", "additionalProperties": false,
      "required": ["entity_id", "expected_version", "payload"],
      "properties": { "entity_id": { "$ref": "#entity" }, "expected_version": { "$ref": "#seq" },
        "payload": { "type": "object", "additionalProperties": false,
          "required": ["lane", "rank", "seq", "worker", "lease_until", "attempt"],
          "properties": { "lane": { "$ref": "#lane" }, "rank": { "$ref": "#rank" }, "seq": { "$ref": "#seq" },
            "worker": { "pattern": "^[A-Za-z0-9_.-]{1,64}$" }, "lease_until": { "$ref": "#ts" },
            "attempt": { "type": "integer", "minimum": 1 } } } } },
    "output_schema": { "oneOf": [ { "required": ["job"] }, { "skip": "version_conflict" } ] } },
  { "instruction": "APPEND(terminal)",
    "input_schema": { "type": "object", "additionalProperties": false,
      "required": ["entity_id", "event", "expected_version", "payload"],
      "properties": { "entity_id": { "$ref": "#entity" },
        "event": { "enum": ["completed", "dead_lettered", "dismissed", "expired"] },
        "expected_version": { "$ref": "#seq" },
        "payload": { "type": "object", "additionalProperties": false, "required": ["lane", "rank", "seq"],
          "properties": { "lane": { "$ref": "#lane" }, "rank": { "$ref": "#rank" }, "seq": { "$ref": "#seq" },
            "ref": { "type": "string", "maxLength": 256 }, "data": { "type": "object" },
            "reason": { "type": "string", "maxLength": 1024 } } } } },
    "output_schema": { "oneOf": [ { "ok": true }, { "error": "LeaseLost | ItemNotOpen | PayloadTooLarge" } ] } },
  { "instruction": "APPEND(released) | APPEND(retry_scheduled)",
    "input_schema": "as APPEND(terminal), with event in [released, retry_scheduled]; retry_scheduled requires not_before (ts) and reason",
    "output_schema": { "oneOf": [ { "ok": true }, { "error": "LeaseLost" } ] } },
  { "instruction": "APPEND(progress)",
    "input_schema": { "type": "object", "additionalProperties": false, "required": ["entity_id", "payload"],
      "properties": { "entity_id": { "pattern": "^queue:[a-z][a-z0-9_]{0,41}:progress$" },
        "payload": { "type": "object", "additionalProperties": false, "required": ["item", "seq_at_report", "data"],
          "properties": { "item": { "pattern": "^[0-9A-HJKMNP-TV-Z]{26}$" }, "seq_at_report": { "$ref": "#seq" },
            "data": { "type": "object" } } } } },
    "output_schema": { "oneOf": [ { "ok": true }, { "coalesced": true } ] } },
  { "instruction": "STORE(view_definition)",
    "input_schema": { "type": "object", "additionalProperties": false, "required": ["view", "definition"],
      "properties": { "view": { "pattern": "^queue_[a-z][a-z0-9_]{0,41}$" },
        "definition": { "const": "<the SDK's generated definition for this queue name, structurally equal>" } } },
    "output_schema": { "oneOf": [ { "required": ["generation"] }, { "error": "QueueDefinitionMismatch | ViewsDisabled" } ] } },
  { "instruction": "MIGRATE(view_definition)",
    "input_schema": { "type": "object", "additionalProperties": false,
      "required": ["view", "expected_generation", "definition"],
      "properties": { "view": { "pattern": "^queue_[a-z][a-z0-9_]{0,41}$" },
        "expected_generation": { "type": "integer", "minimum": 1 },
        "definition": { "const": "<the SDK's generated definition for this queue name, structurally equal>" } } },
    "output_schema": { "oneOf": [ { "required": ["generation"] }, { "error": "QueueDefinitionMismatch" } ] } },
  { "instruction": "LOAD(latest_event)",
    "input_schema": { "type": "object", "additionalProperties": false, "required": ["entity_id"],
      "properties": { "entity_id": { "$ref": "#entity" } } },
    "output_schema": "ambiguous outcome: the events of the sent type, up to 5 newest, and whether one has version == seq (and, for claimed, this worker and lease_until); recovery: the highest-version event among the 3 newest of any type; both with header X-Consistency: strong; an event_type outside the queue vocabulary is returned as foreign; entity_version is discarded" },
  { "instruction": "HOLD(changes_wait)",
    "input_schema": "view name as above; after = integer revision from an earlier answer; wait = clamp(ceil(seconds to a future due), 1, 20); limit 100; one per client per queue",
    "output_schema": "the contract section 4 changes body, or view_reset, or a refusal handled by BACKOFF" },
  { "instruction": "PRUNE(view)",
    "input_schema": { "type": "object", "additionalProperties": false,
      "required": ["expected_revision", "checkpoint", "ready", "prune", "changes"],
      "properties": { "expected_revision": { "type": "integer", "minimum": 1 },
        "checkpoint": "the model's current checkpoint, unchanged", "ready": "the model's current ready, unchanged",
        "prune": { "const": true }, "changes": { "const": {} }, "reset": { "const": false } } },
    "output_schema": "{revision, keys, rows} with keys == rows, or 409 on a moved revision (dropped, re-checked next commit)" },
  { "instruction": "LOAD(lane_page) | LOAD(changes_wait) | LOAD(view_info)",
    "input_schema": "view name as above; prefix = <lane>:; after = integer revision; wait 1..20; limit 1..500",
    "output_schema": "the contract section 4 bodies; rows parsed into {key, status, seq, lane, rank, worker?, lease_until?, not_before?, expires_at, attempts}; a row missing seq, lane or rank is dropped and counted" }
]
```

A binding failure is refused, never coerced: a row whose `seq` is a string is dropped, not parsed.

### Taint and sinks

- **Taint sources:** caller inputs (`data`, `ref`, `reason`, `lane`, `rank`, `worker`, `expectedGeneration`);
  `HANDLE` output; view rows (any tenant writer can shape them, and they lag); the newest event read by
  `LOAD(latest_event)` (any tenant writer can append it); `409` bodies (`current_version` may count another
  tenant's writes); the clock.
- **Propagation:** anything computed from a tainted value is tainted: `seq` from a row, `lease_until`
  from the clock. Tag-dropping paths and how the tag survives: a value appended to Core and read back as a
  view row re-enters as a row, which is a taint source in its own right (STORE then LOAD cannot launder);
  a pending progress value held across the coalescing window keeps its tag in memory; a `Job` object carries
  its version only from the kernel's own successful append, never from caller input.
- **Sinks:** every Execution instruction above.
- **Clearing:**

| Sink | Input cleared by | Deterministic check |
|---|---|---|
| `STORE(view_definition)` | `VERIFY(view_definition)` | `LOAD(view_info)` returned `404 view_not_found` (not `views_disabled`), and the body is the SDK's generated definition for a name matching `^[a-z][a-z0-9_]{0,41}$`; on any stored definition not structurally equal, refuse |
| `APPEND(enqueued)` | `VERIFY(item_input)` | schema above; payload ≤ 4,096 bytes by the defined measure; lane in `lanes`; id SDK-generated and 26 Crockford base32 characters |
| `APPEND(claimed)` (claim) | `VERIFY(claimable)` | row passed binding; status and times as in "Claim", against the recorded clock value; `attempts < maxAttempts` (else the row goes to `dead_lettered`); `expected_version = row.seq`, `seq = row.seq + 1`; the 409 fallback is "skip", never "retry with `current_version`" |
| `APPEND(dead_lettered)` from a row | `VERIFY(claimable)` | the row is claimable with a lapsed lease and `attempts >= maxAttempts`; `expected_version = row.seq`; `reason: "max_attempts"` |
| `APPEND(claimed)` (auto-extend) | `VERIFY(job_held)` | job held; at least `lease / 2` since its last claim or extend by the recorded clock |
| Every append | `VERIFY(append_answer)` | classify the answer in the fixed order of "Answers to an append": `402` and `429 quota_exceeded` never resend; only the class-4 refusals named by `error` code resend the identical body, at most 3 sends; `422 schema_violation` and other `4xx` never resend; everything else, `500` and unnamed `503` bodies included, reaches the ambiguous rule, which resends only an enqueue the read shows absent; per job, at most one claim, one extend per `lease / 2`, one progress per minute and one terminal |
| `HOLD(changes_wait)` | `VERIFY(changes_wait)` | `after` came from an answer in this loop; `wait` = `clamp(ceil(seconds to a due time later than now), 1, 20)`, else 20; one held request per client per queue; `402`/`quota_exceeded` ends the loop |
| `LOAD(latest_event)` and every other `LOAD` | `VERIFY(read_budget)` | `job.data()` at most one successful read per job (cached; a failed read is re-issued on the next call); at most one read per ambiguous append and one per recovered sweep or dismiss; `402`/`quota_exceeded` on a read raises and ends `work()` |
| `PRUNE(view)` | `VERIFY(prune)` | the `keys` and `rows` in Core's last commit answer give `keys - rows` over the threshold; `changes` empty, `reset` false, `checkpoint` and `ready` copied from the model; `expected_revision` is the revision just committed |
| `APPEND(claimed)` (extend), `released`, `retry_scheduled`, terminal from a job | `VERIFY(job_held)` | the job's version came from this process's successful append; payload ≤ 4,096 bytes; `reason` ≤ 1,024 bytes; event in the closed vocabulary |
| `MIGRATE(view_definition)` | `VERIFY(migration)` | called explicitly through `migrateView`, never from `work()`; a fresh `LOAD(view_info)` shows `generation == expected_generation`; the body is the SDK's generated definition, never caller-supplied; on a moved generation, refuse |
| `APPEND(terminal)` (`expired`, `dismissed`) from a row | `VERIFY(expirable)` | `expires_at ≤ now` and not held (for `expired`), row passed binding, `expected_version = row.seq` |
| `APPEND(terminal)` (`expired`, `dismissed`) after a `409` | `VERIFY(recovered_version)` | at most one retry per call; `LOAD(latest_event)` returned an event in the queue vocabulary that is not terminal; for `expired` also: that event has no `seq` and is not a `claimed` whose `lease_until + clockSkew` is later than now; `expected_version` = that event's `version`, `seq` = it plus one; `lane` and `rank` from the row, not from the read event |
| Any append after no answer, `502`, `504` or a body-less `503` | ambiguous-outcome rule | success only if `LOAD(latest_event)` shows the sent `seq`, event type and, for `claimed`, this worker and `lease_until`; for `enqueue` with no events, one identical resend; otherwise treated as `409`; never resends any other append |
| `APPEND(progress)` | `VERIFY(progress_window)` | job held; no progress for this item in the last 60 s of the recorded clock; payload ≤ 4,096 bytes |

The last line of defence for harm 1 (two committed results) is outside the kernel and deterministic: Core's
`expected_version` check (`store.rs:827-831`). For harm 2 it is the fold's `initial` / `on_reject`, except
for a forged `enqueued`, which `dismiss()` clears.

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| Input fails a binding | instruction, field, value length (not the value) | typed error to the caller (`InvalidQueueInput`, `PayloadTooLarge` naming `ref`); nothing sent |
| Row fails binding | view, key, missing field | row dropped from candidates, counted; loop continues |
| `409` on claim | entity id, expected version | skip to next candidate (FALLBACK); no error |
| `409` on a job write | entity id, job version | `LeaseLost` to the caller; job discarded |
| Stored definition differs | view, stored generation | `QueueDefinitionMismatch`; no `PUT`; caller runs `migrateView()` deliberately |
| Generation moved during `migrateView` | view, expected and stored generation | `QueueDefinitionMismatch`; no `PUT`; caller re-reads and decides |
| Append with no answer, `502`, `504` or a body-less `503` | entity id, sent `seq`, status | one `LOAD(latest_event)`; success or `409` path by its result; one resend for an absent `enqueue`; `OutcomeUnknown` if still unknown |
| Append refused with a named class-4 refusal (`503` with `archive_index_incomplete`, `archive_hydration_refused`, `archive_budget_exceeded`, `not_ready`, or a non-quota `429`) | entity id, status, `error`, `Retry-After` | sleep and resend the identical append, at most 3 sends; then the SDK's existing error |
| `429 quota_exceeded` on an append | tenant quota error | `QuotaExceeded`; nothing resent; `work()` stops claiming |
| `422 schema_violation` on an append | detail | `EventRejected`; nothing resent |
| Lapsed lease with `attempts >= maxAttempts` | entity id, attempts | `dead_lettered` with `max_attempts` instead of a claim |
| View info `404 views_disabled` | view | `ViewsDisabled`; no `PUT` |
| `409` on `expired` or `dismissed` | entity id, row `seq`, newest version read | one recovery retry under `VERIFY(recovered_version)`; second `409` skips (sweep) or raises `ItemNotOpen` (dismiss) |
| Tombstones over the threshold (Query Service) | view, `keys`, `rows` | `PRUNE(view)`; readers get one `409 view_reset`; a `409` on the prune is dropped and re-checked on the next commit |
| `402` or `429 quota_exceeded` on any request | status, tenant quota error | `QuotaExceeded`; nothing resent; `work()` ends |
| Another `4xx` on an append | status, detail | `EventRejected` or the existing error; nothing resent |
| `500` or an unnamed `503` body on an append | entity id, sent `seq`, status, body | the ambiguous-outcome read; success or `409` path by its result |
| `429` / `503` / network on a read | status, `Retry-After` | BACKOFF and repeat the identical request inside `work()`; typed error outside it |
| Call outside the instruction set | the attempted operation | refused at the type level (no such method); nothing sent |

### Kernel sketch

Language-neutral; each SDK implements it as a pure function inside its queue module. The clock is read
once per decision by `READ_CLOCK` and passed in, so every admit decision is reproducible from its inputs.

```
admit(instruction, inputs, now, registry) -> Run | Refuse { rule, evidence }
  if !binding(instruction).accepts(inputs)               -> Refuse("schema")
  if is_sink(instruction) and !cleared(inputs, instruction, now)
                                                          -> Refuse("uncleared-input-at-sink")
  Run
```

### ISA test matrix

Driven by stub transports and a scripted clock, in each SDK's fixture suite or unit tests; no live service
and no model in the loop.

| Sink | Tainted input refused | VERIFY-cleared input admitted |
|---|---|---|
| `STORE(view_definition)` | stored definition differs → no `PUT` (`queue_view_mismatch`); views off → no `PUT` (`queue_views_disabled`) | `view_not_found` then the definition `PUT` (`queue_view_define`); same definition with reordered keys → no `PUT` (`queue_view_get_existing`) |
| `MIGRATE(view_definition)` | generation moved since the caller read it → no `PUT` (`queue_view_migrate_moved`); `work()` never calls it (unit test) | generation unchanged → `PUT` of the SDK's definition (`queue_view_migrate`) |
| `APPEND(terminal)` after `409` | sweep: newest event is a live SDK claim → no retry (`queue_sweep_live_claim`); newest event terminal or foreign → no retry; a second `409` → no third request (unit test) | sweep: non-terminal newest event without `seq` → one retry at its version (`queue_sweep_recover`) |
| Append, ambiguous outcome | newest event is another worker's claim → treated as `409`, no second append (unit test) | newest event is this worker's claim at the sent `seq` → job yielded (`queue_claim_ambiguous`); absent enqueue → one resend (`queue_enqueue_ambiguous_absent`) |
| Every append, answer class | `429 quota_exceeded` → nothing resent (`queue_enqueue_quota_exceeded`); twenty `409`s → next request still sent (unit test) | named `503` refusal → sleep and identical resend (`queue_enqueue_archive_503`, `queue_complete_archive_503`) |
| `APPEND(dead_lettered)` from a row | live lease or `attempts < maxAttempts` → claimed instead, no dead letter | lapsed lease, `attempts` 5 of 5 (`queue_claim_exhausted`) |
| `HOLD(changes_wait)` | a past due time → `wait=20`, not 1 (`queue_wait_due_past`); a second `work()` loop in the process → no second held request (unit test) | future due → `wait=8` (`queue_wait_due`); idle → same `after` repeated (`queue_wait_idle`) |
| `PRUNE(view)` | under the threshold → no prune sent; a prune carrying `changes` or `reset` → Core `400`; a stale revision → `409`, dropped (Core and QS tests) | over the threshold → one prune, `keys == rows` after, no row changed (Core and QS tests, e2e) |
| `LOAD` with `VERIFY(read_budget)` | a second `job.data()` → no request; `402` on `changes` → no further request (`queue_wait_payment_required`) | first `job.data()` → one read (`queue_job_data`) |
| Every append, answer class (round 3) | `500` → read, no resend (`queue_complete_500`); `402` → nothing resent (`queue_enqueue_payment_required`) | ambiguous enqueue followed by another worker's claim → success by `version == seq` (`queue_enqueue_ambiguous_claimed`) |
| `APPEND(enqueued)` | 4,097-byte payload → no request (`queue_enqueue_too_large`); invalid name (`queue_name_invalid`); lane not in `lanes` | valid item → `expected_version: 0`, `seq: 1` (`queue_enqueue`) |
| `APPEND(claimed)` claim | row with live lease, row with future `not_before`, row missing `seq`: no request | enqueued row (`queue_claim`); lapsed lease (`queue_claim_expired_lease`); claimable row on page 2 (`queue_work_page_2`) |
| `APPEND(claimed)` extend | job whose last write got 409 → `LeaseLost`, no request | held job (`queue_extend`) |
| `APPEND(released)` | job not held → no request | `queue_release` |
| `APPEND(retry_scheduled)` | attempts exhausted → routed to dead letter instead | `queue_fail_retry` |
| `APPEND(terminal)` from job | `reason` over 1,024 bytes truncated, then size-checked; lease lost → `LeaseLost` (`queue_complete_lease_lost`) | `queue_complete`, `queue_fail_dead_letter` |
| `APPEND(terminal)` from row | `expires_at` in the future, or held with a live lease → no `expired` | `queue_sweep_expire`, `queue_dismiss` |
| `APPEND(progress)` | second report inside 60 s → nothing sent (`queue_progress_coalesced`) | `queue_progress` |
| Tag-dropping path | a value written then read back as a row is re-validated: a row whose `seq` was altered by a foreign writer causes a 409 and a skip, not a retry | — |
| Outside the set | no method exists to append another event type or delete the view; a compile-time or attribute check in each SDK's tests | — |

Rollout: the fold change is opt-in per view, so existing views are unaffected, and it deploys before any SDK
release (Design, "Rollout order"). After the first queue runs, its `rejected_transition` count is read: a
non-zero count is a writer bypassing the SDK, which is the case the change exists for.

## Review history

- Round 1, implementer view: [2026-12-05-sdk-work-queues-design-review-r1-implementer.md](2026-12-05-sdk-work-queues-design-review-r1-implementer.md),
  `findings` (4 blocking, 8 should, 4 nit), against `design-sha256` `e75ea3fc…9ffb9`; all 16 resolved in
  round 2's revision.
- Round 1, correctness view: not completed (the reviewer stopped at a permission prompt and reached its
  deadline without output).
- Round 2, correctness view: [2026-12-05-sdk-work-queues-design-review-r2-correctness.md](2026-12-05-sdk-work-queues-design-review-r2-correctness.md),
  `findings` (6 blocking, 6 should, 4 nit), against `design-sha256` `3227a985…824b`; all 16 resolved in
  round 3's revision. Finding 1 (read-model caps) was first resolved by the owner's choice of Query Service
  compaction, replaced in round 3 by the Core prune.
- Round 2, implementer view: [2026-12-05-sdk-work-queues-design-review-r2-implementer.md](2026-12-05-sdk-work-queues-design-review-r2-implementer.md),
  `findings` (2 blocking, 9 should, 7 nit), against the same digest; all 18 resolved in round 3's revision.
  Finding 18 (a PR against the repo's commit-to-main default) stands: the owner asked for one draft PR for
  this flow.
- Round 3, correctness view: [2026-12-05-sdk-work-queues-design-review-r3-correctness.md](2026-12-05-sdk-work-queues-design-review-r3-correctness.md),
  `findings` (3 blocking, 8 should, 2 nit), against `design-sha256` `eee2b7ac…8d13`; all 13 resolved in this
  revision. Finding 1 (multi-node race in the compaction) led the owner to choose the atomic Core prune.
- Round 3, implementer view: [2026-12-05-sdk-work-queues-design-review-r3-implementer.md](2026-12-05-sdk-work-queues-design-review-r3-implementer.md),
  `findings` (5 blocking, 7 should, 4 nit), against the same digest; all 16 resolved in this revision.
- Round 3 reached the review cap; on the owner's instruction this revision goes to the owner for approval
  without a fourth reviewer round, so no review has checked it.
