# ADR-023: Hosted Event Search Through the Gateway and the SDKs

**Status:** Accepted
**Date:** 2026-12-15
**Builds on:** [ADR-008](008-vector-search-fastembed.md) (fastembed, all-MiniLM-L6-v2) · [ADR-020](020-prime-stateless-over-core.md) (no Prime inside Core) · [Pluggable embedder proposal](../proposals/PLUGGABLE_EMBEDDER_DESIGN.md)

## Decision

Hosted tenants search their own events through `api.all-source.xyz` with any of the
four SDKs. The control plane gains two explicit routes,
`POST /api/v1/search/hybrid` and `GET /api/v1/search/semantic`, proxied to Core
like every other read. Production Core builds a new feature, `search-remote-embed`,
which embeds text by calling an OpenAI-compatible embeddings endpoint and never
links fastembed or onnxruntime. That endpoint is a new internal-only Fly app,
`allsource-embed`, running Hugging Face text-embeddings-inference (TEI) with
`sentence-transformers/all-MiniLM-L6-v2` (384 dimensions), the model the
self-hosted in-process path already uses.

Core indexes a tenant only after that tenant's first search call. The enrollment
is recorded in the system metadata store, so a restart re-indexes the same tenants
from boot. Every tenant's share of index memory is capped. Each SDK gets hybrid and
semantic search methods with their own retry rules, pinned by shared contract
fixtures.

## Context

- **Core search exists but is unreachable when hosted.**
  `apps/core/src/infrastructure/web/search_api.rs` serves both routes. `admit`
  (`search_api.rs:183`) requires `Permission::Read`, takes the tenant from the
  credential (`:195`) and refuses a body or query `tenant_id` that differs
  (`:199`). `search_api::start` receives only the `EventStore`
  (`api_v1.rs:594`). Its maintenance loop starts on the first search's
  `demand.notify_one()` (`search_api.rs:76-77, 205`).
- **The index today.** It lives in
  `apps/core/src/infrastructure/search/event_search.rs`:
  - One in-memory index for all tenants, filtered by tenant at query time
    (`tenant_event`, `:366`).
  - Rebuilt after a restart by a global rescan through `events_after_offset`
    (`store.rs:1452`), which pages every resident event of every tenant.
  - The indexer runs under one mutex (`:127`). A failed embedding is stored as
    `None` and its event is still marked indexed, so it is never retried
    (`:443-455, 424-428`).
  - `QueryEmbedder::embed` is synchronous (`:45`); `hybrid()` calls it inline on
    the request's async worker (`:287, 311`).
  - Memory is charged to one `Tally` for `Owner::Search` (`:169`). The charge
    counts the event and one embedding copy, not the copy kept by the hybrid
    engine or the extracted source text (`:398-420`).
  - Errors are a single `Unavailable` variant rendered as `{"error": "<text>"}`
    (`search_api.rs:205-236`).
- **Production Core has no embedder.**
  - `apps/core/Dockerfile` builds `community,analytics` or `enterprise,analytics`
    on `rust:*-alpine` (musl).
  - The dependency warm-up (`cargo chef cook`, `Dockerfile:99-135`) uses
    `--features analytics`.
  - `prime-vectors` pulls `fastembed` and `ort` 2.0.0-rc.15, whose prebuilt
    onnxruntime targets glibc. `prime-remote-embed` (`apps/core/Cargo.toml:87`)
    implies `prime-vectors`.
  - `EventSearch`, `VectorSearchEngine::with_external_embeddings` and
    `VectorSearchService` compile without any search feature; only the
    in-process `TextEmbedder` binding needs `prime-vectors` (`event_search.rs:49`).
    `reqwest` is already a dependency of the `server` feature.
  - Without an embedder, semantic search answers 503 and hybrid search answers
    keyword-only.
- **Tenant data may be cold.** After a restart a tenant's Parquet history is not
  resident until `ensure_tenant_loaded` hydrates it (`store.rs:1958`).
  `tenant_feed` pages one tenant's events, at most 500 per page
  (`store_feed.rs:583, 609`).
- **System metadata.** `SystemMetadataStore::append` accepts only `_system.*`
  event types (`system_store.rs:445`), grouped by `SystemDomain`
  (`domain/value_objects/system_stream.rs:33`). It has its own WAL and checkpoints.
  The 30-day `ALLSOURCE_RETENTION_SYSTEM_DAYS` (`apps/core/fly.toml:64`) applies to
  the event store's `system` tenant, not to this store. The store is optional at
  boot (`main.rs:241`).
