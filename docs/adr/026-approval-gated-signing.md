# ADR-026: Approval-Gated Signing in Core's KMS

**Status:** Proposed
**Date:** 2026-12-16
**Builds on:** [ADR-005](005-postgresql-removal-event-sourced-metadata.md) (event-sourced system metadata) · [ADR-022](022-tenant-self-serve-client-keys.md) (registered client keys) · [ADR-023](023-hosted-event-search.md) (SDK contract fixtures)
**First consumer:** Longhand control plane, first-party skill and workflow-template publishing (Longhand repo, branch `feat/signed-mcp-publish`)

## Decision

Core signs a payload with a tenant's Ed25519 key only after an approval of that
exact payload's SHA-256 digest. A registered client key that Core has granted
the `request` role files a **signature request** naming a key alias and a
digest. A different registered client key granted the `approve` role, used by
the consumer only from a human session, approves or rejects it. On approval Core
receives the payload bytes, checks they hash to the approved digest, signs them
and records approval and signature in one event. Every step is an event in a new
system stream, so a request's history is foldable and auditable.

The key material and the grants live in Core. Core's KMS gains Ed25519 keys,
`sign`, `public_key` and `import_key`, stored durably in the system metadata
store and wrapped under a master key only Core holds. A tenant imports its
existing Ed25519 seed once, so signatures from Core verify against public keys
its clients already pin. Core records which client key (by `client_id` and JWK
thumbprint) holds which signing role; only an offline signing-admin key can
change keys or grants. The gateway proves each call's caller to Core with a
token signed by a gateway-only asymmetric key. `JWT_SECRET`, dashboard sessions
and operator JWTs can neither approve nor provision.

## Context

- **Core's KMS exists but cannot sign and is not wired.** `KmsClient`
  (`apps/core/src/security/kms.rs:100`) offers create, get, list, encrypt,
  decrypt, rotate, disable, enable and `generate_data_key`; there is no `sign` or
  `public_key`. `LocalKms` holds keys in a `DashMap` only (`kms.rs:135`), so key
  material does not survive a restart, and `create_key` refuses every algorithm
  except AES-GCM (`kms.rs:178`) although `KeyAlgorithm::Ed25519` exists
  (`kms.rs:87`). `KeyStatus` is `Active | Rotating | Deprecated | Destroyed`
  (`kms.rs:91`) and `KeyMetadata` has no tenant. Nothing outside
  `apps/core/src/security/` constructs a `KmsManager` or `LocalKms`; the only
  reference is the re-export in `security/mod.rs:32`.
- **System metadata is event-sourced, on one Core only.** `SystemMetadataStore`
  (`apps/core/src/infrastructure/persistence/system_store.rs:165`) has its own WAL
  and appends one event at a time through `append_system_event`
  (`system_store.rs:488`), with no expected-version check. It accepts only event
  types prefixed `_system.` (`system_store.rs:469`), under entity ids
  `_system:<domain>:<id>`, domains listed in `SystemDomain`
  (`apps/core/src/domain/value_objects/system_stream.rs:33`). The DI container
  exposes it as an `Option` (`apps/core/src/infrastructure/di/container.rs:192`).
  Replication ships the EventStore WAL only
  (`apps/core/src/infrastructure/replication/wal_shipper.rs:119`), so system
  streams never reach followers. Followers refuse writes on the paths in
  `WRITE_PATHS` (`apps/core/src/infrastructure/web/api_v1.rs:657`) with `409
  read_only`. Tenant ingest cannot write system streams.
- **Approval shapes exist only as a fold.** `apps/core/src/embedded/replicant.rs:115`
  folds `workflow.approval.requested/granted/rejected`. It gates nothing.
- **Core is internal-only, not gateway-only.** Public ingress is removed
  (`apps/core/fly.toml:96`), but any app in the Fly org reaches Core on the
  internal network.
- **The gateway authenticates; everything after it trusts `JWT_SECRET`.** The
  gateway (`apps/control-plane`, Go) forwards to the tenant's home Core
  (`coreForTenant`, `delegation.go:121`; regional Cores in `main.go:431`) with a
  60-second HS256 delegation JWT (`SignDelegationJWT`, `auth.go:165`) carrying
  user, tenant and role. `JWT_SECRET` is shared with Core, the Query Service and
  the web app. Dashboard sessions, operator tokens and long-lived service JWTs
  (`main.go:195`) are HS256 JWTs under the same secret, and `credentialType`
  (`managed_keys.go:306`) calls every non-API-key JWT `human`.
