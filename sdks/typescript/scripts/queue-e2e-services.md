# Queue end-to-end services

`test/queue-e2e.test.ts` runs a TypeScript worker against a real Core and a real
Query Service. It is skipped unless `ALLSOURCE_E2E_URL` is set. This file is the
start script it refers to: run the commands below from the repository root, each
service in its own terminal. Ports 3990 (Core) and 3902 (Query Service) avoid a
Core another process may already run on 3900.

## Who does what

- **Core** stores events, view definitions and view rows, and serves every route
  the queue uses: `POST /api/v1/events`, `GET /api/v1/events/query`,
  `PUT|GET /api/v1/views/{view}`, `GET /api/v1/views/{view}/entities`,
  `GET /api/v1/views/{view}/changes` and `GET /api/v1/read-models/{name}`.
- **Query Service** folds views. Its `ViewCatalog` polls Core's
  `GET /api/v1/admin/views` every 30 s and starts one `ViewFolder` per
  `{tenant, view}`; each folder tails the event feed and commits rows into the
  read model `view_<name>`. After each commit it sends a prune when
  `keys - rows` passes `ALLSOURCE_VIEW_PRUNE_TOMBSTONES`.

Two Core rules decide the credentials:

- `/api/v1/admin/views` answers only an Admin of tenant `system`
  (`apps/core/src/infrastructure/web/read_model_api.rs`, `is_admin`). The Query
  Service sends `CORE_API_KEY` on every Core call, so Core is started with a
  bootstrap Admin key for tenant `system` and the Query Service gets the same key.
- Core's data-plane routes (`/api/v1/events*`) skip authentication: in
  production the gateway authenticates the caller and injects its `tenant_id`.
  There is no gateway here, so the test's fetch wrapper injects
  `ALLSOURCE_E2E_TENANT_ID` (default `default`) the same way, and the client's
  key must belong to that tenant so the authenticated view routes see the same
  events.

## 1. Core

Build under the machine's build lock (one build at a time), then run:

```bash
export E2E_DATA_DIR="$(mktemp -d -t allsource-queue-e2e)"
export E2E_SYSTEM_KEY="ask_$(openssl rand -hex 24)"
ALLSOURCE_VIEWS=1 \
ALLSOURCE_AUTH_DISABLED=true \
ALLSOURCE_HOST=127.0.0.1 \
ALLSOURCE_PORT=3990 \
ALLSOURCE_BOOTSTRAP_API_KEY="$E2E_SYSTEM_KEY" \
ALLSOURCE_BOOTSTRAP_TENANT_ID=system \
ALLSOURCE_DATA_DIR="$E2E_DATA_DIR" \
  cargo run -p allsource-core --bin allsource-core
```

- `ALLSOURCE_VIEWS=1` turns on the view routes; without it every view call
  answers `404 views_disabled`.
- Core validates a token as an API key only when it starts with `ask_`.

Ready when `curl -fsS http://127.0.0.1:3990/health` exits 0.

## 2. Query Service

```bash
mix deps.get   # once, in apps/query-service
MIX_ENV=dev \
VIEWS_FOLD_ENABLED=true \
CORE_URL=http://127.0.0.1:3990 \
CORE_WS_URL=ws://127.0.0.1:3990/api/v1/events/stream \
CORE_API_KEY="$E2E_SYSTEM_KEY" \
ALLSOURCE_VIEW_PRUNE_TOMBSTONES=50 \
AUTH_DISABLED=true \
  mix phx.server
```

Run it with `apps/query-service` as the working directory; dev config serves it
on 3902. Folding works when the log shows no `[ViewCatalog] listing views failed`
warning.

## 3. A client key for the test tenant

```bash
curl -sS -X POST http://127.0.0.1:3990/api/v1/auth/api-keys \
  -H "Authorization: Bearer $E2E_SYSTEM_KEY" -H "Content-Type: application/json" \
  -d '{"name":"queue-e2e","role":"developer","tenant_id":"default"}'
```

Take `key` from the answer as `E2E_CLIENT_KEY`.