- **Core's machine is near its memory ceiling.** `apps/core/fly.toml`: one
  shared-cpu-6x machine with 12 GB; observed peak RSS 9.6 GB. Core listens on IPv6
  (`ALLSOURCE_HOST="::"`, `fly.toml:24`), as Fly's private network requires.
- **How the gateway handles a read today.** `apps/control-plane` terminates
  `api.all-source.xyz`:
  - It authenticates the caller (`main.go:562-598`) and proxies each route
    explicitly (`main.go:718-740`). There is no generic passthrough, so
    `/api/v1/search/*` answers 404 today.
  - `forwardRequest` (`delegation.go:222`) sends a 60-second delegation JWT that
    carries the caller's tenant (`SignDelegationJWT`, `auth.go:165`). It never
    forwards the caller's key.
  - It copies back `Retry-After` (`delegation.go:357-392`). The Core-hold retry
    only retries `not_ready` responses.
  - Billing: `enforceEgress` (`main.go:688`, `egress_guard.go:204`) debits the
    tenant's egress ledger for billable `/api/v1/*` paths. `recordQueryUsage`
    (`query_meter.go:23-46`) writes a durable query-usage increment, and runs
    only on success.
  - Refusals: a view-as session's non-GET request is refused with 403 and a
    durable `admin.viewas.write_refused` event (`view_as_refusal.go:44-77`).
- **No SDK has a search method.**
  - Each SDK retries every 503 on any method: three times, about 6 s in total.
  - The Rust SDK ignores `Retry-After` (`sdks/rust/src/error.rs:229`,
    `client.rs:415`).
  - Repeated 503s can open the SDK's circuit breaker, which then blocks the same
    client's ingest.
  - The contract fixtures under `sdks/contract/fixtures/` drive all four SDKs.

## Design

### Terms

- **Embedding service:** the `allsource-embed` Fly app.
- **Remote embedder:** Core's client for the embedding service, feature
  `search-remote-embed`.
- **Enrolled tenant:** a tenant whose events Core indexes.
- **Backfill:** indexing an enrolled tenant's resident events, after enrollment
  or at boot.
- **Tenant search state:** `cold`, `backfilling`, `ready`, or `capped`.

### 1. Embedding service

- **App:** Fly app `allsource-embed` in the `allsource` org, config
  `apps/embed/fly.toml`.
- **Image:** `ghcr.io/huggingface/text-embeddings-inference`, pinned to a CPU
  tag by digest.
- **Arguments:**
  `--model-id sentence-transformers/all-MiniLM-L6-v2 --revision <pinned sha> --hostname :: --port 8080 --auto-truncate`.
  - `--hostname ::` because Fly's private network is IPv6.
  - `--auto-truncate` so that one long input does not fail its batch.
- **No ingress:** no `[[services]]` and no `[http_service]`. The app is
  reachable only at `http://allsource-embed.internal:8080` on the org's private
  network, and has no public IP.
- **Storage:** the model downloads from huggingface.co to a 1 GB volume at first
  boot. Later boots read the volume.
- **Endpoint used:** `POST /v1/embeddings` with
  `{"model": "...", "input": [<strings>]}`, answering
  `{"data": [{"embedding": [f32; 384], "index": n}]}`.

### 2. Core: remote embedder without onnxruntime

- **Feature.** `search-remote-embed = []` in `apps/core/Cargo.toml`, independent
  of `prime-vectors` and of `keyword-search`. `reqwest` comes from `server`.
  Hybrid search keeps the existing keyword fallback (`search/keyword_fallback.rs`)
  rather than adding tantivy to the production build.
- **Dockerfile.** Both editions add `search-remote-embed`. The `cargo chef cook`
  warm-up steps use the same feature set as the final build, so the build does
  not compile it cold.
- **Code.** `infrastructure/search/remote_embedder.rs` implements:
  - `QueryEmbedder::embed`;
  - a new trait method `embed_many(&[&str]) -> Result<Vec<Vec<f32>>>` (a loop
    over `embed` by default), which sends up to 32 inputs per request. Each input
    is cut to 8,192 characters before sending.
- **The HTTP client:**
  - is built once, with redirects disabled and proxies disabled
    (`reqwest::ClientBuilder::redirect(Policy::none()).no_proxy()`), so a request
    can only reach the configured URL;
  - uses a 10 s timeout, with at most 4 requests in flight.
