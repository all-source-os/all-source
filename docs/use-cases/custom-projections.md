# Custom Projections with `ProjectionWorker`

_Describes the `allsource` Rust SDK 0.31.2, where the worker reads the event feed. Earlier releases drove Core's durable-consumer routes, which are not tenant-scoped and which the hosted gateway does not forward._

## When to use `ProjectionWorker` vs. other options

| Need | Use |
|---|---|
| One-off query across events | `QueryClient::query_events` |
| Fold events to state in a single call (stateless callers) | `QueryClient::query_and_fold` with `EventFolder` |
| Server-tracked Entity Snapshot / Event Counter projections | Query Service built-in projections |
| **Custom read model, kept current, survives process restarts** | **`ProjectionWorker`** |
| Cross-process / cross-service read model | `ProjectionWorker` + `.state_flush_entities` push-back |

`ProjectionWorker` is the right answer when you want a long-lived read model that stays current with new events and doesn't replay from scratch on every process start. It reads the tenant's event feed (`GET /api/v1/event-feed`, scope `events:read`) and keeps its position as the checkpoint of the read model named after it (`GET|PUT /api/v1/read-models/{name}`, scopes `projections:read` and `projections:write`). Both routes are tenant-scoped by the credential and forwarded by the hosted gateway, so the same worker runs against a local Core and against `api.all-source.xyz`.

## Reducer design

A reducer is a pure function `(state, event) → state`. Expectations:

