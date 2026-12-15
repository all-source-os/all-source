# better-auth-allsource

[![Crates.io](https://img.shields.io/crates/v/better-auth-allsource.svg)](https://crates.io/crates/better-auth-allsource)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](../../LICENSE)

Event-sourced authentication persistence for [better-auth-rs](https://crates.io/crates/better-auth-core), powered by [Allsource](https://github.com/all-source-os/all-source).

Instead of storing auth state in a traditional database, every create, update, and delete becomes an immutable event in Allsource's event store. You get full audit history, time-travel debugging, and crash-safe durability — all with sub-millisecond read performance.

## Quick Start

Add to your `Cargo.toml`:

```toml
[dependencies]
better-auth-allsource = "0.15"
better-auth-core = "0.10"
```

Wire it up:

```rust
use better_auth_allsource::AllsourceAuthAdapter;
use better_auth_core::BetterAuth;

let adapter = AllsourceAuthAdapter::new(
    "http://localhost:3900",  // Allsource Core (event store)
    "http://localhost:3902",  // Allsource Query Service
    "ask_your_api_key",      // API key
);

let auth = BetterAuth::builder()
    .database(adapter)
    .secret("your-secret-key")
    .build()
    .await?;
```

That's it. All 10 `DatabaseAdapter` sub-traits are implemented — users, sessions, accounts, organizations, members, invitations, verification tokens, two-factor auth, API keys, and passkeys all work out of the box.

### Upgrading from 0.14

Use Better Auth Core 0.10 with adapter 0.15. Existing session tokens and auth event streams stay in place. Session, sign-in account, and verification lookups honor deletion markers that lack lookup fields.

Verification consumption requires an AllSource endpoint that honors version-checked appends. Switch verification consumers together: the atomic guarantee applies only to clients that use the conditional write. Keep existing event streams if rolling back binaries.

### Upgrading: email case

Email lookups and email uniqueness ignore case for every user. Each user event that carries an email also carries `emailNormalized` (the trimmed, lowercased address).

Every writer of auth users must run this version before the backfill. An older writer appends user events without `emailNormalized`. The backfill fails with a conflict naming a user it sees updated by an older writer after its sweep started. It cannot see users an older writer creates after the sweep's read, or an older write landing after its own append, so upgrading every writer first is required, not optional. Call the backfill once at startup, after the upgrade and after every writer runs this version:

```rust,ignore
let report = adapter.backfill_normalized_emails().await?;
```

The backfill appends `emailNormalized` to each live user written before this version. It reads the `auth.user.` type once and returns `EmailBackfill` counts. It fails with `Truncated` past 100,000 user events rather than skipping users. Each append is conditional on the version it read, so reruns and concurrent runs are safe: a user already carrying the field is skipped.

Until the backfill has run, a legacy user is found only by an exact-case match on `email`: a user stored in lowercase is missed by a lookup typed in mixed case, and the reverse holds for a user stored in mixed case. A lookup reads `emailNormalized` and then the typed address on `email`, so a miss is two filtered reads in any case, and a candidate matched by both reads costs one entity read. Rolling back to an older binary drops `emailNormalized` from users that binary updates, so rerun the backfill after upgrading again.

### With a registered client key

Against the hosted gateway, the adapter can sign every request with a P-256 key that an AllSource operator registered on your tenant, instead of holding a long-lived API key. `AllsourceAuthAdapter::with_credential_provider` asks its provider for the bearer before every request. The adapter does not depend on the `allsource` SDK, so add it with the `es256-assertion` feature and wrap its `Es256AssertionProvider` in a closure:

```toml
[dependencies]
allsource = { version = "0.30", features = ["es256-assertion"] }
better-auth-allsource = "0.15"
```

```rust,ignore
use allsource::{CredentialProvider as _, Es256AssertionProvider};
use better_auth_allsource::AllsourceAuthAdapter;

let provider = Es256AssertionProvider::from_pkcs8_pem(
    &std::fs::read("client-key.pem")?,
    "my-auth-service",            // client id: the assertion's iss
    "my-tenant",                  // tenant: the assertion's sub
    "registered-kid",             // RFC 7638 thumbprint returned at registration
    "https://api.all-source.xyz", // the gateway's ALLSOURCE_ASSERTION_AUDIENCE
)?;

let adapter = AllsourceAuthAdapter::with_credential_provider(
    "https://api.all-source.xyz",
    "https://api.all-source.xyz",
    move || provider.bearer().map_err(|e| e.to_string()),
);
```

The provider mints a 60-second ES256 assertion and reuses it until 15 seconds before it expires, so a cached token is never sent stale. Only the gateway verifies assertions: point both URLs at it, not at Core or the Query Service directly. Registration is operator-only; see [`docs/runbooks/CLIENT_KEY_ROTATION.md`](../../docs/runbooks/CLIENT_KEY_ROTATION.md). A failing provider surfaces as `AllsourceAuthError::Api` with status `0`, before any request is sent.

API keys minted by the old onboarding flow (HS256 keys with no registration record) are refused with `401` and reason `legacy_key_sunset` once the gateway's `ALLSOURCE_LEGACY_KEY_SUNSET` passes. Dashboard-created keys and registered client keys keep working.

## How It Works

Each auth entity maps to an Allsource event stream:

| Entity | Entity ID Pattern | Event Types |
|---|---|---|
| User | `auth-user:{id}` | `auth.user.created`, `auth.user.updated`, `auth.user.deleted` |
| Session | `auth-session:{token}` | `auth.session.created`, `auth.session.updated`, `auth.session.expiry_updated`, `auth.session.deleted` |
| Account | `auth-account:{id}` | `auth.account.created`, `auth.account.updated`, `auth.account.deleted` |
| Verification | `auth-verification:{id}` | `auth.verification.created`, `auth.verification.consumed`, `auth.verification.deleted` |
| Organization | `auth-org:{id}` | `auth.org.created`, `auth.org.updated`, `auth.org.deleted` |
| Member | `auth-member:{id}` | `auth.member.created`, `auth.member.updated`, `auth.member.deleted` |
| Invitation | `auth-invitation:{id}` | `auth.invitation.created`, `auth.invitation.updated`, `auth.invitation.deleted` |
| Two-Factor | `auth-2fa:{id}` | `auth.two_factor.created`, `auth.two_factor.updated`, `auth.two_factor.deleted` |
| API Key | `auth-apikey:{id}` | `auth.api_key.created`, `auth.api_key.updated`, `auth.api_key.deleted` |
| Passkey | `auth-passkey:{id}` | `auth.passkey.created`, `auth.passkey.updated`, `auth.passkey.deleted` |

**Event pattern:**
- **Create/Update** — appends a full-state snapshot as the event payload
- **Delete** — appends a `{ "_deleted": true }` marker event
- **Read** — fetches the latest event for the entity and deserializes the payload

This means every auth state change is preserved as an immutable event. You can reconstruct any entity's full history by querying its event stream.

### Read cost

Every read carries `x-allsource-caller: better_auth.<entity>` (`better_auth.member`, `better_auth.session`, …), so the gateway's egress dashboard and Core's `read_costs` attribute it. `with_caller_prefix("myapp.auth")` replaces `better_auth`; the prefix must match `^[a-z][a-z0-9_.]*$` or the gateway counts the read as `invalid`.

The adapter remembers each answer's `ETag` and revalidates with `If-None-Match`, so an unchanged answer is a `304` with no body. Answers over 64 events and reads past the 4,096 most recent are not kept.

`with_read_ttl(Duration)` goes further: an answer younger than the TTL is served without a request. A write through the adapter clears the cache at once. A write from another process, such as a second replica, becomes visible after at most the TTL, so keep it short (a few seconds) where a revoked session or removed member must stop working promptly.

```rust,ignore
let adapter = AllsourceAuthAdapter::new(core_url, query_url, api_key)
    .with_read_ttl(std::time::Duration::from_secs(2));
```

## Features

- **Full `DatabaseAdapter` coverage** — all 10 sub-traits (`UserOps`, `SessionOps`, `AccountOps`, `VerificationOps`, `OrganizationOps`, `MemberOps`, `InvitationOps`, `TwoFactorOps`, `ApiKeyOps`, `PasskeyOps`)
- **Event-sourced audit trail** — every auth mutation is an immutable event with timestamp
- **Durable storage** — Allsource Core persists events via WAL + Parquet with CRC32 checksums
- **Fast reads** — latest-state queries hit Allsource's in-memory DashMap (11.9us p99)
- **Soft deletes** — deletion markers preserve history; entities can be restored
- **Field-based search** — find users by email, accounts by provider, sessions by user ID, etc.
- **TLS support** — `rustls` (default) or `native-tls` feature flags

## TLS Configuration

```toml
# Default: rustls
better-auth-allsource = "0.15"

# Or use native-tls
better-auth-allsource = { version = "0.15", default-features = false, features = ["native-tls"] }
```

## Architecture

```
┌─────────────────────────────────────────────┐
│          your application                   │
│                                             │
│  BetterAuth ──► AllsourceAuthAdapter        │
│                    │                        │
│                    ├── writes ──► Core :3900 │
│                    │             (WAL+Parquet)
│                    └── reads ──► QS   :3902 │
│                                  (queries)  │
└─────────────────────────────────────────────┘
```

Writes go directly to Allsource Core (the event store). Reads go through the Query Service, which handles auth validation and query routing. Both are part of the [Allsource](https://github.com/all-source-os/all-source) platform.

## Storing password hashes

better-auth-core 0.10 reads a password hash from two places, and the adapter stores both:

- **`User.metadata.password_hash`** (`better_auth_core::PASSWORD_HASH_KEY`). The email/password plugin writes the hash here on sign-up, and `AuthUser::password_hash` reads it back on sign-in. Use the plugin and nothing else is needed.
- **`Account.password`**, for credentials you create yourself (`AccountOps::create_account` takes a `password: Option<String>` field).

```rust
use better_auth_core::types::{CreateAccount, CreateUser};

let user = db.create_user(CreateUser::new().with_email(&email)).await?;

db.create_account(CreateAccount {
    account_id: user.id.clone(),
    provider_id: "credential".to_string(),
    user_id: user.id.clone(),
    password: Some(password_hash), // <- canonical home for the hash
    access_token: None,
    refresh_token: None,
    id_token: None,
    access_token_expires_at: None,
    refresh_token_expires_at: None,
    scope: None,
}).await?;
```

`User.metadata` is for application-specific data (theme prefs, feature flags, etc.). Since v0.14.10 the adapter:

- **round-trips `User.metadata` losslessly** through the event payload (previously dropped because of upstream `#[serde(skip)]` — see issue #187), so genuine app metadata survives create/update/read
- **rejects** `create_user` / `update_user` whose `metadata` contains a `password`, `passwordHash`, `passwd`, `hashed_password`, or `hashedPassword` key: better-auth-core never reads a hash stored under any of them
- emits a `tracing::warn` whenever `metadata` carries anything besides `password_hash`, so any side-channel use stays visible in production logs

## Error Handling

All methods return `AuthResult<T>` from `better-auth-core`. The adapter maps HTTP, JSON, and API errors into `AuthError::Database(DatabaseError::Query(...))`, and `RateLimited` into `AuthError::RateLimited`:

```rust
use better_auth_allsource::AllsourceAuthError;

// The error type exposes four variants:
// AllsourceAuthError::Http(_)  — network/connection errors
// AllsourceAuthError::Json(_)  — serialization errors
// AllsourceAuthError::Api { status, message } — non-2xx responses from Allsource
// AllsourceAuthError::RateLimited { retry_after, scope } — 429, or 503 with a refusal scope
```

## Requirements

- [Allsource Core](https://github.com/all-source-os/all-source) running (event store)
- [Allsource Query Service](https://github.com/all-source-os/all-source) running (API gateway)
- A valid API key

## License

MIT