- **All embedding runs off the async workers.** Index batches already go through
  `spawn_blocking` (`event_search.rs:432`). The search handlers move `hybrid()`
  and `semantic()` into `spawn_blocking` too.
- **Configuration and precedence.**
  - `ALLSOURCE_EMBED_ENDPOINT` (full URL) and `ALLSOURCE_EMBED_MODEL`.
  - When the endpoint is set, the remote embedder is used even if the binary also
    has `prime-vectors`.
  - When it is unset, behaviour is as today.
- **Installing the embedder.** A background task in `search_api::start` installs
  it only after both checks pass, and retries every 60 s until they do:
  1. The endpoint's host ends in `.internal`, is loopback, or is listed in
     `ALLSOURCE_EMBED_ALLOWED_HOSTS`. Otherwise Core logs the refusal once and
     never installs this embedder.
  2. A probe embedding of a fixed string returns exactly 384 finite values.
  - The retry removes the ordering trap of the write-once `OnceLock`: a Core that
    boots before the embedding service picks it up within a minute.
- **No indexing without an embedder.** When Core is configured with an endpoint,
  no enrolled tenant's events are indexed until the embedder is installed. Those
  tenants stay `backfilling`, so no event enters the index without its embedding.
  A Core with no endpoint configured indexes keyword-only, as today.
- **Checks at index and query time.**
  - Every embedding must have length 384 with all values finite before it is
    stored or compared.
  - A failed or invalid embedding leaves its event out of the indexed set, so the
    next catch-up retries it.
- **Failures are classified:**
  - Transport errors, timeouts and 5xx responses pause indexing for 30 s and count
    nothing against any event. An outage of the embedding service delays
    indexing; it never drops events.
  - A 4xx for one input, or a wrong-shape embedding, counts a strike against that
    event. After 3 strikes the event is recorded as skipped in a per-tenant counter
    and not retried.
- At query time a failed embedding answers `503 search_unavailable`. It never
  silently degrades to keyword-only.

### 3. Core: enrolled tenants only

**Enrollment record.**
- New `SystemDomain::Search` with event types `_system.search.tenant_enrolled` and
  `_system.search.tenant_unenrolled`, each `{tenant_id, at}`.
- These are written to `SystemMetadataStore`. `search_api::start` now receives
  `Option<Arc<SystemMetadataStore>>`.
- Without a system store (some self-hosted setups), enrollment is held in memory
  only and is lost on restart.

**At boot.**
- `search_api::start` folds the Search domain into the enrolled set.
- It starts the maintenance loop immediately, without waiting for a first search.
  The loop indexes live ingest of enrolled tenants from the moment the embedder
  is installed.
- Every enrolled tenant starts in a new state, `cold`. Its history is not hydrated
  or backfilled at boot, so tenants that never search again cost nothing but their
  enrollment record.
- A tenant's first search after boot moves it from `cold` to `backfilling`, starts
  its backfill and answers `index_building`.

**Enrollment.**
- `admit` takes the tenant from the credential only.
- If that tenant is not enrolled, `admit` checks capacity, appends
  `_system.search.tenant_enrolled` and sets the tenant to `backfilling`.

**Indexing.**
- Live ingest: the broadcast drain indexes only events whose tenant is enrolled
  and not `capped`. The enrolled check runs before any text is sent to the
  embedder.
- Backfill: one tenant at a time. It calls `ensure_tenant_loaded(tenant)`, then
  pages `tenant_feed(tenant, cursor, 500)` until the end, and then marks the tenant
  `ready`.
- Backfill holds the indexer mutex only while it inserts a page, so live ingest
  for other tenants keeps being indexed between pages.
- The global rescan through `events_after_offset` is replaced by per-tenant
  backfills. Backfill skips events already indexed.
- **Invariant:** a tenant becomes `ready` only after each event handed to the
  indexer for it is indexed, counted as skipped, or will be paged again. Every
  path that drops queued events of an enrolled tenant goes through
  `EventSearch::repage`, which pages it again from the start of its feed:
  - a broadcast lag (every `ready` and `backfilling` tenant);
  - an overflow of a tenant's retry set (more than 10,000 events);
  - an internal error after a retry batch was taken;
  - a capped tenant that fits again;
  - a purge that lands after the tenant re-enrolled (which also demotes it from
    `ready`).

  A `ready` tenant keeps answering from its existing entries while it is paged
  again. A page read while its backfill job changed (purge, cap change,
  re-enrollment) is dropped.
