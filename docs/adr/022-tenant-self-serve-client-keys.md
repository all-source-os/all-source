# ADR-022: Tenant Self-Serve for Registered Client Keys

**Status:** Proposed
**Date:** 2026-12-11
**Issue:** [#468](https://github.com/all-source-os/all-source/issues/468) · **Builds on:** [decision record of 2026-11-07](../decisions/2026-11-07-tenant-clients-registered-es256-keys.md) · **Guide:** [`docs/guides/REGISTERED_CLIENT_KEYS.md`](../guides/REGISTERED_CLIENT_KEYS.md) · **Runbook:** [`docs/runbooks/CLIENT_KEY_ROTATION.md`](../runbooks/CLIENT_KEY_ROTATION.md)

## Decision

A tenant manages its own `clientkey:<tenant>` registrations. Four writers can
append `clientkey.registered` and `clientkey.revoked` events, and all four run
the same server-side key checks the operator route runs today:

1. **The tenant owner** (the tenant's team administrator, signed in to the
   dashboard) registers, lists and revokes keys through
   `/api/v1/tenants/:id/client-keys[/:kid]` and a dashboard page.
2. **An active registered key** registers one successor with the same
   `client_id` and a subset of its scopes, proving possession of both keys in a
   single-use, purpose-bound proof, and may revoke itself the same way. An owner
   or operator revocation can cascade to every successor a key registered,
   through revoked links.
3. **A tenant JWKS URL**, configured by the owner or an operator, is fetched on a schedule and
   on demand. Each new valid key becomes an ordinary `clientkey.registered`
   event. Verification still reads only `clientkey:<tenant>`; the fetch is never
   on the request path. A key that disappears from the JWKS is revoked only when
   the owner opted in.
4. **The operator** keeps the admin routes as the override, can create a
   tenant with no owner account (`POST /api/v1/admin/tenants`) and set its JWKS
   source, and gains an owner
   invitation for a tenant that has no team administrator, accepted through the
   existing verified-email join flow. That is how a tenant onboarded with a
   placeholder email gets a real owner.

Every self-serve writer respects a per-tenant history budget, so no writer can
fill the stream past the 1,000 events the gateway reads. Registration records
stay readable by every gateway build already deployed: new fields are additive,
there is no new event type on `clientkey:<tenant>`, and the JWKS source lives in
Core config, not on that stream.

## Context

The gateway is `apps/control-plane` (Go). Registered ES256 keys exist since the
2026-11-07 decision:

- **Stream.** `clientkey:<tenant>` holds `clientkey.registered` (a
  `clientKeyRecord`: `kid, client_id, tenant_id, alg, jwk, role, scopes,
  active, created_at, created_by`) and `clientkey.revoked` (`kid, revoked_at,
  revoked_by`). `foldClientKeys` (`apps/control-plane/asserted_keys.go:224`)
  rejects the whole history on an unknown event type, a version gap or a
  timestamp regression; an invalid registration disables only its own kid; a
  revocation is permanent. Payloads decode without `DisallowUnknownFields`, so
  unknown fields are ignored (`asserted_keys.go:243`, `:262`).
- **Read cap.** `clientKeyStates` reads with `limit=1001` and treats more than
  1,000 events as an incomplete authority (`asserted_keys.go:305`, `:351`).
  Past that every asserted key of the tenant stops verifying and every writer,
  which folds first, stops writing.
- **Verification.** `authenticateAssertion` (`asserted_keys.go:678`) reads the
  stream through a 30 s per-machine cache (5 minutes of last-good keys while Core
  is unavailable, `asserted_keys.go:48-50`), verifies the ES256 assertion, and
  grants the registration's scopes through `assertedKeyAllows` →
  `managedKeyAllows` (`managed_keys.go:425`). A path with no entry in
  `managedScope` (`managed_keys.go:325`) is refused to every key credential.
  `jti` must be non-empty and is logged, never checked for reuse; the audience
  is one string for every route (`asserted_keys.go:601-627`).
- **Writes.** Only `registerClientKeyHandler` and `revokeClientKeyHandler`
  (`client_keys_admin.go`) write the stream, behind `AdminAuthMiddleware` and
  `clientKeyOperator` (platform `admin` role). They read the states, then append
  with no `expected_version`; a revoke of an already-revoked kid answers
  `already_revoked` and writes nothing (`client_keys_admin.go:186`). Core's
  ingest takes `expected_version`; an absent entity has version 0, and a
  mismatch answers `409 {"error":"version_conflict","expected_version",
  "current_version"}` (`apps/core/src/store.rs:894-908`,
  `apps/core/src/error.rs:177`). Each event is checked separately.
- **Policy layer.** The global `PolicyMiddleware` (`main.go:591`) classifies
  any path containing `/tenants` as resource `tenant` and any POST as `create`
  (`policy.go:487-511`); default policy `require-admin-tenant-create` denies
  `role != admin` (`policy.go:89-110`).
- **Public ingest** refuses `clientkey:` entities and `clientkey.` event types
  (`containsKeyLifecycle`, `managed_keys.go:434`), on the gateway and the Query
  Service.
- **Who owns a tenant.** There is no owner field on a tenant. The dashboard's
  notion of ownership is the team record `team:<tenant>:members` in Core config
  (`team_membership.go`): members with role `admin` or `member`, written with
  revision CAS. A self-serve signup gets one admin member at creation
  (`initializeWorkspaceOwner`, `oauth_workspace.go:118`). A team admin is a
  `developer` platform role, never a platform `admin`. `readTeamSnapshot`
  answers `errTeamUnavailable` for a missing record as for an outage
  (`team_membership.go:76-78`).
- **Joining a team.** `acceptTeamInvitation` (`team_invitation.go:122`) admits a
  verified email matching an invitation, adds the member (an existing member
  keeps their role), consumes the receipt, and writes
  `customer_agent_v1.member_workspace.<digest>` so the user's later logins land
  on that tenant (`selectMemberWorkspace`; both login paths read it first,
  `oauth_workspace.go:36`, `:106`). `TeamJoinHandler` then mints a replacement
  session with the new `tenant_id` (`team_join.go:49-56`). An invitation is
  honoured only while its inviter is a team admin. No route deletes an
  invitation; they expire after 7 days (`team_invitation.go:17`).
- **Admin-less tenants.** `OnboardHandler` (`onboard.go:78-100`) creates
  `onboard-<slug>` with the email only in tenant metadata and no team record.
  Legacy email-slug workspaces also have none (`oauth_workspace.go:30-57`).
  Nobody is a team admin there and nobody can be invited.
- **Dashboard.** `apps/web` reaches the control plane through Next route
  handlers. The team proxy (`apps/web/src/app/api/team/[...path]/route.ts`)
  forwards the `auth_token` cookie as the bearer to `CONTROL_PLANE_INTERNAL_URL`
  and refuses cross-site non-GET requests, a caller-supplied `Authorization`,
  API-key, view-as and demo sessions, paths off its allow-list, large bodies, and
  redirects.
- **Core archive pool.** Strict retained reads share a pool of 2 workers and 16
  waiting slots with a 5 s response timeout
  (`apps/core/src/infrastructure/web/archive_work.rs:18-24`), the same pool the
  gateway's cache-miss auth reads use.

## Design

### Terms

- **Owner**: a session for which `credentialType(claims)` returns `human` with
  no error, checked in the handler whatever `ALLSOURCE_KEY_AUTHORITY_MODE` says;
  not view-as, not demo; `tenant_id` claim equal to the route's `:id`; role
  `admin` in `team:<tenant>:members`, read fresh on every write.
- **Successor**: a key registered by another key of the same tenant, its
  **parent**. **Descendants** of a kid: every kid reachable by following
  `registered_by_kid` edges forward from it, through revoked kids too.
- **Source**: a tenant's JWKS URL configuration.
- **Budget**: at most 900 events on `clientkey:<tenant>` for self-serve writes.

### Records

`clientkey.registered` gains three optional fields, `clientkey.revoked` one.
Deployed folds ignore them. `sameClientKey` compares only what it compares
today.

| Event | Field | Set by | Meaning |
|---|---|---|---|
| registered | `source` | every writer | `operator`, `owner`, `key` or `jwks` |
| registered | `registered_by_kid` | key rotation | the parent's kid |
| registered | `source_uri_sha256` | JWKS sync | hex SHA-256 of the `jwks_uri` fetched |
| revoked | `source` | every writer | `operator`, `owner`, `key` or `jwks` |
| revoked | `cascade_of` | owner or operator cascade | the kid the cascade was asked for |

`created_by` stays the actor: operator or owner user id, `clientkey:<parent kid>`
for a successor, `jwks:<first 16 hex of source_uri_sha256>` for a fetched key.
`revoked_by` is the actor of the revocation, `clientkey:<kid>` for a self-revoke,
`jwks:…` for a disappearance.

### One write path

Every writer goes through `writeClientKeyEvents(tenant, writer, decide)`:

1. Read and fold `clientkey:<tenant>` with its entity version and event count.
2. `decide(states)` returns the events still needed, or a refusal. It is
   idempotent over its own earlier partial writes: a successor already
   registered by this request's proof (same kid, same parent) counts as done and
   only the parent's revocation remains; a cascade skips descendants already
   revoked.
3. Budget, from the folded stream alone:
   - The key and JWKS writers share a rate: events with `source` `key` or
     `jwks` whose Core event timestamp is within 24 hours of the gateway clock,
     plus the new events, may not exceed 8. A key writer over it is refused
     `429 key_write_rate`; the JWKS writer registers up to the remaining
     allowance and lists the rest as `deferred`. Owner and operator events
     never count against it and are never refused by it, so a leaked key cannot
     spend the allowance an owner needs to revoke it. An event without `source`
     (written before this change) counts as `operator`.
   - Owner registrations and every key or JWKS write are refused
     `409 key_history_full` when the folded count plus the new events exceeds
     900.
   - Owner and operator revocations (cascades included) and operator
     registrations may use the remaining 100, and are refused
     `409 key_history_full` only when the count plus the new events would
     exceed 1,000, so no writer pushes the stream past the read cap.
4. Append each event with `expected_version` (the folded version, then plus one
   per event).
5. A `409` with `error: version_conflict` restarts at step 1, at most three
   times, then answers `409 authority_conflict`. Any other non-2xx answer keeps
   today's mapping (`503 authority_unavailable` or `409 authority_invalid`).
6. After appending, the handling machine drops the tenant's whole cache entry,
   last-good keys included, and bumps its generation, so no revoked kid survives
   in the stale window on that machine. Other machines see the change within the
   30 s TTL, or within 5 minutes if Core is unavailable to them in that window.

`parsePublicClientJWK` holds the key checks for every writer: kty `EC`, crv
`P-256`, 32-byte unpadded base64url `x` and `y` on the curve, no `d`
(`private_key_refused`), the kid computed as the RFC 7638 thumbprint. Owner and
key writers refuse a JWK whose own `kid` member differs from the thumbprint; the
JWKS writer ignores a publisher's `kid`. A revoked kid is never registered again;
the same kid with the same client, scopes and key answers
`200 already_registered` and writes nothing.

At 900 events every registered key keeps verifying and the operator can still
register and revoke, and the owner can revoke; nothing else can add events.
Daily rotation (two events a day) reaches 900 in about 450 days; the shared
key-and-JWKS rate makes the fastest unattended fill about 112 days. A lineage holds at most two active keys
(section 2), so a cascade costs at most two events per lineage. The gateway
exports `control_plane_client_key_history_events{tenant}` from every fold, and
an alert fires at 600. The recovery is a paged strict read of the stream over
Core's `retained-prefix-v1` integrity protocol
(`apps/core/src/infrastructure/web/api.rs:627`), raising the read cap; it is a
separate decision taken when the alert first fires, and the runbook names it.
The operator list and the dashboard show the count.

### Routing

The new tenant routes register on the authenticated `/api/v1` group.
`extractResourceAndOperation` classifies a request whose matched route
(`c.FullPath()`) is one of the client-key routes as resource `client_key`
before its `/tenants` match, so
`require-admin-tenant-create` no longer applies to them; no default policy
names `client_key`, and the engine allows when no policy matches
(`policy.go:289-290`). The handlers are the gate.

The `/api/v1` group also runs `enforceEgress` and, when configured, the x402
auto-pay middleware (`main.go:682-695`). `billableEgressPath`
(`egress_guard.go:399`) exempts the same matched routes (never a raw-path
substring, which a tenant id could contain), and the x402 middleware passes
unpriced routes through already (`autopay.go:52-56`), so a tenant
whose egress is exhausted can still register, rotate and revoke. Their answers
are a few hundred bytes and carry no tenant data.

`managedScope` maps exactly two shapes to the sentinel scope `client_keys:self`:
`POST /api/v1/tenants/{id}/client-keys` and
`DELETE /api/v1/tenants/{id}/client-keys/{kid}`. `assertedKeyAllows` grants the
sentinel, before calling `managedKeyAllows`, and only there; managed keys never
pass it. `authenticateAssertion` sets `auth_assertion_kid` in the gin context
next to `auth_assertion_jti`, and handlers read the caller's kid from it, never
by splitting `UserID`.

### 1. Owner routes and dashboard page

| Route | Body / answer |
|---|---|
| `POST /api/v1/tenants/:id/client-keys` | `{client_id, jwk, scopes}` → `201 {kid, tenant_id, client_id, alg, role, scopes, source}` |
| `GET /api/v1/tenants/:id/client-keys` | `{tenant_id, event_count, client_keys: [...]}`, the operator list's shape plus `source`, `registered_by_kid`, `cascade_of`, `descendants` (active kids) |
| `DELETE /api/v1/tenants/:id/client-keys/:kid?cascade=true\|false` | `{kid, revoked_at?, already_revoked?, cascaded: [kids]}` |

Owner check, in order: the session is an owner kind, else `403 owner_required`;
`tenant_id` claim equals `:id`, else `403 owner_required`; team record found and
caller is a team admin, else `403 owner_required` with a message naming the
operator owner invitation (a missing team record is read as found = false, as
`workspaceConfig` reads a 404; any other failure answers `503`).

DELETE cascade: `cascade` defaults to `true` for an active kid and `false` for a
revoked one. With `cascade=true` it revokes the kid if it is active, then every
active descendant, each event carrying `cascade_of`. An already-revoked kid
with `cascade=true` revokes its active descendants and answers
`already_revoked: true` with the `cascaded` list, so a leaked key that revoked
itself after registering a successor is still reachable. The operator DELETE
gets the same parameter and defaults.

The dashboard gets `/dashboard/client-keys`, linked next to API Keys: the list
(kid, client id, scopes, source, parent, created by and when, state), a register
form (client id, public JWK pasted as JSON, scope checkboxes) that shows the
returned kid, a revoke action that lists the active descendants it will also
revoke, a "revoke successors" action on a revoked row that has active
descendants, the history count against the budget, and the JWKS source
settings. It calls Next route handlers under `apps/web/src/app/api/client-keys/`
with the team proxy's protections: same-origin check on non-GET, refusal of a
caller `Authorization` header and of API-key, view-as and demo sessions, a path
allow-list, a 16 KiB body limit, `redirect: "error"`, and the tenant segment
taken from the session's `tenant_id`, never from the browser path.

The admin app's client-keys panel shows the same cascade preview and result,
and the tenant detail page gets an owner-invitation action (section 4).

### 2. Key-authenticated rotation

A rotation request carries the ordinary parent assertion as the bearer, which
gets it through the middleware, plus two proofs in the body. A proof is a
compact ES256 JWS with these claims, all required:

| Claim | Value |
|---|---|
| `iss` | the parent's `client_id` |
| `sub` | the tenant |
| `aud` | `<ALLSOURCE_ASSERTION_AUDIENCE>/client-keys/rotate` |
| `parent_kid`, `successor_kid` | the two thumbprints |
| `scopes` | the successor's scopes |
| `revoke_self` | boolean |
| `jti`, `iat`, `exp` | `exp - iat` ≤ 60 s, ±30 s skew |

`POST /api/v1/tenants/:id/client-keys` with `{jwk, parent_proof,
successor_proof}`:

- `parent_proof` is signed by the parent (header `kid` = parent), the
  bearer's kid (`auth_assertion_kid`) is the same parent, and the assertion's
  tenant equals `:id`.
- `successor_proof` is signed by the private half of `jwk` (header `kid` = its
  thumbprint). It proves possession of the successor.
- Both proofs carry the same claim set, and it matches the request:
  `successor_kid` is the thumbprint of `jwk`, `scopes` is a non-empty subset of
  the parent's (else `403 scope_escalation`). A `client_id` or `scopes` body
  field is refused (`400 invalid_request`); scopes come from the proof.
- The parent must be active; at least 1 hour old by its registration event's
  timestamp (else `429 rotation_too_soon`); not `source: jwks` (else
  `409 parent_is_jwks`: a JWKS key rotates by changing the JWKS, so it stays
  under `revoke_missing`); without an active successor (else
  `409 successor_exists`); and, if it was itself registered by a key, its own
  parent must be revoked (else `409 lineage_active`). A lineage therefore holds
  at most two active keys.
- `jti` is single-use. The request is dispatched on credential kind (an
  assertion bearer is a rotation, a human session is an owner registration),
  then every check above and the budget run against the folded states, and only
  then a conditional-absent Core config write of
  `clientkey_jti_v1.<sha256(tenant|parent_kid|jti)>` must succeed, else
  `409 proof_replayed`; the append follows. Refused requests write nothing, and
  the shared key-and-JWKS rate bounds the records a key holder can create. A retry
  of a request whose proof already landed sends a new `jti`; `decide` finds the
  successor and completes only what is missing.
- The successor gets the parent's `client_id`, `source: key`,
  `registered_by_kid: <parent>`. With `revoke_self: true` the parent's
  revocation is appended in the same write; the answer carries `revoked_kid`.

Self-revocation: `DELETE /api/v1/tenants/:id/client-keys/:kid` with the bearer
signed by `:kid` and a header `AllSource-Key-Proof` holding a proof signed by
`:kid` with `iss` (its `client_id`), `sub` (the tenant, equal to `:id`), `aud`
`<audience>/client-keys/revoke`, `kid`, `jti`, `iat`, `exp` (no rotation
claims), its `jti` single-use as above, claimed after the other checks. Any other kid answers
`403 own_key_only`. A self-revocation never cascades, which is what lets a
successor outlive the parent that registered it.

A captured bearer assertion therefore buys what it bought before: up to 90 s of
the key's data scopes. It cannot register a key (it lacks both proofs, and the
successor proof needs a private key the attacker would have to hold for a key
they register themselves, which is the residual: someone holding the parent's
private key can rotate to a key of their own). That residual is contained by
lineage: the owner revokes the original kid with `cascade=true`.

