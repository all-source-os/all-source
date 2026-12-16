# Changelog

All notable changes to `@allsourcedev/client`, the TypeScript SDK.

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org).

## [Unreleased]

## [0.32.0] — 2026-12-16

### Added

- `searchHybrid` and `searchSemantic` (ADR-023): hits with `payload`, plus
  `partial` and `mode` from the `X-Allsource-Search-Partial` and
  `X-Allsource-Search-Mode` headers. No `tenant_id` is sent.
- `503 index_building` is waited out per `Retry-After` for `searchIndexWait`
  (default 30 s), then raises `SearchIndexBuildingError`. `search_capacity`
  and `search_unavailable` raise `SearchCapacityError` and
  `SearchUnavailableError` without retry. Search failures never count toward
  the circuit breaker.

## [0.31.1] — 2026-12-15

Parity with the Rust SDK 0.31.1. The version jumps from 0.26.0 to line up
with the other SDKs.

### Added

- `CoreClient` (Core, `:3900`) and `QueryClient` (Query Service or gateway,
  `:3902`), both `AllSourceClient` subclasses; `AllSourceClient` is unchanged.
- `circuitState()` reads the circuit breaker.
- `listEntities` and `listEntitiesPaged`, `queryEventsPaged`: offset walks
  (`EventPaginator`, `EntityPaginator`) with `nextPage`, `collectAll` and
  `for await`. A page that repeats the previous page's first item throws
  `ProtocolError` instead of looping. Every page of one event walk carries
  the same `X-Allsource-Read-Id`.
- `ReadId` and `QueryEventsParams.read_id`; `QueryEventsParams.caller`,
  `event_type_prefix`, `payload_filter` and `order`. Caller and read id go
  out as headers, never as query parameters.
- `QueryEventsResponse.meta`: `etag`, `rateLimit`, `rateLimitPolicy`,
  `bodyBytes`.
- `getEntityEvents`, `getEventsByType`, `detectDuplicates`,
  `listProjections`.
- Projection replays: `analyzeProjectionReplay`, `startProjectionReplay`,
  `listProjectionReplays`, `getProjectionReplay`, `cancelProjectionReplay`.
- Durable consumers: `registerConsumer`, `getConsumer`,
  `pollConsumerEvents`, `ackConsumer`, `saveCheckpoint`, `loadCheckpoint`.
- `listStreams` (`withBytes`, `sort`, `limit`, `offset`) with `complete` and
  the `incomplete` reason, and `tenantStats`.
- `eventStream()` and `EventStreamClient`: Core's `/api/v1/events/stream`
  over the runtime's `WebSocket` (or `config.webSocket`), with replay,
  `replay_complete`, live and `lagged` items.
- `ProjectionWorker`, `ProjectionWorkerBuilder` and `ProjectionHandle`:
  durable consumer plus event stream, per-entity version dedup, replay
  checkpoints, read-model state flush and reconnect backoff.
- `RetryConfig.unavailableWindow` (default 20 s): a `503 not_ready` /
  `core_unavailable` or a refused connection is resent until Core is back,
  without spending `maxRetries` or counting towards the breaker; a GET also
  waits out `503 egress_budget_unavailable` / `ledger_unavailable`.
- `AllSourceError.isCoreRestarting()`, `isEgressLedgerUnavailable()` and
  `code`; `isCoreRestarting(error)` for any thrown value.
- `normalizeEventType`, applied by `ingestEvent` and `ingestBatch`.
- `Queue.ensureView()` is public.
- Requests send `Accept-Encoding: gzip`; `gzip: false` turns it off.

### Changed

- `ingestEvent` and `ingestBatch` normalize event types: `UserCreated` is
  stored as `user.created`.
- A refused connection is now resent for up to 20 s before the ordinary
  retries; set `retry.unavailableWindow: 0` for the old behaviour.

## [0.26.0] — 2026-12-09

Work queues on Core views. Each item is its own entity
(`queue:<name>:item:<ulid>`) written by conditional appends, and the open set is
the declarative view `queue_<name>`, folded by the Query Service. Design:
`docs/plans/2026-12-05-sdk-work-queues-design.md`.

### Added