- **Registered client keys are tenant events.** ADR-022's ledger is the tenant
  entity `clientkey:<tenant>`, written and read through Core's ordinary event
  routes with a delegation JWT (`client_key_writes.go:229`,
  `asserted_keys.go:310`). Only the gateway and the Query Service refuse public
  ingest into it; Core does not. Anyone holding `JWT_SECRET` can therefore append
  a registration. `authenticateAssertion` (`asserted_keys.go:699`) verifies an
  ES256 assertion against the registered JWK and yields `client_id:kid`
  (`asserted_keys.go:725`); `ecJWK.thumbprint` (`asserted_keys.go:140`) computes
  the RFC 7638 thumbprint. Scope checks run in the auth middleware through
  `assertedKeyAllows` and `managedScope` (`managed_keys.go:325`), before any
  handler; managed keys are refused on a scope miss only when
  `ALLSOURCE_KEY_AUTHORITY_MODE=enforce` (`auth.go:488`). The bearer middleware
  is global (`main.go:580`) with a skip list (`auth.go:432`), and the egress
  guard treats every `/api/v1/` path as billable unless listed
  (`egress_guard.go:399`). Core's own `/api/v1/events` route accepts appends
  from any app on the internal network (`apps/core/src/infrastructure/security/middleware.rs:30`).
- **The first consumer signs in its own process today.** Longhand's control
  plane builds `SkillSigner` from an Ed25519 seed in its environment
  (`longhand/control-plane/api/src/infrastructure/skill_signing.rs:89`) and
  signs canonical manifest bytes directly, not a digest (`:124`). Canonical
  form: `serde_json` value, object keys sorted recursively, no whitespace
  (`canonical_json`, `:168`). The wire `key_id` is the lowercase hex of the first
  8 bytes of SHA-256 over the 32-byte public key (`derive_key_id`, `:193`).
  Desktops verify against the key `/skills/pubkey` serves. The signer has eight
  call sites (section 6). Longhand's MCP `publish_skill` refuses
  `workspace:longhand` outright, so an agent cannot ship a first-party skill.
  Longhand reaches AllSource with a registered ES256 client key through the Rust
  SDK `allsource` 0.31 (`longhand/control-plane/Cargo.toml:89`).

## Design

### Terms

- **Signing key:** an Ed25519 key in Core's KMS, owned by one tenant, addressed by
  `alias` within that tenant. Has a `key_id` (Core's id) and a `public_key`.
- **Payload:** the exact bytes to sign. The consumer produces them; Core never
  parses or canonicalises them.
- **Digest:** lowercase hex SHA-256 of the payload, 64 characters.
- **Signature request:** one attempt to obtain one signature over one digest with
  one key. States: `pending`, `issued`, `rejected`, `cancelled`, `expired`. The
  last four are terminal.
- **Principal:** a registered client key as Core sees it: `client_id` plus the
  RFC 7638 thumbprint of the JWK the gateway verified the assertion with.
- **Grant:** a Core record giving one principal one role, `request`, `approve` or
  `read`. **Request key / approve key:** a client key whose principal holds the
  `request` / `approve` grant.
- **Caller token:** the gateway-signed proof of who made a signing call.
- **Signing-admin token:** the owner's offline-signed authorisation for a key or
  grant change.

### 1. KMS

`KmsClient` gains three operations and two changed ones. What must be true:

- `sign(tenant_id, key_id, payload) -> 64-byte signature`: pure Ed25519
  (RFC 8032) over the payload bytes, no prehash. Refused for a key that is not
  `Ed25519`, not `Active`, or not owned by `tenant_id`.
- `public_key(tenant_id, key_id) -> 32 bytes`.
- `import_key(tenant_id, alias, purpose, seed)`: stores a supplied 32-byte
  Ed25519 seed. The public key follows from the seed, so an imported key produces
  signatures byte-identical to the consumer's current ones.
- `create_key` takes `tenant_id`, accepts `Ed25519` and generates the seed from
  the OS RNG. `purpose` is `KeyPurpose::Custom(<label>)`.
- `encrypt`, `decrypt`, `rotate_key` and `generate_data_key` refuse an Ed25519
  key with `ValidationError`. AES keys keep their current in-memory behaviour;
  nothing uses them.

`KeyMetadata` gains `tenant_id` and `origin: created | imported`. `KeyStatus`
gains `Disabled`; disable sets `Disabled`, enable sets `Active`. Keys are never
destroyed, so an alias is unique per tenant forever.

**Construction.** The DI container builds a `SigningService` (KMS plus request
lifecycle) when `system_store()` is `Some` and the master key, the caller public
key and the signing-admin public keys are all loaded. Otherwise the signing
routes are mounted and answer `503`: `signing_unconfigured` when either public
key is missing, else `kms_unavailable`. The log says which, once.

**Durability.** Every key change is an event in a new system domain,
`SystemDomain::Kms` (entity `_system:kms:<key_id>`; the tenant is in the
payload), named as a const module beside `search_events` in `system_stream.rs`.
The `SigningService` appends them; the KMS trait stays storage-free.

| Event type | Payload |
|---|---|
| `_system.kms.key_created` | `key_id, tenant_id, alias, algorithm, purpose, origin, public_key, wrapped_seed, nonce, created_by, admin_jti, created_at` |
| `_system.kms.key_imported` | same fields as `created` |
| `_system.kms.key_disabled` | `key_id, by, admin_jti, at` |
| `_system.kms.key_enabled` | `key_id, by, admin_jti, at` |

`wrapped_seed` is the seed sealed with AES-256-GCM under the **master key**, read
from Core's environment (`ALLSOURCE_KMS_MASTER_KEY`, 32 bytes, base64, a Fly
secret), with `tenant_id` and `key_id` as associated data so a wrapped seed cannot
be replayed under another key record. On boot the KMS folds the stream and
unwraps seeds lazily on first use; after unwrapping it derives the public key
and refuses the key (`kms_unavailable`, logged) if it differs from the stored
one. Master-key rotation is out of scope; it needs
its own decision and a rewrap event.