Routine rotation keeps the guide's waits: register kid2 with proofs signed by
kid1 and kid2, wait 30 s, switch to kid2, wait 90 s, self-revoke kid1.
`revoke_self: true` is for a key the client believes leaked.

Every SDK that signs assertions (Rust, TypeScript, Python, Go) gains a
rotation call and a self-revoke call beside its assertion provider: each builds
both proofs from the two PEMs and sends the request. A shared fixture under
`sdks/rust/tests/fixtures/` (a second test key, a parent proof, a successor
proof and a revoke proof) is checked by each SDK's tests and verified by the
gateway's interop test, as the assertion fixture is today
(`sdks/contract/README.md`).

### 3. JWKS source

Owner routes:

| Route | Body / answer |
|---|---|
| `PUT /api/v1/tenants/:id/client-key-source` | `{jwks_uri, client_id, scopes, revoke_missing}` → the stored source |
| `GET /api/v1/tenants/:id/client-key-source` | the source and its last sync status |
| `DELETE /api/v1/tenants/:id/client-key-source` | removes the source and its index entry; registered keys stay |
| `POST /api/v1/tenants/:id/client-key-source/sync` | runs one sync now and answers its status; once per 60 s per tenant per machine, else `429 sync_too_soon` |

The operator gets the same four routes under `/api/v1/admin/tenants/:id/client-key-source`,
with the same body validation, storage, sync spacing (one limiter per tenant
shared with the owner) and answers; `updated_by` is `operator:<operator id>`.
This lets an operator stand up a service tenant that has no owner account,
entirely from the admin app.

