# Registered client keys

A registered client key lets a service authenticate to the hosted gateway
(`https://api.all-source.xyz`) without holding a long-lived bearer. The service
keeps a P-256 private key. The tenant's owner registers the public half on the
tenant, from the dashboard or the API. On every request the service signs a
60-second ES256 assertion and sends it as `Authorization: Bearer <assertion>`.

Use one when a long-running service, agent or MCP server talks to the hosted
gateway. Dashboard API keys (`ask_...`) still work and are the simpler choice for
scripts and local tools.

Background and rejected alternatives:
[the decision record](../decisions/2026-11-07-tenant-clients-registered-es256-keys.md)
and [ADR-022](../adr/022-tenant-self-serve-client-keys.md) (self-serve).
Operator procedure (override, owner invitations, sunset):
[CLIENT_KEY_ROTATION.md](../runbooks/CLIENT_KEY_ROTATION.md).

## The three credential kinds

| Credential | Lifetime | Issued by | Typical holder |
|---|---|---|---|
| Dashboard API key (`ask_...`) | until revoked | Dashboard, API Keys page | scripts, CLIs, `chronis` |
| Registered client key | the keypair lives until revoked; each assertion lives 60 s | the client signs; the tenant owner (or an operator) registers the public key | services, agents, `allsource-mcp --remote` |
| Managed onboarding key (HS256 JWT from the old onboarding flow, no registration record) | until `ALLSOURCE_LEGACY_KEY_SUNSET` | the old onboarding `SignAPIKey` | early tenants |

After `ALLSOURCE_LEGACY_KEY_SUNSET`, only the third kind stops working: such a
key gets `401` with reason `legacy_key_sunset`. Dashboard keys are not affected.