**Where keys live.** Keys, grants and requests live in the system store of the
tenant's home Core, the leader. They are not replicated: a promoted follower has
none of them until system-WAL shipping exists. `/api/v1/signing` joins
`WRITE_PATHS`, so a follower answers signing writes with `409 read_only`. Every
Core app that is the home of a tenant with signing keys holds
`ALLSOURCE_KMS_MASTER_KEY`.

**Recoverability.** Losing the leader's system store or the master key loses the
key. Two prerequisites gate any consumer deleting its own copy of a seed: the
master key has an offline copy in the owner's password manager, held by the
owner and nowhere else outside Fly, and a restore drill passes and is recorded in
the master-key runbook (`docs/runbooks/`): restore the system store from
the volume snapshot onto a fresh Core with the backed-up master key, and sign
with the restored key. Plan confirms the system store is inside the volume
snapshot Core already takes.

### 2. Grants

A new system domain, `SystemDomain::SigningGrant`, named `signing_grant`
(entity `_system:signing_grant:<grant_id>`, where `grant_id` is the first 32 hex
characters of SHA-256 over `<tenant>\n<client_id>\n<thumbprint>`, so the entity
id stays inside the 128-character limit; the three values are in the payload):

| Event type | Payload |
|---|---|
| `_system.signing_grant.added` | `tenant_id, client_id, thumbprint, role, by, admin_jti, at` |
| `_system.signing_grant.revoked` | `tenant_id, client_id, thumbprint, role, by, admin_jti, at` |

- Grants are written only through the admin routes (section 4) under a
  signing-admin token. ADR-022's ledger gains no signing scope, and nothing in
  `clientkey:<tenant>` affects signing: a registration injected there under
  `JWT_SECRET` authenticates at the gateway but holds no grant in Core.
- **Separation per `client_id`:** Core refuses a grant that would leave one
  `client_id` holding both `request` and `approve` across its thumbprints.
- A grant names a thumbprint, so rotating a client key (ADR-022 successor) needs
  a new grant for the new key. Cancel matches by `client_id` (section 3), so a
  rotated request key still cancels its predecessor's requests.

### 3. Signature requests

A new system domain, `SystemDomain::Signature`, named `signature`, holds the
lifecycle (entity `_system:signature:<request_id>`; the tenant is in the
payload). `request_id` is a UUIDv4 minted by Core. Domain names are chosen so
none is a string prefix of another: the store matches a domain by prefix
(`system_store.rs:84`).

| Event type | Payload |
|---|---|
| `_system.signature.requested` | `request_id, tenant_id, key_alias, key_id, purpose, subject, payload_digest, payload_size, client_request_id, requester {client_id, thumbprint}, on_behalf_of {subject, kind: agent \| human}, expires_at, requested_at` |
| `_system.signature.issued` | `request_id, payload_digest, key_id, signature, public_key, approver {client_id, thumbprint, subject, display, session_kind}, approved_at` |
| `_system.signature.rejected` | `request_id, payload_digest, approver {...}, reason, rejected_at` |
| `_system.signature.cancelled` | `request_id, requester {...}, cancelled_at` |
| `_system.signature.expired` | `request_id, expired_at` |

- `requester` and the approver's `client_id` and `thumbprint` come from the caller
  token, never from the request body.
- `on_behalf_of`, `approver.subject`, `approver.display` and
  `approver.session_kind` are asserted by the consumer and recorded as asserted.
- `purpose` and `subject` are consumer labels, 1 to 128 characters of printable
  ASCII, shown to the approver and recorded; Core does not interpret them.
- Other bounds: `on_behalf_of.subject` and `approver.subject` 1 to 128
  printable ASCII; `on_behalf_of.kind` is `agent` or `human`;
  `approver.display` 1 to 256 UTF-8 characters; `approver.session_kind` must be
  `human`; `reason` 1 to 1,024 UTF-8 characters.
- `payload`, `seed`, `signature` and `public_key` are standard base64 with
  padding (RFC 4648 §4).

**Approval and issuance are one event.** The system store cannot append two
events atomically, so Core appends `_system.signature.issued` only after the
signature exists. If signing fails nothing is appended and the approve call
fails; the approver retries.

**Invariants** (each one a test):

1. No `issued` unless the request was `pending` and unexpired, the approve call's
   digest equals the requested digest, the supplied payload's length equals
   `payload_size`, and its SHA-256 equals the digest.
2. At most one terminal event per request. Every state change for a request runs
   under a per-request lock held across the fold check and the append. Approve
   re-reads the key's status and the approver's grant inside that lock; a
   disable or revoke that lands after the signature is appended does not undo
   the issue.