- Skipped events and strike counts belong to their tenant and are dropped on
  unenroll, so a re-enrolled tenant tries them again.
- A batch whose vector or keyword insert fails is refunded and the caps are
  re-checked, so paging it again charges it once.

**Resolving hits.**
- Before resolving a search's hits, the handler calls
  `ensure_tenant_loaded(tenant)`. Evicted history is therefore hydrated again, not
  dropped.
- Each hit is then resolved with `EventStore::resolve_for_tenant`, which reports
  each id as resident for the caller's tenant, resident under another tenant, or
  absent, and whether the tenant's whole history was certified resident for the
  lookup.
- An id the index holds that is not in the store for that tenant has one of two
  causes:
  - **Stale:** the id is absent from the store (trimmed by retention, or archived
    beyond hydration). The hit is dropped and `allsource_search_stale_drops_total`
    increments. The store keeps no trim watermark, so the entry is purged
    (`VERIFY(event_trimmed)`) only when the tenant's history was certified
    resident for the lookup; otherwise it stays, charged, until a restart or
    unenroll.
  - **Cross-tenant:** the store holds the id under another tenant. The hit is
    dropped and `allsource_search_cross_tenant_drops_total` increments. This
    counter is the one that alerts.

**Memory accounting and caps.**
- Charging moves from one `Tally` to a per-tenant map. Each event is charged
  `resident_bytes()`, plus both embedding copies (`2 × 384 × 4` bytes), plus the
  extracted source text.
- `ALLSOURCE_SEARCH_MAX_TENANT_BYTES` (default 256 MiB) caps one tenant. A tenant
  that reaches it becomes `capped`:
  - searches answer from what is indexed, with header `X-Allsource-Search-Partial: true`;
  - new events of that tenant are not indexed;
  - a warn-level log names the tenant and its bytes;
  - the gauge `allsource_search_tenant_capped` is set for it.
- `ALLSOURCE_SEARCH_MAX_BYTES` (default 1 GiB) caps the whole index:
  - **At enrollment:** enrolling while total bytes plus the per-tenant cap would
    exceed it answers `503 search_capacity` and records nothing.
  - **On every insert:** an insert that would take the total over it is refused,
    and the inserting tenant becomes `capped`.
  - The total can therefore never exceed the cap, whatever the number of enrolled
    tenants.
- `capped` is re-evaluated after any unenroll or cap change: a capped tenant whose
  bytes fit again returns to `backfilling`.
- **Unenroll triggers:**
  1. **Tenant deletion.** The tenant delete handler unenrolls at once, and the
     boot fold of `SystemDomain::Tenant` deletions catches any it missed.
  2. **An admin route,** `DELETE /api/v1/admin/search/tenants/{tenant_id}` in Core,
     with admin permission.
  3. **Idle tenants.** A tenant that has not searched for
     `ALLSOURCE_SEARCH_IDLE_DAYS` (default 30) is unenrolled at the next boot. The
     last-search time is kept per tenant in memory, and written as
     `_system.search.tenant_searched` at most once a day per tenant.
- Unenrolling drops the tenant's entries from the vector repository, the hybrid
  engine (a per-tenant delete is added to `HybridSearchEngine`, which has only a
  full clear today) and the keyword index, and subtracts its bytes.

**Search states.**

| State | Search answers |
|---|---|
| `cold` | starts the backfill; `503 {"error":"index_building", ...}`, `Retry-After: 2` |
| `backfilling` | `503 {"error":"index_building", ...}`, `Retry-After: 2` |
| `ready` | 200 |
| `capped` | 200 with `X-Allsource-Search-Partial: true` |

**Hits** gain `payload`, the event's own payload. Callers no longer need a second
read to show a result.

**New metrics:**
- `allsource_search_cross_tenant_drops_total`
- `allsource_search_stale_drops_total`
- `allsource_search_tenant_capped` (gauge)
- `allsource_search_bytes` (gauge, total)

**Alerts:** two rules join the repository's alert definitions listed in
`docs/operations/ALERTS.md`:
- `allsource_search_cross_tenant_drops_total` increased at all (page);
- `allsource_search_bytes` above 90 % of `ALLSOURCE_SEARCH_MAX_BYTES` (warn).

**Memory of hydration.** A tenant's first search after boot hydrates its history
through `ensure_tenant_loaded`. That is the same cost any read of that tenant
already pays, and memory upkeep evicts it the same way. Idle enrolled tenants are
never hydrated by search.