**Storage.** Core config, revision CAS, as the team record does:

- `clientkey_source_v1.<tenant>`: `{version: 1, jwks_uri, client_id, scopes,
  revoke_missing, updated_by, updated_at}`.
- `clientkey_source_status_v1.<tenant>`: `{version: 1, next_due_at,
  running_until, last: {at, outcome, kids, etag, registered, revoked,
  skipped}}`. The sync owns it; an owner edit never conflicts with it.
- `clientkey_sources_v1`: `{version: 1, tenants: [...]}`, at most 1,000
  tenants; a PUT past that answers `409 source_limit`.

`jwks_uri` must be an absolute `https` URL with a host name (no IP literal, no
userinfo, no fragment), at most 2,048 bytes, checked at PUT and again before
every fetch. `client_id` and `scopes` pass the owner registration's checks.

**Schedule.** A `jwksSync` component in package main, holding the `AuthClient`,
is started from `main.go` with the server's context and stopped with it, waiting
for its goroutine on shutdown. Every 15 minutes plus up to 60 s of jitter it
walks the index, one tenant at a time, skipping the walk if the previous one is
still running and stopping at a 12-minute deadline (tenants left over go first
next time, ordered by `next_due_at`). For each tenant it reads the status record
and syncs only when `next_due_at` has passed (hourly) and no other machine holds
`running_until`; it claims the tenant by a revision-CAS write of
`running_until = now + 30 s`, so one machine syncs a tenant at a time. On-demand
sync takes the same claim.