3. Filing, key create, import, disable and enable, and grant changes run under a
   per-tenant lock held across the fold check (pending count,
   `client_request_id`, alias, key status, grant separation, signing-admin `jti`)
   and the append, so one admin token cannot apply twice.
4. Every route checks Core's own grants for the caller token's principal: file
   and cancel need `request`; approve and reject need `approve`; reads need any
   role. Approve and reject also need `approver.session_kind = "human"`.
5. A request past `expires_at` is `expired` for every reader, whether or not
   `_system.signature.expired` was appended yet.
6. A key used by a request belongs to the request's tenant.
7. A client assertion is used for at most one signing write. The caller token
   carries the assertion's `jti`; Core keeps the `jti`s of the last 120 seconds
   per tenant on the leader and refuses a repeat with `403 assertion_replayed`.

**Expiry.** `expires_at` defaults to 72 hours after filing; the requester may set
`expires_in_seconds` from 60 to 604,800 (7 days). A task in Core checks on each
tick that it is the leader, and appends `_system.signature.expired` for every
overdue pending request once at boot and then every
`ALLSOURCE_SIGNING_SWEEP_SECS` (default 60). The `SigningService` reads time
from an injected clock, so tests move expiry without waiting.

**Idempotent filing.** A `client_request_id` (1 to 256 printable ASCII) that
matches a **pending** request of the same tenant with the same digest, alias,
purpose, subject and `payload_size` returns that request with `200`. A pending
match differing in any of those is `409 client_request_id_reused`. Once the
earlier request is terminal (`issued`, `rejected`, `cancelled` or `expired`),
filing the same id creates a new request with a new `request_id` (`201`).

**Cancel** is allowed to any principal with the `request` grant and the same
`client_id` as the requester.

**Bounds.** At most 100 pending requests per tenant. At most 60 signing writes
(file, approve, reject, cancel) per client key (tenant and `client_id`) per
minute on each gateway machine, so a requester in a loop cannot throttle the
approver; the effective ceiling is that times the gateway's machine count. `payload_size`
is 1 byte to 4 MiB at filing, and the approve payload at most 4 MiB decoded.
Core never stores the payload: the approver resends it, and only its digest is
recorded.

**Retention.** `Kms`, `SigningGrant` and `Signature` are verbatim domains: every
event stays resident and in each checkpoint, and the full history of every
request is kept. A request is at most two events (filing and terminal), about
1 KiB together. Growth is bounded by the write ceiling (86,400 writes per tenant
per day per gateway machine, plus one sweeper event per expired request) and in
practice by the consumer's publish rate. A
per-tenant resident-event gauge over these domains alerts at 100,000; reaching it
needs a retention decision of its own.

**Not a read model.** The lifecycle fold is system metadata kept by Core, like
the auth repository's users and keys, not a per-tenant projection over tenant
events, so the per-tenant projection rule of `CLAUDE.md` does not apply.

### 4. Routes and admission

**Request routes**, under `/api/v1/signing/`, called with a registered client
key and carrying a caller token:

| Method and path | Body / result | Body limit |
|---|---|---|
| `POST /requests` | `{key_alias, payload_digest, payload_size, purpose, subject, on_behalf_of, expires_in_seconds?, client_request_id?}` → `201 {request}`, or `200` on an idempotent hit | 16 KiB |
| `GET /requests/{id}` | → `{request}` | — |
| `GET /requests?state=&purpose=&limit=&after=` | → `{requests: [...], next}`, oldest `requested_at` first; `after` is the opaque `next` of the previous page; `limit` 1 to 100, default 50 | — |
| `POST /requests/{id}/approve` | `{payload_digest, payload, approver {subject, display, session_kind}}` → `200 {request}` with the signature | 6 MiB |
| `POST /requests/{id}/reject` | `{payload_digest, reason, approver {...}}` → `200 {request}` | 16 KiB |
| `POST /requests/{id}/cancel` | → `200 {request}` | 1 KiB |
| `GET /keys` | → `{keys: [<key>...]}` | — |
| `GET /keys/{alias}` | → `<key>` = `{key_id, alias, algorithm, status, origin, public_key, created_by, created_at}` | — |

`{request}` is `{request_id, state, key_alias, key_id, purpose, subject,
payload_digest, payload_size, client_request_id, requester {client_id,
thumbprint}, on_behalf_of, expires_at, requested_at, decided_at?, approver?,
reason?, signature?, public_key?, history: [{type, at, by}]}`, where `state` is
one of the five states, `decided_at` is the terminal event's time and `history`
lists the request's events oldest first, `by` being a principal, an admin `sub`
or `sweeper`.

**Admin routes**, under `/api/v1/signing/admin/`, called only by
`tooling/signing-admin` with a signing-admin token and no bearer credential:

