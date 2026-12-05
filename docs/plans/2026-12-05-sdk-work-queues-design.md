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
closed item, and progress reports move to their own entity so they never advance the item's version. The
SDK wire shape is pinned by new contract fixtures that all four suites consume.

## Context

### What exists

| Piece | Where | What it gives the queue |
|---|---|---|
| Conditional append | `apps/core/src/infrastructure/web/api.rs:255-282` (`ingest_event`), `archive_work.rs:54-71` (`append`), `apps/core/src/store.rs:790-854` | `expected_version` checked and the WAL appended under one DashMap entry lock (`store.rs:821-847`). A mismatch is `VersionConflict`, answered as `409 {"error":"version_conflict","expected_version","current_version"}` (`apps/core/src/error.rs:177-183`). The new version is returned in the ingest response (`api.rs:280`). |
| Version counter | `apps/core/src/store.rs:203-206`, `:1281-1283`, `:1317-1324` | `entity_versions` is keyed by the bare entity id, not by tenant. See "Findings" below. |
| View definitions and validation | `apps/core/src/store_view.rs:135-145` (name), `:178-201` (key template), `:203-229` (value expressions), `:280-319` (`status`), `:30-31` (64 views per tenant, 8 KiB per definition), `:56-59` (views off unless `ALLSOURCE_VIEWS=1`) | Core validates and stores; it never applies a reducer. |
| View routes | `apps/core/src/infrastructure/web/view_api.rs:136-287` | define, get, delete, list, one row, pages, changes. |
| View row ordering | `apps/core/src/store_read_model.rs:103` (`rows: BTreeMap<String, Value>`), `:466-468` and `:597-599` (page by `range(prefix..)` while `starts_with(prefix)`) | Pages are in byte-lexical key order within a prefix. |
| The fold | `apps/query-service/lib/query_service_ex/views/reducer.ex` (pure reducer), `view_folder.ex:251-256` (loads the row by key, calls `Reducer.fold/3`, emits `rejected_transition` telemetry) | Applied by the Query Service per tenant, per ADR-021 and CLAUDE.md "Per-tenant read-model compute lives in the Query Service". |
| Contract | `docs/contracts/latest-state/README.md` section 4 (views, `status`, `delete`, pages, `changes?after&wait`, `409 view_reset`), section 4 "SDK surface" (`sync`) | The queue reuses these routes unchanged. |
| Fixtures | `sdks/contract/README.md`, `sdks/contract/fixtures/*.json` (24 files) | One request/response per file; every suite enumerates the directory and fails on a fixture no runner consumes (`sdks/typescript/test/contract-fixtures.test.ts:50`, `:424`). |
| Caller attribution | `docs/contracts/read-cost.md:16-31`; gateway `apps/control-plane/query_egress.go:42-120` | `X-Allsource-Caller` must match `^[a-z][a-z0-9_.]{0,63}$`. The gateway attributes event-query responses only. |

### Each SDK today

| SDK | Views and sync | Conditional append | Caller header |
|---|---|---|---|
| TypeScript | `sdks/typescript/src/client.ts:372-392` (define/get/delete/list), `:418-447` (pages), `:453-467` (changes with long-poll timeout), `:476-` (`sync`), `:690` (`Retry-After`); types in `src/types.ts:387`, `:455`, `:520-545` | **Missing**: `IngestEventInput` (`types.ts:56-68`) has no `expected_version`. The 409 parser exists (`client.ts:105`) | **Missing** |
| Rust | `sdks/rust/src/latest.rs:856` (`define_view`), `:929` (`sync`), `:52` and `:1110` (`Retry-After`) | Present: `client.rs:846` (`with_expected_version`), 409 parsing `client.rs:442-449` | Present but static: `ClientConfig::caller: Option<&'static str>` (`client.rs:78-103`); per-request override only on `QueryEventsParams` |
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
   (`reducer.ex:236`). Within one op object the order is fixed by `@operations` (`reducer.ex:18`,
   `:230`), so a `delete` beside a `status` in the same object runs first.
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
   2). The queue works around this (Design, "Entity ids") and records the Core fix as a dependency.
8. **Progress on the item entity would break claims.** Any append to the item entity advances its version.
   If progress events lived there outside the view's source, the row's `seq` would go stale and the item
   would become unclaimable after its lease expired; inside the source, `progress` would become a status.
   Progress gets its own entity.
