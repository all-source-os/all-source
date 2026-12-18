# Approval-gated signing

AllSource signs a payload with a tenant's Ed25519 key only after a human
approves that exact payload. An agent can file a request; it cannot obtain a
signature on its own. The design is
[ADR-026](../adr/026-approval-gated-signing.md); operating the keys is in the
[signing KMS runbook](../runbooks/SIGNING_KMS.md).

## The flow

```mermaid
sequenceDiagram
  participant A as Agent or service (request key)
  participant G as Gateway (api.all-source.xyz)
  participant C as Home Core
  participant H as Consumer admin page (approve key)
  A->>G: POST /api/v1/signing/requests {digest, size, purpose, subject}
  G->>C: + caller token (client_id, thumbprint)
  C-->>A: 201 {request_id, state: pending}
  H->>G: POST /requests/{id}/approve {digest, payload, approver}
  G->>C: + caller token
  C->>C: payload hashes to digest, approver holds approve, key active
  C-->>H: 200 {state: issued, signature, public_key}
```

1. A client key with the `request` grant files a request naming a key alias,
   the payload's lowercase hex SHA-256 and its length. Core stores the digest,
   never the payload.
2. A different client key with the `approve` grant, used by the consumer only
   from an authenticated human session, approves: it resends the exact payload
   bytes. Core checks that they hash to the requested digest, signs them (pure
   Ed25519, no prehash), and records approval and signature as one event.
3. Anyone with a grant reads the request back: `issued` carries `signature`
   and `public_key` (standard base64).

A request is `pending` until it is `issued`, `rejected`, `cancelled` or
`expired`. It expires 72 hours after filing unless `expires_in_seconds` (60 to
604,800) says otherwise, and every reader sees `expired` the moment it passes,
before Core's sweeper records it.

## Roles

Core keeps the grants; the gateway only proves which registered client key
made a call. A grant names one client key by `client_id` and the RFC 7638
thumbprint of its JWK.

| Role | Allows |
|---|---|
| `request` | file, cancel (any key of the same `client_id` as the requester), read |
| `approve` | approve, reject, read |
| `read` | read requests and keys |

One `client_id` never holds both `request` and `approve`: Core refuses the
second grant with `409 grant_conflict`. Only the owner changes grants, with
`tooling/signing-admin` and an offline key. Dashboard sessions, operator
tokens, `ask_` keys and managed keys reach no signing route.

Rotating a client key needs a new grant for the new thumbprint (see
[registered client keys](REGISTERED_CLIENT_KEYS.md#signing-grants)).

## What AllSource guarantees about the human

AllSource guarantees that no signature exists without an approval by a key
holding the `approve` grant, whose `client_id` holds no `request` grant,
proven by the gateway, bound to this request and digest, and recorded with the
approver the consumer named. The approver's `subject`, `display` and
`session_kind: "human"` are asserted by the consumer: AllSource cannot see the
consumer's user session. Keeping the approve key on code paths reached only
from an authenticated human session is the consumer's job. A consumer that
wants no agent path to it runs the approve key where no agent or MCP ingress
reaches.

## Calling it from an SDK

All four SDKs expose the request routes. TypeScript:

```ts
const { request } = await client.fileSignatureRequest({
  keyAlias: "longhand-skills",
  payloadDigest: sha256Hex(bytes),
  payloadSize: bytes.length,
  purpose: "longhand.skill.publish",
  subject: "pr-summary@1.2.0",
  onBehalfOf: { subject: userId, kind: "agent" },
  clientRequestId: `longhand.skill.publish:pr-summary@1.2.0:${sha256Hex(bytes)}`,
});

// Later, from the human's session, with the approve key's client:
const issued = await approver.approveSignatureRequest(request.request_id, {
  payloadDigest: request.payload_digest,
  payload: bytes,
  approver: { subject: adminId, display: adminEmail, sessionKind: "human" },
});
```

Go (`FileSignatureRequest`, `ApproveSignatureRequest`), Python
(`file_signature_request`, `approve_signature_request`) and Rust
(`file_signature_request`, `approve_signature_request` on `QueryClient`)
follow the same shape. Shared behaviour, pinned by
`sdks/contract/fixtures/signing_*.json`:

- A filing with a `client_request_id` that matches a pending request with the
  same fields returns that request (`created: false`).
- Approve, reject and cancel are never retried. A filing is resent once after
  `Retry-After` on `429 signing_rate_limited`.

The AllSource MCP server offers `signing_file_request`,
`signing_get_request`, `signing_list_requests` and `signing_cancel_request`
when its operator sets `ALLSOURCE_SIGNING_TOOLS=true` with a client key that
holds the `request` grant. It has no approve or reject tool.

## Limits

- At most 100 pending requests per tenant (`429 signing_pending_limit`).
- At most 60 signing writes (file, approve, reject, cancel) per client key
  (tenant and `client_id`) per minute on each gateway machine (`429 signing_rate_limited`, `Retry-After`).
- `payload_size` 1 byte to 4 MiB; the approve body at most 6 MiB.
- `purpose`, `subject` and `on_behalf_of.subject`: 1 to 128 printable ASCII.

## Error codes

Every refusal is `{"error": "<code>", "message": "..."}`.

| Status | Code | When |
|---|---|---|
| 400 | `invalid_digest` | digest not 64 lowercase hex |
| 400 | `invalid_payload` | payload not standard base64 |
| 400 | `invalid_payload_size` | `payload_size` outside 1 byte to 4 MiB |
| 400 | `invalid_seed` | imported seed not base64 of 32 bytes |
| 400 | `invalid_label` | a label, role or approver field out of bounds |
| 400 | `invalid_expiry` | `expires_in_seconds` outside 60 to 604,800 |
| 403 | `signing_credential_refused` | anything but a registered client key assertion on a request route |
| 403 | `caller_token_required` | the gateway's caller token is missing or does not match the call |
| 403 | `signing_role_required` | the key lacks the route's grant |
| 403 | `approver_not_human` | `approver.session_kind` is not `human` |
| 403 | `not_requester` | cancel by another `client_id` |
| 403 | `assertion_replayed` | a client assertion reused for a second signing write |
| 403 | `signing_admin_required` | admin route without a valid, unused signing-admin token |
| 404 | `request_not_found`, `key_not_found` | unknown, or another tenant's |
| 409 | `digest_mismatch` | approve or reject digest, or payload length or hash, differs |
| 409 | `request_not_pending` | already decided |
| 409 | `client_request_id_reused` | the id names a different pending request |
| 409 | `alias_taken` | create or import with an existing alias |
| 409 | `grant_conflict` | one `client_id` would hold `request` and `approve` |
| 409 | `key_disabled` | key disabled at filing or approval |
| 409 | `read_only` | signing write on a follower |
| 410 | `request_expired` | past `expires_at` |
| 413 | `payload_too_large` | body over the route limit, or payload over 4 MiB |
| 429 | `signing_pending_limit` | 100 pending requests |
| 429 | `signing_rate_limited` | over 60 writes per minute |
| 503 | `signing_unconfigured` | caller or signing-admin keys missing |
| 503 | `kms_unavailable` | no master key or no system store, or a key that does not unwrap |
| 503 | `home_core_unknown` | the tenant's home region could not be resolved |