| Method and path | Body | Body limit |
|---|---|---|
| `POST /keys` | `{alias, purpose}` → `201 <key>` | 4 KiB |
| `POST /keys/import` | `{alias, purpose, seed}` → `201 <key>`; body never logged | 4 KiB |
| `POST /keys/{alias}/disable`, `/enable` | → `200 <key>` | 1 KiB |
| `GET /grants` | → `{grants: [...]}` | — |
| `POST /grants` | `{client_id, thumbprint, role}` → `201` | 4 KiB |
| `POST /grants/revoke` | `{client_id, thumbprint, role}` → `200` | 4 KiB |

Both layers enforce the body limits: the gateway with its per-route
`MaxBodySize`, Core with an explicit body-limit layer per route (Core's default
is smaller than the approve limit) and a rejection mapper that turns the
limit's plain-text refusal into `413 payload_too_large` JSON.

**Gateway admission, request routes.** `authenticateAssertion` stores the
verified registration record and the RFC 7638 thumbprint of its JWK
(`ecJWK.thumbprint`) in the request context, only after the ES256 assertion
verifies. That context value is the only proof of a client key the signing
handler accepts; a `credential_kind` claim in an HS256 token proves nothing.
`managedScope` returns a dedicated `signingRouteScope` for every path under
`/api/v1/signing/` except `admin/`, which `assertedKeyAllows` admits whatever the
key's ADR-022 scopes, and which the managed-key path refuses in every
`ALLSOURCE_KEY_AUTHORITY_MODE`. Credentials the middleware does not scope-check
(`ask_` keys, dashboard, operator and service JWTs, managed keys in `off` mode)
reach the signing handler, which refuses anything without the context value
with `403 signing_credential_refused`. The gateway does not judge roles; Core
does, from its grants. `billableEgressPath` (`egress_guard.go:399`) returns false
for `/api/v1/signing/`, as it does for client-key routes.

**Gateway admission, admin routes.** `/api/v1/signing/admin/` joins the bearer
middleware's skip list (`auth.go:432`). Its handler verifies the signing-admin
token (signature, `aud`, `exp`, method, path, body digest) and forwards with a
delegation for the token's tenant, role `admin`, user `signing-admin:<sub>`.
Core verifies the token again; the delegation alone admits nothing.

**Home routing.** Every signing call, reads included, goes to the tenant's home
Core through `coreForTenant` and `forwardRequestChecked`
(`delegation.go:226`). With no regional map configured, the default Core is the
home. With a regional map configured, a tenant placed in the default region goes
to the default Core, and a tenant whose region lookup fails (the resolver
returns `""`, `main.go:452`) gets `503 home_core_unknown` instead of the default
Core.

**Caller token.** For every admitted request-route call, the gateway signs a
compact JWS (`EdDSA`) with `ALLSOURCE_SIGNING_CALLER_KEY`, held only by
`allsource-control-plane`; Core holds the public key as
`ALLSOURCE_SIGNING_CALLER_PUBKEY`. Header `X-Allsource-Signing-Caller`. Claims:
`aud = core-signing`, `tenant_id`, `route = "<METHOD> <path template>"` (for
example `POST /api/v1/signing/requests/{id}/approve`), `client_id`,
`thumbprint` (from the request context, never the asserted `kid`),
`assertion_jti`, `body_sha256` (of the forwarded body), `iat`, `exp = iat + 60`,
and for approve, reject and cancel `request_id`, and for approve and reject
`payload_digest`. Core verifies signature, `aud`, expiry with 30 seconds of
skew, tenant, route, body digest, and the request and digest against the call,
refuses a replayed `assertion_jti`, then checks the principal's grant.