**Sync.** Fetch the document, with `If-None-Match` only when `last.outcome` is
`ok`. `VERIFY(skip_allowed)`: the sync skips the stream when `last.outcome` is
`ok` with nothing deferred, the source has not changed since `last.at`, and the
answer is `304` or the admitted kid set equals `last.kids`; then it writes no
event and only `next_due_at` moves. Otherwise it runs the write path, which
also catches up any registration or disappearance an earlier failed write left
undone. `last.etag` and `last.kids` are stored only with outcome `ok`. A source
PUT clears `last`, so a changed `jwks_uri`, client, scopes or `revoke_missing`
always runs a full sync. The status record is rewritten with `running_until`
cleared; `last` is replaced only when the outcome, kid set or etag changed.

The claim is renewed (`running_until` moved 30 s on) before each write step, and
a sync that cannot renew stops without writing; the write path's
`expected_version` makes an overlap after a lapsed claim harmless.

**Fetch.** `http.fetch_jwks` runs on a client whose dialer resolves the host
and connects only to an address that passes `publicAddress`: after
`netip.Addr.Unmap()`, `IsGlobalUnicast()` and not `IsPrivate()`, and not in
`0.0.0.0/8`, `100.64.0.0/10`, `192.0.0.0/24`, `198.18.0.0/15`, `240.0.0.0/4`,
`64:ff9b::/96`, `2002::/16`. Every resolved address must pass, and the dialer
connects to the checked address, never resolving again. TLS verifies the
original host name (SNI and certificate). No redirects, no environment proxy,
5 s overall timeout, body at most 64 KiB. The resolver and dialer are fields of
`jwksSync` set at construction; tests construct it with a stub resolver. There
is no runtime flag that relaxes the check.