### 4. Errors

`EventSearchError` gains `IndexBuilding`, `Capacity` and `Unavailable` (existing)
plus `InvalidInput`. Search responses switch from a human sentence to
`{"error": "<code>", "message": "<text>"}`. The body never carries a `scope`
field, which the Rust and Python SDKs read as a rate-limit response
(`sdks/rust/src/response_meta.rs:76`). This is a breaking change for
self-hosted callers that parsed the old text; no SDK did.

| Condition | Status | `error` |
|---|---|---|
| endpoint unset (self-hosted without embeddings) | semantic 503 | `search_unavailable` |
| | hybrid 200, keyword-only, header `X-Allsource-Search-Mode: keyword` | |
| endpoint set, embedder checks not yet passed | 503, `Retry-After: 2` (tenant stays `backfilling`) | `index_building` |
| search index failed to start | 503 | `search_unavailable` |
| tenant backfilling | 503, `Retry-After: 2` | `index_building` |
| capacity reached at enrollment | 503 | `search_capacity` |
| query embedding failed | 503 | `search_unavailable` |
| bad parameters | 400 | `invalid_input` |
| caller `tenant_id` differs from credential | 400 | `tenant_mismatch` |
| no read permission | 403 (gateway) | |
| body over 16 KiB | 413 (gateway) | |

### 5. Control plane routes

In `apps/control-plane/main.go` after the entity routes:

```go
api.GET("/search/semantic", RequirePermission(entities.PermissionRead), cp.ProxySearchSemantic)
api.POST("/search/hybrid", MaxBodySize(16*1024), RequirePermission(entities.PermissionRead), cp.ProxySearchHybrid)
```

- `ProxySearchSemantic` follows `proxyTenantGET` (`delegation.go:642`) and sets
  `tenant_id` from `auth_tenant_id`.
- `ProxySearchHybrid` decodes the body as a JSON object and sets `tenant_id` the
  same way (`injectTenantIntoObject`, `delegation.go:182`).
- Both forward through `forwardRequestChecked` with
  `beforeSuccess: recordQueryUsage`. One successful search counts as one query.
- `enforceEgress` debits egress as for other reads.
- `X-Allsource-Search-Partial` and `X-Allsource-Search-Mode` are added to the
  response headers copied back.
- A view-as session gets 403 on `POST /search/hybrid`, like every non-GET in that
  mode. This is accepted, because view-as exists to inspect, not to query on the
  tenant's bill.

### 6. SDKs

| SDK | Methods |
|---|---|
| TypeScript | `searchHybrid({query, limit?, eventType?, entityId?, semanticWeight?, keywordWeight?})`, `searchSemantic({query, limit?, eventType?, minSimilarity?})` |
| Python | `search_hybrid(...)`, `search_semantic(...)`, sync and async |
| Go | `SearchHybrid(ctx, HybridSearchParams)`, `SearchSemantic(ctx, SemanticSearchParams)` |
| Rust | `search_hybrid(HybridSearchParams)`, `search_semantic(SemanticSearchParams)` |

- Each returns hits `{event_id, score, semantic_score?, keyword_score?, event_type,
  entity_id, timestamp, payload}`, plus `partial` and `mode` read from the
  response headers.
- No SDK sends `tenant_id`.
- **Retry rules for the search methods only**, replacing the general 503 retry:
  - `index_building`: wait `Retry-After` (default 2 s), and retry until 30 s have
    passed. Configurable as `searchIndexWait` / `search_index_wait`.
  - `search_capacity` and `search_unavailable`: no retry. Raise a typed error.
  - Search responses never count toward the circuit breaker.
  - The Rust SDK reads `Retry-After` for this path.
- **Fixtures:** `search_hybrid.json`, `search_semantic.json`,
  `search_index_building.json` and `search_capacity.json` join
  `sdks/contract/fixtures/`.

### 7. The notes MVP

- `docs/articles/examples/notes-mvp-allsource/src/server.ts` calls `searchHybrid`
  and builds its results from the hits' `payload`.
- It drops the raw fetch, the `withTenant` wrapper and the second read.
- It runs against `https://api.all-source.xyz` with `ALLSOURCE_API_KEY`.
- The article states hosted results.

### 8. Rollout

Each step deploys only after the previous one is verified:

1. **`allsource-embed`.** Verify with `fly ips list -a allsource-embed` (empty),
   and with a probe from Core's machine through `fly ssh console` that returns 384
   values.
