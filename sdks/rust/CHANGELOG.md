# Changelog

All notable changes to the `allsource` Rust SDK.

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org).

## [Unreleased]

## [0.31.2] — 2026-12-18

### Changed

- `ProjectionWorker` reads the tenant's event feed (`GET /api/v1/event-feed`)
  instead of Core's durable-consumer routes, which are global rather than
  tenant-scoped and which the hosted gateway does not forward (404), so a
  0.31.1 worker could not run against hosted AllSource. Its position is now the
  checkpoint of the read model named after it, written in the same commit as
  the flushed state; a first start with no checkpoint replays from the
  beginning. When Core renumbers the feed (a restart without durable feed
  positions) the worker resets its state, replays the new epoch and commits
  with `reset: true`.
- A worker upgraded from 0.31.1 finds no checkpoint in its read model and
  replays the feed from the beginning once. The consumer cursor it kept in
  Core is no longer read.
- `ProjectionWorkerBuilder::build` refuses names Core cannot hold as a read
  model (1..64 of `[A-Za-z0-9_-]`, not `view_*`, `views_registry` or
  `views_index`) and more than 8 event types or one over 128 bytes.
- Commits happen after `checkpoint_interval` applied events, after
  `state_flush_every` events when set, on first reaching the feed head, every
  `state_flush_interval` while progress is uncommitted, and on `stop()`.
  Without `state_flush_entities` a commit carries the position only.
- `ProjectionHandle::current_position` is a feed position;
  `is_caught_up` is `false` again while a renumbered feed is replayed.

### Added

- `ProjectionWorkerBuilder::poll_interval` (default 1s): the wait between feed
  reads once caught up.

- `QueryClient::search_hybrid` and `search_semantic` (ADR-023): a
  `SearchResult` of `SearchHit`s with `payload`, plus `partial` and `mode`
  from the `X-Allsource-Search-Partial` and `X-Allsource-Search-Mode`
  headers. No `tenant_id` is sent.
- `503 index_building` is waited out per its `Retry-After` for
  `ClientConfig::search_index_wait` (default 30s), then returns
  `Error::SearchIndexBuilding`. `search_capacity` and `search_unavailable`
  return `Error::SearchCapacity` and `Error::SearchUnavailable` without retry.
  Search failures never count toward the circuit breaker.

### Deprecated

- `CoreClient::register_consumer`, `get_consumer`, `poll_consumer_events`,
  `ack_consumer`, `save_checkpoint` and `load_checkpoint`: the consumer routes
  are not tenant-scoped and are not forwarded by the hosted gateway. Use
  `feed` and `read_model`.

- `ProjectionWorker::run_with_stream`. It now applies the stream's events to
  the in-memory state and commits nothing: it checkpointed WebSocket replay
  positions through the consumer routes, which have no feed equivalent.

## [0.31.1] — 2026-12-11

### Added

- `Queue::ensure_view()`: check that the queue's view exists with this SDK's
  definition, defining it on `404` when `define_view` is on. It never replaces
  a stored definition: a different one fails with `QueueDefinitionMismatch`,
  and a missing one with `define_view` off fails with `ViewNotDefined`. A
  process that owns the view can now define it before the first `enqueue` or
  `work()`, without appending an item or holding a `changes` wait.

## [0.31.0] — 2026-12-09

Work queues on Core views, behind the new `queue` feature. Each item is its own
entity (`queue:<name>:item:<ulid>`) written by conditional appends, and the open
set is the declarative view `queue_<name>`, folded by the Query Service. Design:
`docs/plans/2026-12-05-sdk-work-queues-design.md`.

### Added

- `queue` feature (adds `getrandom`): `QueryClient::queue(name, QueueOptions)`
  and `CoreClient::queue` return a `Queue`. `QueueOptions` sets `lanes`, `lease`,
  `max_age`, `max_attempts`, `retry_backoff`, `clock_skew`, `define_view`,
  `page_limit` and `max_pages_per_scan`.