9. **Views are off by default** (`store_view.rs:56-59`) and `apps/core/fly.toml` does not set
   `ALLSOURCE_VIEWS`. Assumption: production enables it through a Fly secret; not checked, since this
   design runs nothing. If it does not, enabling it is a dependency.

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
| Job | `job.complete({ref?, data?})`, `job.fail({reason, retry?})`, `job.release()`, `job.extend({lease?})`, `job.progress(data)` | same names, snake case | `Complete`, `Fail`, `Release`, `Extend`, `Progress` | snake case |

Options, all optional except the name: `lanes` (ordered list, default `["default"]`), `lease` (default
5 minutes), `maxAge` (default 14 days), `maxAttempts` (default 5), `retryBackoff` (base delay, doubled per
attempt, default 30 seconds, capped at `lease`), `clockSkew` (default 5 seconds), `defineView` (default
`true`). Defaults are configuration values copied from the proposal, not forecasts.

Input rules, enforced client-side before any request:

- `name`: `^[a-z][a-z0-9_]{0,41}$` (Findings 5).
- `lane`: `^[a-z0-9_]{1,32}$`, and listed in `lanes`.
- `rank`: integer `0..=999_999_999`, default `500_000_000`, sent as a 9-digit zero-padded string. Lower
  ranks are served first.
- `worker`: `^[A-Za-z0-9_.-]{1,64}$`.
- `ref`: string, at most 256 bytes, opaque to the SDK (an entity id or content hash).
- `data`: JSON object; the whole event payload, serialized, at most 4,096 bytes.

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

Progress: entity `queue:<name>:progress:<id>`, event `queue.<name>.progress.reported`, payload
`{seq_at_report, data}` at most 4,096 bytes, appended without `expected_version`. It is outside the view's
source prefix and never touches the item's version (Findings 8).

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
        "lane": "payload.lane", "rank": "payload.rank", "ref": "payload.ref", "data": "payload.data",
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
`released` and `retry_scheduled` clear the holder; `initial` and `on_reject` added (1, 2). The definition is
about 1.6 KB, under the 8 KiB cap (`store_view.rs:31`). Each queue uses one of the tenant's 64 views
(`store_view.rs:30`).

`work()` and `enqueue()` call `GET /api/v1/views/queue_<name>` once per process; on `404` and
`defineView: true` they `PUT` the definition. On a stored definition that differs from the SDK's, they raise
`QueueDefinitionMismatch` and do not `PUT`: a redefinition bumps `generation` and rebuilds the rows, and
two SDK versions alternating definitions would rebuild forever. An explicit `q.migrateView()` replaces it.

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
  (`:293-309`) returns a halt marker when the transition is rejected and `on_reject` is `"skip_event"`;
  `transition_allowed?` (`:349-359`) consults `initial` when `current` is `nil`. `view_folder.ex:253-256`
  already handles `{:skip, _}` and the telemetry.
- **Core** `store_view.rs:282`: `only_keys(status, &["field", "from", "transitions", "initial", "on_reject"], …)`
  plus bounds for the two fields. Validation only; Core still applies no reducer, so the
  `tenant-isolation-check` gate is unaffected.
- **Contract** `docs/contracts/latest-state/README.md` section 4, the `status` row of the operations
  table.

The SDK does not depend on this change for safety under its own writes: every SDK append is conditional and
a terminal event advances the version, so a stale SDK writer gets `409` before it can resurrect anything.
The change protects the open set against writers that bypass the SDK (a raw `POST /api/v1/events` without
`expected_version`) and against a future retention rule that drops part of an item's history.

### Claim with `expected_version` and 409 handling

1. Read one page of the first lane: `GET /api/v1/views/queue_<name>/entities?prefix=<lane>:&limit=20`.
2. **Claimable** rows, decided by the SDK with its own clock `now`: `status` in `enqueued`, `released` or
   `retry_scheduled` with `not_before` absent or `<= now`; or `status = claimed` with
   `lease_until + clockSkew < now`. Rows with `expires_at <= now` are skipped (sweep expires them).
3. Append `claimed` with `expected_version = row.seq`, `seq = row.seq + 1`, `lease_until = now + lease`,
   `attempt = row.attempts + 1` (for a re-claim of an expired lease, the attempt counts too).
