# ADR-023: Hosted Event Search Through the Gateway and the SDKs

**Status:** Proposed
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
self-hosted in-process path already uses. Core indexes a tenant only after that
tenant's first search call, and records the enrollment as a durable system event
so a restart re-indexes the same tenants. Each SDK gets `searchHybrid` and
`searchSemantic` (named idiomatically per language), pinned by shared contract
fixtures.

## Context

- **Core search exists but is unreachable when hosted.**
  `apps/core/src/infrastructure/web/search_api.rs` serves both routes. `admit`
  (`search_api.rs:183`) requires `Permission::Read`, takes the tenant from the
  credential (`:195`) and refuses a body or query `tenant_id` that differs (`:199`).
  The index lives in `apps/core/src/infrastructure/search/event_search.rs`: one
  in-memory index for all tenants, filtered by tenant at query time
  (`tenant_event`, `:366`), rebuilt after every restart by rescanning every resident
  event (`catch_up`, `:188`), with memory charged to `Owner::Search` (`:169`).
- **Production Core has no embedder.** `apps/core/Dockerfile` builds
  `community,analytics` or `enterprise,analytics` on `rust:*-alpine` (musl).
  `prime-vectors` pulls `fastembed` and `ort` 2.0.0-rc.15, whose prebuilt
  onnxruntime targets glibc. `prime-remote-embed` (`apps/core/Cargo.toml:88`)
  implies `prime-vectors`, so it does not avoid them. Without an embedder,
  semantic search answers 503 and hybrid search answers keyword-only.
- **Core's machine is near its memory ceiling.** `apps/core/fly.toml`: one
  shared-cpu-6x machine with 12 GB; observed peak RSS 9.6 GB.
- **The gateway forwards reads to Core with a delegation JWT.** `apps/control-plane`
  terminates `api.all-source.xyz`, authenticates the caller (`main.go:562-598`),
  and proxies each route explicitly (`main.go:718-740`). `forwardRequest`
  (`delegation.go:222`) sends a 60-second HS256 delegation JWT carrying the
  caller's tenant (`SignDelegationJWT`, `auth.go:165`) to
  `http://allsource-core.internal:3900`, never the caller's key. There is no
  generic passthrough, so `/api/v1/search/*` answers 404 today. `enforceEgress`
  (`egress_guard.go:204`) already covers every billable `/api/v1/*` path; the query
  meter (`recordQueryUsage`, `query_meter.go:23`) is wired per route.
- **No SDK has a search method.** The contract fixtures under
  `sdks/contract/fixtures/` drive all four SDKs: an unconsumed fixture fails each
  SDK's suite (`sdks/contract/README.md`).

## Design

### Terms

- **Embedding service:** the `allsource-embed` Fly app.
- **Remote embedder:** Core's client for the embedding service, feature
  `search-remote-embed`.
- **Enrolled tenant:** a tenant whose events Core indexes. A tenant enrolls by
  calling either search route once.
- **Backfill:** indexing an enrolled tenant's resident events after enrollment or
  restart.

### 1. Embedding service

- Fly app `allsource-embed` in the `allsource` org, config `apps/embed/fly.toml`,
  image `ghcr.io/huggingface/text-embeddings-inference` pinned to a CPU tag by
  digest, `--model-id sentence-transformers/all-MiniLM-L6-v2` pinned to a model
  revision.
- No `[[services]]` or `[http_service]`: reachable only on the private network at
  `http://allsource-embed.internal:80`.
- The model downloads to a small volume at first boot, so a restart does not
  re-download it.
- Endpoint used: `POST /v1/embeddings` with `{"model": "...", "input": [<strings>]}`,
  answering `{"data": [{"embedding": [f32; 384], "index": n}]}`.

### 2. Core: remote embedder without onnxruntime