- `Queue::enqueue(NewItem)`, `list(ListOptions)` (with `if_none_match`),
  `sweep()`, `dismiss(&QueueRow, DismissOptions)` and
  `migrate_view(expected_generation)`.
- `Queue::work(WorkOptions)` returns a `JobStream` of `Job`s. Claims use the
  item's `expected_version`, so two racing workers get one claim and one 409;
  an idle worker holds one changes long-poll per client per queue. A held
  job's lease is extended every `lease / 2`.
- `Job::data`, `complete(CompleteOptions)`, `fail(FailOptions)`, `release`,
  `extend(ExtendOptions)` and `progress`.
- Queue errors: `Error::InvalidQueueInput`, `PayloadTooLarge` (4,096-byte cap),
  `AlreadyEnqueued`, `QueueDefinitionMismatch`, `ViewsDisabled`,
  `ViewNotDefined`, `LeaseLost`, `ItemNotOpen`, `OutcomeUnknown`,
  `QuotaExceeded` and `EventRejected`.

### Behaviour

- Queue requests bypass the client's retries, restart ride-through, rate-limit
  gate and circuit breaker. A `402` or `429 quota_exceeded` ends `work()`; named
  `503` refusals are resent at most three times; any other `5xx` or no answer is
  settled by one strong-consistency read of the item.
- Queue requests carry `X-Allsource-Caller: queue.<name>`, so the name lands in
  tenant metrics labels and must not contain personal data.
- The suite consumes the 46 queue fixtures in `sdks/contract` and fails on an
  unconsumed one.

## [0.30.0] — 2026-11-24

Read attribution. A caller names itself on each read, and each response reports
how many body bytes it carried, so reads can be counted by who made them.

### Added

- `ClientConfig::with_caller`: sends `x-allsource-caller` on every request,
  including `get_optional` lookups. A caller that does not match
  `^[a-z][a-z0-9_.]{0,63}$`, or is `unattributed`, `other` or `invalid`, fails
  client construction with `Error::Config`, since the gateway and Core would
  count it as `invalid`.
- `QueryEventsParams::caller`: overrides the default caller for one query. The
  same check fails the query with `Error::Config` before it is sent.
- `QueryEventsParams::read_id` and `ReadId`: `x-allsource-read-id` on one
  request. `EventPaginator` creates one `ReadId` per walk and sends it on
  every page.
- `ResponseMeta::body_bytes`: length of the decoded body. Set on every
  response read through `get_with_meta`, which serves `QueryEventsResponse::meta`
  and the meta returned by the latest-state and view-row reads; `None` on a
  `304`. The decoded length is reported, so under `gzip` it is not the wire
  length.
- `ReadId::parse`, with `FromStr` and `TryFrom<&str>`: accepts exactly 16
  lowercase hex characters, the pattern Core and the gateway accept. A failure
  is `InvalidReadId`.
- `CoreClient::list_streams` with `StreamsParams` (`with_bytes`, `sort`,
  `limit`, `offset`): `GET /api/v1/streams`, answering `ListStreamsResponse`
  of `StreamInfo` rows. With `with_bytes`, each row carries `estimated_bytes`
  and `events_last_7d`. `complete` is `false` and `incomplete` names why:
  `scan_interrupted` when Core saw events removed during the scan and its
  retry, `bytes_unavailable` when `with_bytes` was asked and Core sent no
  `complete` or a row without `estimated_bytes` or `events_last_7d` (a Core
  older than 0.30 ignores `with_bytes`), `completeness_unknown` for a plain
  listing without `complete`, or Core's own `reason` such as `no_tenant` or
  `tenant_evicted`.
  `ListStreamsResponse` is `#[non_exhaustive]` and is not `Deserialize`.
- `CoreClient::tenant_stats`: `GET /api/v1/stats`, answering `TenantStats`
  (per-event-type counts and the oldest and newest event). A reply without
  `event_types` is `Error::Json`, never an empty census.

### Changed

- `handle_response` decodes from the buffered body, so `body_bytes` is known
  before parsing.