4. `200`: the job holds `version = seq` (or the response's `version` when present; a mismatch between the
   two is logged and the response wins). Yield the job.
5. `409 version_conflict`: someone else wrote the item, or the row is stale. Move to the next claimable
   row. A stale row is harmless: the item entity decides. The SDK does not retry with `current_version`
   from the 409 body, because a different version means the state it reasoned about is gone, and because
   that number may count another tenant's writes (Findings 7).
6. Page exhausted with no claim: next lane in `lanes` order. All lanes exhausted: wait (below).

To spread racing workers, each worker starts at a random offset among the first four claimable rows of a
page and wraps. Assumption: this keeps 409s per claim low under four workers; the integration test measures
it.

### Leases in the claim payload

A lease is `lease_until` on the `claimed` event. No heartbeat, no timer in Core. A worker that needs longer
calls `job.extend()`, which appends another `claimed` with the job's version; Findings 3 makes this a
same-state update that the fold accepts. If the lease already lapsed and another worker re-claimed,
`extend`, `complete`, `fail` and `release` all get `409` and raise `LeaseLost`; the caller's work result is
discarded by design. Assumption: worker clocks agree within `clockSkew`; a worker whose clock runs fast
re-claims early by at most the skew.

### The `work()` wait loop

```
revision ← page.revision of the last scan
loop
  scan lanes in order (claim procedure above); on a claim, yield the job and rescan after it settles
  due ← earliest of (lease_until + clockSkew, not_before, expires_at) among scanned rows, if any
  wait ← min(20, max(1, seconds until due))
  GET /api/v1/views/queue_<name>/changes?after=<revision>&wait=<wait>&limit=100
    200, changes non-empty  → revision ← response.revision; rescan
    200, empty, caught_up   → revision ← response.revision; if due passed, rescan; else wait again
    409 view_reset          → drop revision; rescan from pages (contract section 4)
    429 / 503               → sleep Retry-After if present, else backoff; repeat the identical request
    network error           → backoff; repeat
  every `lease` interval: run sweep() once
```

- **One long-poll per queue, not per lane.** `changes` is per view (`view_api.rs:252`), and every lane is in
  one view, so one held request covers all lanes. This settles the brief's open question.
- An idle worker with nothing due makes one request per 20-second window. Time-driven events (a lease
  lapsing, a retry coming due, an item aging out) produce no view change, so the loop shortens its wait to
  the earliest such time it saw.
- Backoff: full jitter, base 250 ms, doubling, capped at 20 s, reset on a success. `Retry-After` (seconds or
  HTTP date) overrides it. Each SDK reuses its existing helper: TypeScript `honouringRetryAfter`
  (`client.ts:497`, `:690`), Rust `latest.rs:52` and `:1110`, Go `parseRetryAfter` (`allsource.go:276`),
  Python `parse_retry_after` (`_protocol.py:139-169`).
- The client's HTTP timeout for the held request is `wait + grace`, as `viewChanges` already does
  (`client.ts:462-464`).
- Cancellation (`signal`, `ctx`, dropping the stream) ends the loop after the in-flight request; a job
  already yielded stays claimed until its lease lapses.

### `sweep()`

Pages every lane (`prefix=<lane>:`, `limit=500`) and, for each row with `expires_at <= now` that is not
held (`status != claimed`, or its lease has lapsed by `clockSkew`), appends `expired` with
`expected_version = row.seq`. A 409 means another sweeper or a claimer got there first; it is skipped, not
retried. Two sweepers therefore cannot double-write. Leases need no sweep: a claimer takes over a lapsed
lease directly. `work()` calls `sweep()` at most once per `lease` interval per worker; callers may also run
it on their own schedule. `maxAge` is stamped into `expires_at` at enqueue, so changing `maxAge` later
affects only new items.

### 4 KB payload cap

Before any request, the SDK serializes the event payload as it will be sent and refuses one over 4,096
bytes with `PayloadTooLarge { bytes, limit: 4096 }`, message:
`queue payload is <n> bytes, over the 4096-byte limit; store the document elsewhere and pass its id as ref`.
The cap applies to `enqueue`, `complete`, `fail` (the `reason` is truncated to 1,024 bytes first, then the
cap applies), `dismiss` and `progress`. No request is sent on refusal.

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
attribution is a dependency.

### Errors