- New feature `search-remote-embed = ["dep:reqwest"]` in `apps/core/Cargo.toml`,
  independent of `prime-vectors`. It adds
  `infrastructure/search/remote_embedder.rs` implementing the existing
  `QueryEmbedder` trait (`event_search.rs:45`) plus a batch method
  `embed_many(&[&str]) -> Vec<Vec<f32>>` that sends up to 32 inputs per request.
- Configuration: `ALLSOURCE_EMBED_ENDPOINT` (full URL) and `ALLSOURCE_EMBED_MODEL`.
  When the endpoint is unset, no embedder is installed and behaviour is as today.
- **Startup checks before the embedder is installed:**
  1. The endpoint's host ends in `.internal`, or is `localhost` / `127.0.0.1`, or
     matches `ALLSOURCE_EMBED_ALLOWED_HOSTS`. Otherwise Core logs the refusal and
     runs without an embedder.
  2. A probe embedding of a fixed string returns exactly 384 finite values.
     Otherwise the same.
- Every embedding returned at index or query time is checked the same way
  (length 384, all finite) before it is stored or compared. A failing batch leaves
  its events unindexed and is retried on the next catch-up.
- Request timeout 10 s; at most 4 requests in flight from one Core.
- `apps/core/Dockerfile` adds `search-remote-embed` and `keyword-search` to both
  editions. `apps/core/fly.toml` sets
  `ALLSOURCE_EMBED_ENDPOINT=http://allsource-embed.internal/v1/embeddings`.

### 3. Core: enrolled tenants only

- `EventSearch` keeps an enrolled set and a per-tenant state, `backfilling` or
  `ready`.
- `admit` (`search_api.rs:183`) enrolls the credential's tenant if it is not
  enrolled. Enrollment appends one system event, `search.tenant_enrolled`, with the
  tenant id and time, to Core's system stream, and starts that tenant's backfill.
- On startup Core folds `search.tenant_enrolled` to rebuild the enrolled set and
  backfills each enrolled tenant.
- `catch_up` indexes only events of enrolled tenants, both from the rescan and from
  the ingest broadcast. Backfill pages through the tenant's resident events, 1,000
  at a time.
- A search for a tenant that is `backfilling` answers
  `503 {"error":"index_building"}` with `Retry-After: 2`. The global `ready` flag is
  replaced by the per-tenant state.
- **Capacity:** `ALLSOURCE_SEARCH_MAX_BYTES` (default 1 GiB) caps
  `Owner::Search`. Enrolling a tenant while the cap is reached answers
  `503 {"error":"search_capacity"}` and records nothing. When indexing reaches the
  cap mid-backfill, the tenant stays `backfilling`, the event is logged with the
  tenant and byte count, and an alert fires.
- An enrollment is removed only by an operator, by appending
  `search.tenant_unenrolled`; its index entries are dropped on the next catch-up.

### 4. Control plane routes

In `apps/control-plane/main.go` after the entity routes:

```go
api.GET("/search/semantic", RequirePermission(entities.PermissionRead), cp.ProxySearchSemantic)
api.POST("/search/hybrid", MaxBodySize(16*1024), RequirePermission(entities.PermissionRead), cp.ProxySearchHybrid)
```

- `ProxySearchSemantic` follows `proxyTenantGET` (`delegation.go:642`): it sets
  `tenant_id` from `auth_tenant_id`, overwriting any caller value.
- `ProxySearchHybrid` decodes the body as a JSON object, sets `tenant_id` the same
  way (`injectTenantIntoObject`, `delegation.go:182`), and re-encodes it.
- Both forward through `forwardRequestChecked` with
  `beforeSuccess: recordQueryUsage`, so a search is metered as one query and
  egress-guarded like other reads. `Retry-After` is already copied back
  (`delegation.go:375-392`).

### 5. SDKs

