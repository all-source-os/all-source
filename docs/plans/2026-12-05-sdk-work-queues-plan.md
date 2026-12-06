# SDK work queues: plan

Design: [2026-12-05-sdk-work-queues-design.md](2026-12-05-sdk-work-queues-design.md) (approved without
review by the owner, sha256 `5c10e320aced5b627253bad07ee1b6692eb4242f918f109558d487031f1b7a5f`). Section
names below ("Answers to an append", "The prune commit", the fixture table) refer to that design.

Branch: `feat/sdk-work-queues`. One draft PR for the flow, one commit per author.

### Quality gates

#### Epic-level (once, when every story is done; each command under 5 minutes)

- `bun --cwd=sdks/typescript run type-check` and `bun --cwd=sdks/typescript test` (bun 1.4.3 needs the
  `--cwd=` form)
- `cargo test -p allsource --features queue` and `cargo test -p allsource`, under the build lock:
  `/bin/sh /Users/decebaldobrica/Projects/chronos/flow-handoff/with-build-lock.sh cargo test -p allsource …`
- `go vet ./...` and `go test -race -count=1 ./...` in `sdks/go`, outside the hire sandbox (older tests bind
  a local port)
- `python -m pytest` in `sdks/python-client`
- Core, each under the build lock: `cargo test -p allsource-core --lib store::read_model`,
  `--lib storage_model_journal`, `--test shared_read_model --test shared_read_model_http
  --test feed_without_history --test view_api_http --test system_checkpoint --test read_model_fold_property`,
  and `--test shared_read_model_sync --features embedded-sync`. Core's view tests are integration tests; no
  lib test matches `store_view`.
- `mix test test/query_service_ex/views` in `apps/query-service`, outside the hire sandbox (Mix needs a
  local socket)
- the TypeScript end-to-end test against a local Core and Query Service (US-009), set up as
  `sdks/typescript/scripts/queue-e2e-services.md` describes. No CI job starts the two services, so this
  gate runs by hand before the PR is marked ready, and its printed output goes in the PR's evidence
  report.

#### Story-level

- SDK stories: the SDK's own suite, contract fixtures included, passes.
- Core and Query Service stories: the named test files pass, and the changed endpoint answers as the
  design says when called on a local service.

### Testing trophy