2. **Core** with `search-remote-embed` and enrollment. Verify the log line showing
   the embedder installed after the probe. With no route at the gateway yet, no
   tenant can enroll.
3. **Control plane** routes. Verify with the first enrolled tenant's search moving
   from `index_building` to 200.
4. **SDK releases.**

Out-of-order deploys:
- Core before the embedding service: enrolled tenants stay `backfilling` and
  answer `index_building`. Nothing is indexed without embeddings. Core installs
  the embedder within 60 s of the service appearing, and indexing then starts.
- The gateway before Core's enrollment change is excluded by this order. With the
  old Core, the first search would rescan every tenant.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Affected if it misfires |
|---|---|---|---|
| Deploy `allsource-embed` app and 1 GB volume | Fly | yes: destroy the app | none until Core points at it |
| Embedding service downloads the model from huggingface.co at first boot | internet egress | n/a: read-only fetch | none (no tenant data sent) |
| Deploy Core image with `search-remote-embed` | Fly, Core | yes: roll back the release | every tenant (Core restart) |
| Deploy control plane with two routes | Fly, gateway | yes: roll back | every API caller |
| Core sends tenant event text and query text to the embedding service | private network | no: the text was sent | the tenant whose text it is |
| Core appends `_system.search.tenant_enrolled` / `_unenrolled` / `_searched` | system metadata WAL | append-only; undone by the opposite event | the enrolled tenant |
| Admin unenrolls a tenant through `DELETE /api/v1/admin/search/tenants/{tenant_id}` | Core | yes: the tenant re-enrolls on its next search | that tenant's search availability |
| Core purges stale index entries | Core memory | n/a: the events are gone from the store | none |
| Search hydrates the caller's history before resolving hits (`ensure_tenant_loaded`) | Core memory | yes: evicted by memory upkeep | all tenants, through memory pressure |
| The tenant delete handler unenrolls the tenant | system metadata WAL | append-only | the deleted tenant |
| System checkpoints compact the Search domain | system metadata store | yes: recomputed from the WAL | none |
| Prometheus alert rules and scrape config for search metrics | monitor stack | yes: revert the rules | operators |
| Gateway forwards `X-Allsource-Search-Partial` and `X-Allsource-Search-Mode`, and serves both routes in `GET /openapi` | control plane | yes: roll back | API callers |
| Backfill hydrates a cold tenant (`ensure_tenant_loaded`) | Core memory | yes: evicted by memory upkeep | all tenants, through memory pressure |
| Core stores embeddings, payload copies and source text in memory | Core memory | yes: lost on restart or unenroll | all tenants, through memory pressure |
| Gateway debits the tenant's egress ledger for a search | control plane ledger | no: settled | the tenant's bill |
| Gateway writes a query-usage increment for a successful search | Core (usage metering) | no | the tenant's bill and quota |
| Gateway refuses a view-as hybrid search and writes `admin.viewas.write_refused` | Core audit | no | the admin using view-as |
| Search returns event ids, payloads and scores to the caller | gateway response | no: the response was sent | the tenant whose events are returned |
| SDK search retry: waits up to 30 s on `index_building` | the caller's process | yes | the caller's latency |
| SDK releases with search methods | npm, PyPI, Go proxy, crates.io | no: a published version cannot be unpublished | SDK users |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(caller_tenant)`: tenant from the delegation JWT | Memory | deterministic, from a signed claim | no |
| `VERIFY(tenant_matches_credential)`: `admit` | Normative | deterministic | no |
| `VERIFY(tenant_enrolled)`: event's tenant in the enrolled set and not capped | Normative | deterministic | no |
| `VERIFY(embed_endpoint_private)`: host check, redirects and proxies off | Normative | deterministic | no |
| `VERIFY(embedding_shape)`: 384 finite values | Normative | deterministic | no |
| `VERIFY(search_capacity)`: per-tenant and total bytes under caps | Normative | deterministic | no |
| `VERIFY(billable_success)`: gateway response 2xx and tenant from auth | Normative | deterministic | no |
| `TOOL_CALL(embed)`: POST text to the embedding service | Execution | deterministic I/O | **yes** |
| `STORE(enrollment)`: append the enrollment event | Memory | deterministic write | **yes** |
| `STORE(index_entry)`: add an embedding, payload and text to the index | Memory | deterministic write | **yes** |
| `STORE(usage)`: query-usage increment and egress debit | Memory | deterministic write | **yes** |
| `RENDER(search_hits)`: return hits to the caller | Execution | deterministic | **yes** |

### Bindings

```json
{"instruction": "TOOL_CALL(embed)",
 "input_schema": {"type": "object", "additionalProperties": false,
   "required": ["model", "input"],
   "properties": {"model": {"type": "string", "minLength": 1},
     "input": {"type": "array", "minItems": 1, "maxItems": 32, "items": {"type": "string", "maxLength": 8192}}}},
 "output_schema": {"type": "object", "required": ["data"],
   "properties": {"data": {"type": "array", "items": {"type": "object", "required": ["embedding", "index"],
     "properties": {"embedding": {"type": "array", "minItems": 384, "maxItems": 384, "items": {"type": "number"}},
       "index": {"type": "integer", "minimum": 0}}}}}}}