| SDK | Methods |
|---|---|
| TypeScript | `searchHybrid({query, limit?, eventType?, entityId?, semanticWeight?, keywordWeight?})`, `searchSemantic({query, limit?, eventType?, minSimilarity?})` |
| Python | `search_hybrid(...)`, `search_semantic(...)`, sync and async |
| Go | `SearchHybrid(ctx, HybridSearchParams)`, `SearchSemantic(ctx, SemanticSearchParams)` |
| Rust | `search_hybrid(HybridSearchParams)`, `search_semantic(SemanticSearchParams)` |

- Each returns hits `{event_id, score, semantic_score?, keyword_score?, event_type,
  entity_id, timestamp}`.
- No SDK sends `tenant_id`.
- `503 index_building` and `503 search_capacity` surface as typed errors. The
  existing retry honours `Retry-After` for `index_building` only.
- Fixtures `search_hybrid.json`, `search_semantic.json` and
  `search_index_building.json` join `sdks/contract/fixtures/`.

### 6. The notes MVP

`docs/articles/examples/notes-mvp-allsource/src/server.ts` calls `searchHybrid` and
drops the raw fetch and the `withTenant` wrapper. It runs against
`https://api.all-source.xyz` with `ALLSOURCE_API_KEY`. The article states hosted
results.

### Errors

| Condition | Response |
|---|---|
| no embedder installed (endpoint unset or startup check failed) | semantic `503 search_unavailable`; hybrid keyword-only |
| tenant backfilling | `503 index_building`, `Retry-After: 2` |
| search capacity reached at enrollment | `503 search_capacity` |
| embedding service unreachable or returns a wrong shape at query time | `503 search_unavailable` |
| caller lacks read permission | `403` (gateway) |
| body over 16 KiB | `413` (gateway) |

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Affected if it misfires |
|---|---|---|---|
| Deploy `allsource-embed` Fly app and volume | Fly | yes: destroy the app | none until Core points at it |
| Deploy Core image with `search-remote-embed` | Fly, Core | yes: roll back the release | every tenant (Core restart) |
| Deploy control plane with two routes | Fly, gateway | yes: roll back | every API caller |
| Core sends tenant event text to the embedding service | private network | no: the text was sent | the tenant whose text it is |
| Core appends `search.tenant_enrolled` | Core system stream | append-only; undone by `search.tenant_unenrolled` | the enrolled tenant |
| Core stores embeddings and payload copies in memory | Core memory | yes: lost on restart | all tenants, if memory runs out |
| Search returns event ids and scores to a caller | gateway response | no: the response was sent | the tenant whose events are returned |
| SDK releases with search methods | npm, PyPI, Go proxy, crates.io | no: a published version cannot be unpublished | SDK users |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(caller_tenant)`: tenant from the delegation JWT | Memory | deterministic, from a signed claim | no |
| `VERIFY(tenant_matches_credential)`: `admit` | Normative | deterministic | no |
| `VERIFY(embed_endpoint_private)`: host allow-check at startup | Normative | deterministic | no |
| `VERIFY(embedding_shape)`: 384 finite values | Normative | deterministic | no |
| `VERIFY(search_capacity)`: `Owner::Search` bytes under cap | Normative | deterministic | no |
| `TOOL_CALL(embed)`: POST text to the embedding service | Execution | deterministic I/O | **yes** |
| `STORE(enrollment)`: append `search.tenant_enrolled` | Memory | deterministic write | **yes** |
| `STORE(index_entry)`: add an embedding and payload to the index | Memory | deterministic write | **yes** |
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
   "required": ["tenant_id", "enrolled_at"],
   "properties": {"tenant_id": {"type": "string", "minLength": 1}, "enrolled_at": {"type": "string", "format": "date-time"}}},
 "output_schema": {"type": "object", "required": ["event_id"], "properties": {"event_id": {"type": "string", "format": "uuid"}}}}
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
{"instruction": "RENDER(search_hits)",
 "input_schema": {"type": "object", "additionalProperties": false,
   "required": ["tenant_id", "hits"],
   "properties": {"tenant_id": {"type": "string", "minLength": 1},
     "hits": {"type": "array", "maxItems": 100, "items": {"type": "object", "required": ["event_id", "score"],
       "properties": {"event_id": {"type": "string", "format": "uuid"}, "score": {"type": "number"}}}}}},
 "output_schema": {"type": "object", "required": ["results"], "properties": {"results": {"type": "array"}}}}
```

