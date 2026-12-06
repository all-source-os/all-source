---
design: docs/plans/2026-12-05-sdk-work-queues-design.md
design-sha256: superseded
target: 54ba1275 design amendment
verdict: findings
---

Design: `docs/plans/2026-12-05-sdk-work-queues-design.md` (line numbers after 54ba1275).
Read only. No build, no test run.

## 1. APPEND(progress) binding (design :1068-1071) — TRUE

Entity `queue:<name>:progress`, payload `{item, seq_at_report, data}` in every SDK and fixture:
- TS `sdks/typescript/src/queue-job.ts:262-268` — `queue:${name}:progress`, `{item: this.id, seq_at_report, data}`
- Rust `sdks/rust/src/queue/job.rs:287-296` — `item: Some(self.id)`, `queue:{}:progress`
- Go `sdks/go/queue.go:634-638` (struct `item`/`seq_at_report`/`data`), `:1745-1747` (`"queue:"+name+":progress"`)
- Python `sdks/python-client/src/allsource_client/_queue_core.py:1257-1265`
- Fixture `sdks/contract/fixtures/queue_progress.json:228-236` — `queue:triage:progress`, `item` 26 chars, no `expected_version`; `queue_progress_coalesced.json:229,262` same entity
- Agrees with design prose :227-229 and fixture table :742.

## 2. `422 schema_violation` on append → EventRejected, nothing resent (design :1156) — TRUE

- Core `apps/core/src/error.rs:257-275` — `SchemaViolation` → `UNPROCESSABLE_ENTITY`, `error.code = "schema_violation"`; test `:392-404`
- TS `sdks/typescript/src/queue-core.ts:449` — throws `EventRejected`, before readBack/resend
- Rust `sdks/rust/src/queue/wire.rs:335-347` — returns `Error::EventRejected`
- Go `sdks/go/queue.go:719-724` — returns `EventRejectedError`, no loop
- Python `sdks/python-client/src/allsource_client/_queue_core.py:760-761` — raises `EventRejected`
- Progress append exempt (drops any non-2xx: `queue-job.ts:279-281`, `job.rs:317-319`); design :481-482 carves this out. Consistent.

## 3. One long-poll per queue per client (design :527-531) — TRUE

Shared state keyed per client, not per process:
- TS `sdks/typescript/src/queue-core.ts:53-57` (`QueueShared` "per name on one client"), `:61` `transport.shared(name)`; used `sdks/typescript/src/queue.ts:534`
- Rust `sdks/rust/src/queue/mod.rs:471-488` — map keyed `(transport ptr, view)`
- Go `sdks/go/queue.go:204` — `c.queues.LoadOrStore(name, ...)` on client; `:1462-1467` awaitChanges uses `q.shared`
- Python `sdks/python-client/src/allsource_client/client.py:143-144`, `async_client.py:157-158`, `queue.py:67-73` ("Per client, per queue name")

## 4. Read-model page `keys` + `row_count`, commit answer `keys` + `rows` (design :353-355) — TRUE

- Page: `apps/core/src/store_read_model.rs:205-216` (`ModelPage { keys, row_count, rows: BTreeMap }`), filled `:737-739`
- Commit: `apps/core/src/infrastructure/web/read_model_api.rs:226` — `{"revision", "keys", "rows"}` from `ModelMeta` (`store_read_model.rs:57-66`)
- Contract `docs/contracts/latest-state/README.md:101-111` (page), `:125` (commit). Agrees.

## 5. `job.data()` one successful read cached, failed read re-issued (design :1130) — TRUE

- TS `sdks/typescript/src/queue-job.ts:96-101` — `dataRead ??=`, `.catch` resets to `undefined`
- Rust `sdks/rust/src/queue/job.rs:102,465-491` — `tokio::sync::OnceCell::get_or_try_init`; error leaves cell empty
- Go `sdks/go/queue.go:1817-1835` — `dataLoaded` set only after successful query; error returns early
- Python `sdks/python-client/src/allsource_client/_queue_core.py:1240-1253` — `job.data` set only after `check_read` passes; sync `queue.py:253-257`, async `async_queue.py:247-251` delegate

## Leftover-wording scan

rg for `progress:`, `400`, `per process`, `rows` on pages, `at most once per job`:
- `progress:<ulid>` entity: gone. `:742`, `:227` agree.
- `400` schema refusal: gone. `:446-447`, `:644`, `:1162` say `422 schema_violation`. Remaining `400`s (`:352`, `:379`, `:448`, `:814`, `:916`, `:1194`) are prune / invalid_view / generic 4xx — unrelated.
- `rows` on read-model page: gone (`:353-355` only).
- `at most once per job`: gone.
- `per process`: still at `:276`, `:855`, `:1012`, `:1090`, `:1129`. See F1, F2.

## Findings

**F1 — `:276` "once per process" contradicts code and sits outside the redefinition's scope.**
`:531` says "per process" *below* means per client. `:276` is above it, so it still reads literally: view info fetched once per process. Code checks view info per client: TS `queue-core.ts:55` (`viewReady` on `QueueShared`), Go `queue.go:128-129,581-583` (`viewChecked` on per-client `queueShared`), Python `queue.py:67-68,113-114` (`view_ok` on per-client `SharedState`), Rust per-client shared core.
Fix: `:276` → "the first `work()` or `enqueue()` on a client calls ... (once per client per queue)".

**F2 — `:531` scoping clause instead of fixing the four sentences it redefines.**
`:855`, `:1012`, `:1090`, `:1129` still say "one per process per queue"; a reader landing on the Semantic ISA tables (`:1012`, `:1090`, `:1129`) never sees `:531`. Fragile: any new "per process" below `:531` silently changes meaning.
Fix: replace "per process" with "per client" at `:855`, `:1012`, `:1090`, `:1129`; drop the "per process below means..." sentence from `:531`.

**F3 (minor, outside design) — code comments still say per process.**
`sdks/typescript/src/queue-core.ts:65` "One held `changes` request per process per queue"; `sdks/go/queue.go:128` "per-process state of one queue name on one client". Contradict `:527-531` and their own structs.
Fix: "per client" in both comments (separate code change; not part of this doc commit).

**F4 (nit) — `:1156` and `:1162` duplicate the 422 row.**
Both rows say `422 schema_violation` → `EventRejected`, nothing resent. No contradiction.
Fix: drop the `422 schema_violation or` part of `:1162`, leaving "another `4xx`".