- `es256-assertion` no longer enables `dep:uuid`: `uuid` is a required
  dependency now, used by `ReadId`.

### Breaking

- `ClientConfig` and `ResponseMeta` are `#[non_exhaustive]`: struct literals
  no longer compile outside this crate. Build a `ClientConfig` with
  `ClientConfig::new` and assign its fields, and read `ResponseMeta` by field.
- `QueryEventsParams` gained the public fields `caller` and `read_id`, so
  struct literals that name every field no longer compile. Use the builders.
- A 2xx body that fails to decode is now `Error::Json`, on every endpoint;
  before it was `Error::Http`, from `reqwest::Response::json`. `Error::Json`
  is not retryable and does not count against the circuit breaker, so a
  malformed body now fails on the first attempt instead of being retried, and
  code matching `Error::Http` for decode failures no longer sees them.
  `reqwest` offers no public way to build its error from a `serde_json` error,
  so keeping `Error::Http` would mean decoding through `Response::json` and
  losing the body length.

## [0.29.0] — 2026-11-07

Registered client keys. A tenant client can authenticate with a short-lived
ES256 assertion signed by a P-256 key whose public half is registered on the
tenant, instead of a long-lived API key. The gateway serves managed onboarding
keys with no registration record until its `ALLSOURCE_LEGACY_KEY_SUNSET`, then
refuses them with `401 legacy_key_sunset`; dashboard `ask_` keys are
unaffected. Design:
`docs/decisions/2026-11-07-tenant-clients-registered-es256-keys.md`;
registration and rotation: `docs/runbooks/CLIENT_KEY_ROTATION.md`.

### Added

- `CredentialProvider`: produces the bearer for one request. Any
  `Fn() -> Result<String, Error> + Send + Sync` closure is one. The client asks
  it on every request attempt, retries included, and on every WebSocket
  connect. Return `Error::Config` when no token can be produced; the client
  does not retry it.
- `QueryClient::with_config_and_credential_provider` and
  `CoreClient::with_config_and_credential_provider`. `ClientConfig::api_key`
  is ignored and may be empty on a client built this way.
- `EventStreamClient::with_credential_provider` (`ws` feature).
- `es256-assertion` cargo feature with `Es256AssertionProvider`.
  `from_pkcs8_pem(pem, client_id, tenant, kid, audience)` signs a
  `ASSERTION_LIFETIME_SECS` (60 s) assertion with `iss` = client id,
  `sub` = tenant, `aud` = audience, the registered `kid` in the header and a
  fresh `jti`, and reuses it until `ASSERTION_REFRESH_SECS` (15 s) before it
  expires. It pulls in `jsonwebtoken` and `uuid`.

### Changed

- A static API key is marked sensitive in the default headers, so it no
  longer appears in reqwest's `Debug` output.

## [0.28.0] — 2026-11-06

Valid time beside record time. An event can say when its fact was true;
Core still assigns the record time.

### Added

- `IngestEventInput::valid_from` / `valid_to` and the `with_valid_from` /
  `with_valid_to` builders. Sent only when set; without `valid_from` Core uses
  the record time.
- `Event::valid_from` / `valid_to`, and `IngestResponse::valid_from` /
  `recorded_at`. All `None` from a Core without valid time.
- `QueryEventsParams::as_of` (record time) and `as_of_valid`, `since_valid`,
  `until_valid` (valid time), with builders. `since` and `until` stay on the
  record axis.
- `EntityStateParams::as_of_valid` and its builder; `EntityState::as_of_valid`
  echoes it.

### Changed

- `IngestEventInput`, `Event`, `IngestResponse`, `QueryEventsParams`,
  `EntityStateParams` and `EntityState` have new public fields, so struct
  literals of them need updating. The input types (`IngestEventInput`,
  `QueryEventsParams`, `EntityStateParams`) take `..Default::default()` or
  their builders.
- `EntityStateParams::as_of` is documented as record time.

## [0.27.0] — 2026-11-04

