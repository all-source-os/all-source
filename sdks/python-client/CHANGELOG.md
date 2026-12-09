# Changelog

All notable changes to the `allsource-client` Python SDK.

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org).

## [Unreleased]

## [0.26.0] - 2026-12-09

Work queues on Core views, sync and async. Each item is its own entity
(`queue:<name>:item:<ulid>`) written by conditional appends, and the open set is
the declarative view `queue_<name>`, folded by the Query Service. Design:
`docs/plans/2026-12-05-sdk-work-queues-design.md`.

### Added

- `AllSourceClient.queue(name, **options)` returns a `Queue`;
  `AllSourceAsyncClient.queue` returns an `AsyncQueue`. Options: `lanes`,
  `lease`, `max_age`, `max_attempts`, `retry_backoff`, `clock_skew`,
  `define_view`, `page_limit`, `max_pages_per_scan`.
- `enqueue`, `list`, `sweep`, `dismiss` and `migrate_view` on both queues.
- `work(worker=..., stop=...)` yields `Job` (or `AsyncJob`) values. Claims use
  the item's `expected_version`, so two racing workers get one claim and one
  409; an idle worker holds one changes long-poll per client per queue.
- `Job.data`, `complete`, `fail`, `release`, `extend` and `progress`.
- Result types `QueueEnqueued`, `QueuePage`, `QueueRow`, `SweepResult`.
- Queue errors: `QueueError` and its subclasses `InvalidQueueInput`,
  `PayloadTooLarge` (4,096-byte cap), `AlreadyEnqueued`,
  `QueueDefinitionMismatch`, `ViewsDisabled`, `ViewNotDefined`, `LeaseLost`,
  `ItemNotOpen`, `OutcomeUnknown`, `QuotaExceeded` and `EventRejected`.
- `ingest(..., expected_version=, caller=)` on both clients: a conditional
  append that raises `VersionConflictError` and is never retried, and
  `X-Allsource-Caller` for one request.

### Behaviour

- Queue requests are sent once, outside the client's retries. A `402` or
  `429 quota_exceeded` ends `work()`; named `503` refusals are resent at most
  three times; any other `5xx` or no answer is settled by one
  strong-consistency read of the item.
- Queue requests carry `X-Allsource-Caller: queue.<name>`, so the name lands in
  tenant metrics labels and must not contain personal data.
- The suite consumes the 46 queue fixtures in `sdks/contract`.

## [0.25.0] - 2026-11-07

Registered client keys. A tenant client can authenticate to the hosted gateway
with a short-lived ES256 assertion signed by a P-256 key whose public half an
operator registered on the tenant, instead of a long-lived API key. Design:
`docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md`;
registration and rotation: `docs/runbooks/CLIENT_KEY_ROTATION.md`.

### Added

- `credential_provider` keyword argument on `AllSourceClient` and
  `AllSourceAsyncClient`: a callable returning the bearer token. The client
  calls it on every request attempt, retries included, and sends the result as
  `Authorization: Bearer <token>`. The async client also awaits a coroutine
  result. Exported type aliases: `CredentialProvider`, `AsyncCredentialProvider`.
- `Es256AssertionProvider` behind the new `assertion` extra
  (`pip install 'allsource-client[assertion]'`, which adds `cryptography`).
  `from_pkcs8_pem(pem, client_id, tenant, kid=None, audience="https://api.all-source.xyz")`
  signs a 60 s assertion with `iss` = client id, `sub` = tenant, `aud` =
  audience, the registered `kid` in the header and a fresh `jti`, and reuses it
  until 15 s before it expires. `kid` defaults to the key's RFC 7638
  thumbprint. The provider is safe to share between threads. A key that is not
  P-256, or an empty client id, tenant, kid or audience, is refused at
  construction.
- `jwk_thumbprint(public_key)`: the RFC 7638 thumbprint the gateway uses as `kid`.
- `AllSourceError.reason`: the gateway's refusal reason when the error body
  carries one (for example `asserted_unregistered` or `asserted_expired`).
- `LegacyKeySunsetError` and `LEGACY_KEY_SUNSET`. Raised on
  `401 legacy_key_sunset`, which the gateway returns after
  `ALLSOURCE_LEGACY_KEY_SUNSET` for a managed key minted by the old onboarding
  flow that has no registration record. Dashboard keys are not affected.

### Changed

- `api_key` is now optional. Pass exactly one of `api_key` and
  `credential_provider`; passing both or neither raises `ValueError`. Existing
  calls that pass `api_key` behave as before.