The tenant's owner is its team administrator: the dashboard user who manages
members on the Team page. A tenant with no team administrator (for example, one
onboarded with a placeholder email) asks an operator for an **owner invitation**:
a one-time code, valid 72 hours, that the new owner accepts on the dashboard's
join page with a verified email matching the invitation
([runbook](../runbooks/CLIENT_KEY_ROTATION.md#give-an-admin-less-tenant-an-owner)).
From then on everything below is self-serve. Until the service can sign
assertions, an operator can also issue a replacement managed key
(`POST /api/v1/admin/tenants/:id/api-keys`,
[runbook](../runbooks/CLIENT_KEY_ROTATION.md#replace-a-sunset-onboarding-key)).
The tenant keeps its data; only the credential changes.

## 1. Generate a keypair

On the machine that will hold the key:

```bash
openssl ecparam -name prime256v1 -genkey -noout \
  | openssl pkcs8 -topk8 -nocrypt -out client-key.pem
```

Keep `client-key.pem` in your secret store. It never leaves the client.

## 2. Build the public JWK and compute the kid

The `kid` is the RFC 7638 SHA-256 thumbprint of the public JWK, base64url
without padding. The gateway computes it at registration and returns it; the
local value is a cross-check.

```bash
b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }

# The last 64 bytes of a P-256 SubjectPublicKeyInfo are x || y.
openssl ec -in client-key.pem -pubout -outform DER 2>/dev/null | tail -c 64 > pub.raw
X=$(head -c 32 pub.raw | b64url)
Y=$(tail -c 32 pub.raw | b64url)

printf '{"kty":"EC","crv":"P-256","x":"%s","y":"%s"}\n' "$X" "$Y" > client-key.jwk.json

# RFC 7638: members in lexicographic order, no whitespace.
printf '{"crv":"P-256","kty":"EC","x":"%s","y":"%s"}' "$X" "$Y" \
  | openssl dgst -sha256 -binary | b64url; echo
```

The kid is 43 characters. Send only `client-key.jwk.json` (`kty`, `crv`, `x`,
`y`). A JWK that contains `d` is refused.

## 3. Register it

Signed in to the dashboard as the tenant's owner, open **Client Keys** (next to
API Keys), paste the public JWK, enter a `client_id` and tick the scopes. The page
shows the `kid` the gateway computed. The same call over the API, with the
dashboard session as the bearer:

```bash
curl -sS -X POST "https://api.all-source.xyz/api/v1/tenants/$TENANT/client-keys" \
  -H "Authorization: Bearer $OWNER_SESSION" -H 'Content-Type: application/json' \
  -d "{\"client_id\":\"my-service\",\"jwk\":$(cat client-key.jwk.json),\"scopes\":[\"events:read\",\"events:write\"]}"
```

- `client_id`: 1-200 characters; it becomes the assertion's `iss`.
- `scopes`: a non-empty subset of `events:read`, `events:write`,
  `queries:execute`, `projections:read`, `projections:write`, `schemas:read`,
  `schemas:write`.

The answer is `201` with the `kid`. Compare it with the one you computed. The
role is always `serviceaccount`; role and scopes come from the registration,
never from the token. Repeating the same registration answers `200
already_registered`. `GET` on the same path lists the tenant's keys (public
halves only) and `DELETE …/client-keys/$KID` revokes one.

Only the tenant's team administrator can call these routes; a team member, a
dashboard API key or a session for another tenant gets `403 owner_required`. An
operator can do the same through `/api/v1/admin/tenants/:id/client-keys`.

Wait 30 seconds after registration before the first request. That is the
gateway's cache TTL.

### From an AI agent (MCP)

An agent connected to the AllSource MCP server can prepare a registration but
cannot make one. `client_key_propose` takes `client_id`, `scopes` and the public
JWK; `client_key_source_propose` takes an https `jwks_uri` (section 6). Both
validate the input, change nothing, and return a `dashboard_url` such as
`https://all-source.xyz/dashboard/client-keys?propose=…` with an
`owner_instruction`. The owner opens the link signed in, sees the form filled
and marked **Proposed by an agent**, and clicks **Register key** or **Add
source**. The dashboard validates the link again; the Control Plane checks the
request as for any owner registration.

A JWK with any private member (`d`, `p`, `q`, `dp`, `dq`, `qi`, `oth`, `k`) is
refused by both the tool and the page, and the tool tells the agent to treat
that key as exposed. Generate the keypair where the service runs; the private
key never goes through the agent. `ALLSOURCE_DASHBOARD_URL` points the link at
another dashboard. Link format: [client-key proposal
contract](../contracts/client-key-proposal/README.md).

## 4. Configure the client

Every SDK below signs the assertion itself, reuses it until shortly before it
expires, and sends only `Authorization` (no `X-API-Key`). All of them take the
same five inputs: the PEM, `client_id`, tenant, `kid` and audience
(`https://api.all-source.xyz` unless the gateway sets
`ALLSOURCE_ASSERTION_AUDIENCE` to something else).

### Rust

Feature `es256-assertion`. See [the Rust SDK README](../../sdks/rust/README.md).

```rust,ignore
let provider = allsource::Es256AssertionProvider::from_pkcs8_pem(
    &std::fs::read("client-key.pem")?,
    "my-service",
    "my-tenant",
    "registered-kid",
    "https://api.all-source.xyz",
)?;
let client = allsource::QueryClient::with_config_and_credential_provider(
    allsource::ClientConfig::new("https://api.all-source.xyz", ""),
    provider,
)?;
```

### TypeScript

See [the TypeScript SDK README](../../sdks/typescript/README.md).

```typescript
import { readFileSync } from "node:fs";
import { AllSourceClient, Es256AssertionProvider } from "@allsourcedev/client";

const credentials = await Es256AssertionProvider.fromPkcs8Pem(
  readFileSync("client-key.pem", "utf8"),
  {
    clientId: "my-service",
    tenant: "my-tenant",
    kid: "registered-kid",
    audience: "https://api.all-source.xyz",
  },
);
const client = new AllSourceClient({ baseUrl: "https://api.all-source.xyz", credentials });
```

### Python

Install the `assertion` extra (`pip install "allsource-client[assertion]"`). See
[the Python SDK README](../../sdks/python-client/README.md).

```python
from allsource_client import AllSourceClient, Es256AssertionProvider

provider = Es256AssertionProvider.from_pkcs8_pem(
    open("client-key.pem", "rb").read(),
    client_id="my-service",
    tenant="my-tenant",
    kid="registered-kid",
    audience="https://api.all-source.xyz",
)
client = AllSourceClient(base_url="https://api.all-source.xyz", credential_provider=provider)
```

### Go

See [the Go SDK README](../../sdks/go/README.md).

```go
pem, err := os.ReadFile("client-key.pem")
if err != nil {
	return err
}
provider, err := allsource.NewES256AssertionProvider(
	pem, "my-service", "my-tenant", "registered-kid", "https://api.all-source.xyz",
)
if err != nil {
	return err
}
client := allsource.New("", "https://api.all-source.xyz", allsource.WithCredentialProvider(provider))
```

### allsource-mcp (remote mode)

```bash
allsource-mcp --remote https://api.all-source.xyz
```

with these environment variables:

| Variable | Value |
|---|---|
| `ALLSOURCE_CLIENT_SIGNING_KEY` | the PEM itself, or a path to it |
| `ALLSOURCE_CLIENT_ID` | the registered `client_id` |
| `ALLSOURCE_TENANT_ID` | the tenant |
| `ALLSOURCE_CLIENT_KID` | the kid from registration |
| `ALLSOURCE_ASSERTION_AUDIENCE` | optional; defaults to `https://api.all-source.xyz` |

See [ALLSOURCE_MCP.md](ALLSOURCE_MCP.md#remote-gateway).

### Without an SDK

Mint the token yourself with any JOSE library:

- header: `{"alg":"ES256","typ":"JWT","kid":"<kid>"}`
- claims: `iss` = `client_id`, `sub` = tenant, `aud` = the audience as one
  string (an array is refused), `iat` = now, `exp` at most 60 s after `iat`,
  `jti` = a unique id per token
- signature: ES256 over the P-256 key, in JOSE (r || s) form, not DER

`jti` is logged for audit and not checked for reuse, so a token can be cached
and reused until shortly before `exp`. The Rust SDK reuses it until 15 seconds
before expiry.

Fail the service's boot when the key is missing or unreadable, rather than
starting without a credential.

## 5. Rotate

A registered key can register its own successor, so a service can rotate on a
schedule with nobody signed in. The request carries the ordinary assertion
signed with the current key (kid1) as the bearer, plus two proofs over the same
claims, one signed by kid1 and one signed by the new key (kid2):

| Proof claim | Value |
|---|---|
| `iss`, `sub` | the `client_id` and the tenant |
| `aud` | the assertion audience plus `/client-keys/rotate` |
| `parent_kid`, `successor_kid` | kid1 and kid2 |
| `scopes` | kid2's scopes, a subset of kid1's |
| `revoke_self` | `true` to revoke kid1 in the same call |
| `jti`, `iat`, `exp` | a fresh id; `exp - iat` at most 60 s |

Header: `{"alg":"ES256","typ":"JWT","kid":"<signing kid>"}`.
`POST /api/v1/tenants/$TENANT/client-keys` with
`{"jwk": <kid2 public JWK>, "parent_proof": …, "successor_proof": …}`.
Each SDK has a call that builds both proofs from the two PEMs; the shared
fixture is `sdks/rust/tests/fixtures/client_key_proofs.json`.

Routine rotation:

1. Register kid2 with proofs signed by kid1 and kid2.
2. Wait 30 seconds.
3. Switch every instance to the new PEM and kid2.
4. Wait 90 seconds (60 s assertion lifetime plus 30 s skew).
5. Revoke kid1 from kid1 itself: `DELETE /api/v1/tenants/$TENANT/client-keys/$KID1`
   with a kid1 assertion as the bearer and an `AllSource-Key-Proof` header
   holding a proof signed by kid1 (`iss`, `sub`, `aud` = audience plus
   `/client-keys/revoke`, `kid`, `jti`, `iat`, `exp`).

Rules the gateway enforces:

- kid2 inherits kid1's `client_id`; its scopes never exceed kid1's.
- A key must be an hour old to register a successor, and has at most one active
  successor. A successor can rotate only after its own parent is revoked, so a
  lineage holds at most two active keys.
- A proof's `jti` works once (`409 proof_replayed`); a retry signs a new proof.
- A key registered from a JWKS (section 6) rotates by changing the JWKS.
- Key and JWKS writes are limited to 8 per tenant per 24 hours.

A revocation is permanent: the same key cannot be registered again. On a leaked
key, revoke first and skip the waits. The owner's revoke reaches every successor
the key registered, even through keys that already revoked themselves: on the
dashboard, **Revoke** on an active key also revokes its successors, and
**Revoke successors** on a revoked key revokes the successors it left behind
(`DELETE …/client-keys/$KID?cascade=true`).

## 6. Register from a JWKS URL

A service that already publishes a JWKS can have AllSource pick its keys up.
The owner sets the source on the dashboard's Client Keys page, or:

```bash
curl -sS -X PUT "https://api.all-source.xyz/api/v1/tenants/$TENANT/client-key-source" \
  -H "Authorization: Bearer $OWNER_SESSION" -H 'Content-Type: application/json' \
  -d '{"jwks_uri":"https://keys.example.com/.well-known/jwks.json","client_id":"my-service","scopes":["events:read"],"revoke_missing":false}'
```

AllSource fetches the URL every hour and on `POST …/client-key-source/sync`
(once a minute). Each new P-256 key in it is registered with the source's
`client_id` and scopes, as if the owner had registered it. Verification never
reads the URL: if it is down, keys already registered keep working and new ones
wait for the next successful fetch. `GET …/client-key-source` shows the last
sync's outcome.

- The URL must be `https` with a host name that resolves to a public address.
  Redirects are not followed; the document must answer within 5 s and be at most
  64 KiB with at most 20 keys.
- The publisher's `kid` is ignored. Each key is registered under its RFC 7638
  thumbprint, and assertions must carry that thumbprint as `kid`.
- A key with `use` other than `sig` or `alg` other than `ES256` is skipped. A
  document containing any private key (`d`) is refused whole.
- With `revoke_missing: true`, a key that disappears from a successful fetch is
  revoked. A failed fetch, an empty document or a changed URL never revokes.
  Revocation is permanent, so publish a new key rather than restoring an old one.
- `DELETE …/client-key-source` stops syncing; registered keys stay.

A tenant with no owner account (a service tenant) is set up by a platform
operator on admin.all-source.xyz: **Tenants → Create tenant**
(`POST /api/v1/admin/tenants`), then on the
tenant's page **JWKS source → Set source** and **Sync now**. The operator
routes are the same under `/api/v1/admin/tenants/$TENANT/client-key-source`
and record `updated_by: operator:<id>`; owner and operator share the
once-a-minute sync spacing.

## Signing grants

A registered client key's ADR-022 scopes do not cover signing. To file or
approve signature requests ([approval-gated signing](APPROVAL_GATED_SIGNING.md)),
the owner grants the key a role in Core with `tooling/signing-admin`, naming
its `client_id` and its `kid` (the JWK thumbprint). A grant belongs to one
thumbprint: after rotating a key (section 5), the owner grants the new
thumbprint before the old one is revoked, or signing calls from the new key
answer `403 signing_role_required`. Cancel matches by `client_id`, so the
rotated key still cancels requests its predecessor filed. See the
[signing KMS runbook](../runbooks/SIGNING_KMS.md#5-grants).

## 7. Troubleshoot

Every refusal has the body `{"error", "reason", "message"}`.

| reason | Status | Meaning | Fix |
|---|---|---|---|
| `asserted_signature` | 401 | malformed token or `kid`, missing `jti`, or the signature does not verify with the registered key | sign with the key that was registered; check the kid |
| `asserted_audience` | 401 | `aud` is not the single configured string | set the audience to the gateway's `ALLSOURCE_ASSERTION_AUDIENCE` |
| `asserted_skew` | 401 | `iat`/`nbf` more than 30 s in the future, or `exp - iat` over 60 s | fix the clock or the token lifetime |
| `asserted_expired` | 401 | `exp` missing or more than 30 s past | mint a fresh assertion |
| `asserted_unregistered` | 401 | no registration for (tenant, kid), or `iss`/`sub` mismatch | register the key, or fix `client_id` and tenant; wait 30 s after registering |
| `asserted_revoked` | 401 | the kid was revoked | rotate to a new key |
| `asserted_unavailable` | 503 | the gateway cannot read registrations and has no recent good read | retry after the `Retry-After` (5 s) |
| `scope` | 403 | the registration's scopes do not cover the route | register a key with the needed scopes |
| `legacy_key_sunset` | 401 | a managed onboarding key with no registration record, used after `ALLSOURCE_LEGACY_KEY_SUNSET` | move to a registered client key or a dashboard key; without dashboard access, ask an operator for an owner invitation or a replacement managed key |

The Query Service nests `reason` and `message` under `error` for
`legacy_key_sunset`. More detail: [TROUBLESHOOTING.md](TROUBLESHOOTING.md#client-assertion-and-legacy-key-refusals).

### Refusals on the key-management routes

These routes answer `{"error", "message"}`.

| error | Status | Meaning |
|---|---|---|
| `owner_required` | 403 | not the tenant's team administrator, or a session for another tenant |
| `own_key_only` | 403 | a key acting on another kid or tenant |
| `scope_escalation` | 403 | successor scopes exceed the parent's |
| `invalid_jwk`, `private_key_refused`, `invalid_client_id`, `invalid_scopes`, `invalid_proof`, `invalid_source`, `invalid_request` | 400 | the body or a proof failed its checks |
| `kid_revoked`, `kid_conflict` | 409 | the key was revoked, or is registered with another client or scopes |
| `successor_exists`, `lineage_active`, `parent_is_jwks`, `proof_replayed` | 409 | a rotation rule (section 5) |
| `sync_in_progress` | 409 | a JWKS sync of this source is already running on another machine |
| `key_history_full` | 409 | the tenant's key history is full; ask an operator |
| `authority_conflict` | 409 | concurrent writes; retry |
| `source_limit` | 409 | the platform's JWKS source limit is reached |
| `team_has_admin` | 409 | (operator) an owner invitation on a tenant that has an owner |
| `rotation_too_soon`, `sync_too_soon`, `key_write_rate` | 429 | a rate rule |
| `authority_unavailable` | 503 | Core cannot answer; retry after `Retry-After` |
