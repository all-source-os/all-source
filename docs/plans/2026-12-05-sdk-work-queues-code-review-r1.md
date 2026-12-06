---
target: feat/sdk-work-queues 35d70eda..HEAD
verdict: findings
---

Commands run (reviewer):
- `bun --cwd=sdks/typescript test` → `191 pass, 11 skip, 0 fail, 1755 expect() calls, Ran 202 tests across 9 files`. All 11 skips = `test/queue-e2e.test.ts` (`describe.skipIf(!BASE_URL)`, :218) plus integration.test.ts SKIPPED lines (pre-existing).
- `bun --cwd=sdks/typescript run type-check` → clean (per TS sub-review).
- `sdks/python-client/.venv/bin/python -m pytest -q --rootdir sdks/python-client sdks/python-client/tests` → `321 passed in 19.49s`. Same command from worktree root without a path collects `integrations/langgraph-checkpoint-allsource/tests` and stops: `ModuleNotFoundError: No module named 'langgraph'` (pre-existing, cwd-dependent; plan gate runs it from `sdks/python-client`, where `testpaths = ["tests"]`, pyproject.toml:55).
- Fixture check script (scratchpad, `.venv/bin/python -I`): `files 46`, every `name` == file name, every request (top-level + `exchanges`) carries `X-Allsource-Caller: queue.triage`, `bad []`.
- Python regex check script: `name match newline: True`, `worker match newline: True`.
- Not run: cargo, mix, go (conductor's); e2e (needs live services). No run record of `queue-e2e.test.ts` against services in the diff.

## Sink-to-VERIFY

Lines are `file:line` of the gate, then of its test. Call-site sweep per SDK: every `POST /api/v1/events` goes through the single append path (TS `queue-core.ts:421`, Rust `queue/wire.rs:286`, Go `queue.go:690`, Py `_queue_core.py:731`), except progress (TS `queue-job.ts:262`, Rust `job.rs:298`, Go `queue.go:1789`, Py `_queue_core.py:1244-1284`), unconditional by design. View PUT only from ensure-view and migrate (TS `queue.ts:348/362`, Rust `mod.rs:632`, Go `queue.go:514`, Py `_queue_core.py:852-877`). `changes` GET only from the wait loop (TS `queue.ts:535`, Rust `work.rs:133-150`, Go `queue.go:1503`, Py `_queue_core.py:1114-1121`). Events-query GET only from ambiguous read / recovery read / `data()`. No call site bypasses its gate. Bypasses of the *answer-class* rule listed as verdict `blocking` below.

| Sink | SDK | VERIFY | Test | Verdict |
|---|---|---|---|---|
| STORE(view_definition) | TS | queue.ts:326-360 | queue.test.ts:415-451; fx view_define/mismatch/views_disabled/get_existing | ok |
| | Rust | queue/mod.rs:643-669 | contract_fixtures.rs:1132-1156 | ok |
| | Go | queue.go:498-564 | queue_fixtures_test.go:276,340,369; queue_test.go:454 | ok |
| | Py | _queue_core.py:852-862 | queue_drivers.py:296-300; test_queue.py:549 | ok |
| MIGRATE(view_definition) | TS | queue.ts:288-301 | queue.test.ts:416-441; fx view_migrate(_moved) | ok |
| | Rust | mod.rs:1087-1096 | contract_fixtures.rs:1162-1177; queue.rs:705 (work never migrates) | ok |
| | Go | queue.go:569-585 | queue_fixtures_test.go:376,388 | ok |
| | Py | _queue_core.py:864-877 | test_queue.py:532-546 | ok |
| APPEND(enqueued) / VERIFY(item_input) | TS | queue.ts:139-176; queue-wire.ts:3-6 | queue.test.ts:673-682; fx enqueue_too_large, payload_boundary | ok |
| | Rust | mod.rs:945-1013; wire.rs:93-124 | contract_fixtures.rs:1132-1139,1188-1204 | ok |
| | Go | queue.go:844-888 | queue_fixtures_test.go:317; queue_test.go:601 | ok |
| | Py | _queue_core.py:881-901, regexes :54-58 | test_queue.py:264-295 | should (F7: `$` regex) |
| APPEND(claimed) claim / VERIFY(claimable) | TS | queue.ts:377-412,435-465 | queue.test.ts:684-712; fx claim*, work_page_2 | ok |
| | Rust | job.rs:146-190; work.rs:375-466 | queue.rs:200,458; contract 1284-1303 | ok |
| | Go | queue.go:985,1320-1414 | queue_test.go:236,542,570 | blocking (F3) |
| | Py | _queue_core.py:684-691,1064-1102 | test_queue.py:146-153,244-258 | ok |
| APPEND(dead_lettered) from row | TS | queue.ts:400-402,467-476 | queue.test.ts:605-631; fx claim_exhausted | ok |
| | Rust | work.rs:435-437; job.rs:194-215 | contract 1373 (asserts little) | ok |
| | Go | queue.go:1376-1383 | queue_test.go:570 | ok |
| | Py | _queue_core.py:1065-1071 | fx claim_exhausted only | ok |
| APPEND(claimed) extend / VERIFY(job_held) | TS | queue-job.ts:217-238; auto 156-179 | queue.test.ts:375-413; fx extend | should (F6) |
| | Rust | job.rs:248-276; auto 354-377 | contract 1350-1358 | **blocking** (F2) |
| | Go | queue.go:1671-1720 | queue_test.go:403,629; fx extend | ok |
| | Py | _queue_core.py:1197-1214; queue.py:304-322; async_queue.py:299-329 | test_queue.py:502-526 | **blocking** (F1) |
| APPEND(released) | TS/Rust/Go/Py | queue-job.ts:120-122 / job.rs:329-351 / queue.go:1575-1581,1650 / _queue_core.py:1194 | fx release in each suite | ok |
| APPEND(retry_scheduled) | TS/Rust/Go/Py | queue-job.ts:104-118 / job.rs:496-519 / queue.go:1628-1647 / _queue_core.py:1182-1189 | fx fail_retry; Go queue_test.go:317; Py test_queue.py:365 | ok |
| APPEND(terminal) from job | TS/Rust/Go/Py | queue-job.ts:95-118,194-215 / job.rs:329-351,496-519 / queue.go:1575,1610,1644 / _queue_core.py:1167-1192 | fx complete, complete_lease_lost, fail_dead_letter | ok |
| APPEND(expired/dismissed) from row / VERIFY(expirable) | TS | queue.ts:236-282,319-324,479-492 | queue.test.ts:454-561 | ok |
| | Rust | mod.rs:845-884,1068-1082 | queue.rs:496,552,570,587 | ok |
| | Go | queue.go:1109,1140-1231 | queue_test.go:487,520 | ok |
| | Py | _queue_core.py:919-980 | test_queue.py:580-646 | ok |
| APPEND(terminal) after 409 / VERIFY(recovered_version) | TS | queue.ts:495-506 | queue.test.ts:475-506; fx sweep_recover, sweep_live_claim | ok (no dismiss-recovery success test) |
| | Rust | mod.rs:780-874 | queue.rs:552,570,587 | ok |
| | Go | queue.go:1155-1183,1215-1231 | queue_test.go:487 | ok |
| | Py | _queue_core.py:804-837 | test_queue.py:580-595,611-646 | ok |
| Ambiguous-outcome rule | TS | queue-core.ts:421-485 | queue.test.ts:262-272,579-603; fx claim_ambiguous, enqueue_ambiguous_* | should (F5) |
| | Rust | wire.rs:396-425; mod.rs:989-1006 | queue.rs:421 | ok |
| | Go | queue.go:729-800 | queue_fixtures_test.go:465; queue_test.go:542 | **blocking** (F4) |
| | Py | _queue_core.py:762-802 | test_queue.py:189-238 | ok |
| Every append / VERIFY(append_answer) | TS | queue-core.ts:421-460 | queue.test.ts:200-272; fx complete_500, *_quota_exceeded, *_archive_503, enqueue_payment_required | ok |
| | Rust | wire.rs:279-357 | queue.rs:183,250,299,356,376 | ok |
| | Go | queue.go:687-748; skippable 1131-1137 | queue_test.go:236,272 | **blocking** (F3) |
| | Py | _queue_core.py:724-769 | test_queue.py:147-200 | ok |
| APPEND(progress) / VERIFY(progress_window) | TS/Rust/Go/Py | queue-job.ts:138-153,259-270 / job.rs:537-598 / queue.go:1731-1759 / _queue_core.py:1244-1284 | fx progress, progress_coalesced in each | ok |
| HOLD(changes_wait) / VERIFY(changes_wait) | TS | queue.ts:509-566; queue-core.ts:53-86 | queue.test.ts:633-671; fx wait_* | ok |
| | Rust | work.rs:59-177,303-351; mod.rs:471-488 | contract 1373-1383 | should (F8) |
| | Go | queue.go:1284-1316,1446-1496 | queue_fixtures_test.go:492,498; queue_test.go:698 | should (F9) |
| | Py | _queue_core.py:1104-1144 | test_queue.py:245-258,652-718 | ok |
| LOAD + VERIFY(read_budget) | TS | queue-job.ts:87-93,181-192 | queue.test.ts:564-576; fx job_data, wait_payment_required | nit (F20) |
| | Rust | job.rs:448-475; wire.rs:361-394 | contract 1309-1319 | nit (F20) |
| | Go | queue.go:472-491,1794-1813 | queue_fixtures_test.go:512 | nit (F20) |
| | Py | _queue_core.py:1005-1025,1216-1229 | test_queue.py:406-413 | ok |
| PRUNE(view), Core half / VERIFY(prune) input checks | Core | store_read_model.rs:264-266,353-373 (refuse changes/reset :354-358; CAS :500-505; checkpoint check skipped :474) | apps/core/tests/shared_read_model.rs:194,246,266,342; view_api_http.rs:667-673 | ok |
| PRUNE(view), QS trigger / VERIFY(prune) | QS | view_folder.ex:366,403-441 (threshold :409, body :414-421, 409 drop :428-429, env :444-451) | view_folder_test.exs:254,283,295,315 | ok |
| Fold change (harm 2): initial / on_reject | QS | reducer.ex:45-54,232-253,312-334,375-380 | reducer_test.exs (status describe :275+) | should (F10) |
| | Core validator | store_view.rs:282-286,322-338 | view_api_http.rs:529,550 | ok |

## Findings

1. blocking sdks/python-client/src/allsource_client/queue.py:316-322 (and async twin async_queue.py:320-329): `_auto_extend` catches every non-`LeaseLost` exception, logs, waits `_WATCH_POLL_SECONDS` (1.0, queue.py:22) and calls `extend` again. `QueueCore.extend` advances `job.last_write` only after a successful write (_queue_core.py:1212-1213), so `extend_due` stays in the past: a `402`/`429 quota_exceeded`, an `OutcomeUnknown` or a 4xx re-appends `claimed` every second for the life of the handler. Breaks VERIFY(append_answer) ("402 and 429 quota_exceeded never resend", design :1125) and VERIFY(job_held) ("one extend per lease / 2"), and `work()` does not end on quota (design :641). Evidence: read queue.py:304-322, _queue_core.py:1197-1214. No test drives an extend failure. Fix: on `QuotaExceeded` stop auto-extend and surface it to `work()`; on any other failure wait until the next `lease / 2` (advance a retry deadline), never a fixed 1 s; add a scripted test (quota answer to an extend → exactly one extend request).

2. blocking sdks/rust/src/queue/job.rs:367-373: same defect. `Err(e)` other than `LeaseLost` → `tracing::warn!(… "auto-extend failed; will try again")` then `sleep(EXTEND_TICK)` and `extend` again; `last_hold` unchanged, so `QuotaExceeded` re-appends each tick. Evidence: job.rs:354-377. Fix: return (and surface) on `Error::QuotaExceeded`; back off to `lease / 2` on other errors; test it.

3. blocking sdks/go/queue.go:1131-1137: `skippable` returns true for any `*APIError` with status 429. `QuotaExceededError.Unwrap` returns its `API` error (queue_errors.go:113), so `errors.As` matches a `429 quota_exceeded`. The claim scan then `continue`s to the next candidate (queue.go:1354-1357) and sweep `expire` keeps going (queue.go:1148): every candidate gets a fresh append into a spent quota and `work()` does not stop. Design :437, :1152, :1158 ("`work()` stops claiming"). A `402` is unaffected (status not 429). No Go test sends a quota answer to a claim. Fix: `if quotaError(err) != nil { return false }` first in `skippable`; add a test (429 quota on a claim → no second append, `Work` returns `QuotaExceeded`).

4. blocking sdks/go/queue.go:732-737: a `402`/`429 quota_exceeded` on the ambiguous-outcome read is wrapped as `&OutcomeUnknownError{Err: readErr}`, which `skippable` swallows (queue.go:1132-1134), so `work()` keeps claiming. Design :476-478, :1127 ("402/quota_exceeded on a read raises and ends work()"). Rust (mod.rs:993-995) and Python (_queue_core.py:782-783) raise `QuotaExceeded` here; Go diverges. Fix: `if q := quotaError(readErr); q != nil { return 0, false, q }` before wrapping; test.

5. should sdks/typescript/src/queue-core.ts:438 with :450-455: after an ambiguous enqueue whose read showed nothing, the resend answered `409 version_conflict` returns `{ ok: false }` and queue.ts:174 throws `AlreadyEnqueued`. The 409 means the first send landed late. Design :465-466 and errors table :634: never `AlreadyEnqueued` from an ambiguous outcome. Rust (mod.rs:1000-1001), Python (_queue_core.py:747-748) and Go (queue.go:729-730) raise `OutcomeUnknown`. Fix: `if (status === 409 && code === "version_conflict") { if (write.enqueue && resent) throw new OutcomeUnknown(write.id); return { ok: false }; }`; add the fixture-style unit test.

6. should sdks/typescript/src/queue-job.ts:169: `autoExtend` returns silently on `QuotaExceeded`; the handler keeps running unextended and `work()` keeps claiming until a later request hits the quota. Design :437, :641 (`work()` ends). No resend storm here (unlike F1/F2). Fix: record the error on the job and rethrow from `work()` once the yielded job settles.

7. should sdks/python-client/src/allsource_client/_queue_core.py:54-58: `NAME`, `LANE`, `WORKER`, `ULID`, `RANK` use `re.compile("^…$")` with `.match`; Python `$` matches before a trailing `\n`. Evidence: scratchpad script → `name match newline: True`, `worker match newline: True`. `client.queue("triage\n")` passes and puts a newline into the view name, entity id and `X-Allsource-Caller`; a 27-char `new_id` ending `\n` passes the id check (:895). Binding must refuse (design :1102). Fix: `fullmatch` (or `\Z`) on all five; test with trailing newline.

8. should sdks/rust/src/queue/work.rs:174-177: `ReadClass::Fatal` with a non-`Error::Api` error maps to `PollAnswer::Retry(None)`. `classify_read` returns `Fatal(error_from(resp))` for every 4xx (wire.rs:211), and `error_for_status` turns view refusals (client.rs:524, e.g. `404 view_not_found` after an operator deletes the view, `400 invalid_view`) and `409 version_conflict` into typed non-`Api` variants, so `work()` backs off forever instead of ending. Design :509 ("other 4xx → raise unchanged; work() ends"). Fix: map every `Fatal(e)` to a terminal answer returning `e`; test with a `404 view_not_found` on `changes`.

9. should sdks/go/queue.go:1486-1490 with :1311: a loop that joins another loop's held `changes` request returns the owner's page, fetched with the owner's `after`; `Work` then adopts `page.Revision`. If the joiner's own `after` was lower, changes in (its after, owner's after] never wake it. The doc comment at :1443-1445 says a joiner "reports nothing changed", which the `p.done` branch does not do. Liveness only (the owner loop saw those changes). Fix: for a non-owner, return `&ViewChangesPage{Revision: after, CaughtUp: true}` unless the owner's request `after` equals its own, or rescan whenever the adopted page came from a different `after`.

10. should apps/query-service/lib/query_service_ex/views/reducer.ex:312-319: `initial_allowed?(…, row, …)` checks the row accumulated so far in this event, not the row before it. `@operations` (reducer.ex:18) runs `status` last inside one op, and earlier ops in the list run first, so an op `{"on": …, "set": {…}, "status": {"initial": […]}}`, or any `set` op listed before the status op, creates the row map before the check and `initial` never fires. The contract (docs/contracts/latest-state/README.md status row) says "when the row is absent". The SDK's queue view is safe (status is its first op, alone). Fix: pass the pre-event row into `operate("status", …)` for the `initial` check; add a reducer test with `set` + `status` in one op.

11. should .github/workflows/ci.yml:711: Rust CI runs `cargo test --locked -p allsource` (also :715, :719 with other features); no step enables `queue`. `sdks/rust/tests/queue.rs` is `#![cfg(feature = "queue")]` and the queue fixture arms in contract_fixtures.rs need it, so the Rust queue suite runs only where someone runs the plan's local gate. A gate that runs nowhere looks like a pass. Fix: add `cargo test --locked -p allsource --features queue` to ci.yml.

12. should sdks/typescript/test/queue-e2e.test.ts:218: the whole Integration trophy layer (plan :62-68, "every layer blocks merge") is `describe.skipIf(!BASE_URL)`; nothing in CI or a gate sets `ALLSOURCE_E2E_URL`, and the diff carries no record of a run (409 count / fold lag the plan asks to be printed). It is also the only proof of design Acceptance 5 and the PRUNE "admitted" row (design :1191). Fix: attach the run output (the `console.log` lines) to the PR, and either wire a job or state in the plan that the gate is manual.

13. should .cos/seed (47 lines) and commits dad3668e, 927c3d5f, ff4fbd01: hire-worktree seeding tooling, outside the epic (no story's scope lists `.cos/`; plan :93-210). It is also a shell script where the repo owner's standing preference is a Rust tool. Fix: move to its own change; keep this PR to the epic.

14. nit sdks/rust/tests/contract_fixtures.rs:893-900: the no-feature `queue_case` stub asserts `exchanges.is_some() || request.is_some() || response.is_none()`, true for nearly any file, so without `--features queue` the queue fixtures are only shape-checked. With F11 fixed this matters less. Fix: assert a parsed request shape.

15. nit drift, all four SDKs (TS queue-core.ts:53-86, Rust mod.rs:471-488 keyed by transport pointer, Go queue.go:129-135 shared per client, Py client.py `_queues`): the shared long-poll is per client, design :526-531 says per process. Code is right (two clients may carry different keys or tenants); amend the design.

16. nit drift apps/core/src/store_read_model.rs:212-213: page carries `keys` and `row_count`; design :353-354 says `keys` and `rows` on "every commit answer and read-model page". `rows` is already the page's row map, so `row_count` is right and the contract README documents it; amend the design. The plan's Core unit rows (plan :42-45, "file: store_read_model.rs tests") landed in apps/core/tests/shared_read_model.rs:193-357; fine.

17. nit drift design :1153 vs :445/:1159: "400 schema refusal → EventRejected" vs "422 schema_violation → EventRejected". All four SDKs implement 422 (matches apps/core/src/error.rs:257-275). Fix the design line 1153.

18. nit public API beyond the design: TS `ingestEvent` gains `expected_version` and `caller` (client.ts:263-268, types.ts:66-80) and index.ts:37-39 exports `monotonicUlid`, `queueViewDefinition`, `truncateUtf8`; Python `ingest(..., caller=)`; Go `IngestWithOptions` documents a caller pattern it does not validate. Fix: keep the per-request caller internal to the queue (or validate it), stop exporting helpers.

19. nit dead code: sdks/rust/src/client.rs:474-476 `Resilience::Client` never constructed, hidden by `#[allow(dead_code)]`; sdks/typescript/src/queue-core.ts:71-73 `ChangesWatcher.holding` unused; sdks/go/queue.go:1208-1210 `encodeAppend("", "", …)` pre-check in `Dismiss` can never exceed the cap; sdks/rust/tests/common/queue_seams.rs:5 blanket `#![allow(dead_code)]`. Remove.

20. nit drift TS queue-job.ts:88-91, Rust job.rs:448-475 (`OnceCell::get_or_try_init` caches only `Ok`), Go queue.go:1804-1812: a failed `job.data()` read is re-issued on the next call. Design :1127 says at most once per job. Re-reading after a failure is reasonable; amend the design to "one successful read, cached".

21. nit sdks/python-client/src/allsource_client/_queue_core.py:960 and sdks/go/queue.go:1195-1196: `dismiss` accepts a caller-built row type and trusts its `seq`/`lane`/`rank`/id (taint source, design :1106, "row passed binding" :1131). Fix: re-run row binding in `dismiss`.

22. nit sdks/typescript/src/queue-job.ts:277 `flushLater`: progress timer not `unref`'d (autoExtend is, :163), so a process can stay alive up to 60 s after `complete()`. Fix: unref or clear on settle.

23. nit apps/core/src/store_read_model.rs:119-123: `prune` has `#[serde(default)]` but no `skip_serializing_if`, so every journaled commit (MODEL_EVENT payload, store_read_model.rs:519-524) now carries `"prune":false` forever. Fix: `#[serde(default, skip_serializing_if = "std::ops::Not::not")]`.

24. nit sdks/go/contract_fixtures_test.go:254-264: `fixtureClient` moved from `httptest` to a stub transport; unrelated to queues. Justify in the commit body or split.

25. nit branch shape: 21 commits by one author (`git log --oneline 35d70eda..HEAD`); plan :7 and repo rules require one commit per author before ready. Collapse before marking ready.

Checked and clean:
- Core prune (store_read_model.rs:353-373): drops only version entries with no row, subtracts `key.len() + 128` (matches the add at :275), sets `reset_revision` and `revision`, keeps `checkpoint`/`ready`; refuses `changes`/`reset` with `InvalidInput` before journaling (:354-358, apply runs on a clone at :516-518); CAS at :500-505; journaled and replayed by `fold_journal` (:185-203). `changes?after` older than it → `view_reset` via `after < model.reset_revision` (:650). No per-tenant compute added.
- Core validator (store_view.rs:282-338): `initial` ≤32 strings ≤128 bytes, `on_reject` ∈ {apply_rest, skip_event}, else `invalid_view`.
- QS: `commit_read_model_meta` (rust_core_client.ex:797-829) tolerates a Core without counts (`nil` → no prune, view_folder.ex:412); prune keeps the checkpoint, so a sibling's conflict path (view_folder.ex:384) retries its batch instead of resyncing.
- Fixtures: 46 files, all requests carry the caller header (script above). All four suites fail on an unconsumed `queue_*` fixture (TS contract-fixtures.test.ts:425-427; Rust contract_fixtures.rs:1392-1395 with `--features queue`; Go contract_fixtures_test.go:113; Py `test_fixtures_exist` set equality).
- Acceptance 7: `rg -n "(apps|crates)/" sdks/typescript/src sdks/rust/src sdks/go sdks/python-client/src -g "!*.md"` → 0 matches.
- Task-tracker ids in changed source: none (the one `US-005` hit, sdks/rust/src/projection_worker.rs:211, predates this range).
- Secrets: none added in the range (PEM hits are pre-existing test fixtures).
- No-retry/breaker bypass on queue requests: TS client.ts:792-815 `sendDirect`; Rust `Resilience::Off` (wire.rs:274, work.rs:148 → client.rs:460-461); Go `once` path; Python has none.

Not checked: Rust and Go suites not run by me (per brief); e2e not run; Rust sub-review read only; TS `queue-e2e.test.ts` helpers above :190 only skimmed.