- **Applied once per process.** Within one process each feed event reaches the reducer once. After a restart the worker replays from its last commit into a fresh `Default` state, so events between the last commit and the stop are applied again to that fresh state, never twice to the same state.
- **Total**. Return `Ok(())` for event types you don't care about (the `_` match arm). The prefix filter is a pre-filter, not a contract — new event types may leak in if your prefix is permissive.
- **Synchronous**. The reducer signature is `FnMut(&mut S, &Event) -> Result<(), Error>`. Reading from a database or a network service inside the reducer is a code smell and blocks the event loop. If you need external lookups, compute them in a side channel and pass the derived facts in as `metadata`.
- **Errors abort the worker**. Returning `Err` stops the worker and logs at `error!`; the events of the failing page are not committed. Save this for genuinely unrecoverable conditions (schema violation, malformed payload that shouldn't exist). Transient errors should be swallowed and logged.

### State shape

For the canonical case — a keyed collection of entity states — use `HashMap<EntityId, State>`:

```rust
struct AssetState { symbol: String, altname: String, /* ... */ }
let worker = ProjectionWorker::<HashMap<String, AssetState>>::builder(core)
    .reducer(|state, event| {
        // state: &mut HashMap<String, AssetState>
        Ok(())
    })
    /* ... */
```

For aggregate counters, a single struct works:

```rust
#[derive(Default, Serialize, Deserialize)]
struct TotalVolume { usd: f64, trade_count: u64 }
let worker = ProjectionWorker::<TotalVolume>::builder(core) /* ... */
```

State must be `Default + Send + Sync + Serialize + DeserializeOwned + 'static`.

## Checkpoint semantics

### What gets stored

The read model named after the worker holds:

- its `checkpoint`: the feed position `{epoch, position}` the worker had folded to, and
- the rows `.state_flush_entities` returns, when push-back is on.

Both are written by the same `PUT`, so a reader never sees rows ahead of or behind the checkpoint. When the flushed state is over 500 rows or 192 KiB it takes several commits; only the last carries the new position, so a crash in between leaves the checkpoint at the old position. The in-memory state itself is not reloaded on start; to warm it, read the rows back (`CoreClient::read_model(name).page(...)`) and merge them into `handle.state()`.

### How resume works

1. `start()` reads the read model. No checkpoint: the worker reads the feed from position 0. A checkpoint: it reads from there.
2. It reads pages of up to 500 events filtered by `event_types` and applies each event.
3. It commits after `checkpoint_interval` applied events, after `state_flush_every` events when set, when it first reaches the feed head, every `state_flush_interval` while progress is uncommitted, and on `stop()`.
4. Once at the head it reads again every `poll_interval` (default 1 s). Through the hosted gateway every read counts as one query against the tenant's usage.

### Feed renumbering

Core numbers a tenant's feed per process unless the tenant's positions are made durable (`ALLSOURCE_FEED_DURABLE_LOG`). After a Core restart the worker's checkpoint is in an older epoch and the feed answers `409`. The worker then resets its state to `Default`, replays the whole feed of the new epoch and commits with `reset: true`, which replaces the model's rows. `is_caught_up()` is `false` until the replay reaches the head.

### Upgrading from a consumer-based worker (SDK 0.31.1 and earlier)

The old worker's position lived in Core's consumer registry, which the new worker never reads. On its first start with 0.31.2 the worker finds no checkpoint in its read model and replays the feed from the beginning. If push-back was on, the rows it wrote stay and are overwritten as the replay reaches each entity. Nothing needs to be migrated; the cost is one full replay.

### What happens when the reducer changes

A changed reducer means the projection is a different read model. Options:

- **Rename the worker.** `ProjectionWorker::builder(core).name("assets_v2")` — fresh read model, full replay.
- **Run both side-by-side.** The old worker keeps serving readers of the old shape while the new one builds; switch readers when the new one is caught up.

The SDK doesn't automate any of this — migration is a domain-specific operational decision.

## Operational concerns

### Errors and backoff

A failed feed read backs off exponentially from 100 ms to 30 s and retries from the same position; the backoff resets after a successful read. A failed commit is logged and retried at the next commit point. The worker keeps reading meanwhile, so in-memory state stays current and only the committed position lags.

### Observability

The worker emits structured tracing events on the `allsource` target:

| Level | When |
|---|---|
| `info!` | First read that reaches the feed head |
| `warn!` | Feed read failed (with backoff delay), feed renumbered |
| `debug!` | State and position committed |
| `error!` | Reducer error (aborts worker), commit failure (retried) |

Structured fields: `worker` (the read model name), `position`, `error`, etc. With `tracing-subscriber`, filter with `RUST_LOG=allsource=debug` to see the full lifecycle.

Metrics the operator should scrape:

- Worker process up/down (via process supervision, not exposed by SDK)
- Feed read failures (counter derived from `warn!` events)
- Reducer latency (instrument inside the closure if needed)
- Lag — compare `ProjectionHandle::current_position()` to the feed `head` (`CoreClient::feed` with `limit(0)`)

## Migrating from polling `QueryClient`

The polling pattern:

```rust
// OLD: O(n) every cold start
async fn rebuild_state(query: &QueryClient) -> HashMap<String, AssetState> {
    let mut state = HashMap::new();
    let mut offset = 0;
    loop {
        let resp = query.query_events(
            QueryEventsParams::new().event_type_prefix("asset.").offset(offset).limit(1000)
        ).await.unwrap();
        if resp.events.is_empty() { break; }
        for e in &resp.events { apply(&mut state, e); }
        offset += resp.events.len() as u32;
    }
    state
}
// …then poll for new events every N seconds, track high-water mark yourself, etc.
```

The `ProjectionWorker` equivalent:

```rust
// NEW: position committed to Core, O(events since the last commit) on restart
let worker = ProjectionWorker::<HashMap<String, AssetState>>::builder(core)
    .name("assets")
    .event_types(&["asset."])
    .reducer(|state, event| { apply(state, event); Ok(()) })
    .checkpoint_interval(100)
    .build()?;
let handle = worker.start().await?;
// handle.state() is the HashMap, kept current.
```

Key differences:
- Restart replays from the last commit, not from the beginning.
- The feed position, not an offset into query results, so concurrent writes are never skipped or repeated.
- Backoff and dedup are handled for you.

## Known limitations

- **Single-instance only.** Two workers with the same `name` in one tenant write the same read model; their commits conflict and their checkpoints fight. Use different names (`"assets-shard-0"`, `"assets-shard-1"`) if you need sharding — but that requires partition-aware reducers.
- **Polling, not push.** New events reach the reducer within `poll_interval` of being written.
- **Reducer is sync.** If you need async work per event (e.g. enrichment from an external service), do it via a channel outside the reducer, or batch it.
- **Names are read-model names.** 1..64 characters of `[A-Za-z0-9_-]`, not starting with `view_`, not `views_registry` or `views_index`; `build()` refuses anything else.
- **At most 8 event-type prefixes** of 128 bytes each, Core's feed limit.

## Related docs

- Working example: [`sdks/rust/examples/asset_projection.rs`](../../sdks/rust/examples/asset_projection.rs)
- Original feature request: [issue #155](https://github.com/all-source-os/all-source/issues/155)
- Feed and read-model contract: [`docs/contracts/latest-state/README.md`](../contracts/latest-state/README.md); Core implementation in `apps/core/src/store_feed.rs` and `apps/core/src/store_read_model.rs`
- Built-in Query Service projections (for comparison): [`SERVER_SIDE_PROJECTIONS_USE_CASES.md`](../archive/2026-11-23/use-cases/SERVER_SIDE_PROJECTIONS_USE_CASES.md)