```

```json
{"instruction": "STORE(enrollment)",
 "input_schema": {"type": "object", "additionalProperties": false,
   "required": ["event_type", "tenant_id", "at"],
   "properties": {"event_type": {"enum": ["_system.search.tenant_enrolled", "_system.search.tenant_unenrolled", "_system.search.tenant_searched"]},
     "tenant_id": {"type": "string", "minLength": 1}, "at": {"type": "string", "format": "date-time"}}},
 "output_schema": {"type": "object", "required": ["sequence"], "properties": {"sequence": {"type": "integer", "minimum": 0}}}}
```

```json
{"instruction": "STORE(index_entry)",
 "input_schema": {"type": "object", "additionalProperties": false,
   "required": ["event_id", "tenant_id", "embedding"],
   "properties": {"event_id": {"type": "string", "format": "uuid"}, "tenant_id": {"type": "string", "minLength": 1},
     "embedding": {"type": "array", "minItems": 384, "maxItems": 384, "items": {"type": "number"}}}},
 "output_schema": {"type": "object", "required": ["charged_bytes"], "properties": {"charged_bytes": {"type": "integer", "minimum": 0}}}}
```

```json
{"instruction": "STORE(usage)",
 "input_schema": {"type": "object", "additionalProperties": false,
   "required": ["tenant_id", "route", "status"],
   "properties": {"tenant_id": {"type": "string", "minLength": 1},
     "route": {"enum": ["GET /api/v1/search/semantic", "POST /api/v1/search/hybrid"]},
     "status": {"type": "integer", "minimum": 200, "maximum": 299}}},
 "output_schema": {"type": "object"}}
```

```json
{"instruction": "RENDER(search_hits)",
 "input_schema": {"type": "object", "additionalProperties": false,
   "required": ["tenant_id", "hits"],
   "properties": {"tenant_id": {"type": "string", "minLength": 1},
     "hits": {"type": "array", "maxItems": 100, "items": {"type": "object", "required": ["event_id", "score", "payload"],
       "properties": {"event_id": {"type": "string", "format": "uuid"}, "score": {"type": "number"}, "payload": {}}}}}},
 "output_schema": {"type": "object", "required": ["results"], "properties": {"results": {"type": "array"}}}}
