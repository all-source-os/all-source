# Changelog

All notable changes to the Go Control Plane will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Operator plan assignment**: `PUT /api/v1/admin/tenants/:id/plan` with `{tier, status?, egress_included_bytes?}` writes the tenant's subscription (`payment_provider: comp` when none is set) through the canonical billing-metadata path, so quotas follow the tier, then sends Core an egress `configure` when `egress_included_bytes` is given. Core funds egress from the plan only for free, indie, studio and scale; a tier or status it cannot fund (enterprise, or a canceled paid plan) is refused with 400 unless the request carries an allowance, at most 100,000,000,000,000 bytes. A configure Core refuses after the subscription landed returns 502 with each step's outcome. The admin tenant page has a Plan control for it.
- **Readable operator-created tenants**: `POST /api/v1/admin/tenants` stamps `metadata.subscription = {tier: free, status: active}` when the request carries none. Core grants egress only from that block, so a tenant created without it refused every billable read (`egress refused reason=ledger_unavailable`). Free has no expiry; the trial sweep touches only tier `trial`.
- **Tenant self-serve client keys** (ADR-022): the tenant's team administrator registers, lists and revokes registered ES256 keys through `POST|GET|DELETE /api/v1/tenants/:id/client-keys[/:kid]`. A registered key registers one successor with a parent proof and a successor proof (single-use `jti`, scopes a subset of the parent's, at most two active keys per lineage) and revokes itself with an `AllSource-Key-Proof` header. Owner and operator revocations take `?cascade=` and reach every successor a key registered, through revoked links. A tenant JWKS URL (`/api/v1/tenants/:id/client-key-source`) is synced hourly and on demand into ordinary `clientkey.registered` events, fetched only from public addresses. Every write appends with `expected_version`; key and JWKS writes are limited to 8 per tenant per 24 hours and self-serve writes stop at 900 events (`control_plane_client_key_history_events`).
- **Operator JWKS source**: `PUT /api/v1/admin/tenants/:id/client-key-source` and `POST /api/v1/admin/tenants/:id/client-key-source/sync` give the operator the owner's set and sync-now, with the same validation, storage and per-tenant sync spacing; `updated_by` records `operator:<id>`. With `POST /api/v1/admin/tenants` (the tenant create handler on the operator group, exempt from egress billing like every admin route), an operator can stand up a tenant whose service authenticates by a JWKS URL without a tenant-owner account.
- **Operator owner invitations**: `POST|DELETE /api/v1/admin/tenants/:id/owner-invitations` issues or withdraws a 72-hour admin invitation on a tenant with no team administrator; the invitee accepts through the existing join flow with a matching verified email.
- **Legacy key sunset signal**: while `ALLSOURCE_LEGACY_KEY_SUNSET` is in the future, a response served with an unregistered managed onboarding key carries `Deprecation: @1794009600` (RFC 9745, 2026-11-07) and `Sunset: <HTTP-date of the sunset>` (RFC 8594). Refusals, registered client keys and dashboard `ask_` keys carry neither.
- **Operator-issued managed keys**: `POST /api/v1/admin/tenants/:id/api-keys` issues a registered managed key for an existing tenant and returns the secret once (`Cache-Control: no-store`); `DELETE /api/v1/admin/tenants/:id/api-keys/:key_id` revokes it. The `apikey.created` record carries `created_by` (the operator) and `issue_reason`. This is the replacement for a sunset onboarding key when nobody can sign in to the dashboard as the tenant's owner.

### Fixed
- A legacy key refused after `ALLSOURCE_LEGACY_KEY_SUNSET` is logged as `API key authority refused` in every mode; under `shadow` it read `would refuse` although the request was refused.

### Documentation
- README lists `ALLSOURCE_LEGACY_KEY_SUNSET`, `ALLSOURCE_ASSERTION_AUDIENCE` and the operator-only client-key routes under `/api/v1/admin/tenants/:id/client-keys`.

## [0.10.7] - 2026-02-26

### Fixed
- **OAuth proxy**: stopped forwarding Host header to prevent Fly.io misrouting
- **Service JWT auth**: Core requests now authenticated with service JWT instead of anonymous
- **OAuth callback URL**: uses `FRONTEND_URL` for callback base URL
- **External OAuth calls**: uses plain HTTP client (no service auth headers) for provider API calls
- **Go lint**: fixed staticcheck SA5011 nil pointer in cache_test.go, errcheck for godotenv.Load

### Added
- Demo account provisioning endpoint (`POST /api/v1/demo/start`)

## [0.10.6] - 2026-02-19

### Fixed
- **Go lint**: extracted `providerGitHub`/`providerGoogle` constants (goconst), added `stringFromMap`/`boolFromMap` helpers (errcheck), `//nolint:gosec` for OAuth URL constants

### Added
- OAuth login flow for GitHub and Google providers with CSRF state cookie protection
- `isSecureContext()` derives HTTPS from `FRONTEND_URL` scheme for correct cookie flags behind reverse proxies

---

## [0.2.0] - 2026-02-03

### Added

#### Performance Optimizations (US-026, US-027, US-028)

**Connection Pooling** (US-026)
- HTTP client connection pooling for Core communication
- Configurable pool size and idle timeout
- Connection reuse for reduced latency
- Health checking for pooled connections

**Response Caching** (US-027)
- `ResponseCache` with TTL-based expiration
- Cluster status caching (30s TTL)
- Metrics caching (10s TTL)
- Prometheus metrics for cache hits/misses
- Thread-safe `sync.Map` implementation

**Async Audit Logging** (US-028)
- Buffered channel (10,000 capacity) for async processing
- Background goroutine for log consumption
- Graceful backpressure handling with timeout
- Non-blocking audit writes in request path
- Clean shutdown with event draining

### Changed
- Updated Go to 1.24
- Improved error handling in API endpoints
- Enhanced metrics collection

### Performance
- API latency: <10ms p99
- Connection pool hit rate: >95%
- Throughput: 5K+ req/sec

---

## [0.1.0] - 2025-10-21

### Added

#### Foundation - Complete

**Authentication & Authorization**
- JWT authentication client
- Role-based access control (RBAC)
- Policy engine with 5 default policies

**Observability**
- Comprehensive audit logging
- Prometheus metrics integration
- OpenTelemetry tracing (Jaeger)
- Health checks and cluster status

**API**
- RESTful management API (12 endpoints)
- Clean Architecture implementation
- Domain layer with entities and repository interfaces
- Application layer with use cases and ports
- Infrastructure layer with concrete implementations

**Quality**
- Dependency injection with Google Wire
- 95%+ test coverage
- SOLID principles compliance

### Performance
- API latency: <15ms p99
- Throughput: 3K+ req/sec

---

## Version History

| Version | Date | Status | Highlights |
|---------|------|--------|------------|
| [0.2.0] | 2026-02-03 | Current | Connection Pooling, Performance |
| [0.1.0] | 2025-10-21 | Stable | Foundation, Auth, Observability |