A Core restart no longer fails calls. On 2026-11-01 a restart refused clients
for 5 m 45 s; the SDK gave up on each call after about 0.6 s, and five failed
attempts opened the circuit breaker for a further 30 s after Core was back.

### Added

- `RetryConfig::unavailable_window` (default 20 s). While Core is restarting,
  a call keeps starting resends until the window is spent, then falls back to
  the ordinary `max_retries`. The resends inside the window do not count
  against `max_retries` or the circuit breaker. The last one can finish up to
  one request timeout after the window.
- `Error::is_core_restarting`: a refused connection, or a `503` whose `error`
  (or the Query Service's `error.code`) is `not_ready` or `core_unavailable`.
  No handler ran, so writes resend too.
- `Error::is_egress_ledger_unavailable`: `503 egress_budget_unavailable` with
  `reason: ledger_unavailable`. A gateway can send it after Core ran the
  request, so only GETs wait it out.

### Changed

- `RetryConfig` has a new public field. Code that builds it with a struct
  literal needs `..RetryConfig::default()`.
- A Core that stays unreachable now costs each call `unavailable_window` plus
  the ordinary retries before it fails. `is_core_restarting` also covers DNS
  and TLS connect failures, so a misconfigured URL costs the same. Set the
  window to `Duration::ZERO` for the old behaviour.

## [0.26.0] — 2026-10-27

Implements the latest-state read contract
(`docs/contracts/latest-state/README.md`). Every new call is on both
`QueryClient` and `CoreClient`, and `tests/contract_fixtures.rs` runs the SDK
against every shared fixture in `sdks/contract/fixtures/`.

### Added

- `entity_state(id, &EntityStateParams)`: current state of one entity without
  its history (`history` is sent only when set), with `as_of` and
  `if_none_match`. Returns `Conditional::Modified(EntityState)` carrying
  `version` and `etag`, or `Conditional::NotModified { etag }` on a 304.
- `QueryEventsResponse::entity_version`, sent by Core when the query filters by
  `entity_id`.
- `feed(&FeedParams)` for `GET /api/v1/event-feed`, with
  `FeedPage::next_cursor`. A cursor from an older epoch fails with the new
  `Error::FeedEpochChanged { expected, current }`.
- `read_model(name)` returning a `ReadModel` handle with `page` and `commit`.
  `ReadModelCommit::delete` sends the row as JSON `null`; a stale
  `expected_revision` fails with `Error::VersionConflict` and is not retried.
- Views: `define_view`, `get_view`, `delete_view`, `list_views`;
  `latest(view, key, if_none_match)` returning `LatestRow::Found`,
  `NotModified` or `NotFound { ready }`; `latest_many` (a
  `LatestManyPaginator` over every page); `view_entities` and `view_changes`
  for single calls.
- `sync(view, SyncOptions)` returning a `ViewSync`: every entity page, then a
  `changes` loop that long-polls with `wait` once caught up. It re-reads the
  pages with `reset: true` on `view_reset`, waits out `Retry-After` on 429 and
  503, and yields `SyncBatch` values of `SyncChange::Upsert` / `Delete` plus a
  checkpoint to store and pass back through `SyncOptions::checkpoint`.
- `Error::ViewReset { generation }` and `Error::InvalidView { detail }`.

### Changed

- `ProjectionWorker` state flush (`state_flush_entities`) commits to the Core
  read model named after the worker instead of the retired projection-state
  routes, at the feed head, resetting a model committed in an older epoch.
  `ProjectionHandle::get_state` reads that read model. Worker names must now be
  valid read-model names (1..64 of `[A-Za-z0-9_-]`).
- `Error` has new variants, so exhaustive matches need updating.

### Removed

- `CoreClient::get_projection_state`, `get_projection_state_summary`,
  `get_projection_state_summary_paged`, `bulk_get_projection_states`,
  `put_projection_state`, `bulk_put_projection_state`, and
  `ProjectionStateSummaryParams` / `ProjectionStateSummaryPage`. Core removed
  `/api/v1/projections/{name}/state`, `/{name}/{entity_id}/state`, `/bulk` and
  `/bulk/save` because their store carries no tenant key. Use a read model or
  a view.

## [0.25.0] — 2026-10-24

### Added

- `Error::RateLimited { retry_after, scope }` for a 429, and for a 503 whose
  body names a refusal `scope` (the control plane's global capacity refusal).
  `retry_after` is `Retry-After` in delta-seconds; `scope` is `tenant`,
  `global_fair_share` or `global`. `Error::retry_after()` reads it.
- A client-wide not-before deadline: after a refusal with `Retry-After`, every
  call on that client and its clones fails with `RateLimited` (carrying the
  time left) without a network call until the deadline passes.
- `QueryEventsParams::if_none_match` and `QueryClient::query_events_conditional`,
  which returns `EventsQuery::NotModified(ResponseMeta)` on a 304.
  `query_events` returns `Error::NotModified` for the same case.
- `QueryEventsResponse::meta: ResponseMeta` with the response's `ETag`,
  `RateLimit` and `RateLimit-Policy` headers.
- `gzip` cargo feature: sends `Accept-Encoding: gzip` and decodes gzip bodies.
- `CircuitBreaker::acquire` and `CircuitPermit`; `QueryClient::circuit_state`
  and `CoreClient::circuit_state`; `CircuitState` re-export.

### Changed

- A 429 is no longer retried inside the client and no longer counts as a
  circuit-breaker failure. Retrying a refusal inside its `Retry-After` only
  adds load to the server that refused it.
- Half-open admits exactly one probe, with no retries; concurrent callers get
  `CircuitOpen` until it resolves. `CircuitBreaker::check` reports a half-open
  breaker with a probe in flight as closed to new requests.
- `QueryEventsResponse` and `QueryEventsParams` have new public fields, so
  struct literals of either need updating.

## [0.24.0] — 2026-08-12

### Added

- `IngestEventInput::expected_version` — compare-and-swap ingest. Core has read
  and enforced this field since 0.23.0 (`api.rs:286`, `store.rs:503`), but the
  SDK's input type had no way to express it, so any consumer needing a versioned
  write stood up a second `reqwest::Client` beside the SDK — forfeiting the retry
  loop and circuit breaker, and duplicating auth. Honoured by single ingest and
  by every item of a batch, matching Core, which reads the field per event rather
  than per request. Resolves issue #257.
- `Error::VersionConflict { expected, current }` — Core answers a CAS rejection
  with `409 {"error":"version_conflict",...}`; the SDK now surfaces that as its
  own variant carrying both versions instead of an opaque `Error::Api`. It is
  deliberately **not** retryable: an unchanged retry either fails identically or
  lands on a version the caller never inspected. (Note Core classifies the same
  error `is_retryable()` server-side; that is Core's internal storage-retry
  notion, not a licence for a client to replay a rejected CAS.)
- `IngestResponse::version` — the entity's version after the append. Core has
  always returned it; the SDK dropped it, which forced a re-read between chained
  CAS writes. Feed it straight into the next `with_expected_version`.
- `IngestEventInput::new` / `with_metadata` / `with_expected_version` builders,
  so future field additions stop breaking construction.
- `CoreClient::get_projection_state_summary_paged` with
  `ProjectionStateSummaryParams` (`limit` / `offset` / `entity_id_prefix`) and
  `ProjectionStateSummaryPage` (`states` / `total` / `has_more`). Core shipped
  this pagination for issue #249; the SDK sent none of the parameters and
  discarded `total`/`has_more`, so from Rust the feature did not exist. This is
  the only endpoint that can *enumerate* a projection —
  `bulk_get_projection_states` needs the ids up front — so a projection with one
  entry per tenant was unusable without pulling every tenant in one unbounded
  response. Resolves issue #256.

### Changed

- **Breaking:** `IngestEventInput` gained a public field, so struct-literal
  construction must add `..Default::default()` or move to
  `IngestEventInput::new(..)`. No wire change: the field is skipped when unset,
  so requests from callers that do not opt in are byte-identical.
- `get_projection_state_summary_paged` returns `Error::Protocol` when the server
  answers with more states than `limit` allows. Core's extractor drops unknown
  query parameters silently, so against a pre-#249 Core the request *looks*
  accepted and quietly returns the whole projection. Failing loudly is the
  point — issue #250 was this exact shape, an ignored `offset` that turned a
  paginator into an infinite loop of duplicate pages while CI stayed green.
  `get_projection_state_summary` (unbounded) is unchanged and still works
  against an older Core.

## [0.23.0] — 2026-08-11

### Added

- `CoreClient::get_projection_state_summary` (`GET /api/v1/projections/:name/state`),
  `CoreClient::bulk_get_projection_states` (`POST /api/v1/projections/:name/bulk`)
  and `CoreClient::poll_consumer_events` (`GET /api/v1/consumers/:id/events`).
  These three Core routes had no SDK method, and `CoreClient::transport()` is
  `pub(crate)`, so reaching them meant standing up a second HTTP client without
  the SDK's retry loop and circuit breaker. Polling returns the new
  `ConsumerEvent` type (WAL `position` + `event`) to ack with `ack_consumer`.
  Resolves issue #246.
- `Error::Protocol` — the server answered 2xx with a body that breaks the API
  contract (currently: it ignored a pagination parameter). Distinct from
  `Error::Json` (the body did not parse) and `Error::Api` (the server said no).

### Fixed

- Docs: `CoreClient::get_projection_state` and `ProjectionHandle::get_state` no
  longer claim Core's `GET /api/v1/projections/:name/:entity_id/state` requires
  a registered projection. Core ≥ 0.19.1 resolves the registered projection
  first and falls back to the projection state cache, so state pushed with
  `put_projection_state` / `bulk_put_projection_state` reads back through the
  same endpoint — the "one worker computes, many stateless readers read" shape.
  The stale caveat predates the Core v0.19.1 fallback. Resolves issue #247.
- `EventPaginator` and `EntityPaginator` no longer loop forever against a server
  that ignores `offset`. Core's `/api/v1/events/query` dropped the parameter
  until the fix for issue #250 — every page came back as page one with
  `has_more: true`, so `collect_all()` spun and grew until it ran out of memory.
  Both paginators now detect a page that repeats the previous page's first item
  and return the new `Error::Protocol` naming the dropped parameter, instead of
  spinning. A released SDK still meets older Core deployments, so the client
  needs its own guard.

## [0.21.0] — 2026-05-16

### Added

- `QueryEventsParams::order` plus the `SortOrder` enum (`Asc`/`Desc`) and the
  `order_desc()` / `order_asc()` builder shorthands. This sends `order=desc` to
  Core's `/api/v1/events/query`, so clients can fetch newest-first (e.g. the
  latest event for an entity with `.order_desc().limit(1)`) without folding the
  whole stream in memory. Resolves issue #178.
- `EventPaginator` / `EntityPaginator` and the `QueryClient::query_events_paged`
  / `list_entities_paged` constructors. They drive `limit`/`offset` paging:
  `next_page()` fetches the next batch until the server reports no more,
  `collect_all()` drains everything. `has_more` is used when present, with
  short-page fallback for older Core. `DEFAULT_PAGE_SIZE` (100) is the per-page
  size when params set no `limit`.
- `list_entities` now accepts an `order` parameter (`asc`/`desc`) via the new
  `ListEntitiesParams::order`. Core's entity-listing endpoint sorts by
  last-event time with an `entity_id` tie-break, making the order total and
  offset pagination stable.

### Changed

- **Breaking:** `QueryClient::list_entities` now takes a single
  `ListEntitiesParams` (builder: `event_type_prefix` / `limit` / `offset` /
  `order`) instead of three positional `Option` arguments. Migration:
  `list_entities(Some("p."), Some(50), None)` →
  `list_entities(ListEntitiesParams::new().event_type_prefix("p.").limit(50))`.
- `QueryEventsParams` / `QueryEventsResponse` / `query_events` rustdoc now state
  the result ordering guarantee: events are ordered by `(timestamp, version)`,
  ascending by default, so `limit`/`offset` pagination over a sorted view is
  well-defined.

## [0.19.2] — 2026-04-17

### Changed

- Documentation-focused release. No public API changes in the SDK.
- README rewritten with a "Which client do I want?" decision table, "Performance cheatsheet", and "API keys" section so consumers don't need a separate perf guide.
- Crate-level rustdoc updated to mirror the same guidance (shows in rust-analyzer hover and docs.rs).
- Per-type rustdoc expanded on `CoreClient`, `QueryClient`, and `ProjectionWorker` explaining when each is the right default.

### Fixed (monorepo, no SDK-code impact)

- Core `Dockerfile` now stubs `sdks/rust/examples/asset_projection.rs` so cargo-chef parses the workspace correctly during image build. v0.19.1's Docker tag build failed on this; v0.19.2's ships.
- Monorepo `Makefile` `set-version` regex handles 3-segment versions in `apps/prime-mcp/Cargo.toml`'s `allsource-core` dep constraint (was silently skipping on 3-segment patterns).

[0.19.2]: https://github.com/all-source-os/all-source/releases/tag/v0.19.2

## [0.19.1] — 2026-04-17

### Changed

- Version bump as part of monorepo-wide v0.19.1 release. No SDK source changes. Pairs with Core v0.19.1, which adds cache-fallback to `GET /api/v1/projections/:name/:entity_id/state` so `ProjectionHandle::get_state` now works for SDK-managed projections (no registered projection required). The caveat previously documented in the README / use-case guide is resolved against any Core ≥ 0.19.1.

[0.19.1]: https://github.com/all-source-os/all-source/releases/tag/v0.19.1

## [0.19.0] — 2026-04-17

### Added

- **`ProjectionWorker`** — first-party worker for building custom projections from Core's event stream ([#155]). Handles WebSocket subscription, durable-consumer registration, replay → live transition, per-entity version dedup, checkpointing, and exponential-backoff reconnection. Users provide only the reducer closure.
  - Builder API: `ProjectionWorker::<S>::builder(core).name(...).event_types(...).reducer(...).checkpoint_interval(...).build()`
  - Optional state push-back: `.state_flush_entities(...).state_flush_every(...).state_flush_interval(...)`
  - Lifecycle: `worker.start().await?` → `ProjectionHandle<S>` with `state()`, `get_state(id)`, `is_caught_up()`, `current_position()`, `stop().await`
- **`ws` feature** — WebSocket client (`EventStreamClient`, `EventStream`, `StreamItem`) for Core's `/api/v1/events/stream`. Parses replay/replay_complete/live/lagged frames into a typed stream.
- **`projection-worker` feature (default-on)** — pulls in `ws` + async-trait for the worker. Disable with `default-features = false` for HTTP-only builds.
- **`CoreClient` projection + consumer helpers**: `get_projection_state`, `put_projection_state`, `bulk_put_projection_state`, `register_consumer`, `get_consumer`, `ack_consumer`, `save_checkpoint`, `load_checkpoint`.
- **`ConsumerState` type** for durable-consumer responses.
- Integration tests against a live Core (skip gracefully without `ALLSOURCE_TEST_CORE_URL`): cold start, restart resume, version dedup, reducer-error propagation.
- Runnable example: `examples/asset_projection.rs` (mirrors the API shape requested in #155).
- Documentation: README "Building custom projections" section + full guide in `docs/use-cases/custom-projections.md`.

### Changed

- README rewritten: the old `Client::new` snippet referenced a type that hasn't existed for several releases; it's now `QueryClient` + `CoreClient`.
- `Error::WebSocket(String)` variant added (behind `ws` feature).

### Internal

- `HttpTransport` exposes `pub(crate)` methods for `put` and `get_optional` (404 → None). No user-facing change.

[#155]: https://github.com/all-source-os/all-source/issues/155
[0.19.0]: https://github.com/all-source-os/all-source/releases/tag/sdk-rust-v0.19.0