**Admission.** The body must be a JSON object with a `keys` array of at most 20
entries. A key carrying `d` fails the whole sync (`outcome:
private_key_published`) and nothing is written. Other keys are skipped and
listed, not fatal, when they are not EC P-256, or have a `use` other than `sig`
or an `alg` other than `ES256`. The publisher's `kid` is ignored; each admitted
key is identified by its thumbprint, which is the kid the client's assertions
must carry. A kid not yet on the stream is registered with the source's
`client_id` and `scopes`, `source: jwks`, `source_uri_sha256`, up to the
allowance the shared key-and-JWKS rate leaves (the rest wait for a later sync,
listed as `deferred`). A kid already registered by any writer, or revoked, is left as it
is.

**Disappearance.** With `revoke_missing: true`, a sync whose fetch succeeded and
admitted at least one key revokes each active kid with `source: jwks` and the
current `source_uri_sha256` that the fetch no longer lists. A failed fetch, an
empty or fully skipped key set, or a changed `jwks_uri` never revokes. Keys from
other writers are never revoked by a sync.

A sync failure changes nothing on `clientkey:<tenant>`: the status record says
why, and every registered key keeps verifying.

### 4. Ownership transfer for admin-less tenants

`POST /api/v1/admin/tenants/:id/owner-invitations` with `{email}`, on the
operator group:

1. The caller passes `clientKeyOperator` (platform admin, human sign-in).
2. The tenant exists (`GET /api/v1/tenants/:id` on Core), else `404`.
3. The team record has no admin member, else `409 team_has_admin`. A missing
   record counts as none and is created by a conditional absent write of
   `{schema_version: 2, members: [], invitations: {}}`.
4. It writes an `admin` invitation for the lower-cased email with
   `invited_by: operator:<operator id>`, `operator_issued: true` and a 72-hour
   lifetime, plus the lookup pointer, as `createTeamInvitation` does, and
   answers `201 {token, email, expires_at}` once. The operator gives the token to
   the new owner out of band.

`DELETE /api/v1/admin/tenants/:id/owner-invitations` removes every pending
operator-issued invitation on the tenant, so a token sent to the wrong address
can be withdrawn.

`acceptTeamInvitation` accepts an operator-issued invitation only when, at the
revision it saves, the team has no admin, the invitation is an `admin`
invitation, and the user's provider-verified email equals the invitation's.
An existing member accepting it is promoted to `admin`. Then, as today, the
receipt is consumed, the user's logins point at the tenant, and the join answer
carries a session for it. The user loses nothing on their previous workspace:
its team record is unchanged, and the team page's existing flows switch back.
Items 1 and 2 then apply. The section covers any admin-less tenant: placeholder
`onboard-*` tenants and legacy email-slug workspaces.

### Errors

| Code | Status | Writer |
|---|---|---|
| `owner_required` | 403 | owner routes, source routes |
| `own_key_only` | 403 | self-revoke |
| `scope_escalation` | 403 | rotation |
| `invalid_request`, `invalid_jwk`, `private_key_refused`, `invalid_client_id`, `invalid_scopes`, `invalid_proof`, `invalid_source` | 400 | owner, rotation, source |
| `kid_revoked`, `kid_conflict` | 409 | owner, operator, rotation |
| `successor_exists`, `lineage_active`, `parent_is_jwks`, `proof_replayed` | 409 | rotation |
| `key_history_full` | 409 | every writer (operator only past 1,000) |
| `key_write_rate` | 429 | owner, rotation, self-revoke, JWKS |
| `authority_conflict` | 409 | every writer, after three CAS retries |
| `authority_invalid` | 409 | every writer, unreadable history |
| `source_limit` | 409 | source PUT |
| `team_has_admin` | 409 | owner invitation |
| `rotation_too_soon`, `sync_too_soon` | 429 | rotation, on-demand sync |
| `authority_unavailable` | 503 + `Retry-After: 5` | every writer |

Every refusal answers `{"error", "message"}`.

## Semantic ISA

### Side-effect inventory

