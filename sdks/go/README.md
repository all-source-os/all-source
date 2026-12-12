# allsource-go

Go client for the [AllSource Event Store](https://all-source.xyz) API.

## Installation

```bash
go get github.com/all-source-os/allsource-go
```

## Authentication

### API key

Get a key from your dashboard at [all-source.xyz](https://all-source.xyz) (Settings → API Keys) or mint one via `POST /api/v1/auth/api-keys`. The SDK sends it on every request in both `Authorization: Bearer <key>` (read by the gateway) and `X-API-Key` (read first by the Query Service).

```go
client := allsource.New(os.Getenv("ALLSOURCE_API_KEY"), "https://api.all-source.xyz")
```

### Registered client key (ES256)

Registering a key, computing its kid and rotating it: [the registered client keys guide](https://github.com/all-source-os/all-source/blob/main/docs/guides/REGISTERED_CLIENT_KEYS.md).

A service can instead sign a short-lived ES256 assertion with a P-256 private
key whose public half is registered on the tenant. The tenant's owner registers
it from the dashboard's Client Keys page or `POST /api/v1/tenants/:id/client-keys`;
the key then rotates and revokes itself (below), and the operator routes stay as
the override ([ADR-022](../../docs/adr/022-tenant-self-serve-client-keys.md)). See
[`docs/runbooks/CLIENT_KEY_ROTATION.md`](../../docs/runbooks/CLIENT_KEY_ROTATION.md)
and the design in
[`docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md`](../../docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md).
Role and scopes come from the registration, not the token.

```go
pemKey, err := os.ReadFile("client-key.pem") // PKCS#8 PEM, P-256
if err != nil {
	log.Fatal(err)
}
signer, err := allsource.NewES256AssertionProvider(
	pemKey,
	"my-service",                       // client id, sent as iss
	"my-tenant",                        // tenant id, sent as sub
	os.Getenv("ALLSOURCE_CLIENT_KID"),  // RFC 7638 thumbprint of the registered public key
	allsource.DefaultAssertionAudience, // must equal the gateway's ALLSOURCE_ASSERTION_AUDIENCE
)
if err != nil {
	log.Fatal(err) // bad key or missing argument
}
client := allsource.New("", "https://api.all-source.xyz", allsource.WithCredentialProvider(signer))
```

Each assertion lives 60 seconds and is reused until 15 seconds before it
expires. The provider is asked on every request attempt, retries included, so
a retry never carries an expired token. On this path the SDK sends only
`Authorization: Bearer <assertion>` and no `X-API-Key`: only the gateway
verifies assertions. `allsource.JWKThumbprint(&key.PublicKey)` computes the
`kid` from a public key.

Any `CredentialProvider` works, for example a token fetched from your own
secret store:

```go
client := allsource.New("", baseURL, allsource.WithCredentialProvider(
	allsource.CredentialProviderFunc(func(ctx context.Context) (string, error) {
		return tokens.Current(ctx)
	}),
))
```

A provider error fails the request with a `*allsource.CredentialError` before
anything is sent, and is not retried.

### Rotating and revoking a key with the key itself

A registered key can register its own successor and revoke itself, with no
operator ([ADR-022](../../docs/adr/022-tenant-self-serve-client-keys.md)). The
rotation sends `POST /api/v1/tenants/{tenant}/client-keys` with the parent's
assertion as the bearer and `{jwk, parent_proof, successor_proof}`: one claim
set (`aud` `<audience>/client-keys/rotate`, `parent_kid`, `successor_kid`,
`scopes`, `revoke_self`, `jti`, `iat`, `exp`) signed by each key. The successor
inherits the parent's client id; `scopes` must be a non-empty subset of the
parent's. Self-revocation sends `DELETE /api/v1/tenants/{tenant}/client-keys/{kid}`
with an `AllSource-Key-Proof` header and never revokes successors. Routine
rotation: register kid2, wait 30 s, switch to kid2, wait 90 s, revoke kid1.
Every attempt mints new proofs, so a retry is never refused as `proof_replayed`.

```go
kid1, _ := allsource.NewES256AssertionProvider(pem1, "my-service", "my-tenant", "kid1", allsource.DefaultAssertionAudience)
kid2, _ := allsource.NewSuccessorKey(pem2)
rotated, err := client.RotateClientKey(ctx, kid1, kid2, []string{"events:read"}, false)
// rotated.Kid == kid2.Kid(). Switch to kid2, wait 90 s, then:
_, err = client.RevokeOwnClientKey(ctx, kid1)
```

A refusal is an `*APIError` whose `Code` is the gateway's code
(`scope_escalation`, `rotation_too_soon`, `successor_exists`, `lineage_active`,
`parent_is_jwks`, `proof_replayed`, `own_key_only`, `key_write_rate`, ...).

### Legacy key sunset

When the gateway's `ALLSOURCE_LEGACY_KEY_SUNSET` date has passed, a managed
onboarding key with no registration record is refused with
`401 legacy_key_sunset` (`apiErr.IsLegacyKeySunset()`). Dashboard keys keep
working. Register a client key, or create a dashboard key.

## Quickstart

```go
package main

import (
	"context"
	"fmt"
	"log"

	allsource "github.com/all-source-os/allsource-go"
)

func main() {
	client := allsource.New("as_your_api_key", "https://api.all-source.xyz")

	ctx := context.Background()

	// Ingest an event
	event, err := client.Ingest(ctx, "user.signup", "user-123", map[string]any{
		"plan": "pro",
		"source": "web",
	})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("Ingested event: %s\n", event.EventID)

	// Query events
	result, err := client.Query(ctx, allsource.QueryOptions{
		EventType: "user.signup",
		Limit:     10,
	})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("Found %d events\n", result.Count)
}
```

## Latest state

Read one entity's folded state without its history. Pass the `ETag` back as
`IfNoneMatch`; an unchanged state returns `ErrNotModified` and no body.

```go
st, err := client.EntityState(ctx, "skill:abc", allsource.EntityStateOptions{})
// later
_, err = client.EntityState(ctx, "skill:abc", allsource.EntityStateOptions{IfNoneMatch: st.ETag})
if errors.Is(err, allsource.ErrNotModified) {
	// st is still current
}
```

`Query` results carry `EntityVersion` when the query filters by entity, and
`QueryOptions.IfNoneMatch` makes a query conditional too.

## Views

A view is a declarative read model. You define it; the Query Service folds it
from the event feed and AllSource stores the rows.

```go
_, err := client.DefineView(ctx, "ops_status", allsource.ViewDefinition{
	Source: allsource.ViewSource{Prefixes: []string{"ops.probe."}},
	Key:    "{payload.probe}:{day:timestamp}",
	Ops: []allsource.ViewOp{
		{On: "ops.probe.observed", When: map[string]any{"payload.ok": true}, Increment: map[string]int64{"ok": 1}},
		{On: "ops.probe.observed", Max: map[string]any{"last_seen_at": "timestamp"}},
	},
})

row, err := client.Latest(ctx, "ops_status", "probe-a:2026-10-27", allsource.LatestOptions{})

for row, err := range client.LatestMany(ctx, "ops_status", allsource.LatestManyOptions{Prefix: "probe-a:"}) {
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(row.Key, row.State)
}
```

`Sync` keeps a local copy current: a snapshot of every page, then a
long-polled changes loop. Store `Checkpoint` after applying a batch whose
`Snapshotting` is false, and pass it back to resume. A view reset re-runs the
snapshot (that batch has `Reset` set), and a `429` or `503` with `Retry-After`
is waited out. The HTTP client timeout must exceed `Wait`.

```go
err := client.Sync(ctx, "ops_status", allsource.SyncOptions{Checkpoint: stored, Wait: 20 * time.Second},
	func(b allsource.SyncBatch) error {
		if b.Reset {
			clear(rows)
		}
		for _, r := range b.Upserts {
			rows[r.Key] = r.State
		}
		for _, k := range b.Deletes {
			delete(rows, k)
		}
		if !b.Snapshotting {
			saveCheckpoint(b.Checkpoint)
		}
		return nil
	})
```

`GetView`, `ListViews` and `DeleteView` manage definitions.

## Event feed and read models

`Feed` pages through the tenant's event feed; resume from `page.Next()`. An
`*EpochChangedError` means the feed generation changed: rebuild from position
0 of the new epoch and commit with `Reset`. `ReadModel(name).Page` and
`.Commit` read and write a read model; a stale `ExpectedRevision` returns a
`*VersionConflictError`.

## Error Handling

API errors are returned as `*allsource.APIError` with helper methods.
`Reason` carries the gateway's cause for an auth denial (for example
`legacy_key_sunset`, `asserted_expired`, `asserted_unregistered`):

```go
_, err := client.Ingest(ctx, "user.signup", "user-123", data)
if err != nil {
	var apiErr *allsource.APIError
	if errors.As(err, &apiErr) {
		switch {
		case apiErr.IsLegacyKeySunset():
			log.Fatal("Key retired: register a client key or create a dashboard key")
		case apiErr.IsAssertionDenied():
			log.Fatalf("Client assertion refused: %s", apiErr.Reason)
		case apiErr.IsUnauthorized():
			log.Fatal("Invalid API key")
		case apiErr.IsRateLimited():
			log.Println("Rate limited, retrying...")
		case apiErr.IsNotFound():
			log.Println("Resource not found")
		case apiErr.IsForbidden():
			log.Println("Insufficient permissions")
		default:
			log.Printf("API error %d: %s", apiErr.StatusCode, apiErr.Message)
		}
	}
}
```

## Query Options

```go
result, err := client.Query(ctx, allsource.QueryOptions{
	EventType: "order.placed",     // Filter by event type
	EntityID:  "order-456",        // Filter by entity ID
	Start:     "2026-01-01T00:00:00Z", // Start of time range (ISO-8601)
	End:       "2026-02-01T00:00:00Z", // End of time range (ISO-8601)
	Limit:     50,                 // Max results
	Offset:    10,                 // Skip first N results
})
```

## Custom HTTP Client

```go
httpClient := &http.Client{Timeout: 60 * time.Second}
client := allsource.New("as_key", "https://api.all-source.xyz", allsource.WithHTTPClient(httpClient))
```