| Error | Raised when | Retried by the SDK? |
|---|---|---|
| `InvalidQueueInput { field }` | an input breaks a rule above | no |
| `PayloadTooLarge { bytes, limit }` | payload over 4,096 bytes; message names `ref` | no |
| `AlreadyEnqueued { id }` | `enqueue` gets `409` (only on an entity-id collision, since ids are ULIDs) | no |
| `QueueDefinitionMismatch { stored_generation }` | stored view differs from the SDK's | no |
| `LeaseLost { id }` | a job write gets `409` | no |
| `ItemNotOpen { id }` | `dismiss` gets `409`, or the row is gone | no |
| existing `RateLimited` / `Unavailable` | `429` / `503` outside `work()` | inside `work()` only |

### New contract fixtures

All under `sdks/contract/fixtures/`, queue `triage`, lanes `["urgent", "default"]`, every request with
`"headers": {"X-Allsource-Caller": "queue.triage"}`. Two additions to the fixture format in
`sdks/contract/README.md`: an optional top-level `"now"` (RFC 3339) that the runner sets as the SDK's clock,
and `"request": null, "response": null` for a call the SDK must refuse without sending anything (the
description names the typed error). Existing fixtures are unchanged.

| File | Pins |
|---|---|
| `queue_view_get_missing.json` | `GET /api/v1/views/queue_triage` → `404`; SDK proceeds to define |
| `queue_view_define.json` | `PUT /api/v1/views/queue_triage` with the exact definition above |
| `queue_view_mismatch.json` | `GET` returns a different definition → `QueueDefinitionMismatch`, no `PUT` |
| `queue_name_invalid.json` | `queue("Triage-1")`: request null; `InvalidQueueInput { field: "name" }` |
| `queue_enqueue.json` | `POST /api/v1/events`, `expected_version: 0`, `seq: 1`, padded rank, `expires_at` from `now` + 14 d |
| `queue_enqueue_too_large.json` | 4,097-byte payload: request null; `PayloadTooLarge`, message contains `ref` |
| `queue_list_lane.json` | `GET …/entities?prefix=urgent%3A&limit=50`; typed rows with `seq`, `status` |
| `queue_list_not_modified.json` | same with `If-None-Match` → `304` → `NotModified` |
| `queue_claim.json` | `claimed` with `expected_version` = row `seq` 1, `seq: 2`, `lease_until` = `now` + 5 min, `attempt: 1` |
| `queue_claim_conflict.json` | `409 version_conflict`; SDK moves on, nothing raised |
| `queue_claim_expired_lease.json` | row `claimed`, `lease_until` older than `now - clockSkew`; claim sent with `attempt: 2` |
| `queue_complete.json` | `completed`, `expected_version` = job version, `ref` |
| `queue_complete_lease_lost.json` | `409` → `LeaseLost` |
| `queue_fail_retry.json` | `retry_scheduled`, `not_before` = `now` + 30 s × 2^(attempt−1), `reason` |
| `queue_fail_dead_letter.json` | attempt 5 of 5 → `dead_lettered` |
| `queue_release.json` | `released` with the job version |
| `queue_extend.json` | `claimed` with the job version, new `lease_until` |
| `queue_dismiss.json` | `dismissed` with row `seq` |
| `queue_sweep_expire.json` | page with one aged row → `expired` with row `seq`, `reason: "max_age"` |
| `queue_wait_idle.json` | `GET …/changes?after=7&wait=20&limit=100` → empty, `caught_up`; repeated with the same `after` |
| `queue_wait_changed.json` | changes non-empty → SDK rescans lane pages |
| `queue_wait_unavailable.json` | `503` with `Retry-After: 2` → identical request after at least 2 s |
| `queue_wait_reset.json` | `409 view_reset` → SDK re-reads lane pages, drops its revision |
| `queue_progress.json` | `POST` on `queue:triage:progress:<id>`, `queue.triage.progress.reported`, no `expected_version` |
| `queue_progress_coalesced.json` | second `progress` inside 60 s: request null; nothing sent |

The README gains a "work scenario", derivable from the fixtures alone like the existing sync scenario:
`queue_view_get_missing` → `queue_view_define` → `queue_list_lane` (urgent) → `queue_claim_conflict` →
`queue_claim` on the next row → `queue_complete` → `queue_wait_idle`.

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
  durably as events in Core (WAL and Parquet) and, while the item is open, as view rows. Terminal items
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
  item entity, and `initial`/`on_reject` keep a foreign write from reopening a closed item.
