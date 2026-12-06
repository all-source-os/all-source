---
design: docs/plans/2026-12-05-sdk-work-queues-design.md
design-sha256: 50013cf6c3195cbf9df26a46812e1ca0dd84b09fb0c64e73930e7a25fbcbcc34
verdict: clean
---

Hash confirmed: `shasum -a 256` matches. Reviewed commit 83363b2b. Read only; no build, no test.

- F1 fixed: docs/plans/2026-12-05-sdk-work-queues-design.md:276 — "on a client ... (once per client per queue)".
- F2 fixed: no "per process" / "per-process" left in design (rg empty); scoping clause gone from :531; per client at :855 (budget row), :1012, :1090, :1129 (HOLD(changes_wait) rows).
- F3 fixed: sdks/go/queue.go:128, :535; sdks/typescript/src/queue-core.ts:65; sdks/rust/src/queue/mod.rs:472; sdks/python-client/src/allsource_client/queue.py:27; sdks/python-client/src/allsource_client/async_queue.py:38 — all say per client; rg "per process|per-process|this process" over the five files empty.
- F4 fixed: failure table carries `422 schema_violation` in one row only, :1156; :1162 now "Another `4xx`". Other mentions are different tables and agree: :446 (answer order), :644 (error type), :1128 (VERIFY(append_answer)).

Consistency, whole design:
- One long-poll per client per queue: :276, :527-531, :855, :1012, :1090, :1129 agree.
- `422 schema_violation` → EventRejected, never resent: :446, :644, :1128, :1156 agree.
- Progress entity `queue:<name>:progress`, `item` in payload: :227, :742, :1068 agree.
- Page `keys` + `row_count`, commit `keys` + `rows`: :353-356, :1160 agree.
- `job.data()` one successful read cached, failed read re-issued: :134, :1130, :1195 agree.

Non-blocking nits (no contradiction):
- docs/plans/2026-12-05-sdk-work-queues-design.md:531 — "tenants; The gateway" capital after semicolon, left by the clause removal. Fix: "tenants. The gateway".
- docs/plans/2026-12-05-sdk-work-queues-design.md:532 — "8 worker processes per queue" assumes one client per process; :530 just said two clients in one process hold two. Fix: "8 worker clients per queue (one per process in the usual case)".
- docs/plans/2026-12-05-sdk-work-queues-design.md:833 — e2e case "four `work()` loops in one process share one held `changes` request"; sharing is per client. Fix: "four `work()` loops through one client".