- `AllSourceClient.queue(name, options)` returns a `Queue`. `QueueOptions`
  covers lanes, lease, max age, max attempts, retry backoff, clock skew,
  `defineView` and page limits.
- `Queue.enqueue`, `list` (returns `NotModified` on a matching ETag), `sweep`,
  `dismiss` and `migrateView`.
- `Queue.work(options)`, an async generator of `Job`s. Claims use the item's
  expected version, so two racing workers get one claim and one 409; an idle
  worker holds one changes long-poll per client per queue.
- `Job.data`, `complete`, `fail`, `release`, `extend`, `progress` and
  `autoExtend`.
- Queue errors: `QueueError` and its subclasses `InvalidQueueInput`,
  `PayloadTooLarge` (4,096-byte cap), `AlreadyEnqueued`,
  `QueueDefinitionMismatch`, `ViewsDisabled`, `ViewNotDefined`, `LeaseLost`,
  `ItemNotOpen`, `OutcomeUnknown`, `QuotaExceeded` and `EventRejected`.
- `queueViewDefinition`, the view a queue defines.
- `ingestEvent(event, { caller })`: `X-Allsource-Caller` for one request.

### Behaviour

- Queue requests bypass `maxRetries` and the circuit breaker. A `402` or
  `429 quota_exceeded` ends `work()`; named `503` refusals are resent at most
  three times; any other `5xx` or no answer is settled by one
  strong-consistency read of the item.
- Queue requests carry `X-Allsource-Caller: queue.<name>`, so the name lands in
  tenant metrics labels and must not contain personal data.
- The suite consumes the 46 queue fixtures in `sdks/contract`.

## [0.25.0] — 2026-11-07

Registered client keys. A tenant client can authenticate to the gateway with a
short-lived ES256 assertion signed by a P-256 key whose public half an operator
registered on the tenant, instead of a long-lived API key. This brings the
TypeScript SDK to parity with the Rust SDK 0.29.0. Design:
`docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md`;
registration and rotation: `docs/runbooks/CLIENT_KEY_ROTATION.md`.

### Added

- `credentials` option on `AllSourceClient`: a `CredentialProvider`, either a
  function or an object with a `bearer()` method, returning the bearer (sync or
  async). The client asks it on every request attempt, retries included, and
  sends the result as `Authorization: Bearer` only. Pass exactly one of
  `apiKey` or `credentials`.
- `CredentialError`: thrown when a provider throws or returns an empty bearer,
  and when an assertion provider is given an unusable key or identity. It is
  not retried and does not count toward the circuit breaker.
- `Es256AssertionProvider.fromPkcs8Pem(pem, { clientId, tenant, kid, audience, crypto? })`.
  Uses WebCrypto only, with no new dependency. Signs a 60 s
  (`ASSERTION_LIFETIME_SECS`) assertion with `iss` = client id, `sub` = tenant,
  `aud` = audience, the registered `kid` in the header and a fresh `jti`,
  reuses it until 15 s (`ASSERTION_REFRESH_SECS`) before it expires, and shares
  one mint between concurrent callers. It refuses an unusable key or an empty
  field at construction by test-signing once. `mintAt(iat)` mints an uncached
  assertion at a pinned time, for fixtures.
- `AllSourceError.reason`: the refusal's `reason` code (`legacy_key_sunset`,
  `asserted_expired`, `asserted_unregistered`, ...), read from the gateway's
  top-level `reason` or the Query Service's nested `error.reason`.
- `AllSourceError.isLegacyKeySunset()`: true for a `401 legacy_key_sunset`,
  which a deployment returns after its `ALLSOURCE_LEGACY_KEY_SUNSET` for keys
  minted before managed registration (the old onboarding `SignAPIKey` keys).
  Dashboard keys are not affected.
- `engines.node` is `>=18`. The assertion provider needs a global WebCrypto
  (Node 19+, Bun, browsers) or a `crypto` option.

### Changed

- `AllSourceConfig` is now `AllSourceConfigBase` plus exactly one of `apiKey`
  or `credentials`. Code that passes `apiKey` compiles unchanged.
- The constructor error for a missing key is now
  `apiKey or credentials is required`.
