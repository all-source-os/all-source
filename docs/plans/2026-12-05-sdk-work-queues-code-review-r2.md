---
target: feat/sdk-work-queues 5e6b195f..HEAD
verdict: findings
---

Commands run (reviewer):
- `bun --cwd=sdks/typescript test` → `194 pass, 11 skip, 0 fail` (skips = e2e `skipIf(!BASE_URL)`, as in r1).
- `sdks/python-client/.venv/bin/python -m pytest -q --rootdir sdks/python-client sdks/python-client/tests` → `344 passed in 11.35s` (r1: 321).
- Not run: cargo, mix, go (conductor's).

## r1 findings
- F1 fixed. Py auto-extend: non-LeaseLost error → `extend_failed` (queue.py:326, async_queue.py:333); `_queue_core.py:1219` sets `extend_error` on QuotaExceeded, else `extend_retry = now + lease/2`; `extend_due` (:1211) returns None once `extend_error` set, else max(due, retry). work() raises it after the job (queue.py:199-202, async twin). Tests test_queue.py `test_a_quota_answer_to_an_extend_stops_auto_extend_and_ends_work` (4 requests, then QuotaExceeded 429), `test_an_unknown_extend_outcome_waits_half_the_lease`.
- F2 fixed. Rust job.rs:377-389: QuotaExceeded → `halt.quota(status)` (:383) + return; other errors → `retry_at = now + half`. Loop ends via `halt.check()` in next_job and `select` against `halt.wait()` in the wait (work.rs:351, :403-412). Tests tests/queue.rs `a_quota_refusal_of_an_auto_extend_is_not_resent_and_ends_work`, `a_failed_auto_extend_waits_half_a_lease_before_the_next`.
- F3 fixed. Go `skippable` returns false on `quotaError(err) != nil` first (queue.go:1150-1152). Test queue_test.go `TestQueueQuotaAnswerStopsTheCaller` claim + sweep-expire subtests (1 append).
- F4 fixed. queue.go:737-739 returns quota before wrapping OutcomeUnknown. Subtest "402 on the ambiguous-outcome read".
- F5 fixed. queue-core.ts:437-440 (`write.enqueue && resent` → OutcomeUnknown). Test queue.test.ts:272.
- F6 fixed. queue-job.ts:178 records QuotaExceeded in `extendFailures`; queue.ts:220-221 throws after the yielded job's `finally`. Test queue.test.ts:435.
- F7 fixed for the five queue regexes: `_queue_core.py:54-58` + every call site `.fullmatch` (:496, :578, :633, :635, :643, :897, :999, :1312). Tests: trailing-newline id, worker, name. Residual of same class: see New 1.
- F8 fixed. work.rs:227-256: any 4xx → `PollAnswer::Fatal{status,headers,body}` rebuilt per loop with `error_from` (:434-443); non-HTTP non-answer → `Failed`. Tests `a_view_not_found_on_changes_ends_work` + sibling via `work_ends_on_a_changes_refusal`.
- F9 fixed. queue.go:1510-1512: non-owner with different `after` gets `{Revision: after, CaughtUp: true}`; doc comment updated. Test `TestQueueChangesJoinerFromAnotherAfterReportsNothingChanged`.
- F10 fixed. reducer.ex:236 passes pre-event `row` as `before`; `status_op` (:323) checks `initial_allowed?(…, before, …)`. Tests reducer_test.exs:423 (set+status same op), :435 (earlier op).
- F11 fixed. ci.yml:709-711 clippy `--features queue -D warnings`, :725-727 `cargo test --features queue`.
- F12 accepted-as-is (owner: plan states e2e gate runs by hand, output in PR evidence).
- F13 accepted-as-is (owner: `.cos/seed` stays).
- F14 fixed. contract_fixtures.rs:891-920 no-feature stub now checks method ∈ GET/POST/PUT/DELETE and path `/api/v1/` per request.
- F15 accepted-as-is (design amended 54ba1275/83363b2b); code comments also now say "per client" (queue.py:27, async_queue.py:38, queue-core.ts:65, mod.rs:472, queue.go:128,535).
- F16 accepted-as-is (design amendment).
- F17 accepted-as-is (design amendment).
- F18 partly fixed. TS index.ts:45 drops `monotonicUlid`/`truncateUtf8` (keeps `queueViewDefinition`); Go validates caller (allsource.go:435, `ErrInvalidCaller` :556). TS `ingestEvent` caller validated (client.ts:179-182). Py `ingest(caller=)` validated but with `$` regex: New 1.
- F19 fixed. Rust `Resilience` removed (client.rs:424-460, wire.rs, work.rs); TS `holding` removed; Go `Dismiss` pre-check removed; queue_seams.rs blanket `#![allow(dead_code)]` → item-level on `set` only.
- F20 accepted-as-is (design amendment).
- F21 fixed. Py `dismiss` re-runs `parse_row` and compares id/entity_id/lane/rank/seq (_queue_core.py:964-975); Go `boundRow` (queue.go:982-993) used at :1217. Py parametrized forged-row test (7 forges, 1 request = the list).
- F22 fixed. queue-job.ts:300-315 `waitWindow` unrefs timer; `stopFlush` clears it on complete/settle and lease loss (:209, :244). Test queue.test.ts:378.
- F23 fixed. store_read_model.rs:123 `skip_serializing_if = "std::ops::Not::not"`.
- F24 not fixed. contract_fixtures_test.go untouched in range; no commit body mentions the stub-transport move (04889f59 body checked). Nit; see New 3.
- F25 accepted-as-is (collapse at ship).

Spot-check, tests vs old code:
- Go claim-quota subtest: `git show 5e6b195f:sdks/go/queue.go` → `skippable` at :1131-1138 returns true for any APIError 429; `QuotaExceededError` unwraps to it, so scan `continue`s to row 2 → 2 appends; test wants 1 → fails on old. Valid.
- TS queue.test.ts:272: old queue-core.ts:438 `if (status === 409 && code === "version_conflict") return { ok: false };` → queue.ts throws AlreadyEnqueued; test asserts `name === "OutcomeUnknown"` → fails on old. Valid.

Breakage sweep:
- New resend path: none. Py/Rust extend retry gated to `lease / 2` (not 1 s tick); TS keeps `AUTO_EXTEND_RETRY_MS` for non-quota errors (pre-existing, unchanged by range).
- Quota still ends work(): TS/Py/Rust/Go all checked above. Rust `Halt` is per WorkLoop, passed into `claim` (job.rs:152) — `pub(crate)`, no public signature change.
- Public signature changes: TS index exports removed (`monotonicUlid`, `truncateUtf8`) — both added on this branch, not on a released API. Go adds `ErrInvalidCaller`; `IngestWithOptions` now errors on bad caller (additive refusal).
- Task-tracker ids / narrating comments in added lines: `rg` over `git diff -U0 5e6b195f..HEAD` for tracker ids, "used to|previously|was wrong|no longer|review r1" → 0 matches. New comments state facts (reducer.ex:243-244, work.rs Halt/FailedPoll docs).
- Rust `Duration::from_mins`/`from_hours` (mod.rs:122-123): already used pre-range (circuit_breaker.rs:161), no new MSRV floor.

## New findings
1. should sdks/python-client/src/allsource_client/_protocol.py:194 (regex :56): `caller_headers` uses `_CALLER.match` with `^…$`; Python `$` matches before a trailing `\n`, the exact F7 defect, left in the caller check this branch added (911a8dc0). `ingest(caller="queue.triage\n")` passes validation and the newline reaches the `X-Allsource-Caller` header (httpx/h11 then raises its own protocol error instead of the documented `ValueError`; at worst a header value the binding was meant to refuse). Evidence: `git log --oneline 35d70eda..HEAD -S_CALLER -- …/_protocol.py` → `911a8dc0 feat(sdk-python): work queues…`; _protocol.py:194 `if not _CALLER.match(caller):`. Fix: `_CALLER.fullmatch(caller)`; add trailing-newline test next to the F7 ones. Same check worth applying to `_VIEW_NAME.match` (_protocol.py:82) if it predates nothing else relying on it.
2. nit sdks/rust/src/queue/work.rs:95-102: `FailedPoll::take` gives the first joined loop the real `Error`, every other loop `Error::Config(message)`. A transport-level failure surfaces as a config error to sibling loops; callers matching on variant see different errors for one failure. Evidence: work.rs:101 `.unwrap_or_else(|| Error::Config(self.message.clone()))`. Fix: document on `work()` or map to a variant that names the cause (e.g. keep status-less `Api`-like variant); low impact, only non-HTTP errors reach it (wire.rs:200-201).
3. nit sdks/go/contract_fixtures_test.go:254-264: F24 still open; no commit in 5e6b195f..HEAD justifies the httptest → stub-transport move. Fix: one line in the collapsed commit body at ship.