- **Worker handler output is untrusted.** Results and reasons come from caller code (possibly an LLM
  agent); the SDK validates shape and size and stores them, never executes or renders them.

## Testing

Builders write these later; this design writes none of them.

- **Contract fixtures, all four SDKs.** Each suite already enumerates `fixtures/` and fails on an
  unconsumed file: TypeScript `sdks/typescript/test/contract-fixtures.test.ts`, Rust
  `sdks/rust/tests/contract_fixtures.rs`, Go `sdks/go/contract_fixtures_test.go`, Python
  `sdks/python-client/tests/test_contract_fixtures.py` (sync and async clients). Each gains runners for the
  `queue_*` files, a fixed clock from `"now"`, and an assertion that null-request fixtures send nothing.
- **Query Service reducer tests**, `apps/query-service/test/query_service_ex/views/reducer_test.exs`:
  pin today's behaviour (late event after delete creates a row without `initial`; delete runs after a
  rejected status under `apply_rest`; `claimed → claimed` is accepted and not counted); then the new rules
  (absent row plus `claimed` with `initial: ["enqueued"]` is skipped and counted; `completed` after
  `enqueued` under `skip_event` leaves the row; an existing view without the new fields folds identically).
  `view_folder_test.exs` gains one case that a skipped event commits no change.
- **Core validator test** for `initial` and `on_reject` bounds and unknown values, beside the existing
  `store_view.rs` tests.
- **End to end**, TypeScript against a local Core (`ALLSOURCE_VIEWS=1`) and Query Service, in
  `sdks/typescript/test/` beside `integration.test.ts`: enqueue, claim, complete, fail to retry and to
  dead letter, sweep expiry; two workers racing for one item (exactly one `200`, one `409`); 50 enqueues and
  4 workers (every item completed once, count of 409s and fold lag recorded); an idle worker's request
  count over 60 seconds; two lanes under one long-poll. Go, Python and Rust prove parity through the
  fixtures; their existing integration suites (`sdks/go/integration_test.go`, `sdks/rust/tests/integration.rs`)
  may add a smoke test.
- **Isolation gate**: no SDK file imports from `apps/` or `crates/`.

## Confidence

| Piece | Tier | Why | What moves it up |
|---|---|---|---|
| Event vocabulary, entity ids, `seq` stamping | rock | Every rule traced to `store.rs:821-847` and the reducer | — |
| Claim via `expected_version`, 409 handling | rock | Core's check and WAL append are one critical section | — |
| View definition under the current fold | rock | Read against `reducer.ex` and `store_view.rs` line by line | — |
| `initial` / `on_reject` fold change | sand | Small, but touches the reducer's control flow and the Core validator, and needs a deploy of both before the SDK view validates | Reducer tests above green, and a rebuild of an existing view producing identical rows |
| Lexical rank and per-lane paging | sand | Ordering is clear from `BTreeMap`; paging across a 128 KiB page cap with 4 KB rows is untested | The two-lane fixture plus an e2e page-boundary case |
| `work()` wait loop, backoff, due-time shortening | sand | Long-poll and `Retry-After` exist in all four SDKs; the claim-on-change interplay and fold lag under bursts are unmeasured | e2e: 50 enqueues, 4 workers, 409 count and wait time; idle request count |
| Lease semantics with client clocks | sand | Depends on worker clock agreement | e2e with a skewed clock; a decision on `clockSkew` default from it |
| `sweep()` under OCC | rock | One conditional append per aged row | — |
| Payload cap, progress coalescing, caller header | rock | Client-side only | — |
| Conditional append and caller header in TS, Go, Python; per-request caller in Rust | rock | Wire shape exists in Core and in Rust | — |
| Longhand mapping of `records_removed` and `requeued` | water | Not a deliverable here; meaning unknown | An answer from Longhand |
| Efficiency targets (~40× reads now, ~1,000× with push) | sand | Depend on push through the gateway and read-model retention, both outside this flow | Those flows landing, then the proposal's step-5 measurements |

## Dependencies (outside this flow)

- Read-model commit retention in Core (`READ_MODEL_COMMIT_RETENTION.md`): the open-set view is a read model
  whose commits are journaled and resident. The SDK ships first; the memory target needs that flow.
