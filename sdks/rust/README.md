# AllSource Rust Client

Typed Rust client for the [AllSource](https://github.com/all-source-os/all-source) event store — query, ingest, fold events, and build custom projections.

## Install

```toml
[dependencies]
allsource = "0.30"
# With registered client keys (ES256 assertions):
# allsource = { version = "0.30", features = ["es256-assertion"] }
```

## Which client do I want?

AllSource has **one public front door** (the gateway at `https://api.all-source.xyz` for our hosted offering, or your self-hosted equivalent) and **one internal fast path** (Core, reachable only on your network). The SDK exposes a client for each. Pick based on where your caller runs:

| Caller location | Use | URL shape | Why |
|---|---|---|---|
| Inside your network, same cluster/VPC as Core | `CoreClient` | `http://core.allsource.svc.cluster.local:3900` or internal DNS equivalent | One hop, ~μs key validation, no gateway overhead |
| Outside your network (public API, mobile, third-party) | `QueryClient` | `https://api.all-source.xyz` | Gateway enforces rate limits, quotas, billing |
| Mixed — internal workers + external customers | Both | internal + public URLs | Each for what it's good at |

**Core should never be on public DNS** — it's trust-the-caller by design. If you need internal services to reach Core from outside your network, use a VPN / Tailscale / bastion; don't publish `core.*` records.

```rust
use allsource::{QueryClient, CoreClient, IngestEventInput, QueryEventsParams};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), allsource::Error> {
    let core = CoreClient::new("http://localhost:3900", "your-api-key")?;
    let query = QueryClient::new("http://localhost:3902", "your-api-key")?;

    core.ingest_event(IngestEventInput::new(
        "user.signup",
        "user-123",
        json!({"email": "alice@example.com"}),
    )).await?;

    let events = query.query_events(
        QueryEventsParams::new().entity_id("user-123").limit(10),
    ).await?;
    println!("Found {} events", events.count);

    Ok(())
}
```

See the [connection-path guide](https://all-source.xyz/blog/connection-path) for a deeper treatment of the direct-vs-gateway tradeoff, including latency numbers and when each pattern is the wrong default.

### Paginating large result sets

`query_events` and `list_entities` page with `limit`/`offset` and return a `has_more` flag. Rather than hand-rolling offset arithmetic — and risking a silent truncation at the first page — let the SDK drive the loop:

```rust
use allsource::{QueryClient, QueryEventsParams};

async fn process_all(query: &QueryClient) -> Result<(), allsource::Error> {
    // Page through, one batch at a time:
    let mut pages = query.query_events_paged(
        QueryEventsParams::new().event_type_prefix("auth.org.").limit(500),
    );
    while let Some(events) = pages.next_page().await? {
        println!("page of {} events", events.len());
    }

    // …or drain everything into one Vec:
    let all = query
        .query_events_paged(QueryEventsParams::new().event_type_prefix("auth.org."))
        .collect_all()
        .await?;
    println!("{} events total", all.len());
    Ok(())
}
```

Results are ordered — `query_events` by `(timestamp, version)`, `list_entities` by last-event time with an `entity_id` tie-break — so paging is stable: no row is skipped or repeated across pages. Pass `.order(SortOrder::Desc)` for newest-first. `list_entities_paged` works the same way over `ListEntitiesParams`.

## Latest state without folding history

The calls below implement the [latest-state contract](../../docs/contracts/latest-state/README.md) and are on both `QueryClient` and `CoreClient`.

```rust,no_run
use allsource::{EntityStateParams, LatestRow, QueryClient, SyncChange, SyncOptions, ViewEntitiesParams};
use serde_json::json;
use std::time::Duration;

async fn run(qs: &QueryClient) -> Result<(), allsource::Error> {
    // One entity's current state, no history. Send the ETag back to get a 304.
    let state = qs.entity_state("skill:abc", &EntityStateParams::new()).await?;

    // A view: a declarative fold the Query Service keeps current.
    qs.define_view("ops_status", &json!({
        "source": { "prefixes": ["ops.probe."] },
        "key": "{payload.probe}:{day:timestamp}",
        "ops": [{ "on": "ops.probe.observed", "increment": { "seen": 1 } }]
    })).await?;

    match qs.latest("ops_status", "probe-a:2026-10-27", None).await? {
        LatestRow::Found(row) => println!("{} at version {}", row.state, row.version),
        LatestRow::NotFound { ready } => println!("no row yet (view ready: {ready})"),
        LatestRow::NotModified { .. } => {}
    }

    let all = qs.latest_many("ops_status", ViewEntitiesParams::new()).collect_all().await?;
    println!("{} rows", all.len());

    // Keep a local copy current: entity pages, then long-polled changes.
    let mut sync = qs.sync("ops_status", SyncOptions::new().wait(Duration::from_secs(20)));
    let batch = sync.next().await?;
    for change in batch.changes {
        match change {
            SyncChange::Upsert { key, .. } => println!("upsert {key}"),
            SyncChange::Delete { key, .. } => println!("delete {key}"),
        }
    }
    // Store batch.checkpoint; pass it to SyncOptions::checkpoint on restart.
    let _ = state;
    Ok(())
}
```

`sync` re-reads the entity pages (with `batch.reset == true`) when the view was reset past your checkpoint, and waits out `Retry-After` on 429 and 503. `feed(...)` and `read_model(name).page(...)` / `.commit(...)` expose the event feed and read-model protocol a custom folder needs.

## Search

Hybrid (semantic plus keyword) and semantic search over the calling tenant's
events, through the same gateway and key as every other `QueryClient` call. The
tenant comes from the credential; the SDK never sends `tenant_id`.

```rust,no_run
use allsource::{HybridSearchParams, QueryClient, SemanticSearchParams};

# async fn run(client: QueryClient) -> Result<(), allsource::Error> {
let result = client
    .search_hybrid(
        HybridSearchParams::new("invoice overdue")
            .limit(5)
            .event_type("note.created"), // also entity_id, semantic_weight, keyword_weight
    )
    .await?;
for hit in &result.hits {
    println!("{} {} {}", hit.score, hit.entity_id, hit.payload);
}

client
    .search_semantic(SemanticSearchParams::new("late payment").limit(3).min_similarity(0.5))
    .await?;
# Ok(())
# }
```

Each `SearchHit` carries `event_id`, `score`, `event_type`, `entity_id`,
`timestamp` and the event's `payload`; hybrid hits add `semantic_score` and
`keyword_score`. `result.partial` is true when the tenant reached its index cap
and results cover only what is indexed. `result.mode` is `Some("keyword")` when
the server has no embedder and hybrid answered keyword-only. Only resident
events are searchable, not archived ones.

A tenant's first search enrolls it and its index then builds: Core answers
`503 index_building` with `Retry-After`. The search methods read that header
and wait it out for `ClientConfig::search_index_wait` (default 30s), then
return `Error::SearchIndexBuilding`. `search_capacity` and `search_unavailable`
return `Error::SearchCapacity` and `Error::SearchUnavailable` at once, without
retry. Search failures never count toward the circuit breaker, so a building
index never blocks the same client's other calls.

## Work queues (feature `queue`)

```rust,ignore
use allsource::{CompleteOptions, NewItem, QueueOptions, WorkOptions};
use futures_util::StreamExt;

let q = qs.queue("triage", QueueOptions::new().lanes(["urgent", "default"]))?;
q.enqueue(NewItem::new().lane("urgent").reference("doc:4711")).await?;

let mut jobs = q.work(WorkOptions::new("worker-1"));
while let Some(job) = jobs.next().await {
    let job = job?;
    let data = job.data().await?; // the item's `data`, read once
    job.complete(CompleteOptions::new()).await?;
}
```

Each item is one entity written by conditional appends; the open set is the view `queue_<name>`, which the first `enqueue` or `work` creates (`define_view(false)` for a key without `projections:write`). Delivery is at least once: a job's lease is extended every `lease / 2` while it is held, and a lapsed lease is claimed by the next worker. Queue requests never go through the client's retries, restart ride-through, rate-limit gate or circuit breaker. Payloads are capped at 4,096 bytes; store documents elsewhere and pass their id as `reference`.

The queue name is sent as `X-Allsource-Caller: queue.<name>` and lands in tenant metrics labels, so it must not contain personal data.

## Performance cheatsheet

The SDK defaults are tuned for typical use. A few things worth knowing:

- **`.clone()` is cheap.** Both `CoreClient` and `QueryClient` wrap a `reqwest::Client` in `Arc`; cloning shares the connection pool. Don't wrap them in your own `Arc<Mutex<...>>` — you'll serialize requests unnecessarily.
- **Batch writes.** `core.ingest_batch(Vec<IngestEventInput>)` is one round-trip for N events. Looping `ingest_event` is N round-trips.
- **Use `ProjectionWorker` for long-lived read models** instead of polling `QueryClient::query_events`. The worker holds a WebSocket + Core-tracked cursor, so cold starts are O(events-since-last-ack) rather than O(total-events).
- **Bootstrap the API key on Core** via `ALLSOURCE_BOOTSTRAP_API_KEY` if you go direct. Key validation becomes an in-memory DashMap hash lookup (~1μs) with zero QS roundtrip. See [AUTH_CHAIN.md](https://github.com/all-source-os/all-source/blob/main/docs/current/AUTH_CHAIN.md) for the full mechanics.
- **Tune retry / circuit breaker** via `CoreClient::with_config(ClientConfig { retry, circuit_breaker_threshold, ... })` when your upstream SLO differs from the 3-retry / 5-failure default.
- **Core restarts are waited out.** A refused connection, or a `503` with `not_ready` or `core_unavailable`, means no handler ran, so the call resends (writes included) for up to `retry.unavailable_window` (20s), without spending `max_retries` or tripping the breaker. Reads also wait out `egress_budget_unavailable` / `ledger_unavailable`. A Core that stays down costs each call the whole window plus the ordinary retries before it fails; `Duration::ZERO` restores the old behaviour.
- **Real-time reads** — subscribe to the WebSocket (`ProjectionWorker` or `EventStreamClient`) rather than polling. Sub-millisecond delivery after Core's broadcast vs. whatever interval you poll at.

## API keys

- **Provision** via `ALLSOURCE_BOOTSTRAP_API_KEY` on Core's first boot (idempotent — safe to leave set). Keys persist in Core's system WAL.
- **Authenticate** with `Authorization: Bearer ask_...`. The SDK sends only `Authorization: Bearer`. Core also accepts the legacy `X-API-Key` header, but the hosted gateway at `https://api.all-source.xyz` reads only `Authorization`.
- **Validation** — Core does in-process hash lookup. Query Service adds a 120s ETS cache (SHA-256 keyed) before falling back to Core, so repeat calls through QS don't hammer Core.
- **Rotate** by provisioning a new key, updating clients, then revoking the old one. See the [AllSource API key patterns blog post](https://all-source.xyz/blog/api-keys-and-connections) for rotation without downtime.

### Registered client keys and the legacy key sunset

Registering a key, computing its kid and rotating it: [the registered client keys guide](https://github.com/all-source-os/all-source/blob/main/docs/guides/REGISTERED_CLIENT_KEYS.md).

A service that talks to the hosted gateway can authenticate without a long-lived
bearer. It holds a P-256 private key; the tenant's owner registers the public
half on the tenant, from the dashboard's Client Keys page or
`POST /api/v1/tenants/:id/client-keys`, and gets back its `kid` (the RFC 7638
thumbprint). The key then rotates and revokes itself (below); the operator
routes stay as the override
([ADR-022](../../docs/adr/022-tenant-self-serve-client-keys.md)). The procedure
is in
[`docs/runbooks/CLIENT_KEY_ROTATION.md`](../../docs/runbooks/CLIENT_KEY_ROTATION.md),
and the design in
[`docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md`](../../docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md).

Each request then carries `Authorization: Bearer <JWT>` with header
`{"alg":"ES256","typ":"JWT","kid":...}` and claims `iss` (client id), `sub`
(tenant id), `aud` (default `https://api.all-source.xyz`), `iat`, `exp` at most
60 seconds after `iat`, and a unique `jti`. The role and scopes come from the
registration, not the token. A refused assertion answers `401` with
`{"error", "reason", "message"}`; the runbook lists each `reason`.

The gateway and the Query Service can be given a legacy key sunset
(`ALLSOURCE_LEGACY_KEY_SUNSET`, an RFC 3339 instant).
After it, an API key minted by the old onboarding flow (an HS256 key with no
registration record) is refused with `401` and reason `legacy_key_sunset`.
Dashboard-created keys and registered client keys keep working.

### Short-lived credentials

`CoreClient::with_config_and_credential_provider` and
`QueryClient::with_config_and_credential_provider` replace the static key with a
`CredentialProvider` (any `Fn() -> Result<String, Error> + Send + Sync`). The
client asks it for a bearer on every request attempt, retries included, and on
every WebSocket connect. `api_key` may then be empty.

With the `es256-assertion` feature, `Es256AssertionProvider` signs a 60-second
ES256 assertion with a P-256 key whose public half is registered on the tenant, and reuses it until 15 seconds before it expires:

A runnable version is in [`examples/asserted_client.rs`](examples/asserted_client.rs)
(`cargo run --example asserted_client --features es256-assertion`).

```rust,ignore
let provider = allsource::Es256AssertionProvider::from_pkcs8_pem(
    &std::fs::read("client-key.pem")?,
    "my-service",                    // client_id, the assertion's iss
    "my-tenant",                     // tenant, the assertion's sub
    "registered-kid",                // RFC 7638 thumbprint returned at registration
    "https://api.all-source.xyz",    // the gateway's ALLSOURCE_ASSERTION_AUDIENCE
)?;
let client = allsource::QueryClient::with_config_and_credential_provider(
    allsource::ClientConfig::new("https://api.all-source.xyz", ""),
    provider,
)?;
```

### Rotating and revoking a key with the key itself

A registered key can register its own successor and revoke itself, with no
operator (ADR-022, [`docs/adr/022-tenant-self-serve-client-keys.md`](../../docs/adr/022-tenant-self-serve-client-keys.md)).
`QueryClient::rotate_client_key` sends `POST /api/v1/tenants/{tenant}/client-keys`
with the parent's assertion as the bearer and `{jwk, parent_proof,
successor_proof}`: one claim set (`iss`, `sub`, `aud` `<audience>/client-keys/rotate`,
`parent_kid`, `successor_kid`, `scopes`, `revoke_self`, `jti`, `iat`, `exp`)
signed by each key. The successor inherits the parent's client id; `scopes` must
be a non-empty subset of the parent's. `QueryClient::revoke_own_client_key`
sends `DELETE /api/v1/tenants/{tenant}/client-keys/{kid}` with an
`AllSource-Key-Proof` header (`aud` `<audience>/client-keys/revoke`). Both mint
new proofs on every attempt, so a retry is never refused as `proof_replayed`.

```rust,ignore
let parent = allsource::Es256AssertionProvider::from_pkcs8_pem(
    &std::fs::read("kid1.pem")?, "my-service", "my-tenant", "kid1", "https://api.all-source.xyz",
)?;
let successor = allsource::SuccessorKey::from_pkcs8_pem(&std::fs::read("kid2.pem")?)?;
let rotated = client
    .rotate_client_key(&parent, &successor, &["events:read".into()], false)
    .await?;
assert_eq!(rotated.kid, successor.kid());
// Switch to kid2, wait 90 s for kid1's last assertion to expire, then:
client.revoke_own_client_key(&parent).await?;
```

Refusals are `Error::Api` with the gateway's `error` code in `body`
(`scope_escalation`, `rotation_too_soon`, `successor_exists`, `lineage_active`,
`parent_is_jwks`, `proof_replayed`, `own_key_only`, `key_write_rate`, ...).

## Analyze and rebuild a projection

Replay operations belong to `QueryClient`: Query Service applies the tenant
boundary and rebuilds into a shadow generation before publishing atomically.

```rust,no_run
let analysis = query.analyze_projection_replay("event-count").await?;

if analysis.ready_to_replay && analysis.total_events > 0 {
    let run = query.start_projection_replay(&analysis.projection_name).await?;
    let progress = query.get_projection_replay(&run.replay_id).await?;
    println!("{}%", progress.progress_percentage);
}
# Ok::<(), allsource::Error>(())
```

Use `list_projection_replays` for tenant run history and
`cancel_projection_replay` to stop a running rebuild without publishing partial
state.

## Building custom projections

`ProjectionWorker` is a first-party worker for reducing events into domain state without reimplementing WebSocket subscription, checkpointing, dedup, and reconnection boilerplate.

```rust,no_run
use std::collections::HashMap;
use allsource::{CoreClient, Error, Event, ProjectionWorker};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct AssetState {
    symbol: String,
    altname: String,
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let core = CoreClient::new("http://localhost:3900", "your-api-key")?;

    let worker = ProjectionWorker::<HashMap<String, AssetState>>::builder(core)
        .name("assets")                                  // read model holding position + state
        .event_types(&["asset.registered", "asset.updated"])
        .reducer(|state, event: &Event| {
            if event.event_type == "asset.registered" {
                let symbol = event.payload.get("symbol")
                    .and_then(|v| v.as_str()).unwrap_or("").to_string();
                state.insert(symbol.clone(), AssetState { symbol, ..Default::default() });
            }
            Ok(())
        })
        .checkpoint_interval(100)
        .build()?;

    let handle = worker.start().await?;

    // Wait for catch-up replay to finish.
    while !handle.is_caught_up() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // Read reduced state directly.
    if let Some(asset) = handle.state().read().await.get("BTC") {
        println!("BTC: {asset:?}");
    }

    handle.stop().await?;
    Ok(())
}
```

See the runnable [`examples/asset_projection.rs`](examples/asset_projection.rs) for a full worker covering `asset.registered`, `asset.updated`, and `exchange_mapping.set` — the shape originally requested in [issue #155](https://github.com/all-source-os/all-source/issues/155).

### When to reach for what

| You want... | Use |
|---|---|
| Ad-hoc queries, one-shot reads | `QueryClient::query_events` |
| Fold events into state, one call | `QueryClient::query_and_fold` with `EventFolder` |
| A long-lived read model with live updates | **`ProjectionWorker`** |
| Server-managed projections (Entity Snapshot, Event Counter) | Query Service built-in projections |

`ProjectionWorker` is the right answer when the read model should stay warm and caught-up, when replay-on-cold-start would be O(n) expensive, or when you want the feed bookkeeping (position, commits, renumbering) handled for you.

### Lifecycle notes

- **Feed**: the worker polls the tenant's event feed (`GET /api/v1/event-feed`, scope `events:read`), 500 events per page, then every `poll_interval` (default 1s) once caught up. It works the same against a local Core and through the hosted gateway.
- **Checkpointing**: the feed position is the checkpoint of the read model named after the worker (`PUT /api/v1/read-models/{name}`, scope `projections:write`), written in the same commit as the flushed state. A first start with no checkpoint replays from the beginning; a restart resumes after the last commit.
- **Feed renumbering**: when Core restarts without durable feed positions, the worker resets its state, replays the new epoch from 0 and commits with `reset: true`.
- **Errors**: exponential backoff (100ms → 30s) on feed errors; a failed commit is retried at the next commit point.
- **Dedup**: per-entity version tracking in the worker. Events with `version ≤ last_applied` are skipped.
- **State push-back** (optional, off by default): enable via `.state_flush_entities(...)` to write reduced state into the worker's read model with each commit. Other consumers read it with `core.read_model("assets").page(...)`, and `ProjectionHandle::get_state(id)` reads one row of it.
- **Upgrading from 0.31.1 or earlier**: the old worker kept its position in Core's consumer registry, which 0.31.2 never reads. The first start replays the feed from the beginning.

### Cargo features

- `projection-worker` (default) — enables `ProjectionWorker` (and, for compatibility, WebSocket support)
- `ws` — WebSocket client only (without the worker)
- `rustls` (default) — rustls TLS backend
- `native-tls` — platform-native TLS
- `es256-assertion` — `Es256AssertionProvider`, short-lived ES256 client assertions from a registered P-256 key
- `gzip` — sends `Accept-Encoding: gzip` and decompresses gzip responses
- `queue` — `client.queue(name, QueueOptions)`, work queues on a view (below)

To build without WebSocket support (smaller dep tree):

```toml
allsource = { version = "0.30", default-features = false, features = ["rustls"] }
```

For a deeper guide on projection design, operational concerns, and migration from polling, see [`docs/use-cases/custom-projections.md`](../../docs/use-cases/custom-projections.md).

## API surface

| Client | Method | Purpose |
|--------|--------|---------|
| `CoreClient` | `ingest_event` / `ingest_batch` | Write events |
| Both | `entity_state` | One entity's current state, conditional |
| Both | `feed`, `read_model(name).page` / `.commit` | Event feed and read models |
| Both | `define_view`, `get_view`, `delete_view`, `list_views` | View definitions |
| Both | `latest`, `latest_many`, `view_entities`, `view_changes`, `sync` | View rows |
| `CoreClient` | `register/get/ack_consumer`, `poll_consumer_events`, `save_checkpoint` / `load_checkpoint` | Deprecated: Core's consumer registry is global, not tenant-scoped, and the hosted gateway does not forward it |
| `QueryClient` | `query_events` | Filter events |
| `QueryClient` | `query_and_fold::<F: EventFolder>` | Fold → state in one call |
| `QueryClient` | `list_entities`, `detect_duplicates` | Entity discovery |
| `QueryClient` | `search_hybrid`, `search_semantic` | Hybrid and semantic event search |
| `ProjectionWorker` | `builder(core)` | Start configuring a worker |
| `ProjectionHandle` | `state()`, `get_state(id)`, `is_caught_up()`, `stop()` | Control running worker |

## License

[MIT](../../LICENSE)
