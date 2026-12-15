# Changelog

All notable changes to the `allsource-client` Python SDK.

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org).

## [Unreleased]

### Added

- `search_hybrid` and `search_semantic`, sync and async (ADR-023): a
  `SearchResult` of `SearchHit`s with `payload`, plus `partial` and `mode`
  from the `X-Allsource-Search-Partial` and `X-Allsource-Search-Mode` headers.
  No `tenant_id` is sent.
- `503 index_building` is waited out per `Retry-After` for
  `search_index_wait` (default 30 s), then raises `SearchIndexBuildingError`.
  `search_capacity` and `search_unavailable` raise `SearchCapacityError` and
  `SearchUnavailableError` without retry. Search failures never count toward
  the circuit breaker.

## [0.31.1] - 2026-12-15

Parity with the Rust SDK 0.31.1, sync and async. The version jumps from 0.26.0
to match the other SDKs.

### Added

- Retry and circuit breaking on every client call: `RetryConfig` (`max_retries`
  3, `base_delay` 0.2 s, `backoff_factor` 2, `max_delay` 10 s), resending 408,
  500, 502, 503, 504 and transport errors; `circuit_breaker_threshold` (5) and
  `circuit_breaker_recovery` (30 s); `client.circuit_state()` returns a
  `CircuitState`. A half-open breaker admits one probe, sent once.
- Core-restart ride-through: `RetryConfig.unavailable_window` (20 s) keeps
  resending a refused connection or `503 not_ready` / `core_unavailable`, and
  for reads `503 egress_budget_unavailable` with reason `ledger_unavailable`,
  with delays from 0.25 s doubling to 2 s, outside `max_retries` and the
  breaker. `is_core_restarting(error)`, `AllSourceError.is_core_restarting()`
  and `is_egress_ledger_unavailable()`, plus `is_retryable`, `is_server_error`,
  `is_rate_limited`, `is_not_found`, `is_bad_request`, `is_unauthorized`,
  `is_circuit_open`.
- Rate-limit fast-fail: a 429, or a 503 naming a refusal `scope`, is never
  resent or counted by the breaker; while its `Retry-After` runs every call
  fails with `RateLimitedError` without a request. `RateLimitedError.scope`.
  `CircuitOpenError`, `ProtocolError`.
- `list_entities`, `list_entities_paged` (`EntityPaginator`),
  `query_events_paged` (`EventPaginator`, one `ReadId` per walk) and
  `detect_duplicates`. A paginator stops on `has_more: false` or a short page,
  and raises `ProtocolError` instead of looping when a server ignores `offset`.
- Projections and replays: `list_projections`, `analyze_projection_replay`,
  `start_projection_replay`, `list_projection_replays`,
  `get_projection_replay`, `cancel_projection_replay`.
- Durable consumers: `register_consumer`, `get_consumer`,
  `poll_consumer_events`, `ack_consumer`, `save_checkpoint`, `load_checkpoint`.
- `list_streams` (`with_bytes`, `sort`, `limit`, `offset`) with `complete` and
  the `incomplete` reason (`bytes_unavailable`, `completeness_unknown`,
  `scan_interrupted` or Core's own), and `tenant_stats`.
- `EventStreamClient` / `SyncEventStreamClient` over
  `/api/v1/events/stream?consumer_id=`, yielding `StreamedEvent`,
  `ReplayComplete` and `Lagged`; needs the new `ws` extra
  (`pip install 'allsource-client[ws]'`).
- `AsyncProjectionWorker` / `ProjectionWorker` (a background thread): durable
  consumer, reducer with per-entity version dedup, checkpoints every
  `checkpoint_interval` replay events and at `replay_complete`, optional state
  flush into the read model named after the worker, reconnect with backoff
  (0.1 s doubling to 30 s). Handles expose `state`, `current_position`,
  `is_caught_up`, `get_state(entity_id)`, `error` and `stop()`.
- `ReadId` and `query_events(read_id=..., caller=...)`, sent as
  `X-Allsource-Read-Id` and `X-Allsource-Caller`. A client-wide `caller`
  argument sends `X-Allsource-Caller` on every request.
- `ResponseMeta` (`etag`, `rate_limit`, `rate_limit_policy`, `body_bytes`) on
  `EventList.meta`, and on `NotModified.meta` for a 304 from `query_events`.
- `normalize_event_type`, applied by `ingest` and `ingest_batch`.
- `Queue.ensure_view()` / `AsyncQueue.ensure_view()`, `view_entities`,
  `get_entity_events`, and the `CoreClient` / `QueryClient` (and `Async*`)
  names for the two deployment targets; each is a full client.

### Changed

- Every call except queue and client-key requests now retries as above. A bare
  503 (no `scope`) is resent with backoff before it surfaces as
  `RateLimitedError`; pass `retry=RetryConfig(max_retries=0)` for the old
  single attempt.
- Callers `unattributed`, `other` and `invalid` are refused before sending.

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