- Parquet ZSTD codec: the storage factor.
- Push through the gateway: the read factor beyond long-poll.
- Tenant-scoped OCC counter in Core (Findings 7); then caller-chosen ids and enqueue dedupe.
- Gateway caller attribution for view and append routes.
- `ALLSOURCE_VIEWS` enabled on `allsource-core` (Findings 9; assumed, not checked).

## Assumptions

1. Production has views enabled through a secret (Findings 9).
2. ULIDs make cross-tenant entity-id collisions negligible.
3. Worker clocks agree within `clockSkew`.
4. Feed order matches version order for appends that depend on each other: a writer learns version `n`
   only from a response sent after event `n` was ingested, so its `n+1` follows `n` in the feed.
5. Random start among four candidates keeps claim conflicts low; measured, not proven.
6. Each SDK can carry a per-request header without a breaking change to its public client type.

## Acceptance

A reviewer can run each of these once the work lands.

1. `ls sdks/contract/fixtures/queue_*.json` lists the 25 files in the fixtures table, and every one whose
   `request` is not null has `"X-Allsource-Caller": "queue.triage"` in `request.headers`.
2. All four fixture suites pass: `npm --prefix sdks/typescript test -- contract-fixtures`,
   `cargo test --manifest-path sdks/rust/Cargo.toml --test contract_fixtures`,
   `go -C sdks/go test -run Contract ./...`,
   `python -m pytest sdks/python-client/tests/test_contract_fixtures.py`. Deleting one `queue_*` runner in
   any suite makes that suite fail with "no test consumes fixture".
3. `mix test test/query_service_ex/views/reducer_test.exs` in `apps/query-service` passes, including the
   cases that pin resurrection without `initial` and its absence with it.
4. `PUT /api/v1/views/q_check` with `status.initial` and `status.on_reject` returns `200` on a local Core;
   with `on_reject: "other"` it returns `400 invalid_view`.
5. The TypeScript e2e test passes against local Core and Query Service: two workers racing for one item
   produce exactly one successful claim and one `409`; 50 items with 4 workers are each completed exactly
   once; an idle `work()` issues at most 4 requests in 60 seconds; an item enqueued with a short `maxAge`
   is gone from `list()` after `sweep()` and its entity has an `expired` event.
6. `q.enqueue({ data })` with a 4,097-byte payload throws `PayloadTooLarge` whose message contains `ref`,
   and the stub transport records zero requests (fixture `queue_enqueue_too_large`).
7. `grep -rnE "(apps|crates)/" sdks/typescript/src sdks/rust/src sdks/go sdks/python-client/src` shows no
   import or module path into `apps/` or `crates/`.
8. `docs/contracts/latest-state/README.md` documents `initial` and `on_reject`, and `sdks/contract/README.md`
   documents `"now"`, null-request fixtures and the work scenario.

## Semantic ISA

Mode: DESIGN. The agent is the SDK queue client acting for a caller's worker process. The caller's handler,
which may be an LLM agent, is the proposal generator; the queue module is the kernel that admits or refuses
each write.

### Scope

- **Agent:** a worker loop that turns caller intent (enqueue, finish a job) and view rows into appends.
- **Environment:** Core's event ingest, the view routes through the gateway, the local clock, process memory.
- **Harms, ranked:** (1) an item processed by two workers at once; (2) a closed item reopened; (3) an
  unbounded or oversized write (snapshot-scale payloads, progress storms); (4) a view redefinition that
  rebuilds a tenant's queue repeatedly; (5) a request storm against the gateway on errors; (6) leaking
  another tenant's version counts.

### Side-effect inventory

| Capability | System | Reversible? | Affected if it misfires |
|---|---|---|---|
| Define the queue view | Core `PUT /api/v1/views/{view}` | Yes, by redefinition, at the cost of a full rebuild | every worker and board on the queue |
| Append `enqueued` | Core ingest | No (append-only); a wrong item can be dismissed | the tenant's queue and storage |
| Append `claimed` (claim or extend) | Core ingest | Yes, by `released` or lease lapse | other workers |
| Append `released` | Core ingest | Yes, by a new claim | the worker that released |
| Append `completed`, `dead_lettered`, `dismissed`, `expired` | Core ingest | No: terminal, item never reopens | the item's submitter |
| Append `retry_scheduled` | Core ingest | Yes, the item is claimable after `not_before` | the item's submitter |
| Append `progress.reported` | Core ingest | No; harmless content | storage, readers of progress |
| Read view info, pages, changes | gateway, Core | n/a (read) | gateway egress |
| Sleep / backoff | local | n/a | the worker's latency |

