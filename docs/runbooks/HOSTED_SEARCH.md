# Hosted search

Hosted tenants search their own events through `api.all-source.xyz`:
`POST /api/v1/search/hybrid` and `GET /api/v1/search/semantic`. The four SDKs
call these routes. The design is [ADR-023](../adr/023-hosted-event-search.md).

## The request path

```mermaid
flowchart LR
  sdk[SDK] -->|ask_ key| cp[allsource-control-plane]
  cp -->|60 s delegation JWT, tenant_id overwritten| core[allsource-core]
  core -->|event and query text, private network| embed[allsource-embed :8080]
```

- **Control plane** (`apps/control-plane/delegation.go`): authenticates the key,
  sets `tenant_id` from the credential, meters one query per successful search,
  and copies back `Retry-After`, `X-Allsource-Search-Partial` and
  `X-Allsource-Search-Mode`.
- **Core** (`apps/core/src/infrastructure/search/`): keeps the index in memory
  and indexes only enrolled tenants.
- **`allsource-embed`** (`apps/embed/`): text-embeddings-inference with
  all-MiniLM-L6-v2 (384 dimensions). It has no public IP, and Core reaches it at
  `http://allsource-embed.internal:8080`.

## Configuration

Core settings live in `apps/core/fly.toml`.

| Variable | Default in prod | Effect |
|---|---|---|
| `ALLSOURCE_EMBED_ENDPOINT` | `http://allsource-embed.internal:8080/v1/embeddings` | Unset: semantic search answers 503, and hybrid search runs keyword-only. |
| `ALLSOURCE_EMBED_MODEL` | `sentence-transformers/all-MiniLM-L6-v2` | Model name sent with each request. |
| `ALLSOURCE_EMBED_ALLOWED_HOSTS` | unset | Extra endpoint hosts allowed besides `*.internal` and loopback. |
| `ALLSOURCE_SEARCH_MAX_TENANT_BYTES` | `268435456` (256 MiB) | A tenant over its cap gets partial results. |
| `ALLSOURCE_SEARCH_MAX_BYTES` | `1073741824` (1 GiB) | Total index cap. A new enrollment answers `search_capacity`. |
| `ALLSOURCE_SEARCH_IDLE_DAYS` | `30` | A tenant with no search for this long is unenrolled at the next boot. |

**Footprint.** Measured on a debug build: about 6.2 MB per 1,000 note events.
That makes a tenant's cap about 43,000 events and the total cap about 170,000
events.

## Tenant lifecycle

| State | Search answers |
|---|---|
| not enrolled | First search enrolls the tenant (`_system.search.tenant_enrolled` in the system metadata store) and answers `503 index_building`. |
| `cold` | After a Core restart. First search starts the backfill and answers `503 index_building`. |
| `backfilling` | `503 index_building`, `Retry-After: 2`. SDKs wait up to 30 s. |
| `ready` | 200 |
| `capped` | 200, with header `X-Allsource-Search-Partial: true` |

**Backfill:** about 25 to 40 events/s per Core, bounded by the embedding service.
That figure comes from a local test on arm64; the Fly amd64 machine has not been
measured.

## Operations

### Unenroll a tenant

Core has no public ingress. Reach it through a proxy, with an admin key:

```bash
fly proxy 13900:3900 -a allsource-core &
curl -sS -X DELETE -H "Authorization: Bearer $ADMIN_KEY" \
  http://localhost:13900/api/v1/admin/search/tenants/<tenant_id>
```

This drops the tenant's index entries and bytes. The tenant re-enrolls on its
next search. Deleting a tenant unenrolls it automatically.

### Capacity

The `SearchIndexNearCap` alert fires when `allsource_search_bytes` stays above
90 % of 1 GiB for 15 minutes. Two options:
- Raise `ALLSOURCE_SEARCH_MAX_BYTES` in `apps/core/fly.toml`, within Core's memory
  headroom (12 GB machine, 9.6 GB observed peak). Change the alert's threshold in
  `tooling/monitor-stack/rules/search.yml` to match.
- Unenroll idle tenants.

The gauge `allsource_search_tenant_capped` names tenants over their own cap.

### Cross-tenant drops

`SearchCrossTenantDrop` pages on any increase of
`allsource_search_cross_tenant_drops_total`. Every hit is re-checked against the
store before rendering, so the caller saw nothing from another tenant. The index
itself is wrong, though. Unenroll the tenants whose searches dropped hits, then
investigate.

A rising `allsource_search_stale_drops_total` is normal after a retention trim.
Stale entries stay charged until Core restarts or the tenant unenrolls.

### The embedding service

Deploy: `fly deploy --config apps/embed/fly.toml` from the repo root. For the
first deploy, create the app and its volume as `apps/embed/README.md` describes.

Check that the service is up and private:
- `fly ips list -a allsource-embed` prints nothing.
- From Core, `fly ssh console -a allsource-core`, then:

  ```bash
  curl -s allsource-embed.internal:8080/v1/embeddings \
    -H 'content-type: application/json' \
    -d '{"model":"x","input":["probe"]}'
  ```

  It returns one 384-value embedding.

**When the service is down**, Core pauses indexing 30 s at a time and drops no
events. Queries whose text needs embedding answer `503 search_unavailable`.

**When Core boots before the service**, Core retries the embedder probe every
60 s and starts indexing once it passes.

## Error codes

| `error` | Status | Meaning |
|---|---|---|
| `index_building` | 503 + `Retry-After` | backfill in progress, or embedder not installed yet |
| `search_capacity` | 503 | total index cap reached; enrollment refused |
| `search_unavailable` | 503 | embedder missing or failing, or hydration failed |
| `tenant_mismatch` | 400 | a `tenant_id` differing from the credential |
| `invalid_input` | 400 | bad parameters |
