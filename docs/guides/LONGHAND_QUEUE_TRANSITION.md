# Longhand team queue onto SDK work queues

Written 2026-12-08 against AllSource `main` `5b0841db` and Longhand `main` `0e87c9898`. Status updated
2026-12-11 (section 0).

This guide is for the Longhand engineer who will move Longhand's team queue onto the work queues that
shipped in the AllSource SDKs in `d604d8ca` (PR #456). It records where the queues stand, maps every
Longhand team-queue concept to its SDK equivalent or names the gap, and gives an ordered plan. Each phase
in the plan has an entry condition, a check a person can run, and a rollback. Sections 1 to 9 are the
plan as written on 2026-12-08; section 0 says what was decided and built since, and where it departs
from the plan.

Related: [design](../plans/2026-12-05-sdk-work-queues-design.md),
[proposal](../proposals/QUEUES_ON_CORE.md), [brief](../plans/2026-12-05-sdk-work-queues-brief.md),
[measurements](../reports/2026-12-06-sdk-work-queues.md),
[read-model retention proposal](../proposals/READ_MODEL_COMMIT_RETENTION.md).

Paths starting `longhand:` are in the Longhand repository at `origin/main`. Every other path is in this
repository. `CP/` stands for `longhand:control-plane/`, and `DT/` stands for
`longhand:apps/desktop/src/`.

## 0. Status on 2026-12-11

Phases 0 to 6 are built. Phase 0 ran in production on 2026-12-09. Phases 1 to 6 landed in Longhand as
`longhand:74d0f9ddb` (PR technical-leaders/longhand#2269, merged 2026-12-11), designed in
`longhand:docs/decisions/ADR-111-the-team-queue-offers-work-through-an-allsource-work-queue.md`. Every
team ships in mode `off`. Phases 7 and 8 are not started.

**Decisions that change this plan.** The owner made each one on 2026-12-10 or 2026-12-11.

| Plan as written | Decided | Why |
|---|---|---|
| Route 1, desktops run `work()` (section 5) | **Route 2**: the control plane runs the offer pass inside claim-batch and hands jobs to desktops over its existing API. Desktops hold no AllSource key | Gateway keys are scoped by verb only (`apps/control-plane/managed_keys.go`), and every Longhand org shares one tenant, so a desktop key could read and append any org's events. Peak open desktops were 13 per hour, above the 8-slot cap (R6) |
| GAP-24: mirror team-queue producers only | Also mirror the classification-candidate producer | All 10,547 team-queue enqueues on the one queue-backed team came from it; member shares were 0 |
| GAP-8: complete the job on entering review | The SDK job ends at hand-off. A desktop that dies after hand-off is re-queued by Longhand's heartbeat reap, bounded by its existing `MAX_*` ceilings | With Route 2 the control plane holds the job; no SDK lease spans a run |
| GAP-9: `fail({reason, retry})` with SDK backoff | Not used; Longhand's `classify()` schedule stays | Follows from the hand-off decision |
| GAP-14 to GAP-17 move to the desktop | Stay in the control plane | Route 2 keeps the claim decision there |
| GAP-19: projection or second view | A Longhand projection of terminal items | No AllSource change |
| Phase 4: stale-backlog policy | Carry the Queued backlog across. A new fold reason `sdk_max_age` expires a no-TTL item 14 days after `max(enqueued_at, the team's move to shadow)`; a redrive starts a fresh 14 days; TTL lanes are unchanged | The fold ignored expiry on items without `expires_at`, so the SDK's `max_age` alone was a no-op |
| GAP-2: a separate id map | The SDK row's `ref` is the Longhand item id; the sync planner dedupes | One fewer stream |
| Phase 2: who defines the view | The control plane's mode route calls `Queue::ensure_view()`, added in `allsource` 0.31.1 (AllSource `3da87c94`, tag `sdk-rust-v0.31.1`), before it records the first mode other than `off`. A different stored view is never replaced | 0.31.0 kept the check crate-private |

**Phase mapping.** Longhand's PR numbers its phases differently: its Phase 2 (fold change and the
`off` / `shadow` / `offer` mode route, `GET|POST /api/v1/team-queue/sdk-mode`) covers this guide's
Phase 2; its shadow diff (`queue-sdk-sync` dry run) is Phase 3; its sync duty is Phase 4's backfill; its
offer pass is Phases 5 and 6; `--off --delete-view` is the rollback.

**Production checks run on Longhand's tenant** (scratch queues, views deleted after):

- Phase 1 round trip, queue `lh_phase1_1796962697`: enqueued `bfe879a1-fcbd-4b9f-9f11-534ddd1d668c`,
  claimed `a953d210-4d13-4b49-84db-461c24f9dfef`, completed `7b513f70-66fe-4a47-82c4-77505b752476`.
- R6, queue `lh_r6_1796989667`, 2026-12-11T11:47:55Z: a stopped `work()` loop freed its held `changes`
  slot; 8 concurrent waits were all held, none refused. Not checked: that a ninth is refused.
- Backlog recount (`queue-probe`, read-only): 7,557 items, 4,898 Queued, 49 Claimed, 117 Completed,
  7 DeadLettered, 2,486 Dismissed. One team (`01kwt3gpn0kzrmgar8vp40gxv4`) is queue-backed, with 7 lanes.

**Owner steps left:** deploy the control plane; move one team to `shadow` and read the
`queue-sdk-sync` dry run; move it to `offer` and measure claim latency on the real gateway. Then
Phases 7 and 8, and the open AllSource items in section 9.

## 1. What changed since the brief

The brief and the proposal were measured on a copy of Longhand's archive taken 2026-12-05. They describe
the team queue as storing whole-queue snapshots in Core, and that part is out of date:

- **Longhand stopped writing snapshots to Core on 2026-10-25** (`longhand:d7ecaf05f`, ADR-097). Snapshots
  are now one zstd JSON object per (org, team) in R2, under `regions/{region}/derived-snapshots/v1/...`,
  overwritten in place (`CP/api/src/infrastructure/snapshot_store/mod.rs`, `r2_store.rs`). Board reads
  (`CP/api/src/infrastructure/allsource/team_queue.rs`, `write_checkpoints`), the post-read refresh, and a
  retention change (`CP/api/src/infrastructure/allsource/team_queue_retention.rs:67,86`) all write to
  that object, not to Core.
- **The 1,969 `team_queue.snapshot.chunk` events, 460.2 MB of JSON, are legacy rows still held in Core.**
  Nothing reads or writes them. The commit that retired them says so: "the existing chunk events in the
  tenant are no longer read and can only be removed on the AllSource side". They are most of the 1,488.5 MB
  of resident memory the brief attributes to the queue.
- **Reclaiming that memory does not need the SDK migration.** It needs those events erased on the
  AllSource side, which is step 4 of the retention proposal's recommended order: Longhand confirms the
  generations are unused, then a scoped erasure removes them. That step is tracker task t-7e00c0, and
  it ran in production on 2026-12-09 (Phase 0).

What the SDK migration still fixes is the read shape. Today a desktop polls a whole-team board. After the
migration, workers hold one `changes` long-poll per queue and claim with optimistic concurrency. It also
ends the backlog that never expires: 4,882 items whose newest event is `enqueued`.

Three more corrections:

- **Longhand's queue writes are unconditional by choice.** `ingest_work_item_event` sets no
  `expected_version` (`CP/api/src/infrastructure/allsource/team_queue.rs`). Claims are serialized by a
  Redis `SET NX` gate plus guards in the fold (`CP/api/src/application/claim_gate.rs`,
  `team_queue_arbitration.rs`). The Rust SDK has had `expected_version` since 0.24.0. The comment at
  `CP/api/src/application/team_queue_arbitration.rs:16-18` saying the SDK lacks compare-and-set is out of
  date.
- **`queues/*` is not a separate fold.** It administers `queue_binding:` lanes
  (`CP/interfaces/src/interfaces/http/queues/`).
- **Withdrawn is Longhand's `Cancelled` status**, not a separate state
  (`CP/api/src/domain/team_queue_fold_withdrawn.rs`).

## 2. Where queues stand

| Item | State | How it was established |
|---|---|---|
| SDK queue code | On `main` in `d604d8ca`, merged 2026-12-08 03:38 UTC. No later commit touches `sdks/` or `apps/core/src`. Two later commits touch `apps/query-service`, both deployment fixes for view folding (`98d528bc`, `6110e32f`). | `gh pr view 456`; `git log d604d8ca..origin/main -- sdks apps/core/src apps/query-service` |
| CI | "Queue end to end through the gateway" ran on a push to `main` and passed: run 47992803628, head `f12a4b48`. The tracker entry for `t-5ee546` and the queue report still say it has not run in CI. | `gh run view 47992803628` |
| Core in production | `allsource-core` v71, released 2026-12-08 20:23 UTC: the same image as v70 (digest `sha256:30254f1b…`, labelled `f12a4b48`, which contains `d604d8ca` and `e45e5fff` retention), moved to shared-cpu-6x 12 GB (`502c59eb`). | `fly releases -a allsource-core --image`; `fly machine list -a allsource-core`; `git merge-base --is-ancestor` |
| `ALLSOURCE_VIEWS` on Core | `1`, applied with the `f12a4b48` deploy. `fly secrets list` shows it Deployed, with the same digest as `ALLSOURCE_READ_MODEL_TRIM`, which is also `1`. View routes answer: the production round trip below reads them. | `fly secrets list -a allsource-core`; stand-up "Update 2026-12-08" |
| Query Service in production | `allsource-query` v59, released 2026-12-08 ~19:35 UTC, image `sha-6110e32f…`. View folding is on (`VIEWS_FOLD_ENABLED=true`, `98d528bc`) and signs with its own `system`-tenant admin key, `VIEWS_CORE_API_KEY` (`6110e32f`). Before `98d528bc` production folded no views: a queue item enqueued through the gateway was stored in Core but never appeared in `list()`. Before `6110e32f` the folder signed with a `default`-tenant key and Core answered `403 admin_required` on every catalog poll. | `fly releases -a allsource-query --image`; both commit messages |
| Gateway in production | `allsource-control-plane` v139, released 2026-12-08 04:26 UTC, image tag `deployment-01M99YBZ…` with revision label `unknown`; `/health` reports version 0.30.2. The deployed commit is not recorded. The last commit touching `apps/control-plane` on `main` is `6b3ee3a0` (03:46 UTC, 40 minutes earlier), so v139 is consistent with `main`, not proven to be it. It serves the view routes: the production round trip below goes through it. | `fly releases -a allsource-control-plane --json`; `fly image show`; `curl https://api.all-source.xyz/health`; `git log -- apps/control-plane` |
| Queue end to end in production | **Shown, 9 of 10.** 2026-12-08 ~19:40 UTC, `sdks/typescript/test/queue-e2e.test.ts` through `https://api.all-source.xyz` on trial tenant `onboard-queue-e2e-20261208-delete-me-at-example-com`: 50 items over 4 workers drained in 7,937 ms with 130 claim 409s, fold lag 810 ms, an idle worker made 3 requests in 60 s. The failing case is prune: it assumes `ALLSOURCE_VIEW_PRUNE_TOMBSTONES=50`, and production keeps the default 20,000. Pruning at the real threshold is not shown. | stand-up "Update 2026-12-08" (`docs/reports/2026-12-07-sdk-queue-standup.html`); `docs/reports/2026-12-08-infra-costs-status.md` |
| Rust SDK | Source declares `allsource` 0.30.0 with feature `queue` (`sdks/rust/Cargo.toml:3,28`). crates.io has a 0.30.0 that predates the queue and has no `queue` feature. A new version number is needed. The last `sdk-rust-*` tag is `sdk-rust-v0.24.0`. **Not released.** | crates.io index for `allsource`; `git tag -l 'sdk-*'` |
| TypeScript SDK | Source declares `@allsourcedev/client` 0.25.0. npm latest is 0.23.1. **Not released.** The name `@allsource/client` in `CLAUDE.md` is stale. | `npm view @allsourcedev/client` |
| Python SDK | Source declares `allsource-client` 0.25.0. PyPI returns 404. **Not released.** | `pip index versions allsource-client` |
| Go SDK | Module path `github.com/all-source-os/allsource-go`. The Go proxy returns 404, and no public repository exists at that path. **Not released at that path.** | `proxy.golang.org`; `git ls-remote` |
| Read-model trim | Shipped in `e45e5fff` (PR #455), on in production since 13:46 UTC (`ALLSOURCE_READ_MODEL_TRIM=1`). First pass 13:55:58 UTC: 8 files rewritten, 19,860 rows removed, 0 refused, 0 errors. Longhand's three read models restore afterwards with unchanged digests. No effect on resident memory is visible in the following 6 hours. The tracker entry for `t-fc6d4d` cites PR #463; the actual PR is #455. | stand-up "Update 2026-12-08"; `docs/reports/2026-12-08-infra-costs-status.md` |
| Read-model commits out of the resident set | Epic `t-65180b` is open; its design is a draft with open findings. | `cn show t-65180b` |
| Retention follow-ups | Epic `t-b957e1`: 9 of 10 tasks open. | `cn show t-b957e1` |
| Erasure of legacy snapshot chunks | t-7e00c0. Erased in production 2026-12-09: 2,184 events, `apply` verified with 0 matches. | `cn show t-7e00c0`; [erasure report](../reports/2026-12-09-longhand-snapshot-erasure-dry-run.md) |
| Push through the gateway | Absent. No WebSocket or SSE route is registered in `apps/control-plane`, and there is no tracker task. Wake-ups are long-poll only. | source grep; `cn list --all` |
| Longhand adoption | None. Longhand pins `allsource` 0.30 without `queue` (`CP/Cargo.toml:84`, lock 0.30.0), and no Longhand code calls the SDK queue. | `git grep` on Longhand `origin/main` |

## 3. SDK surface, as shipped

Names are taken from the source on `main`.

- **Rust** (feature `queue`): `QueryClient::queue(name, QueueOptions)`. The queue hangs off `QueryClient`,
  not `CoreClient` (`sdks/rust/src/queue/mod.rs:535`). `Queue` has `enqueue(NewItem)`,
  `list(ListOptions)`, `work(WorkOptions)`, `sweep()`, `dismiss(&QueueRow, DismissOptions)` and
  `migrate_view(u64)`. `Job` has `complete(CompleteOptions)`, `fail(FailOptions)`, `release()`,
  `extend(ExtendOptions)`, `progress(Value)`, `data()` and `version()`.
- **TypeScript**: `client.queue(name, opts)` with `enqueue`, `list`, `work`, `sweep`, `dismiss` and
  `migrateView`. `Job` has `complete`, `fail`, `release`, `extend`, `progress` and `autoExtend`.
- **Go**: `Enqueue`, `List`, `Work(ctx, opts, handler)`, `Sweep`, `Dismiss`, `MigrateView`.
- **Python**: `enqueue`, `list`, `work(*, worker, stop)`, `sweep`, `dismiss`, `migrate_view`.

Behaviour that matters for Longhand:

| Topic | Behaviour | Source |
|---|---|---|
| Defaults | Lanes `["default"]`, lease 5 min, `max_age` 14 days, `max_attempts` 5, `retry_backoff` 30 s, clock skew 5 s. Rust and TypeScript match. | `sdks/rust/src/queue/mod.rs:121-126`; `sdks/typescript/src/queue-core.ts:196-204` |
| Names | Queue `^[a-z][a-z0-9_]{0,41}$`. Lane `^[a-z0-9_]{1,32}$`. A Longhand `workflow_ref` containing dashes, dots or capitals cannot be used raw as a lane. | `sdks/typescript/src/queue-wire.ts:3-4` |
| Item id | `queue:<name>:item:<ULID>`, generated once per `enqueue` call. There is no caller id. `newId` exists only as a test seam. | `queue.ts:150`; `queue-core.ts:108` |
| Enqueue retry | The SDK resends the identical body, with the same id, on named 503 refusals and ambiguous outcomes, up to 3 sends. These retries cannot duplicate. A second `enqueue` call from Longhand mints a new id. | `queue-core.ts:222,421-446` |
| Order | View key `{lane}:{rank}:{entity_id}`. `rank` is supplied by the caller and defaults to 500000000. The order is (lane, rank, ULID creation). `enqueued_at` plays no part in it. | `queue-wire.ts:9`; `queue.ts:139-147` |
| Claim | There is no public claim call in any SDK. Claims happen only inside `work()`. Each claim is one append with `expected_version = row.seq`, so exactly one claimer gets 200 and the rest get 409. A view row the fold has not yet updated can earn the loser more than one 409. | `sdks/rust/src/queue/job.rs:148` (`pub(crate)`); `queue.ts:437` (private) |
| Worker identity | `WorkOptions.worker` is set per `work()` call and recorded on each claim. | `work.rs:47-54`; `queue.ts:60-63` |
| Concurrency | No option exists. Concurrency equals the number of `work()` loops. Rust loops in one process share one held `changes` request per queue. | `work.rs` (`Watcher`) |
| Lease | `lease_until` lives in the `claimed` payload. Every held job auto-extends at half the lease in both SDKs, and there is no ceiling. In TypeScript, a job kept after the `work()` generator resumes past `yield` stops auto-extending and needs `extend()`. | `queue-job.ts:165-186`; `job.rs:363-392,425` |
| Attempts | Every claim counts as an attempt, including re-claims after a lapsed lease. When `attempts >= max_attempts` the row is dead-lettered at scan time with reason `max_attempts`. | `queue.ts:402-405,441`; `work.rs:592-594` |
| Fail | `FailOptions` carries `reason` and `retry`, nothing else. `retry` (the default) gives `retry_scheduled` while attempts remain, with delay `min(retry_backoff × 2^(attempt−1), lease)`. Otherwise, or with `retry: false`, the row becomes `dead_lettered`. There is no per-call delay and no data field. | `queue-job.ts:113-127`; `job.rs:54-76,513-536` |
| Sweep | `work()` calls `sweep()` only while idle, at most once per lease. A worker that never goes idle never sweeps. Expired rows are never claimable. No server timer exists. | `queue.ts:511-523`; `work.rs:425` |
| Dismiss | Admits claimed rows and does not check the lease. The job holding the row is not signalled, and its next write fails with `LeaseLost`. | `queue.ts:259-287`; `mod.rs:1068-1082` |
| List | One lane per call. The cursor is the opaque view key from the previous page's `next`, not an item id. The ETag covers one page body, not the whole queue. | `queue-core.ts:520-548`; `apps/core/src/infrastructure/web/view_api.rs` |
| Wait | `changes?after&wait`. The SDK clamps the wait to 1–20 s and the gateway to 0–20 s (`apps/control-plane/views.go:22,76-84`). The gateway holds 64 slots, at most 8 per tenant, and answers 429 `pool_full` beyond that (`apps/control-plane/egress_guard.go:42`). The SDK backs off on that 429. Only `quota_exceeded` (402, or 429 with that code) ends `work()`. | `queue.ts:102-107,562-568` |
| View definition | The SDK defines the view on first `enqueue` or `work()` unless `defineView: false`. It refuses to run against a different existing definition (`QueueDefinitionMismatch`). Core itself overwrites on `PUT` and has no generation precondition, so any key with `projections:write` can replace a live definition. `DELETE` resets the rows, but any process running with `defineView: true` puts the view back. | `queue.ts:328-348`; `apps/core/src/store_view.rs:536-606` |
| Limits | Payload over 4,096 bytes is refused before sending. `ref` over 256 bytes is refused. `reason` over 1,024 bytes is cut at a character boundary. | `queue-core.ts:366,384`; `queue-job.ts:118` |
| Stop | Rust: drop the stream. TypeScript: `signal`. Go: cancel the context. Python: the `stop` event. A yielded job stays claimed until it settles or its lease lapses. | `work.rs:40-41`; `queue.ts:60-64`; `queue.go:1259-1262` |
| Caller header | Every request carries `X-Allsource-Caller: queue.<name>`. The gateway attributes event-query responses by caller, but not view reads or appends. | `apps/control-plane/query_egress.go` |
| Server caps | A read model holds at most 100,000 keys and 32 MiB. The Query Service prunes at 20,000 tombstones (`ALLSOURCE_VIEW_PRUNE_TOMBSTONES`). | `apps/core/src/store_read_model.rs`; `apps/query-service/lib/query_service_ex/views/view_folder.ex:37,443-447` |

## 4. Concept mapping

The Longhand team queue has eight statuses: Queued, Claimed, Completed, Failed, DeadLettered, Dismissed,
Expired and Cancelled (`CP/api/src/domain/team_queue.rs:74`). It writes 18 `team_queue.work_item.*`
event types (`CP/api/src/domain/team_queue_event_meta.rs:7-26`). The SDK's statuses are `enqueued`,
`claimed`, `released`, `failed`, `retry_scheduled`, `completed`, `dead_lettered`, `expired` and
`dismissed`. The open view keeps only rows that are not terminal.

Status values: **MAPPED** means the same behaviour. **PARTIAL** means close, with the difference stated.
**GAP-n** means there is no SDK equivalent; the disposition is in 4.1.

| # | Longhand | Where | SDK | Status |
|---|---|---|---|---|
| 1 | Enqueue, `POST /team-queue/enqueue`. Admission: the binding must permit enqueue (409 `not_queue_backed`); the workflow must be live (409 `workflow_retired`); classification-candidate and schedule record kinds are refused (400 `reserved_record_kind`) | `CP/interfaces/src/interfaces/http/team_queue/handlers.rs:353-441` | `enqueue`. A direct SDK enqueue skips all three checks. | PARTIAL |
| 2 | Duplicate share of a record that is already live: 200 `alreadyLive`, revised in place if still Queued. 409 `already_enqueued` happens only on a mint-fence race. Shares without a record are never deduplicated | `CP/interfaces/src/interfaces/http/team_queue/share_mint.rs:105` (`revise_live`, `just_shared`) | None | GAP-1 |
| 3 | Item ids. Member shares mint a fresh ULID (`handlers.rs:439`). Classification, schedule and hosted-run producers use deterministic ids (`CP/api/src/domain/work_item_key.rs`) | as cited | SDK ULID only | GAP-2 for the deterministic producers |
| 4 | Revive policy: `DismissedOnly` (default), `Never`, or `Finished` (Dismissed, Completed, Expired, Cancelled). The member route is fixed to the default and always mints a new id, so revive happens only for deterministic-id producers | `CP/api/src/domain/queue_binding_policy.rs:18-27`; `handlers.rs:450` | None | GAP-3 |
| 5 | `revised` (title, expiry) | `share_mint.rs:130` | None | GAP-4 |
| 6 | `expires_at`, stamped server-side from the binding's `item_ttl_minutes`; empty means it never expires | `handlers.rs:449` | `max_age`, one per queue, stamped at enqueue | PARTIAL: per queue, not per lane |
| 7 | Lane = (team, `workflow_ref`) | `CP/api/src/domain/queue_binding.rs:63` | `NewItem.lane`, which must match the lane regex | PARTIAL: needs a name map |
| 8 | Order `(enqueued_at, item_id)` | `handlers.rs:123` | `rank` plus ULID order | PARTIAL: Longhand sets `rank` explicitly if the order must match |
| 9 | Single claim, `POST /team-queue/{id}/claim`, with refusals 409 `lane_paused` and 409 `schedule_ticket` (unless `acceptsTickets`) | `handlers.rs:206`; `CP/interfaces/src/interfaces/http/team_queue/claim_refusal.rs` | Claims happen only inside `work()` | PARTIAL |
| 10 | Batch claim (`won[]`, partial set, 503 `gateUnavailable`), budget 10, ceiling 50, 10 s, top-up 3 s | `CP/interfaces/src/interfaces/http/team_queue/claim_batch*.rs`; `DT/application/services/team_queue_sync/batch_claim*.rs` | None. Run N `work()` loops instead | GAP-5 |
| 11 | Claim fence `claim_seq`, kept on requeue | `CP/api/src/domain/team_queue_fold_claim.rs` | Row `seq` used as `expected_version`; `Job.version()` | PARTIAL: `seq` counts every event, `claim_seq` counts claims |
| 12 | Assign, `POST /team-queue/assign-batch` | `CP/api/src/application/team_queue_assign.rs:87` | None. `worker` is chosen by the claimer, not by an operator | GAP-6 |
| 13 | Start (`run_ref`, `started_at`), `POST /{id}/start`. The `Claimed` payload is `item_id, org_id, team_id, claimed_by, claim_seq, at` | `CP/api/src/application/team_queue_recovery.rs:289`; `team_queue.rs` | None. No started state | GAP-7 |
| 14 | `MAX_STARTS_PER_CLAIM` 3, `MAX_FAULT_RELEASES` 3, `MAX_LEASE_REAPS` 3 | `CP/api/src/domain/work_item_failure.rs:330,361,376` | `max_attempts` (default 5) counts every claim | PARTIAL; the per-cause ceilings are GAP-10 |
| 15 | Heartbeat every 30 s. Redis TTL 300 s, 5 min grace, up to 100 claims per beat. Heartbeats are never events | `CP/api/src/domain/team_queue_lease.rs:71-82`; `CP/interfaces/src/interfaces/http/team_queue/heartbeat.rs:14` | Auto-extend at lease/2, one append per job | PARTIAL: an append per extend instead of a Redis TTL |
| 16 | Reap: a heartbeating claim is reaped when its beat goes silent (after 5 min grace); a non-heartbeating claim at 60 min from `updated_at`; unknown beat at 120 min. "Never started" at 15 min is only a health signal and a bulk-release selector, not a reap | `team_queue_lease.rs:97-117,148,175-186` | A lapsed lease is claimable by the next claimer. No reap event | PARTIAL |
| 17 | In review: no server lease at all, and not counted against in-flight limits or pacing. The desktop renews every 10 min and stops renewing after 8 h | `team_queue_lease.rs:132-163`; `CP/api/src/domain/queue_limits.rs:22`; `queue_pacing.rs:265`; `DT/application/services/team_queue_lease.rs:35,58` | None. An SDK job holds its lease only while the process keeps it alive and auto-extending | GAP-8 |
| 18 | Progress stage (evidence, classified, logged, in_review); skipped when the same stage was renewed within 30 min | `CP/interfaces/src/interfaces/http/team_queue/progress.rs:105` | `Job.progress(data)`: event `queue.<name>.progress.reported`, coalesced to 1 per 60 s, unconditional, dropped on failure | PARTIAL: progress does not extend the lease |
| 19 | Complete (`result_ref`, `review_skipped`) plus the candidate mirror side effect | `team_queue_arbitration.rs:403`; `CP/interfaces/src/interfaces/http/team_queue/terminal.rs:117` | `Job.complete({ref, data})`. `review_skipped` fits in `data` | PARTIAL; the side effect is GAP-10 |
| 20 | Fail with `reason_code` from 30 closed codes, `reason_detail`, `correlation_ref`. The server classifies each code: transient codes get 4 attempts, backoff from 60 s doubling to a 30 min cap with full jitter; permanent codes dead-letter at once; an unknown code gets 2 retries. The server appends `RetryScheduled` in the same request | `work_item_failure.rs:51,182-317` | `fail({reason, retry})`. The client chooses retry or not; the delay comes from queue options | GAP-9 |
| 21 | Snooze for `mcp_not_ready`: up to 8 times, 1 min doubling to 30 min, spending no attempt or release budget | `work_item_failure.rs:381-394`; `CP/api/src/application/team_queue_release_ceiling.rs` | None | GAP-10 |
| 22 | Release. Fenced when the caller passes `claim_seq`; unfenced for manual and admin release. The fault-release ceiling ends in `Failed` then `DeadLettered` | `handlers.rs:279`; `CP/api/src/application/team_queue_release_ceiling.rs:45-100,179` | `Job.release()` is always fenced by the held version | MAPPED for give-back; the ceiling is GAP-10 |
| 23 | Bulk release, `POST /team-queue/release-batch`. By default only idle claims (never started past 15 min, or lease expired); `include_active` opts in to the rest | `CP/api/src/application/team_queue_release.rs:20-37` | None | GAP-10 |
| 24 | Expiry: one `Expired` event per Queued item past `expires_at`. Claimed items never expire | `CP/api/src/domain/team_queue_expiry.rs:17-22`; `team_queue_fold_withdrawn.rs:16-17` | `sweep()` also expires claimed, released and `retry_scheduled` rows | PARTIAL: the SDK is wider |
| 25 | Lifeline runner: expiry, lapsed-lease rescue, hosted-run rescue, default 300 s | `CP/api/src/application/queue_lifeline.rs` | Sweep runs only inside idle workers | PARTIAL (R2) |
| 26 | Dismiss: only Completed, Failed, DeadLettered, Expired and Cancelled rows; Queued and Claimed are refused | `CP/api/src/domain/team_queue_fold_outcome.rs:137-144` | `dismiss` also admits enqueued and claimed rows | PARTIAL: the SDK is wider, so Longhand keeps its rule |
| 27 | Cancel: Queued or Claimed to Cancelled; start, progress and finish then answer 409 `cancelled` | `team_queue_fold_withdrawn.rs:26-39`; `CP/interfaces/src/interfaces/http/team_queue/cancel_batch.rs` | `dismiss` on the row; the holder learns at its next write (`LeaseLost`) | PARTIAL: no immediate abort (GAP-12) |
| 28 | Requeue and redrive: Failed or DeadLettered back to Queued on the same item. Clears holder, stage, reasons, `run_ref` and `not_before`; zeroes the failed, released, reaped and snooze counters; keeps `claim_seq` | `team_queue_fold_outcome.rs:92-94`; `CP/interfaces/src/interfaces/http/team_queue/redrive_batch.rs` | None. `dead_lettered` is terminal and deletes the row | GAP-11 |
| 29 | `records_removed`, its own event: a Queued item becomes Dismissed with `reason_code: records_removed`; a held Claimed item is retired only under its own `claim_seq`. Callers: purge cascade, integrity sweep, orphan sweep, lane clear | `CP/api/src/domain/team_queue_event_meta.rs:24`; `team_queue_fold_outcome.rs:172-196` | `dismiss({reason})` covers enqueued and claimed rows | PARTIAL: the SDK has no claim fence on dismiss |
| 30 | Intake: last writer wins per (team, `workflow_ref`, member). A lane counts as stopped for the set of members whose latest flip is stopped | `CP/api/src/domain/team_queue_intake.rs:115-141` | None | GAP-14 |
| 31 | Lane pause by an operator, at most 7 days, enforced on claim | `CP/interfaces/src/interfaces/http/team_queue/lane_pause.rs:19,55`; `claim_refusal.rs` | None | GAP-15 |
| 32 | Chain `chain_by=source_host`, keeping the oldest Queued item per host | `CP/api/src/infrastructure/allsource/team_queue_lane_pause.rs:179` | None | GAP-16 |
| 33 | In-flight limit, unstarted cap, per-member budgets, pacing | `queue_limits.rs`; `queue_pacing.rs`; `CP/api/src/application/lane_slots.rs` | None | GAP-17 |
| 34 | Desktop launch budget `MAX_CONCURRENT_QUEUE_RUNS` 3 | `DT/application/services/team_queue_autorun/budget.rs:30` | Stays in the desktop | n/a |
| 35 | Batch-settled follow-up: one item enqueued when every item in an import batch settles | `queue_binding_policy.rs:54-65`; `CP/api/src/domain/queue_batch_settled.rs:115` | None | GAP-24 |
| 36 | Record content read, `POST /team-queue/candidates/by-work-items`, claim owner only | `CP/interfaces/src/interfaces/http/team_queue/candidates.rs`; `CP/api/src/domain/team_queue_selection.rs` | None. The SDK `ref` points at the content; reading it is Longhand's | Kept in Longhand |
| 37 | Board `GET /me/team-queue`: everything except Dismissed rows, so Completed, Failed and DeadLettered stay until dismissed; tickets hidden unless `acceptsTickets` | `handlers.rs` (`list_my_team_queue`) | `list`: open rows only, one lane, opaque cursor | GAP-19 for terminal rows |
| 38 | Whole-board ETag and 304 | `CP/interfaces/src/interfaces/http/team_queue/conditional.rs` | ETag per page | PARTIAL |
| 39 | Desktop wake-up by polling: drain tick 10 s, idle 60 s, healthy 10 s, backoff up to 5 min, `limit=200` | `DT/application/services/team_queue_sync/drain_loop.rs:42`, `idle_cadence.rs:3`, `health.rs:23,27`; `DT/infrastructure/external/control_plane_org_client/queue_conditional.rs:101` | `work()` over `changes?wait` | MAPPED |
| 40 | Provisional reconcile: an item absent from the board is rolled back | `DT/application/services/team_queue_sync/mod.rs` | The open view also drops completed items | GAP-20 |
| 41 | Caller label `lh.team_queue` | `CP/api/src/infrastructure/latency/read_caller.rs:81` | `X-Allsource-Caller: queue.<name>`. Views are not attributed | GAP-21 |
| 42 | Raw event list for queue ops; per-item timeline | `team_queue.rs` (`list_team_queue_events`); `CP/interfaces/src/interfaces/http/team_queue/timeline.rs` | The SDK reads events by entity id. Core query by entity prefix is not used by the SDK and not verified | PARTIAL |
| 43 | Retention: read-side board stubs only, never deleting events. Never retires an Expired or Cancelled item that was minted from a candidate | `CP/api/src/domain/queue_retention.rs` | None. Terminal SDK events stay in Core | GAP-22 |
| 44 | Queue binding admin: create, rename, archive, assignments | `queue_binding.rs`; `CP/api/src/infrastructure/allsource/queue_binding_client.rs` | `queue(name)` only | GAP-23 |
| 45 | Classification queue, hosted runs (`_hosted-skill-runs`), schedule tickets | `CP/api/src/application/classification_queue_*.rs`, `hosted_run_queue.rs`; `CP/api/src/domain/schedule/plan.rs` | None | GAP-24 |
| 46 | Cross-lane order: unscoped claim-batch takes the oldest first across lanes | `claim_batch.rs:351`; `DT/application/services/team_queue_autorun/plan.rs:90` | `list` is per lane | GAP-25 |
| 47 | Quota | No `quota_exceeded` handling in the team-queue HTTP or application code | `QuotaExceeded` ends `work()` | Longhand must handle it |

### 4.1 Gap dispositions

**Longhand keeps** means the behaviour stays in Longhand's control plane or desktop. **AllSource adds**
means a separate AllSource flow, not part of this plan.

- **GAP-1 Dedupe.** Longhand keeps a ledger from source record (`kind`, `id`) to SDK entity id and checks
  it before calling `enqueue`. AllSource could add an idempotency key.
- **GAP-2 Deterministic ids.** Longhand keeps a map from its deterministic key to the SDK entity id.
  Caller-chosen ids are a non-goal of the design. Do not depend on `newId`.
- **GAP-3 Revive.** For deterministic producers, Longhand enqueues a new SDK item after the old one ended,
  and applies its own revive policy through the GAP-2 map.
- **GAP-4 Revised.** Title and expiry stay in Longhand's store. An SDK payload is never revised.
- **GAP-5 Batch claim.** Run as many `work()` loops as the claim budget allows. Batch atomicity and
  `won[]` partial sets go away.
- **GAP-6 Assign.** Longhand keeps assignment as a routing record. The assignee's desktop then runs a
  `work()` loop with its own `worker` id over a lane only it serves, or Longhand keeps assigned items out
  of the SDK queue. AllSource could add an assignee field.
- **GAP-7 Started state.** Longhand keeps `run_ref` and `started_at` in its own store, written when the
  handler starts.
- **GAP-8 Review hold.** A job auto-extends as long as the process holds it, with no ceiling, so a parked
  item stays claimed while the desktop keeps the job alive. It is lost on desktop restart, where Longhand
  today keeps no lease at all. Choose one: complete the SDK job when the item enters review and track the
  review in Longhand; or keep the job open and accept re-claim after a restart. The first matches today's
  behaviour.
- **GAP-9 Failure taxonomy.** Longhand keeps `classify()` and calls `fail({reason: code, retry})` with
  `retry` set from its own policy. The SDK backoff then replaces Longhand's: 30 s doubling, capped at the
  lease, versus 60 s doubling capped at 30 min. `reason_detail` and `correlation_ref` stay in Longhand's
  store. AllSource could add a data field to `fail`.
- **GAP-10 Ceilings and side effects.** `MAX_FAULT_RELEASES`, `MAX_LEASE_REAPS`, `MAX_STARTS_PER_CLAIM`,
  snooze, bulk release and the candidate mirror stay in Longhand. Set `max_attempts` to the largest number
  of claims Longhand allows.
- **GAP-11 Redrive.** Re-enqueue as a new SDK item and record the link in the GAP-2 map. The counter reset
  then follows naturally. Keep `claim_seq` continuity in Longhand if anything reads it.
- **GAP-12 Cancel.** Use `dismiss`. The running handler notices only at its next write. If immediate abort
  matters, the desktop must also receive Longhand's cancel signal.
- **GAP-14 to GAP-17 Intake, pause, chain, limits.** An SDK claim never passes Longhand's control-plane
  checks, so enforcement moves into whoever runs `work()`. A paused or stopped lane gets no `work()`
  loop. Limits set the number of loops. Chain needs a `list` before deciding.
- **GAP-19 Terminal rows.** The board today shows terminal rows until they are dismissed. Choose one: a
  Longhand projection of terminal items (a new build, since no store holds them today); or a second
  AllSource view without `delete: true`, which an AllSource flow would have to support.
- **GAP-20 Provisional reconcile.** Change the rule to: absent from the open view and not terminal in
  Longhand's store means rolled back.
- **GAP-21 Attribution.** Count queue reads on the Longhand side until the gateway attributes view reads.
- **GAP-22 Retention.** SDK terminal events stay in Core. Memory falls only through AllSource retention:
  the read-model trim covers the view's journal, and a retention rule for `queue.*` event types does not
  exist yet.
- **GAP-23 Admin.** Binding admin stays in Longhand. Keep SDK queue names fixed.
- **GAP-24 Other producers.** Classification, hosted runs, schedule tickets and batch follow-ups stay on
  Longhand's fold for the first migration. Decide on them after the team queue is cut over.
- **GAP-25 Cross-lane order.** The desktop orders across lanes locally, as it does today in
  `team_queue_autorun/plan.rs`.

## 5. Architecture after the transition

**Who calls the SDK.** Today the desktop talks only to Longhand's control plane, with a bearer key, and
never to Core (`DT/infrastructure/external/control_plane_org_client/`). There are two routes:

- **Route 1, desktop to gateway.** The desktop links `allsource` with `queue` and runs `work()` itself
  with `worker = <member id>`. Execution and the `claimedBy == me` checks already live on the desktop
  (`team_queue_autorun/plan.rs:90`), so this fits the existing shape. It needs a managed key per desktop
  without `projections:write`, set `defineView: false`, and with the control plane as the only definer.
  The gateway allows at most 8 held `changes` requests per tenant (R6). Desktops beyond 8 back off on 429.
- **Route 2, control plane brokers.** The control plane runs `work()` on the desktop's behalf. Because
  claims happen only inside `work()`, the control plane would hold one loop per member and hand jobs over
  a channel. That is more moving parts for the same result.

Recommendation as written: Route 1, gated on the per-tenant 8-slot cap. Decided instead: Route 2
(section 0), because a per-desktop key would reach every org in Longhand's shared tenant.

**Control-plane endpoints.** These go away or become thin: `GET /me/team-queue`, `/enqueue` (keeping
admission and the GAP-1 ledger), `/{id}/claim`, `/claim-batch`, `/heartbeat`, `/progress`, `/complete`,
`/fail` and `/release`. These stay: `start`, `assign-batch`, `release-batch`, `cancel` (calling
`dismiss`), `dismiss-batch`, `lane-pause`, `intake`, `retention`, `redrive-batch`, `timeline`,
`candidates/by-work-items`, `queue-bindings`, `candidate-queue/*` and `queue-ops`.

**Desktop loop.** One `work()` loop per lane the member serves, up to the launch budget. A stopped or
paused lane has no loop. A handler starts only when the launch budget allows, and a job waiting on the
budget still auto-extends. Stop a loop by dropping the stream (Rust). The `team-queue-updated` Tauri event
stays as the UI signal.

## 6. Plan

Confidence uses rock (bet it), sand (shape first) and water (spike first). Each phase says what would move
it up a tier.

### Phase 0. Erase the legacy snapshot chunks (AllSource, independent of the rest)

- **Entry:** Longhand confirms in writing that nothing reads `team_queue.snapshot.chunk` or the
  `team-queue:snapshot:*` entities. ADR-097 and `d7ecaf05f` say so, and Longhand's production code has no
  reader (`CP/api/tests/architecture.rs`, `derived_snapshots_never_reach_the_event_log`); the
  confirmation makes it a decision.
- **Steps:** tracker task t-7e00c0, done in production on 2026-12-09 by
  [Offline erasure on Fly](../runbooks/OFFLINE_ERASURE.md)
  ([report](../reports/2026-12-09-longhand-snapshot-erasure-dry-run.md)): 2,184 events in 227 entities
  (1,969 chunks, 215 manifests), the same count the archive-copy run found.
- **Check:** `allsource-erase apply` on `/app/data` reported `verified`, 0 matches and
  `local_copies_verified`. `allsource_resident_structure_bytes{structure="events"}` read
  3,304,307,635 B before and 1,258,196,175 B two minutes after the restart, with fewer tenants
  hydrated than before, so not all of that drop is the erasure. The archive-copy run measured the
  tenant's share: 2.40 GB to 0.95 GB of resident payload trees.
- **Rollback:** volume snapshot `vs_Gq31KgqLqZy1tYAnonkka`, kept 5 days from 2026-12-09.
- **Confidence:** rock; done.

### Phase 1. Prerequisites

- **Entry:** this guide reviewed.
- **Steps:**
  1. Done on 2026-12-08: `ALLSOURCE_VIEWS=1` on Core, view folding on in the Query Service, and an
     `enqueue`, `list()` and `work()` round trip through the production gateway on a trial tenant
     (section 2). Repeat the round trip once on Longhand's own tenant with a Longhand key, on a scratch
     queue, following `docs/runbooks/LATEST_STATE_VIEWS.md`.
  2. The SDK owner releases a Rust crate version above 0.30.0 that contains `sdks/rust/src/queue`. The
     tag needs the owner's explicit go-ahead (`CLAUDE.md`, Git Workflow).
  3. Longhand moves its pin to that version with `features = ["queue"]` (`CP/Cargo.toml:84`) and, for
     Route 1, adds it to the desktop crate.
- **Check:** with a Longhand key, an authenticated `GET /api/v1/views` returns 200, and the scratch item
  appears in `list()` and a worker completes it. The crates.io index lists the new version with a `queue`
  feature.
- **Rollback:** revert the pin.
- **Confidence:** sand. It becomes rock when every check passes.

### Phase 2. Define the queue

- **Entry:** Phase 1 done. Decided: one SDK queue per (org, team) with lanes named from `workflow_ref`
  through a map, or one queue per lane.
- **Steps:** grant `projections:write` only to the control-plane key. The control plane calls
  `queue(name, opts)` with `lanes`, `lease`, `max_age` (from the binding TTL) and `max_attempts`, and
  defines the view. Every other process sets `defineView: false`. New code goes in a new module under
  `CP/api/src/infrastructure/allsource/`.
- **Check:** a second process with `defineView: false` starts without `QueueDefinitionMismatch`.
  `GET /api/v1/views/<view>` returns the definition.
- **Rollback:** `DELETE /api/v1/views/<view>`, after stopping every process that defines it.
- **Confidence:** rock once the granularity is decided.

### Phase 3. Shadow: mirror enqueue and endings

- **Entry:** Phase 2 done. No `work()` loop runs against the queue.
- **Steps:**
  1. At every Longhand enqueue site, also call SDK `enqueue` and record the Longhand id to SDK id map.
     The sites: `CP/interfaces/src/interfaces/http/team_queue/handlers.rs:441`, `share_mint.rs:27`,
     `CP/api/src/application/classification_queue_enqueue.rs:231` and `hosted_run_queue.rs:103`,
     `CP/api/src/domain/schedule/plan.rs:174`, and `CP/api/src/application/queue_batch_settled.rs:102`.
     Before starting, grep non-test code for `WorkItemEvent::Enqueued` in `control-plane/api/src` and
     `control-plane/interfaces/src`, and confirm the list is complete. For the first cut, mirror only the
     team-queue producers and leave GAP-24 producers out.
  2. When a Longhand item reaches Completed, Failed, DeadLettered, Dismissed, Expired or Cancelled,
     `dismiss` its SDK row with the Longhand status as the reason. Without this step the SDK view keeps
     rows that Longhand has finished.
- **Check:** a diff job, still to be built, reports per lane that the set of Longhand Queued plus Claimed
  ids equals the set of SDK open rows (through the map).
- **Rollback:** stop the mirror. Dismiss the SDK rows; each dismiss is a metered append.
- **Confidence:** sand. It becomes rock when the diff job reports zero differences on one team for a full
  day.

### Phase 4. Backfill the open items that are not yet mirrored

- **Entry:** Phase 3 clean. A policy for the stale backlog has been decided. Count it from Longhand's fold
  (`queue-probe`), not from the brief.
- **Steps:**
  1. Dismiss stale Longhand items under the decided policy, or let them come across and expire under
     `max_age`.
  2. Enqueue only Queued items that are absent from the Phase 3 map, writing a checkpoint after each
     item, because the SDK has no dedupe. Never backfill Claimed items: in the SDK they would arrive as
     `enqueued` and be claimable.
  3. A backfilled item gets a fresh `max_age` window. Longhand's `expires_at` does not carry over.
- **Check:** the diff job shows that every Longhand Queued item is present exactly once in the SDK.
- **Rollback:** dismiss the backfilled rows through the map.
- **Confidence:** sand. It becomes rock when the policy is decided.

### Phase 5. Readers

- **Entry:** Phase 4 clean. GAP-19 decided and built.
- **Steps:** behind a per-team flag, the desktop board reads `list` for open rows and the GAP-19 source
  for terminal rows. Files: `longhand:apps/app/src/lib/domains/team-queue/state/team-queue.svelte.ts`
  (`deriveQueueStats`), `QueueStrip.svelte`, `DT/infrastructure/external/control_plane_org_client/queue_conditional.rs`
  and `DT/application/services/team_queue_sync/mod.rs` (GAP-20). Snapshot writes continue, because the
  rollback reads them.
- **Check:** for each flagged team, the diff job compares ids and statuses. An item Longhand holds as
  Claimed must read `claimed` in the SDK, which is true only after Phase 6. Until then, compare only
  Queued against `enqueued`.
- **Rollback:** turn the flag off.
- **Confidence:** sand. It becomes rock when GAP-19 is built.

### Phase 6. Writers

- **Entry:** Phase 5 clean for the team. The team has zero Longhand Claimed items (drain or release
  first). The SDK's claimable set equals Longhand's Queued set per lane, checked by the diff job.
  Intake, pause, chain and limit enforcement live in the desktop (GAP-14 to GAP-17).
- **Steps:**
  1. The desktop runs `work()` per section 5. Jobs go through `complete`, `fail`, `release` and
     `progress`. `start` stays a Longhand call (GAP-7).
  2. Enqueue writes to the SDK first and records the map. The Longhand `Enqueued` event stops for the team.
  3. Files: `DT/application/services/team_queue_sync/` (`claim.rs`, `batch_claim.rs`,
     `batch_claim_core.rs`, `drain_loop.rs`, `pull_slot.rs`), `team_queue_heartbeat.rs`,
     `team_queue_claim_end.rs`, `team_queue_autorun/`,
     `DT/infrastructure/external/control_plane_org_client/queue.rs` and `queue_transitions.rs`. On the
     control plane: `team_queue_arbitration.rs`, `team_queue_recovery.rs` and
     `team_queue_release_ceiling.rs`.
- **Check:**
  - Race: two desktops serve one lane; for one item, Core events by entity id show exactly one `claimed`
    per `seq`.
  - No item runs twice: count `start` calls per item id in Longhand's store over a day.
- **Rollback:** stop the team's loops. Wait one lease (5 min by default) for SDK claims to lapse. Re-enqueue
  in Longhand the items that are open in the SDK but not in Longhand, then turn the flags off. The
  reconcile tool is the Phase 3 diff job run in reverse; build it before this phase.
- **Confidence:** sand for the claim path. Water for intake, pause and limits until GAP-14 to GAP-17 each
  have an owner.

### Phase 7. Stop the board fold and the R2 snapshots

- **Entry:** Phase 6 holds for every team in scope, and the Phase 5 flag has been removed, since that
  rollback reads the snapshot.
- **Steps:** remove the snapshot writers: the `write_checkpoints` path in
  `CP/api/src/infrastructure/allsource/team_queue.rs`, `write_or_refresh_queue_snapshot` and
  `refresh_queue_snapshot` (`team_queue_retention.rs:67,86`), and the caller at
  `CP/interfaces/src/interfaces/http/team_queue/retention.rs:53`. Move `CP/api/src/infrastructure/queue_canary.rs:131`
  off `read_team_queue_timed`, or retire it.
- **Check:** no new objects under `derived-snapshots/v1/team-queue/` for the team. Name the production
  bucket first.
- **Rollback:** restore the writers from git.
- **Confidence:** sand. It becomes rock once the bucket is named.

### Phase 8. Delete objects and dead code

- **Entry:** Phase 7 holds. GAP-24 producers either moved or still use their own reads (keep what they
  need).
- **Steps:** delete the team-queue snapshot objects. Remove `walk_queue`, `segmented_walk.rs`, `paging.rs`
  if nothing else uses it, the team-queue snapshot and codec code, `conditional.rs`, the lifeline's
  team-queue duties, and on the desktop `drain_loop.rs`, `idle_cadence.rs`, `idle_poll.rs`, `health.rs`
  and `pull_slot.rs`. Keep everything a GAP row keeps.
- **Check:** Longhand's own gates pass on both crates.
- **Rollback:** `git revert`. The objects are caches and rebuild from events.
- **Confidence:** rock once Phase 7 holds.

## 7. Risks and invariants

- **R1 Claim race.** Exactly one 200; every other claim is a 409. A stale view row can earn the loser
  more than one 409. Measured fold lag was 264 ms. With 50 items and 4 workers, the run produced 72 409s
  direct and 146 through the gateway (`docs/reports/2026-12-06-sdk-work-queues.md`). In production on
  2026-12-08 the same run produced 130 409s with a fold lag of 810 ms. Each 409 is a metered request.
- **R2 Sweep depends on idle workers.** No server timer exists. A queue whose workers are always busy, or
  that has no workers, never expires items. Lapsed leases are still claimable. Today's Longhand lifeline
  runs on a 300 s timer.
- **R3 At-least-once delivery.** Two handlers can run the same item if a lease lapses mid-run. Run side
  effects must be idempotent per (item, attempt).
- **R4 Dismiss has no claim fence.** It admits claimed rows and the holder learns late. That is wider than
  Longhand's dismiss (row 26), so the control plane keeps its own admission rule before calling `dismiss`.
- **R5 View ownership.** Core overwrites a view on `PUT`. One definer only, and no `projections:write` on
  desktop keys.
- **R6 Per-tenant held-request cap.** More than 8 concurrent `work()` waits per tenant get 429 and back
  off. Desktops beyond that wake late rather than fail.
- **R7 Reads still cost.** View and `changes` reads are billable. An idle worker measured 3 requests per
  60 s. Measure reads per day after cut-over rather than assuming the proposal's factor.
- **R8 Terminal history stays in Core.** SDK terminal events are not reclaimed (GAP-22). Until a `queue.*`
  retention rule exists, the event log grows with every item, at about 1.8 KB per item by the proposal's
  figure.
- **R9 Names.** Lane and queue regexes force a name map for `workflow_ref`.
- **R10 Quota.** `QuotaExceeded` ends `work()`. Longhand has no handling for it today.

## 8. Done when

A member shares a run. Another member's desktop, with intake on, picks it up within one wait window
without polling. Exactly one desktop starts it, and the board shows it done. An operator dismisses it and
it leaves the board. No snapshot object is written for the team.

Measured, using the same method before and after:

| Measure | Baseline | Method |
|---|---|---|
| Core resident events, all tenants | 3,304,307,635 B on 2026-12-09, read from Core's `/metrics` before the Phase 0 window | `allsource_resident_structure_bytes{structure="events"}` |
| Queue reads per day | 13.4K per day, 26.4 MB (brief, Prometheus, 7 days to 2026-12-04) | `lh.team_queue` before, `queue.<name>` caller after, from the same Prometheus |
| Open items that never expire | 4,882 (brief); recount from the fold | `queue-probe` before; `list` across lanes after |
| Duplicate runs | 0 | `start` calls per item id |

## 9. Open questions

| Question | Who answers |
|---|---|
| Answered 2026-12-10: Route 2 (section 0). Peak desktops were 13 per hour, 9 in the last two weeks | Owner |
| Answered 2026-12-10: one SDK queue per team, one lane per queue-binding slug through a name map | Owner |
| Answered 2026-12-10: a Longhand projection | Owner |
| Answered 2026-12-11: carry the backlog; `sdk_max_age` expires it (section 0) | Owner |
| Answered 2026-12-11: the SDK job ends at hand-off (section 0) | Owner |
| Gateway deployed commit: v139's image carries no revision label. Label the next build with its commit | AllSource operator |
| Pruning at production's threshold of 20,000 tombstones, never exercised | AllSource Query Service owner |
| Answered: Rust `allsource` 0.31.0 (2026-12-09) and 0.31.1 (2026-12-11), tags `sdk-rust-v<VERSION>` | AllSource SDK owner |
| A retention rule for terminal `queue.*` events | AllSource Core owner |
| Whether the two read models idle since 2026-11-24 are still read (retention proposal, step 6) | Longhand control-plane owner |
| Production R2 bucket for team-queue snapshots | Longhand control-plane owner |