## 4. The test

```bash
ALLSOURCE_E2E_URL=http://127.0.0.1:3990 \
ALLSOURCE_E2E_API_KEY="$E2E_CLIENT_KEY" \
ALLSOURCE_E2E_TENANT_ID=default \
ALLSOURCE_VIEW_PRUNE_TOMBSTONES=50 \
  bun --cwd=sdks/typescript test test/queue-e2e.test.ts --timeout 280000
```

The 50-item test prints the number of `409` claim answers and the fold lag
(enqueue to row visible in `list()`).

## 5. Through the control-plane gateway

The same test runs through the gateway, as clients do in production. The
gateway authenticates the client key, mints a JWT for the key's tenant, forces
that tenant onto every forwarded request (the test's own injection is
overwritten), and reserves each billable read against Core's egress ledger.

Stop the Core and Query Service from sections 1 and 2 first (Ctrl-C): this
section starts its own on the same ports, and a running Query Service keeps the
environment it started with. Use a fresh data directory,
`export E2E_DATA_DIR="$(mktemp -d -t allsource-queue-e2e)"`, so the tenant and
its key are created against this Core.

Three changes from the direct setup:

- Core is built with `--features enterprise`, as production is; the egress
  ledger route (`/api/v1/tenants/{id}/egress`) exists only with
  `multi-tenant`. Core runs with auth on (drop `ALLSOURCE_AUTH_DISABLED`) and a
  JWT secret shared with the gateway:

  ```bash
  export E2E_JWT_SECRET="$(openssl rand -hex 32)"
  cargo build -p allsource-core --bin allsource-core --features enterprise
  ALLSOURCE_VIEWS=1 ALLSOURCE_JWT_SECRET="$E2E_JWT_SECRET" \
  ALLSOURCE_HOST=127.0.0.1 ALLSOURCE_PORT=3990 \
  ALLSOURCE_BOOTSTRAP_API_KEY="$E2E_SYSTEM_KEY" ALLSOURCE_BOOTSTRAP_TENANT_ID=system \
  ALLSOURCE_DATA_DIR="$E2E_DATA_DIR" target/debug/allsource-core
  ```

  Restart the Query Service with the section 2 command, adding
  `JWT_SECRET="$E2E_JWT_SECRET"` and dropping `AUTH_DISABLED`.
- The tenant must exist in Core and be funded: the ledger serves a tenant whose
  metadata carries `subscription.status` `trialing` (or `active` with a tier).
  Create it before its key:

  ```bash
  curl -sS -X POST http://127.0.0.1:3990/api/v1/tenants \
    -H "Authorization: Bearer $E2E_SYSTEM_KEY" -H "Content-Type: application/json" \
    -d '{"id":"default","name":"Queue e2e","quota_preset":"trial","metadata":{"subscription":{"status":"trialing"}}}'
  ```

- The gateway runs on 3991 and the test points at it:

  ```bash
  go -C apps/control-plane build -o /tmp/control-plane .
  PORT=3991 CORE_SERVICE_URL=http://127.0.0.1:3990 CORE_API_KEY="$E2E_SYSTEM_KEY" \
  JWT_SECRET="$E2E_JWT_SECRET" QUERY_SERVICE_URL=http://127.0.0.1:3902 GIN_MODE=release \
    /tmp/control-plane
  ALLSOURCE_E2E_URL=http://127.0.0.1:3991 ALLSOURCE_E2E_API_KEY="$E2E_CLIENT_KEY" \
  ALLSOURCE_E2E_TENANT_ID=default ALLSOURCE_VIEW_PRUNE_TOMBSTONES=50 \
    bun --cwd=sdks/typescript test test/queue-e2e.test.ts --timeout 280000
  ```

Without `enterprise` every queue read answers
`503 egress_budget_unavailable` (`reason: ledger_unavailable`); without the
trialing subscription the ledger answers `Unconfigured`, which the gateway
reports the same way.

## 6. Teardown

Stop the processes with Ctrl-C, then `rm -rf "$E2E_DATA_DIR"`.
