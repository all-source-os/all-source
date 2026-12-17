# SDK contract fixtures

Shared request/response pairs for the
[latest-state read contract](../../docs/contracts/latest-state/README.md),
sections 2 to 4. The Go, Python, Rust and TypeScript SDK test suites all read
these files, so the four clients are tested against one set of bodies and a
change to the wire shape is made once, here, next to the contract.

## Rule for every SDK test suite

**Load every `*.json` file in `fixtures/`.** A suite enumerates the directory
and fails when a file has no test that consumes it, so a fixture added for one
SDK cannot be silently skipped by the other three. Never hard-code a list of
fixture names.

For each fixture the test stubs the HTTP transport, calls the SDK method that
the fixture describes, and asserts that:

1. the SDK sent `request.method` to `request.path`;
2. the SDK sent every key in `request.query` with that value (extra query
   parameters the SDK always sends, such as defaults, are allowed only when
   the fixture's description says so);
3. the SDK sent every header in `request.headers` (header names compare
   case-insensitively; the SDK's own `Authorization`, `User-Agent` and
   `Content-Type` are ignored);
4. the SDK sent `request.body` as JSON equal to the fixture value, or no body
   when it is `null`;
5. given `response`, the SDK returned the typed result, `NotModified`, or the
   typed error the description names.

## Authorization

The fixtures do not pin a credential. The SDK's `Authorization: Bearer` value
may be a static API key or an ES256 client assertion minted by a registered
client key (see
[CLIENT_KEY_ROTATION.md](../../docs/runbooks/CLIENT_KEY_ROTATION.md)); the
gateway reads only `Authorization`. An SDK that mints assertions is checked
against the interop pair in `sdks/rust/tests/fixtures/`
(`es256_interop_test_key.pem`, `es256_interop_token.jwt`; client
`longhand-control-plane`, tenant `asserted-tenant`, audience
`https://api.all-source.xyz`, `iat` 1794009600), which the gateway's
`asserted_keys_interop_test.go` also verifies. Its suite must verify the
committed token with the key's public half and must mint the same header and
claims, apart from `jti`, at that `iat`. The pair stays out of `fixtures/`,
which holds only request/response files.

An SDK that rotates or self-revokes a client key (ADR-022 section 2) is checked
against `sdks/rust/tests/fixtures/client_key_proofs.json`, with the second key
`es256_interop_successor_key.pem` beside it. Its suite must verify every
committed proof with the public JWK the file names, and must mint the same
headers and claims (signatures differ) from the two PEMs at the file's `iat`
with its pinned `jti`, and the same `rotation.request` and `revoke.request`
apart from the signatures. The gateway's interop test verifies the same proofs.

## File format

One file per call. A single-request file has exactly this shape:

```json
{
  "name": "view_latest",
  "description": "What the call is and what the SDK must return.",
  "request": {
    "method": "GET",
    "path": "/api/v1/views/ops_status/entities/probe-a%3A2026-10-27",
    "query": {},
    "headers": {},
    "body": null
  },
  "response": {
    "status": 200,
    "headers": { "ETag": "\"sha256:c4e2a7f91b3d5e60a8c2f4b6d8e0a1c3\"" },
    "body": {}
  }
}
```

- `name` equals the file name without `.json`.
- `request.query` values are strings, exactly as they appear on the wire.
  A comma-separated parameter such as `prefixes` is one string.
- `request.path` is percent-encoded with every byte outside
  `[A-Za-z0-9-._~]` encoded in a path segment. SDKs differ on whether `:` is
  encoded, so compare paths after percent-decoding each segment.
- `body` is `null` when there is no body (`GET`, `DELETE`, `304`, and the
  `429` here, which Core sends with an empty body).
- `ETag` values are opaque fixture tags in the contract's
  `"sha256:<32 hex>"` form. They are not the hash of the fixture body; an SDK
  never recomputes a tag, it only stores and resends it.

### Optional fields for calls with state

The `queue_*` files use the fields below. All are optional, so a file without
them is read exactly as above.

- **`now`** (RFC 3339 UTC, milliseconds), top level: the runner sets it as the
  SDK's clock seam before the call. A file whose requests depend on time
  carries it.
- **`now`** on an exchange: the clock moves to it for that exchange. When the
  exchange's request is sent by a call the driver makes (`queue_extend`), the
  driver sets the clock before making that call; in every case the runner has
  set it before serving the exchange's response. This lets time pass between
  two calls (`queue_extend`, `queue_progress_coalesced`).
- **The sleep seam records, it never sleeps.** A sleep the SDK asks for is
  recorded, moves the clock forward by its duration, and returns at once. The
  description names every sleep a file expects (`queue_wait_unavailable`: one
  recorded sleep of 2 s), and the suite asserts them.
- **`ids`** (array of 26-character ULIDs): fed in order to the SDK's item-id
  seam. A file whose call creates an item carries it.
- **`exchanges`**: an ordered array of `{request, response}` pairs (each may
  carry `now`), served in order. A file has either top-level
  `request`/`response` or `exchanges`, never both. The runner checks request
  `i` against exchange `i` with the five rules above and fails on any request
  past the last one. A file whose call needs earlier state (a claimed job, a
  known revision, a page already read) holds the whole sequence from a fresh
  object onwards; there is no test-only constructor for that state.
- **`"response": null` on an exchange**: the request gets no answer. The stub
  transport fails it as a connection error (`queue_enqueue_ambiguous_claimed`).
- **`"request": null, "response": null`** at top level: a call the SDK must
  refuse before sending anything. The description names the typed error; the
  runner asserts the stub transport recorded zero requests.
- **`body_bytes`** (string, on a request): the exact request body. Encode the
  string as UTF-8 and compare byte for byte, instead of rule 4's JSON equality,
  which still applies everywhere else. `body` carries the same value as JSON
  for reading. It pins key order and escaping too
  (`queue_payload_boundary`).

`request.query` values in every file are decoded: `"prefix": "urgent:"`, not
`urgent%3A`. Runners compare decoded values.

**Ending a call.** A single-request file ends when the call returns or raises.
In an `exchanges` file, once the last exchange's response is served, the runner
cancels the call (abort signal, context, or dropping the stream) before the SDK
can send again; any further request fails the test. Handlers in fixtures return
at once.

## Queue fixtures

Every `queue_*` file drives queue `triage` with lanes `["urgent", "default"]`
and default options unless its description says otherwise: lease 5 minutes,
`maxAge` 14 days, `maxAttempts` 5, `retryBackoff` 30 s, `clockSkew` 5 s,
`pageLimit` 20, `maxPagesPerScan` 5. Workers are `"worker-1"`. The runner sets
the queue's five test seams: clock from `now`, sleep recorded, ids from `ids`,
start offset `0`, random `0` (so backoff has no jitter).

- Every request carries `"X-Allsource-Caller": "queue.triage"`. Reads that
  resolve an ambiguous append, and the recovery read of `sweep()`, also carry
  `"X-Consistency": "strong"`.
- An `enqueue()` or `work()` file starts with the view-info
  `GET /api/v1/views/queue_triage`. `list()`, `dismiss()` and `sweep()` make no
  view-info call.
- A `work()` file then reads the `urgent` page and, whenever `urgent` yields no
  claim, the `default` page, before anything else.
- The `PUT` body in `queue_view_define` and `queue_view_migrate` is the queue's
  generated definition from the design
  ([2026-12-05-sdk-work-queues-design.md](../../docs/plans/2026-12-05-sdk-work-queues-design.md),
  "The view definition"). View-info answers serve it with keys sorted, as Core
  does; the SDK compares structurally.
- Every `seq` is the `expected_version` sent plus one, and every `after` comes
  from a `revision` or `next` answered earlier in the same file.

## The sync scenario

`sync(view)` must be derivable from the fixtures alone:

1. `view_entities_page_1`: first snapshot page, `next` is the cursor for
   page 2.
2. `view_entities_page_2`: `after` equals page 1's `next`; `next` is `null`,
   and its `revision` (61) is the watermark.
3. `view_changes`: `after=61`; one upsert and one deletion, new cursor 62.
4. `view_changes_empty_after_wait`: `after=62` with `wait`; nothing changed,
   `caught_up: true`, cursor stays 62.
5. `view_changes_reset`: a stale cursor answers `409 view_reset`; the SDK
   re-runs the snapshot from step 1.
6. `rate_limited_retry_after`: a `429` with `Retry-After: 1`; the SDK waits at
   least one second and repeats the identical request.

After steps 1 to 3 the caller's state is `probe-a:2026-10-26` (version 40),
`probe-a:2026-10-27` (version 62, `ok` 1431) and no `probe-z:2026-10-20`.

## The work scenario

A queue's life must be derivable from the fixtures alone:

1. `queue_view_define`: the first `enqueue` finds no view, `PUT`s the
   definition, then appends `enqueued` with `expected_version` 0 and `seq` 1.
2. `queue_claim_conflict`: `work()` reads view info and the `urgent` page; with
   start offset 0 it claims row 1, loses it to a `409`, and claims row 2 with
   `expected_version` 1, `seq` 2, `lease_until` now + 5 min, `attempt` 1. The
   job holds version 2.
3. `queue_complete`: the job completes with `expected_version` 2, `seq` 3;
   the view deletes the row.
4. `queue_wait_idle`: with no claimable row, `work()` long-polls
   `changes?after=7&wait=20&limit=100`; an empty, caught-up answer sends the
   identical request again.

After steps 1 to 3 the claimed item's entity is at version 3 and has no row,
and nothing in the queue is held by `worker-1`.

## Search fixtures

The `search_*` files pin hosted event search
([ADR-023](../../docs/adr/023-hosted-event-search.md), sections 4 and 6).

- `search_hybrid` and `search_semantic` carry no `tenant_id` in the body or
  query; the gateway takes the tenant from the credential. Each hit has
  `payload`. `partial` comes from `X-Allsource-Search-Partial: true` (false
  when absent) and `mode` from `X-Allsource-Search-Mode` (null when absent).
- `search_index_building`: a `503 {"error":"index_building"}` with
  `Retry-After: 2`. The runner serves it, then `search_hybrid`'s answer; the
  SDK waits at least 2 s and repeats the identical request. A suite with a
  sleep seam asserts one recorded sleep of 2 s.
- `search_capacity`: a `503 {"error":"search_capacity"}`. Exactly one request,
  the SDK's typed capacity error, no retry.
- For both 503 files the suite configures the circuit breaker to open on one
  failure and asserts it is still closed afterwards: search never counts
  toward the breaker.
- Search error bodies are `{"error": "<code>", "message": "<text>"}` and never
  carry `scope`.

## Signing fixtures

The `signing_*` files pin approval-gated signing
([ADR-026](../../docs/adr/026-approval-gated-signing.md), sections 4 and 5).
They cover the request routes only; admin routes are reached only through
`tooling/signing-admin`.

- Every call is made with a registered client key. The fixtures pin no
  credential and no signing header: the gateway adds the caller token.
- `payload`, `signature` and `public_key` are standard base64 with padding
  (RFC 4648 section 4). `payload_digest` is lowercase hex SHA-256 of the
  payload bytes. The payload in `signing_approve` is the canonical manifest
  of `apps/core/tests/fixtures/signing/longhand_skill_vector.json`, and the
  issued `signature` is that vector's signature.
- `fileSignatureRequest` returns the request and whether it was created:
  `201` is created, `200` is an idempotent hit on a pending request
  (`signing_file_idempotent`).
- **Never retry approve, reject or cancel**, on any status. A
  `signing_rate_limited` there surfaces as the SDK's signing error carrying
  the `Retry-After` wait.
- **Filing honours `Retry-After` once** on `429 signing_rate_limited`
  (`signing_rate_limited`, an `exchanges` file: one recorded sleep of 1 s,
  then the identical request). `429 signing_pending_limit` is not retried.
- Signing error bodies are `{"error": "<code>", "message": "<text>"}`. The
  SDK's signing error exposes the code; `signing_digest_mismatch`,
  `signing_request_not_pending`, `signing_request_expired` and
  `signing_pending_limit` each assert it after exactly one request.
- Signing calls never count toward the circuit breaker.
- **Every signing write carries a fresh client assertion.** Core spends an
  assertion on its first signing write and answers a reused `jti` with
  `403 assertion_replayed` (ADR-026 invariant 7). An SDK whose assertion
  provider caches an assertion (all four reuse one for up to 45 s) mints a new,
  uncached one for each file, approve, reject and cancel, retries included;
  reads keep the cached one. Each SDK's suite sends two filings, a cancel and an
  approve within the cache window and asserts four distinct `jti`s, then two
  reads sharing one.

The caller-token vector in `signing/caller_token_vector.json` is not an SDK
fixture: the control plane mints exactly that token and Core verifies it.