| Side effect | System | Reversible? | Affected on misfire |
|---|---|---|---|
| append `clientkey.registered` (owner, key, JWKS) | Core `clientkey:<tenant>` | revocable, never erased; counts against the budget | the tenant: an unwanted key authenticates as `serviceaccount` |
| append `clientkey.revoked` (owner, operator cascade, self, disappearance) | Core `clientkey:<tenant>` | no: a revoked kid is permanent | the tenant: a service is locked out until it rotates |
| single-use proof record `clientkey_jti_v1.*` | Core config | no (kept) | the client: a proof cannot be reused |
| source, status, index config writes and deletes | Core config | yes | the tenant's sync stops or targets a wrong URL |
| operator owner invitation and its pointer; its withdrawal | Core config | yes until accepted (DELETE, 72 h expiry) | the tenant: the wrong person could become owner |
| invitation acceptance: member add or promotion, receipt consumed, login pointer, replacement session | Core config; HS256 session | member removable by the new admin; pointer changed by joining another team | the accepting user lands on the wrong tenant; the tenant gains an owner |
| outbound HTTPS GET of a tenant-supplied URL | the internet | yes (read) | the platform, if it reached an internal address |
| cache drop after a write | gateway memory | yes | none: next read refills |
| dashboard page, proxy routes, admin panel | `apps/web`, `apps/admin` | yes (deploy) | tenants and operators using them |
| deploys | Fly `allsource-control-plane`, `allsource-web`, `allsource-admin` | yes (previous image) | every tenant |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(clientkey_states)` | Memory | strict fold with entity version and count | no |
| `LOAD(team_state)` | Memory | team record read, absent told apart from outage | no |
| `LOAD(jwks_document)` | Memory | output of `http.fetch_jwks` | no |
| `VERIFY(owner)` | Normative | `credentialType` human, no view-as or demo, tenant match, team admin | no |
| `VERIFY(operator)` | Normative | `clientKeyOperator`: admin auth context, platform admin, user id | no |
| `VERIFY(rotation_proofs)` | Normative | bearer kid = parent; both proofs verify; claims equal and match body; scopes ⊆ parent; parent active, ≥ 1 h old, not `jwks`, no active successor, own parent revoked | no |
| `VERIFY(own_kid)` | Normative | bearer kid = `:kid`; revoke proof verifies with `iss`, `sub` = `:id`, `aud …/revoke` | no |
| `VERIFY(public_jwk)` | Normative | `parsePublicClientJWK` | no |
| `VERIFY(budget)` | Normative | key and JWKS events ≤ 8 per 24 h (owner and operator never counted); owner registrations, key and JWKS writes: count + new ≤ 900; owner and operator revocations, operator registrations: count + new ≤ 1,000 | no |
| `VERIFY(skip_allowed)` | Normative | last outcome `ok`, nothing deferred, source unchanged since, `304` or equal kid set | no |
| `VERIFY(source_config)` | Normative | https host URL ≤ 2,048 B, no IP literal or userinfo; client id and scopes valid; index < 1,000 | no |
| `VERIFY(public_address)` | Normative | `publicAddress` on every resolved address | no |
| `VERIFY(jwks_admission)` | Normative | shape, ≤ 20 keys, ≤ 64 KiB, no `d` anywhere, per-key filters, 24 h registration limit | no |
| `VERIFY(disappearance)` | Normative | opted in, fetch succeeded, ≥ 1 key admitted, same URI digest, `source: jwks` | no |
| `VERIFY(no_team_admin)` | Normative | team record absent or with no admin, at the saving revision | no |
| `VERIFY(operator_invitation_acceptable)` | Normative | operator-issued, `admin` role, unexpired, provider-verified email equal, no admin at the saving revision | no |
| `TOOL_CALL(clientkey.append)` | Execution | `expected_version` append | **yes** |
| `TOOL_CALL(config.claim_proof_jti)` | Execution | conditional absent write | **yes** |
| `TOOL_CALL(config.set_source)` | Execution | revision CAS write, index update | **yes** |
| `TOOL_CALL(config.delete_source)` | Execution | delete, index update | **yes** |
| `TOOL_CALL(config.write_sync_status)` | Execution | revision CAS write | **yes** |
| `TOOL_CALL(team.operator_invitation)` | Execution | conditional write; withdrawal | **yes** |
| `TOOL_CALL(team.accept_invitation)` | Execution | team CAS write, login pointer, session mint | **yes** |
| `TOOL_CALL(http.fetch_jwks)` | Execution | outbound GET | **yes** |

### Bindings

```json
{"instruction": "TOOL_CALL(clientkey.append)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["tenant_id", "event_type", "payload", "expected_version"],
  "properties": {
   "tenant_id": {"type": "string", "maxLength": 128},
   "expected_version": {"type": "integer", "minimum": 0},
   "event_type": {"enum": ["clientkey.registered", "clientkey.revoked"]},
   "payload": {"oneOf": [
    {"type": "object", "additionalProperties": false,
     "required": ["kid", "client_id", "tenant_id", "alg", "jwk", "role", "scopes", "active", "created_at", "created_by", "source"],
     "properties": {
      "kid": {"type": "string", "pattern": "^[A-Za-z0-9_-]{43}$"},
      "client_id": {"type": "string", "minLength": 1, "maxLength": 200},
      "tenant_id": {"type": "string", "maxLength": 128},
      "alg": {"const": "ES256"},
      "jwk": {"type": "object", "additionalProperties": false, "required": ["kty", "crv", "x", "y"],
       "properties": {"kty": {"const": "EC"}, "crv": {"const": "P-256"}, "x": {"type": "string"}, "y": {"type": "string"}}},
      "role": {"const": "serviceaccount"},
      "scopes": {"type": "array", "minItems": 1, "items": {"enum": ["events:read", "events:write", "queries:execute", "projections:read", "projections:write", "schemas:read", "schemas:write"]}},
      "active": {"const": true},
      "created_at": {"type": "string"},
      "created_by": {"type": "string"},
      "source": {"enum": ["operator", "owner", "key", "jwks"]},
      "registered_by_kid": {"type": "string", "pattern": "^[A-Za-z0-9_-]{43}$"},
      "source_uri_sha256": {"type": "string", "pattern": "^[0-9a-f]{64}$"}}},
    {"type": "object", "additionalProperties": false,
     "required": ["kid", "revoked_at", "revoked_by"],
     "properties": {
      "kid": {"type": "string", "pattern": "^[A-Za-z0-9_-]{43}$"},
      "revoked_at": {"type": "string"},
      "revoked_by": {"type": "string"},
      "source": {"enum": ["operator", "owner", "key", "jwks"]},
      "cascade_of": {"type": "string", "pattern": "^[A-Za-z0-9_-]{43}$"}}}]}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["event_id"], "properties": {"event_id": {"type": "string"}}}}