### Taint and sinks

- **Taint sources:** the caller's query text and parameters, any caller-supplied
  `tenant_id`, event payloads (tenant-written), and every embedding-service
  response.
- **Sinks and their VERIFY:**

| Sink | Cleared by | Check |
|---|---|---|
| `TOOL_CALL(embed)` | `VERIFY(embed_endpoint_private)` | endpoint host ends in `.internal`, is loopback, or is in `ALLSOURCE_EMBED_ALLOWED_HOSTS`; checked at startup before the embedder is installed |
| `STORE(enrollment)` | `VERIFY(tenant_matches_credential)`, `VERIFY(search_capacity)` | tenant is the credential's tenant, never a caller field; `Owner::Search` bytes below the cap |
| `STORE(index_entry)` | `VERIFY(embedding_shape)`, enrolled-tenant check | 384 finite values; the event's tenant is in the enrolled set |
| `RENDER(search_hits)` | `VERIFY(tenant_matches_credential)`, `tenant_event` filter | every hit's event is held by the store and has the credential's tenant (`event_search.rs:366`) |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| embed endpoint not private | log line with the host; no embedder installed | semantic 503, hybrid keyword-only; operator fixes the env |
| embedding wrong length or non-finite | log line with the length and endpoint; batch skipped | retried on the next catch-up; alert after 3 consecutive failures |
| caller `tenant_id` differs from the credential | 400 from `admit`; gateway overwrites it first | none needed: the request is refused |
| capacity reached | log with the tenant and bytes; 503 `search_capacity` | operator raises the cap or unenrolls tenants |
| a hit for another tenant | dropped by `tenant_event`; counter `search_cross_tenant_drops` | alert on any non-zero count |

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
  following every tenant's feed is more than one feature needs. Core already
  maintains the index.
- **Index every tenant.** This is the current behaviour. The first search from
  anyone would embed every resident event of every tenant, which is unbounded CPU
  and memory on the shared Core.
- **An explicit enable toggle per tenant.** This adds an admin surface and an
  onboarding step. Enrolling on first use gives the same bound without either.

## Security and privacy

- **Read:** the caller's query and the tenant's resident events.
- **Stored:** embeddings and payload copies in Core memory only, lost on restart,
  plus one `search.tenant_enrolled` event per tenant in Core's system stream.
- **Leaves Core:** event text, sent to `allsource-embed` on Fly's private network
  inside the `allsource` org. TEI does not persist inputs. Nothing leaves AllSource
  infrastructure.
- **Isolation:** the tenant comes only from the delegation JWT; the gateway
  overwrites any caller `tenant_id`; Core refuses a mismatch; each hit is
  re-checked against the store's copy of the event.
- **Embedding service exposure:** it has no public ingress and no authentication.
  Anything on the org's private network can call it. It holds no tenant data
  between requests.

## Consequences

- **Positive**
  - Hosted tenants get semantic and hybrid search with no new credential and no new
    SDK client.
  - The article's MVP runs on hosted AllSource like the Cloudflare one.
  - Core's base image and memory budget are unchanged except for the bounded index.
- **Negative**
  - One more Fly app to run and pin.
  - The first search from a tenant, and the first after each Core restart, answers
    503 `index_building` until its backfill finishes.
  - Backfill speed is bounded by the embedding service's throughput.
  - Only resident events are searchable; archived events are not indexed.
  - A global index with a 5x over-fetch can return fewer than `limit` hits for a
    small tenant inside a large index.
- **Rules out:** search over archived events, and cross-tenant search, until a
  later ADR.