```

### Taint and sinks

- **Taint sources:**
  - the caller's query text and parameters;
  - any caller-supplied `tenant_id`;
  - event payloads, which tenants write;
  - every embedding-service response.
- **Propagation:** query text reaches the embedding service and the keyword
  index. Payload text reaches the embedding service and the index. Embeddings come
  back tainted until `VERIFY(embedding_shape)` clears them.

| Sink | Cleared by | Check |
|---|---|---|
| `TOOL_CALL(embed)` | `VERIFY(embed_endpoint_private)`, `VERIFY(tenant_enrolled)` | host ends in `.internal`, is loopback, or is in `ALLSOURCE_EMBED_ALLOWED_HOSTS`; the client is built with redirects and proxies disabled; every indexed event's tenant is enrolled before its text is sent; inputs cut to 8,192 characters |
| `STORE(enrollment)` | `VERIFY(tenant_matches_credential)`, `VERIFY(search_capacity)` | enroll and searched: the tenant is the credential's, never a caller field, and total bytes plus the per-tenant cap is within `ALLSOURCE_SEARCH_MAX_BYTES`; unenroll: the request carries admin permission, or the tenant fold shows a deletion, or the idle check passes at boot |
| `STORE(index_entry)` | `VERIFY(embedding_shape)`, `VERIFY(tenant_enrolled)`, `VERIFY(search_capacity)` | 384 finite values; tenant enrolled and not capped; the tenant's bytes stay under `ALLSOURCE_SEARCH_MAX_TENANT_BYTES` and the total under `ALLSOURCE_SEARCH_MAX_BYTES` |
| `STORE(usage)` | `VERIFY(billable_success)` | `recordQueryUsage` runs only on a 2xx from Core; the tenant is `auth_tenant_id` |
| `RENDER(search_hits)` | `VERIFY(tenant_matches_credential)`, `tenant_event` | every hit's event is held by the store under the credential's tenant (`EventStore::resolve_for_tenant`, via `EventSearch::resolve`) |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| embed endpoint not private | one error log with the host; no embedder | semantic 503, hybrid keyword-only; operator fixes the env and restarts |
| embedding wrong length or non-finite | warn log with the length; event left unindexed | retried on the next catch-up; skipped and counted after 3 failures |
| caller `tenant_id` differs from the credential | 400 `tenant_mismatch` (the gateway overwrites it first) | none needed: refused |
| total capacity reached | warn log with the tenant and total bytes; 503 `search_capacity` | operator raises the cap or unenrolls tenants |
| tenant capped | warn log; gauge `allsource_search_tenant_capped` | searches stay partial; operator raises that tenant's cap |
| a hit for another tenant | dropped; `allsource_search_cross_tenant_drops_total` +1 | page on any increase |
| a hit whose event left the store | dropped; `allsource_search_stale_drops_total` +1 | entry purged when the tenant's history was certified resident; otherwise kept until restart or unenroll |
| embedding service down | warn log; indexing paused 30 s at a time; no strikes | resumes when the service answers; no event is dropped |

The ISA test matrix lives on the flow record and becomes Plan's test rows.

## Alternatives

- **fastembed inside Core.** onnxruntime's prebuilt binaries target glibc while
  Core runs on musl, and the model would add memory to a machine at 9.6 of 12 GB.
  Moving Core to glibc to do this changes the base image of the database for one
  feature.
- **An embeddings route on `allsource-prime`.** No new app, but Core search would
  depend on the Prime MCP service's deploys and load, against ADR-020's separation.
- **OpenAI embeddings.** No app to run, but every indexed event's text would go to
  a third party and be billed per token.
- **A separate search service owning the index.** A second stateful service
  following every tenant's feed is more than one feature needs.
- **Index every tenant.** This is the current behaviour. The first search would
  embed every resident event of every tenant.
- **An explicit per-tenant enable toggle.** This adds an admin surface and an
  onboarding step. Enrollment on first use gives the same bound.
- **tantivy keyword search in production.** It would add a cold compile to the
  image build. The keyword fallback serves the hybrid keyword side.

## Security and privacy

- **Read:** the caller's query and the tenant's resident events.
- **Stored:**
  - embeddings, payload copies and source text in Core memory only, dropped on
    restart or unenroll;
  - one enrollment event per tenant in the system metadata WAL;
  - query-usage and egress records as for other reads.
- **Leaves Core:** event and query text, sent to `allsource-embed` on Fly's
  private network inside the `allsource` org, with redirects and proxies
  disabled. TEI does not persist inputs. Nothing leaves AllSource infrastructure.
  The model download at first boot sends no tenant data.
- **Isolation:**
  - the tenant comes only from the delegation JWT;
  - the gateway overwrites any caller `tenant_id`, and Core refuses a mismatch;
  - only enrolled tenants' text is embedded;
  - each hit is re-checked against the store's copy of the event.
- **The embedding service has no authentication.** Anything on the org's private
  network can call it, but it holds no tenant data between requests.

## Consequences

- **Positive**
  - Hosted tenants get semantic and hybrid search with no new credential and no new
    SDK client.
  - The article's MVP runs on hosted AllSource.
  - Index memory is bounded per tenant and in total.
  - Core's base image is unchanged.
- **Negative**
  - One more Fly app to run and pin.
  - The first search from a tenant, and every search after a Core restart until
    its backfill finishes, answers 503 `index_building`. The SDKs wait up to 30 s
    for it.
  - Backfill speed is bounded by the embedding service's throughput, one tenant at
    a time.
  - Only resident events are searchable.
  - A tenant over its cap gets partial results.
  - Search error bodies change shape for self-hosted callers.
  - Hybrid keyword scoring uses the fallback, not BM25.
  - A view-as session cannot run hybrid search.
- **Rules out:** search over archived events and cross-tenant search, until a
  later ADR.
