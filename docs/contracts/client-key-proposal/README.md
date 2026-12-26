# Client-key proposal link

An AI agent can prepare a client-key registration, but only the tenant's owner,
signed in to the dashboard, can make it ([ADR-022](../../adr/022-tenant-self-serve-client-keys.md)).
The MCP tools `client_key_propose` and `client_key_source_propose`
(`apps/mcp-server-elixir/lib/mcp_server_elixir/protocol/client_key_tools.ex`)
validate the agent's input and return a link. The dashboard page
`/dashboard/client-keys` (`apps/web/src/lib/client-keys.ts`, `parseProposal`)
reads the link, validates it again, and fills the form. Nothing is registered
until the owner clicks **Register key** or **Add source**.

## Format, version 1

```
https://all-source.xyz/dashboard/client-keys?propose=<param>
```

`<param>` is the base64url encoding (RFC 4648 §5, no padding) of UTF-8 JSON,
at most 2048 characters. One of:

```json
{"v":1,"kind":"client_key","client_id":"billing-worker","scopes":["events:read"],
 "jwk":{"kty":"EC","crv":"P-256","x":"<43 chars>","y":"<43 chars>"}}
```

```json
{"v":1,"kind":"jwks_source","jwks_uri":"https://keys.example.com/.well-known/jwks.json",
 "client_id":"billing-worker","scopes":["events:read"],"revoke_missing":false}
```

## Rules both sides enforce

| Field | Rule |
|---|---|
| `v` | `1`; anything else is refused |
| `client_id` | 1-200 characters from `A-Z a-z 0-9 . _ @ : / -` (the Control Plane's rule) |
| `scopes` | non-empty subset of `events:read`, `events:write`, `queries:execute`, `projections:read`, `projections:write`, `schemas:read`, `schemas:write` |
| `jwk` | `kty` `EC`, `crv` `P-256`, `x` and `y` 32 bytes base64url; no private member (`d`, `p`, `q`, `dp`, `dq`, `qi`, `oth`, `k`) |
| `jwks_uri` | `https`, with a host name, no user info, at most 2048 characters |

The MCP tool refuses private key material outright and tells the agent to
treat that key as exposed. The link carries no free text from the agent, so the
page shows nothing the agent wrote except the fields above.

The Control Plane still checks everything on the owner's request (curve point,
thumbprint, public address for the JWKS host); the link is a convenience, not a
grant.

## Fixtures

[`fixtures.json`](fixtures.json) holds links with their decoded proposals. The
MCP test suite asserts that its tools produce exactly these `param` values; the
web test suite asserts that `parseProposal` accepts them.
