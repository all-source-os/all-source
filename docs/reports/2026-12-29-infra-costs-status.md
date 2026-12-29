# Infrastructure costs status (2026-12-29)

Measured 2026-12-29 between 14:00Z and 15:00Z with `fly apps list`,
`fly machines list` and `fly volumes list` for every app on the account, and Fly's
managed Prometheus (`api.fly.io/prometheus/<org>`, one-hour read-only org tokens)
for the six orgs. Compared with the [2026-12-12 report](2026-12-12-infra-costs-status.md).
Dollar figures are Fly list prices as in that report: iad shared-cpu-1x $1.94
(256 MB), $3.19 (512 MB), $5.70 (1 GB); shared-cpu-2x 2 GB $11.39; lhr shared-cpu-1x
$2.21 (256 MB), $3.62 (512 MB), $6.46 (1 GB); volumes $0.15/GB. A figure for a
started machine assumes it runs all month.

## Summary

- **AllSource: about $96.77 → $108.31 a month.** The one change is
  `allsource-embed` (shared-cpu-2x 2 GB plus a 1 GB volume, +$11.54), added on
  12-15 as Core's remote embedder for event search.
- **Measured, then changed the same day: about −$43 a month at list price.**
  Core went to 8 GB (−$25.38) on a 7-day peak of 3.92 GB, the embedder stops when
  idle (up to −$11.39) and Ready Play Days' API stops when idle (−$6.46). See
  [Changes made on 2026-12-29](#changes-made-on-2026-12-29). The sections
  below describe the state before those changes.
- **Four always-on machines appeared outside AllSource since 12-12, about +$28 a
  month.** One of them, Ready Play Days' production API
  (`ready-play-days-api-preview`), served 0 edge requests in 7 days.
- **The rust-v2 bets have their own Cloudflare plan.** ready-play-days
  `docs/reports/2026-12-19-cloudflare-hosting.md` lists every always-on machine in
  the account and the static sites queued for Workers; this report does not repeat
  it.
- **The Cloudflare moves had stalled since 12-20 and are now deployed.**
  sponsor-ledger-uk is fully off Fly; edit-scope-ledger-uk and talk-run-card-uk
  pages now come from Workers, and their Fly web and app apps are destroyed.
  A real sign-in through `app.editscopeledger.com` has not been checked.
- **Egress is still not a lever.** AllSource sent 27.7 GB in 7 days, about $2.4 a
  month.

## AllSource

| App | Machines started | Δ since 12-12 | Note |
|---|---|---|---|
| `allsource-core` | 1 × shared-cpu-6x 12 GB, 10 GB volume | $0 | see below |
| `allsource-embed` | 1 × shared-cpu-2x 2 GB, 1 GB volume | +$11.54 | created 12-15; Core's `ALLSOURCE_EMBED_ENDPOINT` is `http://allsource-embed.internal:8080/v1/embeddings`; peak memory 0.40 GB |
| `allsource-control-plane` | 2 × 256 MB | $0 | 16,748,897 edge requests in 7 days |
| `allsource-auth` | 1 × 256 MB | $0 | 121,260 requests |
| `allsource-web` | 1 × 512 MB | $0 | 350,449 requests; suspends when idle |
| `allsource-query` | 1 × 512 MB | $0 | peak 0.26 GB |
| `allsource-prime` | 1 × 256 MB | $0 | 2 requests |
| `allsource-bandwidth-alerts` | 1 × 256 MB, 1 GB volume | $0 | the alerter |
| `allsource-core-sandbox`, `-control-plane-sandbox`, `-admin` | suspended | $0 | |

`allsource-embed` cannot scale to zero as configured. Core reaches it over
`.internal`, which bypasses the Fly proxy, so a stopped embedder would never wake;
this is the same failure the UK ledger stacks hit on 12-13. Scaling it to zero
needs a Flycast service and an endpoint on `allsource-embed.flycast`, and a measure
of how long the first search after a wake waits.

### Core: 8 GB fits the last 7 days

| Measure (7 days to 2026-12-29 14:00Z) | Value |
|---|---|
| `max(mem_total − mem_available)` | 3.92 GB |
| `max(allsource_process_resident_bytes)` | 2.99 GiB |
| 12-09 burst, for comparison | 7.48 GB / 6.35 GiB RSS |

An 8 GB machine has about 7.7 GB usable, which leaves 3.8 GB above the 7-day peak.
On 12-12 the owner held Core at 12 GB until the
[no-tenant-lockout work](../plans/2026-12-11-core-no-tenant-lockout-design.md)
lands. This report does not establish whether it has. The 7-day window also covers
a holiday week, so a burst like 12-09's (the day after a resize, during hydration)
may simply not have recurred. Resize when the lockout work is confirmed, and keep
12 GB as the rollback.

## Other orgs

| Item | State on 12-29 | Δ / month |
|---|---|---|
| `ready-play-days-api-preview` | recreated 12-13 after the 12-12 deletion; 1 GB lhr, `min_machines_running = 1`, 0 edge requests in 7 days. Despite the name it is Ready Play Days' production API, always-on by design (ready-play-days `docs/reports/2026-12-19-cloudflare-hosting.md`) | +$6.46 |
| `ready-play-days-preview` | recreated 12-14, suspends when idle; 15,848 requests | rootfs only |
| `jbt-fit-api` `video` process group | 2 × shared-cpu-2x 2 GB (ams) created 12-24, one started | about +$13 |
| `thaw-db` (org `thaw-651`) | 256 MB plus 1 GB volume, created 12-22 | +$2.09 |
| `longhand-control-plane-api` | 2 × performance-1x 2 GB started, as on 12-12; a `transcribe` performance 4 GB machine (created 12-15) stopped | $0 started |
| `sponsor-ledger-uk-core` | destroyed; the owner re-exported Core and compared it with the 12-13 archive first | −$0.15 + rootfs |

Started in `personal` and unchanged since 12-12: `huddleboard-api` and `-core`,
`jobbreakdown` (2 × 256 MB) and `jobbreakdown-core`, `move-to-own-uk`,
`wolventech-web`. `mantis-crab-web` (256 MB) is the only started machine in
`mantiscrab`. No volume on the account is unattached; volumes total 29 GB ($4.35).

Longhand's case for shared CPU (about −$40 a month) is unchanged from 12-12 and was
not re-measured: the CPU query run here did not return a per-machine rate that can
be compared with the 12-12 figures.

## Cloudflare

| Stack | State | Next step |
|---|---|---|
| sponsor-ledger-uk | Worker serves `sponsorledger.app` since 12-18; every Fly app destroyed | close wolven-tech/sponsor-ledger-uk#37 with the destroy recorded |
| edit-scope-ledger-uk | active again since 12-19; Fly web, app, api and core suspended | wolven-tech/edit-scope-ledger-uk#63: three `wrangler deploy`, a real sign-in, destroy Fly web and app |
| talk-run-card-uk | edge cache live (#39); Fly web serves 9,424 requests a week | wolven-tech/talk-run-card-uk#41: deploy, destroy `talk-run-card-uk-app`; `talk-run-card-uk-web` waits on the `runmytalk.com` and `talktiming.com` zones moving to Cloudflare |

Both open PRs leave the guaranteed floor at a volume plus rootfs. What they remove
is the machine time each page view spends waking a suspended web or app machine,
which this report did not measure.

## Recommended order

1. `ready-play-days-api-preview`: owner decision. It is the production API, so the
   question is whether 0 edge requests in 7 days justifies an always-on machine
   (−$6.46 if it scales to zero).
2. Core to 8 GB once the lockout work is confirmed (−$25.38).
3. `allsource-embed` behind Flycast with scale to zero, after measuring the cold
   embed wait (up to −$11.39).
4. Find out whether the `jbt-fit-api` `video` machine needs to stay started.
5. Deploy edit-scope-ledger-uk#63 and talk-run-card-uk#41.

## Changes made on 2026-12-29

| Change | When (Z) | Evidence | Δ / month |
|---|---|---|---|
| `allsource-embed`: Flycast IP `fdaa:47:fe35:0:1::2`, private TCP service on 8080 that stops when idle, no public IP | 14:37 | `fly ips list` shows only the private ingress address; cold boot to TEI `Ready` measured 7.1 s before the change | up to −$11.39 |
| `allsource-core`: shared-cpu-6x 12 GiB → shared-cpu-4x 8 GiB, embed endpoint on `allsource-embed.flycast`, same image (`sha256:93f9c7dc…`) | 14:38:57–14:39:20 | `event search remote embedder installed`; 9 responses failed with 5xx at 14:39:20–22 during post-boot hydration, none from 14:40 to 14:43; 0 hydration refusals; 3.25 GB used at 14:43 | −$25.38 |
| `ready-play-days-api-preview`: autostop on, `min_machines_running = 0`, same image | before 14:45 | wolven-tech/ready-play-days#142; `readyplaydays.com` 200, `/api/auth/get-session` 401 through the Worker | −$6.46 |
| talk-run-card-uk: web, app and `www` Workers deployed (#41); `talk-run-card-uk-app` destroyed | 14:45 | 8 sitemap routes 200 from `server: cloudflare`, no `fly-request-id`; `www` 301; `/nope` 404 | rootfs only |
| edit-scope-ledger-uk: web, app and `www` Workers deployed (#63); `edit-scope-ledger-uk-web` destroyed | 14:47 | 13 sitemap routes 200, no `fly-request-id`; `www` 308; `/auth/sign-out` 401 from the API; `/checkout` 503 `checkout_unavailable` | rootfs only |
| `edit-scope-ledger-uk-app` destroyed on the owner's go, without a sign-in check | by 16:20 | `app.editscopeledger.com` 200 from the Worker; no volumes | rootfs only |
| `jbt-fit-api`: stopped second `video` machine `48ee602a035758` destroyed; `fly.toml` deploys `video` with one | 18:02 | `fly machine destroy` | rootfs only |
| `longhand-control-plane-api`: one `app` machine (`891ed0ef411758`) performance-1x → shared-cpu-2x 2 GB, as a trial | 18:04:11–18:04:21 | see [Re-check](#re-check-at-1756z) | about −$21 per machine if kept |

Core's rollback is `cpus = 6`, `memory_mb = 12288` in `apps/core/fly.toml` and a
deploy of the same image. Getting `edit-scope-ledger-uk-app` back means rebuilding
and redeploying it, because the Fly app is gone.

## Re-check at 17:56Z

All four PRs are merged: all-source#506, wolven-tech/ready-play-days#142,
talk-run-card-uk#41, edit-scope-ledger-uk#63.

| Item | Measured | Reading |
|---|---|---|
| `allsource-core` at 8 GiB, 14:39–17:56 | peak used 3.47 GB, now 3.34 GB; peak RSS 3.01 GB; `allsource_hydration_refusals_total` +0 | holding; the one-week check still stands |
| `allsource-embed` | `te_embed_count` +2 in 7 days; stopped since 14:44 | idle by design |
| Flycast wake | from Core, `curl http://allsource-embed.flycast:8080/health` → 200 after 7 s | wakes, inside Core's 10 s embed timeout with 3 s to spare |
| `ready-play-days-api-preview` | stopped since 14:50 | stops as configured |
| `jbt-fit-api` `video` worker | one shared-cpu-2x 2 GB started | always-on by decision: jbt-fit ADR-017 accepts one always-on worker because it serves no HTTP and cannot auto-stop. Cutting it needs the API to start the worker on demand, a code change |
| `longhand-control-plane-api`, 7 days on performance-1x | busy cores avg 0.03–0.04, p99 0.09; peak used 1.04 GB of 2 GB; 3,077,324 edge requests | dedicated CPU is idle |

Longhand's `control-plane/api/fly.toml` records why it runs dedicated CPU: on
shared-cpu-1x on 2026-08-10, `/health` took 0.69–3.36 s and desktop queue pulls
timed out. The trial uses shared-cpu-2x, whose baseline (2/16 core) is above the
measured p99 (0.09 cores). After the resize, `/health` server time from a laptop
was 133–159 ms on the trial machine and 138–160 ms on the dedicated one, which is
the network round trip. `fly_instance_cpu_throttle` was 0 and
`fly_instance_cpu_balance` was building on the trial machine.

Read before keeping it: `fly_instance_cpu_throttle` and `fly_instance_cpu_balance`
for `891ed0ef411758` over a weekday with desktop clients, and the desktop's
`queue_pull_failed` events. If they hold, set `size = "shared-cpu-2x"` in
Longhand's `fly.toml` and resize the second machine (about −$41 for both: about $32 each on performance-1x, $11.39 on shared-cpu-2x). If they do
not, roll back with
`fly machine update 891ed0ef411758 --vm-cpu-kind performance --vm-cpus 1 --vm-memory 2048`.
The next `fly deploy` of Longhand puts the machine back on performance-1x, because
`fly.toml` still says so.

## Sources

- **Machines and volumes:** `fly apps list --json`, then `fly machines list --json`
  and `fly volumes list --json` for each of the 82 apps; `fly status -a
  sponsor-ledger-uk-core` (`Could not find App`).
- **Prometheus, per org:**
  - `sum by (app)(increase(fly_edge_http_responses_count[7d]))`.
  - `max_over_time(max by (app)(fly_instance_memory_mem_total - fly_instance_memory_mem_available)[7d:5m])`.
  - `max_over_time(max(allsource_process_resident_bytes)[7d:5m])`.
  - `sum(increase(fly_edge_data_out[7d]))`.
- **PRs:** wolven-tech/edit-scope-ledger-uk#63, talk-run-card-uk#41,
  sponsor-ledger-uk#37.

## Not checked

- The Fly invoice. Every figure is list price × what runs.
- How long autostop machines are awake. `avg_over_time(fly_instance_up)` reads 1
  for suspended apps too, so it does not separate always-on from woken.
- ams list prices; the `jbt-fit` figure uses lhr's.
- Whether the no-tenant-lockout work has landed.
- Third-party services billed outside Fly.
