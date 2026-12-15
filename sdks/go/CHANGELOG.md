# Changelog

All notable changes to the `allsource-go` SDK (`github.com/all-source-os/all-source/sdks/go`).

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org). Releases are tagged `sdks/go/v<VERSION>`, the form the Go module proxy resolves for a module in a subdirectory.

## [Unreleased]

### Added

- `SearchHybrid` and `SearchSemantic` (ADR-023): a `SearchResult` of
  `SearchHit`s with `Payload`, plus `Partial` and `Mode` from the
  `X-Allsource-Search-Partial` and `X-Allsource-Search-Mode` headers. No
  `tenant_id` is sent.
- `503 index_building` is waited out per `Retry-After` for
  `WithSearchIndexWait` (default 30s), then returns `*SearchError` matching
  `ErrSearchIndexBuilding`. `search_capacity` and `search_unavailable` return
  `ErrSearchCapacity` and `ErrSearchUnavailable` without retry. Search
  failures never count toward the circuit breaker.

## [0.31.1] - 2026-12-15

Parity with the Rust SDK 0.31.1.

### Changed

- The module path is now `github.com/all-source-os/all-source/sdks/go`.
  `github.com/all-source-os/allsource-go` never existed, so nothing could
  `go get` it. Install with `go get github.com/all-source-os/all-source/sdks/go`;
  the package name stays `allsource`.
- `Ingest`, `IngestWithOptions` and `IngestBatch` send the event type through
  `NormalizeEventType`, so `"UserCreated"` is stored as `"user.created"`. A
  type that already contains a dot is only lowercased.

### Added

- `ListEntities` (`EntitySummary`, `ListEntitiesOptions` with `Order`) and
  `DetectDuplicates`.
- `QueryPaged` / `EventPaginator` and `ListEntitiesPaged` / `EntityPaginator`:
  `NextPage`, `CollectAll`, `PageSize`, `Offset`, `Exhausted`. A walk stops on
  `has_more: false` or a short page, and a page that starts with the previous
  page's first item fails with `*ProtocolError` instead of looping.
  `DefaultPageSize` is 100.
- `ReadID`, `NewReadID`, `ParseReadID` and `QueryOptions.ReadID`, sent as
  `X-Allsource-Read-Id`; every page of one `QueryPaged` walk carries the same id.
- `QueryOptions.EventTypePrefix`, `PayloadFilter` and `Order` (`SortAsc`,
  `SortDesc`).
- `ResponseMeta` (`ETag`, `RateLimit`, `RateLimitPolicy`, `BodyBytes`) on
  `EventList.Meta` and `NotModifiedError.Meta`.
- `GetEntityEvents` and `GetEventsByType`.
- `ListProjections`, and projection replay: `AnalyzeProjectionReplay`,
  `StartProjectionReplay`, `ListProjectionReplays`, `GetProjectionReplay`,
  `CancelProjectionReplay`.
- Durable consumers: `RegisterConsumer`, `GetConsumer`, `PollConsumerEvents`,
  `AckConsumer`, `SaveCheckpoint`, `LoadCheckpoint`.
- `ListStreams` with `StreamsOptions` (`WithBytes`, `Sort`, `Limit`,
  `Offset`). `Complete` is false and `Incomplete` names why
  (`bytes_unavailable`, `completeness_unknown`, `scan_interrupted`, or Core's
  own reason) when the listing may skip or repeat events.
- `TenantStats`; a reply without `event_types` is an error, never an empty
  census.
- `EventStreamClient` and `Client.EventStreamClient()`: `Connect` subscribes
  to `/api/v1/events/stream?consumer_id=` and yields replay events, a
  `replay_complete` marker, live events and `lagged` notices. RFC 6455 over the
  standard library; the module still has no dependencies.
- `NewProjectionWorker` / `ProjectionWorker` / `ProjectionHandle`: replay and
  live delivery through the event stream, per-entity version dedup, a
  checkpoint every `CheckpointInterval` replay events and at `replay_complete`,
  optional `StateFlush` into the read model named after the worker, and
  reconnects with backoff from 100ms to 30s. `Stop` flushes and saves a final
  checkpoint; a reducer error stops the worker and is reported by `Err`.
- `RetryConfig.UnavailableWindow` (20s in `DefaultRetryConfig`): while Core is
  restarting (connection refused, or `503` `not_ready` / `core_unavailable`) a
  call resends from 250ms doubling to 2s without spending `MaxRetries` or the
  circuit breaker; a GET also waits out `503 egress_budget_unavailable` with
  reason `ledger_unavailable`. A half-open probe never rides through.
- `IsCoreRestarting(err)`, `IsEgressLedgerUnavailable(err)` and the matching
  `APIError` methods.
- `NormalizeEventType`.
- `Queue.EnsureView`.
- `Client.CircuitState()`.
- `CoreClient` / `NewCoreClient` and `QueryClient` / `NewQueryClient`, which
  validate their arguments and trim a trailing slash; `New` is unchanged.