**Signing-admin token.** A compact JWS (`EdDSA`) signed by an offline Ed25519
key the owner holds on a workstation, produced by `tooling/signing-admin`, a Rust
CLI in its own workspace, excluded from the root workspace like `apps/chronis`.
The CLI builds the request, mints the token and sends both. Header
`X-Allsource-Signing-Admin`. Claims: `sub` (the admin's name), `aud =
allsource-signing-admin`, `tenant_id`, `method`, `path` (the concrete path,
alias included), `body_sha256`, `jti`, `iat`, `exp <= iat + 300`; the JWS
header's `kid` names the admin key. Gateway and Core hold
`ALLSOURCE_SIGNING_ADMIN_PUBKEYS` as comma-separated `<kid>=<base64 public
key>` pairs and pick the key by `kid`.

**Key formats.** `ALLSOURCE_SIGNING_CALLER_KEY` is a base64 32-byte Ed25519 seed;
`ALLSOURCE_SIGNING_CALLER_PUBKEY` and each admin public key are base64 32-byte
Ed25519 public keys; `ALLSOURCE_KMS_MASTER_KEY` is base64 32 bytes. A malformed
value counts as missing. Core records
`jti` in the event and refuses a `jti` it has already recorded for the tenant.

**AllSource's own surfaces never approve.** `apps/mcp-server-elixir` gets file,
get, list and cancel tools, usable only when its operator configures a request
key. There is no approve or reject tool. AllSource's dashboard has no approval
page; a future one needs a step-up (re-authentication or a passkey assertion
over the digest) and its own decision.

**The human is asserted by the consumer.** Core authenticates the consumer's
approve key through the gateway; it cannot see the consumer's user session.
What AllSource guarantees: no signature without an approval by a principal
holding the `approve` grant, whose `client_id` holds no `request` grant, proven
by the gateway, bound to this request and digest, recorded with the asserted
human. Keeping the approve key on code paths reached only from an authenticated
human session is the consumer's obligation. The requester's own human may
approve; Core does not compare `on_behalf_of` with `approver`.

**Errors** are `{"error": "<code>", "message": "..."}`:

| Status | Code | Layer | When |
|---|---|---|---|
| 400 | `invalid_digest` | Core | digest not 64 lowercase hex |
| 400 | `invalid_payload` | Core | payload not base64 |
| 400 | `invalid_payload_size` | Core | `payload_size` outside 1 byte to 4 MiB |
| 400 | `invalid_seed` | Core | seed not base64 of 32 bytes |
| 400 | `invalid_label` | Core | `purpose`, `subject`, `reason`, `client_request_id`, `on_behalf_of`, approver fields or `role` out of bounds or missing |
| 400 | `invalid_expiry` | Core | `expires_in_seconds` outside 60 to 604,800 |
| 403 | `signing_credential_refused` | gateway | request route called with anything but a verified client assertion |
| 403 | `caller_token_required` | Core | caller token missing, invalid, expired, or for another route, tenant, request or digest |
| 403 | `signing_role_required` | Core | the principal lacks the route's grant |
| 403 | `approver_not_human` | Core | `approver.session_kind` is not `human` |
| 403 | `not_requester` | Core | cancel by another `client_id` |
| 403 | `assertion_replayed` | Core | the client assertion's `jti` was already used for a signing write |
| 403 | `signing_admin_required` | gateway, Core | admin route without a valid signing-admin token, or a replayed `jti` |
| 404 | `request_not_found`, `key_not_found` | Core | unknown, or owned by another tenant |
| 409 | `digest_mismatch` | Core | approve/reject digest ≠ requested digest, or payload length or hash ≠ request |
| 409 | `request_not_pending` | Core | already terminal |
| 409 | `client_request_id_reused` | Core | see Idempotent filing |
| 409 | `alias_taken` | Core | create or import with an existing alias |
| 409 | `grant_conflict` | Core | grant would give one `client_id` both `request` and `approve` |
| 409 | `key_disabled` | Core | key not `Active` at filing or approval |
| 409 | `read_only` | Core | signing write on a follower |
| 410 | `request_expired` | Core | past `expires_at` |
| 413 | `payload_too_large` | gateway, Core | body over the route limit or payload over 4 MiB |
| 429 | `signing_pending_limit` | Core | 100 pending requests |
| 429 | `signing_rate_limited` | gateway | over 60 writes per client key per minute, with `Retry-After` |
| 503 | `signing_unconfigured` | gateway, Core | caller key (gateway), or caller or signing-admin public keys (gateway or Core) missing; checked first |
| 503 | `kms_unavailable` | Core | no master key or no system store |
| 503 | `home_core_unknown` | gateway | regional map configured and the tenant's region lookup failed |

### 5. SDKs and fixtures

- The four SDKs gain signing methods: file, get, list, approve, reject, cancel,
  get key, list keys. Admin routes are reached only through
  `tooling/signing-admin`.
- Fixtures join `sdks/contract/fixtures/`, one file per call as
  `sdks/contract/README.md` requires: `signing_file.json`,
  `signing_file_idempotent.json`, `signing_get_issued.json`,
  `signing_list.json`, `signing_approve.json`, `signing_reject.json`,
  `signing_cancel.json`, `signing_key_get.json`, `signing_keys_list.json`, and
  one per error an SDK branches on: `signing_digest_mismatch.json`,
  `signing_request_not_pending.json`, `signing_request_expired.json`,
  `signing_pending_limit.json`, and `signing_rate_limited.json` with the
  `exchanges` form and the recorded `Retry-After` wait.
- SDKs never retry approve, reject or cancel, on any status: a
  `signing_rate_limited` there surfaces as a typed error carrying `retry_after`.
  Filing honours `Retry-After` once on `signing_rate_limited`, which
  `signing_rate_limited.json` exercises. `sdks/contract/README.md` gains a
  Signing section listing these rules.

### 6. Contract with the first consumer (Longhand)

This section is normative for both repos.

1. **Payload** = the UTF-8 bytes of Longhand's `canonical_json(value)`
   (`skill_signing.rs:168`) for the exact manifest being signed: a
   `SkillManifest` for skills, the workflow-template manifest for templates
   (`sign_canonical`, `:122`). These are the bytes signed today.
2. **Digest** = lowercase hex SHA-256 of those bytes. Longhand stores the
   **canonical bytes** with the `request_id` and resends exactly those at
   approval, so a later serializer change cannot turn a pending request into a
   `digest_mismatch`.
3. **Keys.** Longhand registers two client keys (ADR-022, no signing scopes) in
   its AllSource tenant, each with its own `client_id`. The owner grants one
   `request` and the other `approve` with `tooling/signing-admin`, naming each
   key's JWK thumbprint.
4. **Filing:** `purpose` is one of `longhand.skill.publish`,
   `longhand.workflow_template.publish`, `longhand.provisioned_workflow.publish`
   (with `key_alias = "longhand-skills"`) or `longhand.seed.sign` (with
   `key_alias = "longhand-seeds"`); Core treats purposes as labels; `subject = "<slug>@<version>"`; `on_behalf_of = {subject: <Longhand
   user id>, kind: "agent" | "human"}`; `client_request_id =
   "<purpose>:<subject>:<digest>"`, so a skill and a template sharing
   `<slug>@<version>` never collide.
5. **Approval:** a Longhand team admin approves on Longhand's admin page from a
   human session. Longhand calls approve with the approve key, resending the
   stored canonical bytes and `approver = {subject: <admin user id>, display:
   <email>, session_kind: "human"}`.
6. **Issued:** the approve response carries `signature` and `public_key`.
   Longhand writes `{key_id: hex(SHA-256(public_key)[0..8]), signature_base64:
   signature}` (its `derive_key_id`) and publishes the version. Desktops verify
   with no change.
7. **Every signer call site moves or is named.** The seed signs at eight sites
   today (paths under `longhand/control-plane/`); each must use the request flow
   or be listed as an exception in Longhand's ADR:
   - skill version publish (`interfaces/src/interfaces/http/skills/versions.rs:359`);
   - skill history restore (`.../http/skills/history.rs:432`);
   - skill import publish (`.../http/skills/import/publish.rs:113`);
   - skill-improvement promotion (`.../http/skill_improvement/experiment_decisions.rs:300`);
   - workflow-template version publish (`.../http/workflow_templates/versions.rs:228`);
   - provisioned-workflow version publish (`.../http/provisioned_workflows/versions.rs:287`);
   - boot-time catalog seed (`api/src/application/migrations/seed_skill_catalog.rs:264`);
   - boot-time workflow-template seed (`api/src/application/migrations/seed_workflow_templates.rs:167`).

   MCP `publish_skill` for `workspace:longhand` refuses today and becomes a new
   filing site. The two boot-time seeds never file at boot and never sign: they
   ship stored AllSource signatures. A Longhand CLI files one
   `longhand.seed.sign` request per seed entry, in batches that stay under the
   pending cap (about 165 entries against 100 pending), a human approves each
   batch on the admin page, and the CLI commits the returned signatures beside
   the seed content. A changed seed entry is re-filed the same way. A committed
   signature set verifies only under the `longhand-seeds` key that produced it,
   so every Longhand environment that ships one set uses the same seed key;
   Longhand's ADR names which environments share it.
8. **Key continuity:** Longhand uses two signing keys: `longhand-skills` for
   publishes and `longhand-seeds` for seed entries. Each is imported once from
   its current Longhand seed through `tooling/signing-admin`; where Longhand
   uses one seed for both (production may), both aliases are imports of the same
   seed, which Core allows because aliases, not seeds, are unique. Today
   Longhand has one seed, `/skills/pubkey` serves one key and desktops pin one
   key, so with one seed for both aliases desktops need no change. A
   `longhand-seeds` key different from `longhand-skills` needs desktops that pin
   both, a Longhand desktop change owned by Longhand's ADR. Desktops pin the
   `key_id` and public key Longhand serves (`derive_key_id`), never Core's
   `key_id`. Longhand keeps serving its public
   keys from its own non-secret copies and compares each with `GET
   /api/v1/signing/keys/<alias>`, so an AllSource outage never hides a key from
   desktops; a mismatch is an alert, not a fallback. The seeds are removed from
   Longhand's environment and every secret store that held them only when all
   three hold: a Core-issued signature
   verified on a shipped desktop build, no `SkillSigner` caller is left in
   Longhand, and the restore drill of section 1 passed.
9. **Reject, cancel, expiry:** Longhand reads the state from `GET
   /requests/{id}`; a rejected, cancelled or expired request publishes nothing.

### 7. Rollout

1. Core: KMS sign, import and durability; grants; request lifecycle and
   sweeper; caller-token and signing-admin verification; `WRITE_PATHS`; body
   limits. Without its configuration, signing answers `503`.
2. Gateway: `signingRouteScope` admission in every key-authority mode, caller
   tokens, admin-route mount and token check, home routing, rate limit, body
   limits.
3. `tooling/signing-admin`: the offline key and the CLI.
4. SDKs and fixtures, then the AllSource MCP tools.
5. Set `ALLSOURCE_KMS_MASTER_KEY` and back it up; set the caller key pair and
   the signing-admin public keys; import Longhand's two keys; grant Longhand's
   request and approve keys; run the restore drill.
6. Longhand moves its signer call sites to the request flow (its own ADR),
   verifies a desktop install, then drops its seed.

## Alternatives

- **Keep the key in the consumer and gate only the approval in AllSource.** The
  consumer process would still sign without asking anyone. Rejected by the owner
  (2026-12-16). Moving the key to Core removes silent signing from the consumer;
  an approve key in the consumer still leaves one path, narrower and audited
  (see Consequences).
- **Signing scopes on ADR-022 registrations.** The registration ledger is a
  tenant entity that any `JWT_SECRET` holder can append to through Core, so a
  scope recorded there can be forged. Rejected for grants in Core's system store,
  bound to a thumbprint and written only under a signing-admin token.
- **Approve or provision from an AllSource dashboard or operator session.** Both
  are HS256 JWTs any holder of `JWT_SECRET` can mint, and the gateway cannot tell
  a dashboard session from a long-lived service JWT. Rejected until a dashboard
  page with a step-up exists.
- **Carry the approve decision in the HS256 delegation JWT.** That secret is
  shared with the Query Service and the web app. Rejected for a gateway-only
  asymmetric key.
- **Sign the digest instead of the payload.** Ed25519 over a digest, or
  Ed25519ph, produces a different signature from Ed25519 over the bytes, and
  every desktop verifies over the bytes. Rejected.
- **Store the payload in the request.** Puts up to megabytes of consumer content
  into the system store per request. The resend costs one body and keeps the
  digest binding exact. Rejected.
- **Separate `approved` and `issued` events.** The system store cannot append
  two events atomically; a crash between them leaves an approval with no
  signature and a recovery path to build. Rejected for one event.
- **Verify the human in AllSource** (the approver's passkey registered in
  AllSource, asserting over the digest). Removes trust in the consumer's session
  handling, at the cost of AllSource holding consumer users' credentials and an
  enrolment flow. Not now; the caller token and event shape leave room for an
  `attestation` field.
- **An external KMS (cloud HSM).** Stronger custody, but a new vendor and network
  dependency on the signing path. `KmsProvider` stays the seam; `Local` is the
  only provider.
- **Generate a fresh key in Core.** Every installed desktop would refuse new
  first-party content until it trusted a new pinned key. Import keeps them
  working.

## Security and privacy

- **Stored:** wrapped seeds, public keys, grants (client ids and thumbprints),
  digests, consumer labels (`purpose`, `subject`), requester and approver
  principals, and the asserted approver display (an email for Longhand).
  Payloads are never stored or logged.
- **Secret handling:** a seed is unwrapped only in Core memory and never
  returned, logged or included in `Debug` output. An imported seed travels once,
  over TLS, from `tooling/signing-admin`; the import body is excluded from
  request logging. The master key is a Fly secret of each Core that is home to a
  signing tenant; its only copy outside Fly is offline in the owner's password
  manager. Wrapped seeds never leave the home
  Core's system store and its volume snapshots.
- **Trust set:** to obtain a signature an attacker needs one of: Core's master
  key and the home Core's system store; the gateway's caller key together with a
  route to Core; the offline signing-admin key (to grant keys it controls); or a
  consumer's approve key plus a pending request filed by that consumer's request
  key. `JWT_SECRET`, a forged ADR-022 registration, a dashboard session, an
  operator JWT, a JWKS host and a request key alone yield nothing signed.
- **Cross-tenant:** keys, grants and requests are read through the caller's
  tenant only; another tenant's ids answer `404`.
- **Residual:** an assertion intercepted before its first use can be spent once
  within its 90-second life; TLS and single use bound it. Core's unauthenticated
  internal routes (`/api/v1/events` appends, `/internal/*` replication controls)
  can disrupt the home Core but cannot produce a signature, a grant or a key;
  closing them is outside this ADR.
- **Audit:** every request, decision, grant and key change is a system event with
  the principal or admin that made it, kept in full. `GET /requests/{id}` returns
  the request's events and `GET /keys/{alias}` the key's origin and creator.

## Consequences

- An agent can propose a first-party artifact and a human finishes it from the
  consumer's admin page; the signing key leaves every consumer process.
- Any tenant gets the same primitive for its own signed artifacts, once the owner
  grants its keys.
- AllSource narrows the consumer-side threat, it does not remove it: an
  agent-reachable bug in a consumer process that also holds the approve key can
  approve that consumer's pending requests, each recorded with the principal. A
  consumer that wants that path closed runs the approve key in a deployment with
  no agent or MCP ingress.
- The guarantee about the human is as strong as the consumer's handling of its
  approve key; AllSource records but cannot prove that a human clicked.
- Provisioning keys and grants is an owner action with an offline key, never
  self-serve. Losing the offline key means no key or grant changes until a new
  admin public key is deployed. Rotating a client key needs a new grant.
- Core gains its first durable secret material and new configuration (master
  key, caller public key, signing-admin public keys); the gateway gains one
  secret. Losing the master key or the home Core's system store loses every
  signing key of that Core; backup and the restore drill are prerequisites, not
  options.
- Signing is unavailable while a tenant's home Core is down or after failover to
  a follower, until system-WAL shipping exists.
- Signing history grows without compaction; the gauge marks when a retention
  decision is due.
- Ed25519 key rotation, master-key rotation, multi-approver quorums and a
  dashboard approval page are not covered and need their own decisions.
- `ed25519-dalek` (or an equivalent) becomes a Core dependency, and the gateway
  gains an Ed25519 signer.