```

```json
{"instruction": "TOOL_CALL(config.claim_proof_jti)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["key"], "properties": {"key": {"type": "string", "pattern": "^clientkey_jti_v1\\.[0-9a-f]{64}$"}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["claimed"], "properties": {"claimed": {"type": "boolean"}}}}
```

```json
{"instruction": "TOOL_CALL(config.set_source)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["tenant_id", "jwks_uri", "client_id", "scopes", "revoke_missing", "revision"],
  "properties": {
   "tenant_id": {"type": "string", "maxLength": 128},
   "jwks_uri": {"type": "string", "pattern": "^https://", "maxLength": 2048},
   "client_id": {"type": "string", "minLength": 1, "maxLength": 200},
   "scopes": {"type": "array", "minItems": 1, "items": {"enum": ["events:read", "events:write", "queries:execute", "projections:read", "projections:write", "schemas:read", "schemas:write"]}},
   "revoke_missing": {"type": "boolean"},
   "revision": {"type": ["string", "null"]}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["saved", "revision"], "properties": {"saved": {"type": "boolean"}, "revision": {"type": "string"}}}}
```

```json
{"instruction": "TOOL_CALL(config.delete_source)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["tenant_id"], "properties": {"tenant_id": {"type": "string", "maxLength": 128}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["deleted"], "properties": {"deleted": {"type": "boolean"}}}}
```

```json
{"instruction": "TOOL_CALL(config.write_sync_status)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["tenant_id", "revision", "next_due_at"],
  "properties": {
   "tenant_id": {"type": "string", "maxLength": 128},
   "revision": {"type": ["string", "null"]},
   "next_due_at": {"type": "string"},
   "running_until": {"type": ["string", "null"]},
   "last": {"type": "object", "additionalProperties": false,
    "required": ["at", "outcome", "kids"],
    "properties": {
     "at": {"type": "string"},
     "outcome": {"enum": ["ok", "not_modified", "deferred", "fetch_failed", "address_refused", "too_large", "invalid_document", "private_key_published", "key_history_full", "key_write_rate", "authority_unavailable", "authority_conflict", "authority_invalid"]},
     "kids": {"type": "array", "maxItems": 20, "items": {"type": "string"}},
     "etag": {"type": "string", "maxLength": 256},
     "registered": {"type": "array", "items": {"type": "string"}},
     "revoked": {"type": "array", "items": {"type": "string"}},
     "deferred": {"type": "array", "items": {"type": "string"}},
     "skipped": {"type": "array", "maxItems": 20, "items": {"type": "object", "additionalProperties": false, "required": ["reason"], "properties": {"kid": {"type": "string"}, "reason": {"type": "string", "maxLength": 64}}}}}}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["saved"], "properties": {"saved": {"type": "boolean"}}}}
```

```json
{"instruction": "TOOL_CALL(team.operator_invitation)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["tenant_id", "action"],
  "properties": {"tenant_id": {"type": "string", "maxLength": 128}, "action": {"enum": ["issue", "withdraw"]}, "email": {"type": "string", "format": "email", "maxLength": 320}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "properties": {"token": {"type": "string", "pattern": "^[A-Za-z0-9_-]{32}$"}, "email": {"type": "string"}, "expires_at": {"type": "string"}, "withdrawn": {"type": "integer"}}}}
```

```json
{"instruction": "TOOL_CALL(team.accept_invitation)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["token", "subject", "verified_email"],
  "properties": {"token": {"type": "string", "pattern": "^[A-Za-z0-9_-]{32}$"}, "subject": {"type": "string"}, "verified_email": {"type": "string", "maxLength": 320}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["tenant_id", "token"], "properties": {"tenant_id": {"type": "string"}, "token": {"type": "string"}}}}
```

```json
{"instruction": "TOOL_CALL(http.fetch_jwks)",
 "input_schema": {"type": "object", "additionalProperties": false,
  "required": ["jwks_uri"],
  "properties": {"jwks_uri": {"type": "string", "pattern": "^https://", "maxLength": 2048}, "etag": {"type": "string", "maxLength": 256}}},
 "output_schema": {"type": "object", "additionalProperties": false,
  "required": ["status"],
  "properties": {"status": {"type": "integer"}, "etag": {"type": "string"}, "body": {"type": "string", "maxLength": 65536}}}}
```

### Taint and sinks

Taint sources: every request body, header and path parameter; the unverified
assertion and proof headers and claims; the fetched JWKS document and its
headers; the `jwks_uri` read back from config (stored from request input, so it
stays tainted across the config round trip and is re-checked before each
fetch); the invitation token.

| Sink | Cleared by | Check |
|---|---|---|
| `clientkey.append` registered, owner | `VERIFY(owner)`, `VERIFY(public_jwk)`, `VERIFY(budget)` | as listed; `expected_version` |
| `clientkey.append` registered, key | `VERIFY(rotation_proofs)` after `config.claim_proof_jti`, `VERIFY(public_jwk)`, `VERIFY(budget)` | as listed |
| `clientkey.append` registered, JWKS | `VERIFY(jwks_admission)`, `VERIFY(public_jwk)`, `VERIFY(budget)`; skipped only through `VERIFY(skip_allowed)` | client and scopes from the validated source |
| `clientkey.append` revoked | `VERIFY(owner)` or `VERIFY(operator)` (cascade over descendants), `VERIFY(own_kid)` after `config.claim_proof_jti`, or `VERIFY(disappearance)`; `VERIFY(budget)` except operator | per writer |
| `config.claim_proof_jti` | the proof's signature verified with the parent's or own registered key | the key is derived only from verified material |
| `config.set_source`, `config.delete_source` | `VERIFY(owner)` or `VERIFY(operator)`, + `VERIFY(source_config)` on set | as listed |
| `config.write_sync_status` | written only by `jwksSync` from values it computed | closed status schema |
| `team.operator_invitation` | `VERIFY(operator)`, `VERIFY(no_team_admin)` | as listed |
| `team.accept_invitation` | `VERIFY(operator_invitation_acceptable)` for operator-issued; today's inviter rule otherwise | as listed |
| `http.fetch_jwks` | `VERIFY(source_config)` then `VERIFY(public_address)` on every dial | as listed |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| non-owner or wrong tenant | log: route, tenant, subject, reason | `403 owner_required`; sign in as owner or use the operator invitation |
| JWK or proof fails checks | reason code | `400`; client resends |
| replayed proof | tenant, parent kid, jti digest | `409 proof_replayed`; client sends a new proof |
| scope escalation, second successor, too soon | parent kid, requested scopes | `403`/`409`/`429`; rotate within limits |
| budget exhausted | tenant, event count | `409 key_history_full`; operator revocations still work; read-cap decision |
| CAS conflict ×3 | tenant, attempts | `409 authority_conflict`; client retries |
| fetch refused (address, size, time, redirect, document) | status `outcome`, no body stored | nothing written; owner fixes the URL; keys keep verifying |
| private key published | status `outcome: private_key_published` | nothing written; owner removes `d` |
| operator invitation on an owned tenant | `409 team_has_admin` | the tenant's admin invites through the team page |
| invitation sent to the wrong address | operator id, tenant | withdraw with DELETE; 72 h expiry otherwise |

### ISA test matrix

In the flow record's Spec section.

## Alternatives

- **Any team member, or the tenant metadata email, as owner.** Members would get
  key custody, and a metadata email is unverified.
- **Rotation authenticated by the bearer assertion alone.** A captured
  assertion, valid up to 90 s and not bound to a route, would register a
  permanent attacker key. The two proofs bind the request to the parent and
  prove possession of the successor; `jti` is single-use only on these routes,
  since a shared seen-id store on the data path was deferred in the 2026-11-07
  record.
- **Successors without lineage, or cascades only over active kids.** A leaked
  key that registers a successor and revokes itself would leave the owner no
  handle on the successor.
- **Successors pending owner approval.** Defeats rotation with no human.
- **Fetching the client JWKS at verification time.** Rejected in the 2026-11-07
  record: a client outage would look like an auth failure.
- **The source on `clientkey:<tenant>` as a new event type.** Every deployed
  gateway would treat the tenant's history as invalid and refuse all its asserted
  keys during the rollout.
- **The source as its own event entity.** A second strict fold and three more
  public-ingest refusals for data that needs no event history.
- **The operator writing a team member directly.** Needs the user's subject id
  and skips email verification; the invitation reuses both.
- **Raising the read cap now.** No tenant is near it; the budget and rate limits
  keep self-serve writers from reaching it, and a paged read changes the
  verification path for every tenant.

## Security and privacy

- Read: the tenant's client-key stream, its team record, source config and
  status, and the tenant's published JWKS (public keys only).
- Stored: public JWKs, client ids, scopes, actor ids, digests of used proof
  ids, the JWKS URL and the last sync outcome. No private key is accepted or
  stored; a JWKS publishing one is refused whole.
- Leaves the machine: one HTTPS GET to the tenant's JWKS host per due sync, with
  no credentials or cookies, only to public addresses.
- New authority: a team admin (platform role `developer`) gains key custody for
  their own tenant. A registered key's private-key holder can register one
  successor per hour with no more than its own scopes, and revoke its own key.
  An operator can make a verified user the owner of an admin-less tenant.

## Consequences

- A tenant registers, rotates and revokes without an operator; a service can
  rotate on a schedule.
- Admin-less tenants need one operator action, then are self-serve.
- An owner can lock their own service out by revoking its key; revocation stays
  permanent per kid.
- A compromised owner session can register keys for that tenant, the same trust
  the owner already has over dashboard API keys.
- A leaked private key can rotate to an attacker key; the owner's cascade from
  the original kid removes it.
- Writes reach every gateway machine within 30 s, or 5 minutes for a machine
  that cannot read Core in that window.
- Key and JWKS writes are limited to 8 events per tenant per 24 hours; owner
  and key writes stop at 900 events, revocations at 1,000; the count is shown and alerted on at 600, and the read-cap
  decision comes before any tenant reaches the budget.
- A JWKS-sourced key cannot rotate by proof; it rotates through the JWKS.
- Operator routes change only by the cascade parameter on revoke and
  `source: operator` on new records.
- A JWKS publisher that drops a key by mistake with `revoke_missing` on loses
  that kid for good and must publish a new one.

## Addendum, 2026-12-24: MCP proposes, the owner registers

The MCP tools `client_key_propose` and `client_key_source_propose` let an agent
prepare a registration or a JWKS source. They make no Control Plane call and
return a dashboard link that fills the Client Keys form; the owner registers it
from their own human session, so every owner write still passes
`clientKeyOwner`. No MCP tool registers, revokes or changes a source, and the
tools refuse private key material. Link format:
[client-key proposal contract](../contracts/client-key-proposal/README.md).
