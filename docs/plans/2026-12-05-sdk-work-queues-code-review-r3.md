---
target: feat/sdk-work-queues HEAD
verdict: clean
---

HEAD = 24bf5c98 `fix(sdk-python): refuse a trailing newline in caller and view names`. Files: `_protocol.py` (+2/-2), `tests/test_queue.py` (+9/-2), r2 review doc + `docs/README.md` index line.

## Fix correctness
- `sdks/python-client/src/allsource_client/_protocol.py:194` `_CALLER.match` → `_CALLER.fullmatch`. Closes r2 New 1. Pattern `:56` `^[a-z][a-z0-9_.]{0,63}$`: under `fullmatch` the `$` may still sit before a final `\n`, but the `\n` is then left unconsumed and fullmatch fails. `"svc.ingest\n"` refused. Correct.
- `_protocol.py:82` `_VIEW_NAME.match` → `_VIEW_NAME.fullmatch`. Pattern `:55` `^[a-z0-9_-]{1,48}$`. Same reasoning. `_view_path` is the one choke point for define/get/delete/latest/entities/changes and `ViewSync.__init__`, so every view path gets the fix. Sync and async clients share `_protocol`, so both get it.
- `^`/`$` left in both patterns: redundant under fullmatch, harmless. The caller error message still prints `^…$`, which is text only.

## Tests can fail on old code (`git show HEAD~1:…/_protocol.py`)
- `tests/test_queue.py` `test_ingest_refuses_a_bad_caller[svc.ingest\n]`: old `:194` `.match` accepts → no ValueError from `caller_headers` → `client.ingest` → `_send` (`client.py:120-127`) → real httpx to `BASE_URL` `http://localhost:3902` (`tests/queue_harness.py:23`), test has no `httpx_mock`. The outcome is `httpx.ConnectError` or h11 `LocalProtocolError` on the header newline. Both descend from `httpx.HTTPError(Exception)`, not ValueError → `pytest.raises(ValueError)` fails. Valid.
- `test_a_view_name_with_a_trailing_newline_is_refused`: old `:82` `.match` accepts → path `/api/v1/views/orders\n` → httpx URL parse raises `httpx.InvalidURL` (non-printable char), which subclasses `Exception`, not ValueError → fails. Valid.
- `[Bad Caller]` case kept from old test; fails at regex on both versions (guards against an accept-all regression).
- Not run against old code (read-only hire). The reasoning above traces the exception path from httpx's class hierarchy; it is not an observed run.

## Remaining `.match(` in `sdks/python-client/src` (`rg` for `.match(`, `.fullmatch(`, `re.match/search/fullmatch`, `.search(`)
- `_queue_core.py:259` `_TIMESTAMP.match(value)`: pattern `:60` ends with `$`. It is not caller-input validation: `parse_ts` reads server state only (`:657-661`, `:836`, `:1113`, `:1238`). A trailing `\n` still parses to the same datetime because the groups exclude it, so nothing is mis-sent. OK.
- `_queue_core.py:329` `_DELTA_SECONDS.match(value)`: pattern `:62` `^\d+$` ends with `$`. Not caller input: it reads the server's `Retry-After` header (`:706`), and `value.strip()` at `:328` removes any `\n` first. OK.
- `_protocol.py:82`, `:194`: now `fullmatch` (above).
- `_queue_core.py:496, :578, :633, :635, :643, :897, :999, :1312`: `fullmatch` on unanchored patterns `:54-58` (r1 F7). OK.
- `re.match`/`re.search`/`.search(`: 0 matches.
- No other dollar-anchored `.match` validates caller input.

## Suite
- `sdks/python-client/.venv/bin/python -B -m pytest -q -p no:cacheprovider --rootdir sdks/python-client sdks/python-client/tests` → `346 passed in 11.69s` (r2: 344; +2 = new view test + parametrized caller case).

## r2 nits
- New 2 (`sdks/rust/src/queue/work.rs:95-102`, `FailedPoll::take` → `Error::Config` for sibling loops): open, recorded for Reflect. Not blocking.
- New 3 (`sdks/go/contract_fixtures_test.go:254-264`, stub-transport move unexplained): open, goes in the collapsed commit body at ship. Not blocking.

## Findings
None blocking, none should.