### Instruction set

| Instruction | Core | Governance property | Sink? | Replaces capability |
|---|---|---|---|---|
| `HANDLE(job)` (caller's worker code) | Cognitive | Probabilistic output | no | — |
| `LOAD(view_info)` | Memory | Deterministic I/O | no | read view info |
| `LOAD(lane_page)` | Memory | Deterministic I/O | no | read pages |
| `LOAD(changes_wait)` | Memory | Deterministic I/O | no | read changes |
| `READ_CLOCK` | Memory | Deterministic I/O (value is recorded, then passed in) | no | — |
| `VERIFY(view_definition)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(item_input)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(claimable)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(job_held)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(expirable)` | Normative | Deterministic checkpoint | no | — |
| `VERIFY(progress_window)` | Normative | Deterministic checkpoint | no | — |
| `STORE(view_definition)` | Execution | Deterministic action | **yes** | define the queue view |
| `APPEND(enqueued)` | Execution | Deterministic action | **yes** | append `enqueued` |
| `APPEND(claimed)` | Execution | Deterministic action | **yes** | append `claimed` |
| `APPEND(released)` | Execution | Deterministic action | **yes** | append `released` |
| `APPEND(retry_scheduled)` | Execution | Deterministic action | **yes** | append `retry_scheduled` |
| `APPEND(terminal)` (`completed`, `dead_lettered`, `dismissed`, `expired`) | Execution | Terminal action | **yes** | terminal appends |
| `APPEND(progress)` | Execution | Deterministic action | **yes** | append `progress.reported` |
| `BACKOFF` | Meta-cognitive | Deterministic control flow | no | sleep / backoff |

Every inventory row maps to one instruction. There is no instruction to delete the view or to append an
event type outside the vocabulary; a call for either is refused as outside the set.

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
      "properties": { "entity_id": { "pattern": "^queue:[a-z][a-z0-9_]{0,41}:progress:[0-9A-HJKMNP-TV-Z]{26}$" },
        "payload": { "type": "object", "additionalProperties": false, "required": ["seq_at_report", "data"],
          "properties": { "seq_at_report": { "$ref": "#seq" }, "data": { "type": "object" } } } } },
    "output_schema": { "oneOf": [ { "ok": true }, { "coalesced": true } ] } },
  { "instruction": "STORE(view_definition)",
    "input_schema": { "type": "object", "additionalProperties": false, "required": ["view", "definition"],
      "properties": { "view": { "pattern": "^queue_[a-z][a-z0-9_]{0,41}$" },
        "definition": { "const": "<the SDK's generated definition for this queue name, byte for byte>" } } },
    "output_schema": { "oneOf": [ { "required": ["generation"] }, { "error": "QueueDefinitionMismatch" } ] } },
  { "instruction": "LOAD(lane_page) | LOAD(changes_wait) | LOAD(view_info)",
    "input_schema": "view name as above; prefix = <lane>:; after = integer revision; wait 1..20; limit 1..500",
    "output_schema": "the contract section 4 bodies; rows parsed into {key, status, seq, lane, rank, worker?, lease_until?, not_before?, expires_at, attempts}; a row missing seq, lane or rank is dropped and counted" }
]
```

A binding failure is refused, never coerced: a row whose `seq` is a string is dropped, not parsed.

### Taint and sinks

- **Taint sources:** caller inputs (`data`, `ref`, `reason`, `lane`, `rank`, `worker`); `HANDLE` output;
  view rows (any tenant writer can shape them, and they lag); `409` bodies (`current_version` may count
  another tenant's writes); the clock.
- **Propagation:** anything computed from a tainted value is tainted: `seq` from a row, `lease_until`
  from the clock. Tag-dropping paths and how the tag survives: a value appended to Core and read back as a
  view row re-enters as a row, which is a taint source in its own right (STORE then LOAD cannot launder);
  a pending progress value held across the coalescing window keeps its tag in memory; a `Job` object carries
  its version only from the kernel's own successful append, never from caller input.
- **Sinks:** every Execution instruction above.
- **Clearing:**

| Sink | Input cleared by | Deterministic check |
|---|---|---|
| `STORE(view_definition)` | `VERIFY(view_definition)` | `LOAD(view_info)` returned 404, and the body is the SDK's generated definition for a name matching `^[a-z][a-z0-9_]{0,41}$`; on any stored definition that differs, refuse |
| `APPEND(enqueued)` | `VERIFY(item_input)` | schema above; serialized payload ≤ 4,096 bytes; lane in `lanes`; id SDK-generated |
| `APPEND(claimed)` (claim) | `VERIFY(claimable)` | row passed binding; status and times as in "Claim", against the recorded clock value; `expected_version = row.seq`, `seq = row.seq + 1`; the 409 fallback is "skip", never "retry with `current_version`" |
| `APPEND(claimed)` (extend), `released`, `retry_scheduled`, terminal from a job | `VERIFY(job_held)` | the job's version came from this process's successful append; payload ≤ 4,096 bytes; `reason` ≤ 1,024 bytes; event in the closed vocabulary |
| `APPEND(terminal)` (`expired`, `dismissed`) from a row | `VERIFY(expirable)` | `expires_at ≤ now` and not held (for `expired`), row passed binding, `expected_version = row.seq` |
| `APPEND(progress)` | `VERIFY(progress_window)` | job held; no progress for this item in the last 60 s of the recorded clock; payload ≤ 4,096 bytes |

The last line of defence for harms 1 and 2 is outside the kernel and deterministic: Core's
`expected_version` check (`store.rs:827-831`), and the fold's `initial` / `on_reject`.

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| Input fails a binding | instruction, field, value length (not the value) | typed error to the caller (`InvalidQueueInput`, `PayloadTooLarge` naming `ref`); nothing sent |
| Row fails binding | view, key, missing field | row dropped from candidates, counted; loop continues |
| `409` on claim | entity id, expected version | skip to next candidate (FALLBACK); no error |
| `409` on a job write | entity id, job version | `LeaseLost` to the caller; job discarded |
| Stored definition differs | view, stored generation | `QueueDefinitionMismatch`; no `PUT`; caller runs `migrateView()` deliberately |
| `429` / `503` / network | status, `Retry-After` | BACKOFF and repeat the identical request inside `work()`; typed error outside it |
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
| `STORE(view_definition)` | stored definition differs → no `PUT` (`queue_view_mismatch`) | 404 then exact definition `PUT` (`queue_view_get_missing`, `queue_view_define`) |
| `APPEND(enqueued)` | 4,097-byte payload → no request (`queue_enqueue_too_large`); invalid name (`queue_name_invalid`); lane not in `lanes` | valid item → `expected_version: 0`, `seq: 1` (`queue_enqueue`) |
| `APPEND(claimed)` claim | row with live lease, row with future `not_before`, row missing `seq`: no request | enqueued row (`queue_claim`); lapsed lease (`queue_claim_expired_lease`) |
| `APPEND(claimed)` extend | job whose last write got 409 → `LeaseLost`, no request | held job (`queue_extend`) |
| `APPEND(released)` | job not held → no request | `queue_release` |
| `APPEND(retry_scheduled)` | attempts exhausted → routed to dead letter instead | `queue_fail_retry` |
| `APPEND(terminal)` from job | `reason` over 1,024 bytes truncated, then size-checked; lease lost → `LeaseLost` (`queue_complete_lease_lost`) | `queue_complete`, `queue_fail_dead_letter` |
| `APPEND(terminal)` from row | `expires_at` in the future, or held with a live lease → no `expired` | `queue_sweep_expire`, `queue_dismiss` |
| `APPEND(progress)` | second report inside 60 s → nothing sent (`queue_progress_coalesced`) | `queue_progress` |
| Tag-dropping path | a value written then read back as a row is re-validated: a row whose `seq` was altered by a foreign writer causes a 409 and a skip, not a retry | — |
| Outside the set | no method exists to append another event type or delete the view; a compile-time or attribute check in each SDK's tests | — |

Rollout follows the skill's shadow rule where it applies: the fold change ships with `on_reject` opt-in, and
the `rejected_transition` telemetry (`view_folder.ex:255-256`) is read on a real queue before the SDK's
definition depends on `skip_event`.