Every layer blocks merge (owner's choice): background logic, query correctness and orchestration.

#### Unit

- [ ] [Core] prune commit drops only tombstoned version entries, changes no row, sets `reset_revision`;
  `400` on prune with `changes` or `reset`; `409` on a stale revision; restore replays it
  (file: `apps/core/src/store_read_model.rs` tests)
- [ ] [Core] `ModelMeta` carries `keys` and `rows` on commit answers and pages (same file)
- [ ] [Core] view validator accepts `status.initial`/`on_reject` within bounds, refuses unknown values
  (file: `apps/core/src/store_view.rs` tests)
- [ ] [QS] reducer: today's behaviour pinned, then `initial` and `skip_event` rules, including `initial`
  without `transitions` and the `:missing` branch (file: `apps/query-service/test/query_service_ex/views/reducer_test.exs`)
- [ ] [QS] folder sends one prune past the threshold, drops a `409` prune, checks during rebuild
  (file: `apps/query-service/test/query_service_ex/views/view_folder_test.exs`)
- [ ] [SDK ×4] no client retry, breaker or gate on queue requests; 20 claim `409`s and 10 `503`s leave the
  next request sent; `reason` cut at a UTF-8 boundary; progress coalescing and auto-extend over a scripted
  clock; `work()` never calls `migrateView`; sweep recovery limits; second `job.data()` sends nothing

#### Contract

- [ ] [Fixtures] the 46 `queue_*.json` files in the design's fixture table, with `now`, `ids`, `exchanges`,
  `body_bytes` and decoded query values documented in `sdks/contract/README.md`
- [ ] [SDK ×4] each suite consumes every `queue_*` file; deleting one runner fails the suite

#### Integration

- [ ] [Flow] TypeScript worker against local Core and Query Service: enqueue, claim, complete, fail to retry
  and to dead letter, sweep expiry; two racing workers give one claim; 50 items and 4 workers complete each
  item once; idle `work()` at most 4 requests in the 60 s after its first `changes`; four loops share one
  long-poll; more than `pageLimit` held rows; crash-every-time item dead-lettered; prune past a lowered
  threshold leaves `list()` exact and `keys == rows`

#### Semantic ISA test matrix

Every row of the design's ISA test matrix is a test in the story that owns its sink. The four SDK stories
each carry all SDK sink rows; per-sink beads would put four agents on the same SDK files, so the sinks are
grouped by the SDK that implements them.

| Sink | Owned by |
|---|---|
| `STORE(view_definition)`, `MIGRATE(view_definition)`, every `APPEND`, `HOLD(changes_wait)`, every `LOAD` with `VERIFY(read_budget)` | US-005 to US-008, one SDK each |
| `PRUNE(view)` (Core half: the commit) | US-002 |
| `PRUNE(view)` (Query Service half: the trigger) | US-004 |
| the fold change behind harm 2 | US-003 |

Block merge: every test above. Block release: Acceptance 10 of the design (Core and Query Service deployed
with the changes, `ALLSOURCE_VIEWS` set). Follow-up allowed: none.

### Stories

#### US-001: Queue contract fixtures [Contract]

As an SDK builder, I want the queue's wire behaviour pinned as shared fixtures so that four SDKs send
byte-identical requests.

- [ ] The 46 files of the design's fixture table exist in `sdks/contract/fixtures/`, each matching its row
- [ ] `sdks/contract/README.md` documents `now` (top-level and per exchange), `ids`, `exchanges`,
  `body_bytes`, null-request files, decoded query values, call ending, and the work scenario
- [ ] Every request in a `queue_*` file carries `"X-Allsource-Caller": "queue.triage"`
- [ ] A JSON check passes: `python -c` or `jq` over every file parses, `name` equals the file name
- [ ] Scope: `sdks/contract/` only

#### US-002: Core view validator, prune commit and counts [Backend]

As the Query Service, I want Core to accept `initial`/`on_reject`, apply an atomic `prune` read-model
commit and report `keys`/`rows`, so that queue views never reach the key cap.

- [ ] Tests first and failing: the Core unit rows of the trophy (`store_view.rs`, `store_read_model.rs`)
- [ ] `store_view.rs:282` accepts `initial` (≤ 32 states, ≤ 128 bytes each) and `on_reject`
  (`apply_rest` | `skip_event`); other values answer `400 invalid_view`
- [ ] `ModelCommit` gains `prune`; `ReadModel::apply` applies it as the design's "The prune commit" states
- [ ] `ModelMeta` gains `keys` and `rows`, present on commit answers and read-model pages
- [ ] `docs/contracts/latest-state/README.md` documents `initial`, `on_reject`, `prune`, `keys`, `rows`
- [ ] Called on a local Core (`--bin allsource-core`, `ALLSOURCE_VIEWS=1 AUTH_DISABLED=true`): Acceptance 4 of
  the design prints `200` then `400`
- [ ] `tenant-isolation-check` gate passes (no per-tenant compute added)
- [ ] All tests green, under the build lock: `cargo test --manifest-path apps/core/Cargo.toml --lib store_view`
  and `cargo test --manifest-path apps/core/Cargo.toml --lib store_read_model`
- [ ] Scope: `apps/core/src/store_view.rs`, `apps/core/src/store_read_model.rs`, the read-model commit
  handler it needs in `apps/core/src/infrastructure/web/`, `docs/contracts/latest-state/README.md`

#### US-003: Query Service reducer, `initial` and `on_reject` [Backend]

As a queue, I want a late or foreign event never to resurrect a closed item's row.

- [ ] Tests first and failing: the QS reducer rows of the trophy
- [ ] `initial` checked in `operate("status", …)` when the row is `nil`, before `transition_allowed?`;
  the `:missing` branch rejects when `initial` is set
- [ ] `skip_event` makes a rejected status a no-op for the whole event, returning `{:skip, :rejected_transition}`
- [ ] A view without the new fields folds byte-identically (test)
- [ ] All tests green: `mix test test/query_service_ex/views/reducer_test.exs` in `apps/query-service`
- [ ] Scope: `apps/query-service/lib/query_service_ex/views/reducer.ex` and its test

#### US-004: Query Service prune trigger [Backend]

As a queue, I want the folder to prune a view's tombstones before they reach the cap.

- [ ] Tests first and failing: the QS prune trigger rows of the trophy
- [ ] The Core client sends `prune` and returns `keys` and `rows` from the commit answer
  (`rust_core_client.ex:790-809`)
- [ ] The folder sends one prune when `keys - rows` passes `ALLSOURCE_VIEW_PRUNE_TOMBSTONES` (default
  20,000), drops a `409` prune, and checks during rebuilds
- [ ] All tests green: `mix test test/query_service_ex/views/view_folder_test.exs` in `apps/query-service`
- [ ] Scope: `apps/query-service/lib/query_service_ex/views/view_folder.ex`,
  `apps/query-service/lib/query_service_ex/infrastructure/adapters/rust_core_client.ex`, their tests

#### US-005: TypeScript SDK queue [Backend]

As a TypeScript client, I want `client.queue(name)` with the design's full surface.

- [ ] Tests first and failing: the unit rows of the trophy and every `queue_*` fixture runner
- [ ] Conditional append (`expected_version`) and per-request `X-Allsource-Caller` added to the client
- [ ] Queue requests bypass `maxRetries` and the circuit breaker (`409` accepted); raw pre-serialized body
- [ ] Five seams, answer classes, ambiguous-outcome read, wait loop, sweep, dismiss, migrateView, progress,
  `job.data()` as the design states
- [ ] Every ISA matrix row for SDK sinks is a passing test
- [ ] All tests green: `bun --cwd sdks/typescript run type-check` and `bun --cwd sdks/typescript test`
- [ ] Scope: `sdks/typescript/src/`, `sdks/typescript/test/` except `queue-e2e.test.ts`

#### US-006: Rust SDK queue [Backend]

As a Rust client, I want `client.queue(name)` with the design's full surface.

- [ ] Tests first and failing: the unit rows of the trophy and every `queue_*` fixture runner, with an
  ordered wiremock `Respond` serving `exchanges[i]` by call count
- [ ] Queue module behind a `queue` feature enabling `getrandom` and `futures-util`
- [ ] Per-request caller and a per-request flag bypassing retries, `rides_through_restart`,
  `pending_rate_limit` and the circuit breaker; raw `body(Vec<u8>)`
- [ ] Five seams, answer classes, ambiguous-outcome read, wait loop, sweep, dismiss, migrate_view, progress,
  `job.data()` as the design states
- [ ] Every ISA matrix row for SDK sinks is a passing test
- [ ] All tests green, under the build lock: `cargo test --locked -p allsource --features queue` and
  `cargo test --locked -p allsource` in `sdks/rust`
- [ ] Scope: `sdks/rust/`

#### US-007: Go SDK queue [Backend]

As a Go client, I want `client.Queue(name, opts)` with the design's full surface.

- [ ] Tests first and failing: the unit rows of the trophy and every `queue_*` fixture runner
- [ ] Conditional append, `Version` on the ingest ack, per-request caller
- [ ] Queue requests bypass `WithRetry` and the circuit breaker; a `[]byte` body sent unchanged, encoder
  newline trimmed, HTML escaping off
- [ ] Five seams, answer classes, ambiguous-outcome read, wait loop, sweep, dismiss, MigrateView, progress,
  `job.Data()` as the design states
- [ ] Every ISA matrix row for SDK sinks is a passing test
- [ ] All tests green: `go vet ./...` and `go test -race -count=1 ./...` in `sdks/go`
- [ ] Scope: `sdks/go/`

#### US-008: Python SDK queue [Backend]

As a Python client, I want `client.queue(name)` on the sync and async clients with the design's surface.

- [ ] Tests first and failing: the unit rows of the trophy and every `queue_*` fixture runner,
  parametrized over the sync and async clients
- [ ] Conditional append and per-request caller; body sent as measured bytes through `content=`
- [ ] Seams typed with `timedelta`; async sleep `Callable[[timedelta], Awaitable[None]]`
- [ ] Answer classes, ambiguous-outcome read, wait loop, sweep, dismiss, migrate_view, progress,
  `job.data()` as the design states
- [ ] Every ISA matrix row for SDK sinks is a passing test
- [ ] All tests green: `python -m pytest` in `sdks/python-client`
- [ ] Scope: `sdks/python-client/`

#### US-009: End-to-end queue against local Core and Query Service [Integration]

As the owner, I want proof that a TypeScript worker runs the whole queue against real services.

- [ ] Test written first: `sdks/typescript/test/queue-e2e.test.ts`, skipped unless `ALLSOURCE_E2E_URL` is set
- [ ] Local Core (`--bin allsource-core`, `ALLSOURCE_VIEWS=1`, built under the build lock) and Query
  Service with view folding on, started by a script the test documents
- [ ] Every case of the Integration trophy row passes, with the 409 count and fold lag printed
- [ ] All tests green: the e2e command, run against the local services
- [ ] Scope: `sdks/typescript/test/queue-e2e.test.ts` and a start script under `sdks/typescript/scripts/`

### Functional requirements

- FR-1: Each SDK exposes the queue surface in the design's API table, with the same wire requests.
- FR-2: Two workers racing for one item produce exactly one claim.
- FR-3: An idle worker makes at most one request per wait window after startup.
- FR-4: A queue view keeps folding past 100,000 lifetime items.
- FR-5: No queue request is retried by a client's generic retry, breaker or gate.

### Non-goals

- Read-model commit journal retention in Core (separate flow), the Parquet ZSTD codec, push through the
  gateway.
- Migrating Longhand's queue.
- Caller-chosen item ids (blocked on a tenant-scoped OCC counter in Core).

### Open questions

- None blocking Build. The gateway rate-limit `429` being answered before forwarding (design, Assumption 9)
  is checked by reading the gateway code in US-005's research, not by a separate bead.