- Gzip: the standard transport already sends `Accept-Encoding: gzip` and
  decodes the answer; a test now pins it.

### Unchanged

- A `RetryConfig` built as a literal leaves `UnavailableWindow` zero and keeps
  the old behaviour. A client without `WithRetry` makes one attempt.
- A `429` is still retried under `WithRetry` after its `Retry-After`; the Rust
  SDK's fail-fast rate-limit cache is not ported.

## [0.25.0] - 2026-12-09

Work queues on Core views. Each item is its own entity
(`queue:<name>:item:<ulid>`) written by conditional appends, and the open set is
the declarative view `queue_<name>`, folded by the Query Service. Design:
`docs/plans/2026-12-05-sdk-work-queues-design.md`.

### Added

- `Client.Queue(name, QueueOptions)` returns a `*Queue`.
- `Queue.Enqueue(ctx, NewItem)`, `List`, `Sweep`, `Dismiss` and `MigrateView`.
- `Queue.Work(ctx, WorkOptions, handler)` runs `handler` for each claimed
  `*Job`. Claims use the item's expected version, so two racing workers get one
  claim and one 409; an idle worker holds one changes long-poll per client per
  queue.
- `Job.Data`, `Complete`, `Fail`, `Release`, `Extend`, `Progress`, `Held` and
  `Version`.
- `Client.IngestWithOptions(ctx, eventType, entityID, data, IngestOptions)`:
  `ExpectedVersion` makes the append conditional, `Caller` sets
  `X-Allsource-Caller` for one request (`ErrInvalidCaller` when it does not
  match `^[a-z][a-z0-9_.]{0,63}$`). `IngestResponse.Version` carries the
  version the append produced.
- `QueryOptions.Caller`.
- `ViewStatusOp.Initial` and `ViewStatusOp.OnReject` (`apply_rest` |
  `skip_event`).

### Behaviour

- Queue requests are sent once: no `WithRetry` attempts, and the circuit
  breaker is neither consulted nor fed. A quota answer ends `Work`; named `503`
  refusals are resent at most three times; any other `5xx` or no answer is
  settled by one strong-consistency read of the item.
- Queue requests carry `X-Allsource-Caller: queue.<name>`, so the name lands in
  tenant metrics labels and must not contain personal data.
- The contract fixture client uses a stub transport instead of `httptest`, and
  the suite consumes the 46 queue fixtures in `sdks/contract`.

## [0.24.0] - 2026-11-07

Registered client keys. A tenant client can authenticate to the gateway with a
short-lived ES256 assertion signed by a P-256 key whose public half an
AllSource operator has registered on the tenant, instead of a long-lived API
key. Design: `docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md`;
registration and rotation: `docs/runbooks/CLIENT_KEY_ROTATION.md`.

### Added

- `CredentialProvider` interface (`Bearer(ctx) (string, error)`) and the
  `CredentialProviderFunc` adapter. The client asks the provider on every
  request attempt, retries included.
- `WithCredentialProvider` option. With it, the client sends only
  `Authorization: Bearer <token>` and no `X-API-Key`; the API key passed to
  `New` is ignored and may be empty.
- `CredentialError` and `ErrNoCredential`. A provider error, or an empty
  token, fails the request before anything is sent, and is not retried.
- `ES256AssertionProvider` and `NewES256AssertionProvider(pem, clientID,
  tenant, kid, audience)`. Mints a 60-second assertion (`iss` client id,
  `sub` tenant, `aud`, `iat`, `exp`, `jti`; header `alg` ES256, `typ` JWT,
  `kid`) and reuses it until 15 seconds before it expires. The key must be a
  PKCS#8 PEM P-256 private key; a bad key or an empty argument is refused at
  construction. Standard library only.
- `JWKThumbprint`: the RFC 7638 thumbprint of a P-256 public key, which is
  the `kid` the gateway expects.
- `DefaultAssertionAudience` (`https://api.all-source.xyz`),
  `AssertionLifetime`, `AssertionRefresh`.
- `APIError.Reason`: the gateway's `reason` field from an auth denial body
  `{"error","reason","message"}`. Previously dropped.
- `APIError.IsLegacyKeySunset()`: a 401 with reason `legacy_key_sunset`. After
  the gateway's `ALLSOURCE_LEGACY_KEY_SUNSET`, a managed onboarding key with no
  registration record gets this; dashboard keys keep working.
- `APIError.IsAssertionDenied()`: reason starts with `asserted_`
  (`asserted_signature`, `asserted_audience`, `asserted_skew`,
  `asserted_expired`, `asserted_unregistered`, `asserted_revoked`,
  `asserted_unavailable`).

### Unchanged

- A client built without a provider sends the static key in both
  `Authorization: Bearer` and `X-API-Key`, as before.
