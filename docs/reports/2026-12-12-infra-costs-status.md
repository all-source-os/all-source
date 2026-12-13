# Infrastructure costs status (2026-12-12)

Measured 2026-12-12 between 15:00Z and 20:00Z against Fly's managed Prometheus
(`api.fly.io/prometheus/<org>`) and `fly machines list` / `fly volumes list` for
every org on the account. Compared with the
[2026-12-08 report](2026-12-08-infra-costs-status.md). Dollar figures are Fly list
prices for iad: shared-cpu-1x $1.94 (256 MB), $3.19 (512 MB), $5.70 (1 GB),
$10.70 (2 GB); volumes $0.15/GB; AllSource Core priced as in the 12-08 report.
A stopped machine still bills its root filesystem, a few cents a month.

## Summary

- **AllSource: about $100.80 → $96.77 a month.** A Stripe sandbox Core was added on
  12-11 (+$6.84 running) and is now stopped between test rounds (−$6.69). Prime went
  from two machines and two volumes to one machine and none (−$2.24). Auth went from
  two machines to one (−$1.94).
- **Other orgs on the account: about −$53 a month.** Three idle personal app stacks
  now scale to zero and wake on request (up to −$26.67 while idle), and two
  test/preview stacks and three orphan volumes are deleted (−$26.34). saved-ledger
  went back to always-on (below).
- **Core stays at 12 GB.** It is 80% of the AllSource bill and the only cut there
  worth more than a few dollars. 8 GB does not hold the measured burst (below).
- **Longhand's API on dedicated CPU costs about $40 a month more than shared.** Its
  `fly.toml` records the incident that put it there. Nothing changed (below).
- **GitHub and egress are not levers.** GitHub Actions billed $0.31 net in December
  to date (storage only; 8,223 Linux minutes were free). AllSource egress is 29.5 GB
  over 7 days, about $2.5 a month.

## AllSource changes

| App | Before | After | Δ / month | Evidence |
|---|---|---|---|---|
| `allsource-core-sandbox` | 1 × shared-1x 1 GB, running | stopped, 1 GB volume kept | −$6.69 | Stripe sandbox tests run in rounds. Start command in [STRIPE_BILLING_MIGRATION.md](../runbooks/STRIPE_BILLING_MIGRATION.md) |
| `allsource-prime` | 2 × shared-1x 256 MB, 2 × 1 GB volumes | 1 machine, no volume | −$2.24 | 2 public requests in 7 days, 0.1% CPU. The volumes were mounted but never opened in hosted mode. Redeployed the running image (`sha256:69d33cc1…`), health passing |
| `allsource-auth` | 2 × shared-1x 256 MB | 1 machine | −$1.94 | 0.1% CPU, 125,926 requests in 7 days, peak memory 79 MB. One machine means a deploy or host failure interrupts login |

Unchanged and why:

- **`allsource-control-plane` (2 × 256 MB):** bluegreen deploys need both.
- **`allsource-query` (512 MB):** folds view rows; peak 243 MB, which leaves no room
  to step down to 256 MB.
- **`allsource-web`:** already suspends when idle.
- **`allsource-bandwidth-alerts`:** is the alerter.
- **No hidden extras:** no dedicated IPv4 or Fly extensions on any app. Core's
  snapshots (11, 29 GB) expire after 5 days.

## Core: held at 12 GB

8 GB (shared-cpu-4x) would save $25.38 a month. Since the 12-08 resize, Core has
used up to 7.48 GB that it cannot release (`fly_instance_memory_mem_total −
mem_available`, max over 3 d 22 h); its RSS peak was 6.35 GiB. An 8 GB machine has
about 7.7 GB usable, so that burst would have left under 0.5 GB, and a large
hydration would be refused. The 2026-10-24 outage was such a refusal on 8 GiB.

| Window | RSS peak |
|---|---|
| 12-09 (day after the resize) | 6.35 GiB |
| 12-10 | 3.02 GiB |
| 12-11 | 3.08 GiB |
| 12-12 to 20:00Z | 2.68 GiB |

Steady state fits in 8 GB; the burst does not. Owner decision, 2026-12-12: hold at
12 GB until the no-tenant-lockout work
([design](../plans/2026-12-11-core-no-tenant-lockout-design.md)) lands and the
resident trim lowers the burst. Re-measure then.

## Longhand API: written up, not changed

`longhand-control-plane-api` runs 2 × performance-1x 2 GB (about $32 each). Over
7 days each averaged 3–4% of one CPU (p99 of 5-minute averages: 11%) and used
1.0 GB. Two shared-cpu-2x 2 GB machines would cost about $40 a month less.

Its `fly.toml` records why it is on dedicated CPU. On 2026-08-10, shared CPU
served `/health` in 0.7–3.4 s, and in 14 days desktop clients logged 495
`queue_pull_failed` events, 447 of them timeouts. The file sets the bar for going back
down: `/health` measured in single-digit milliseconds. On 2026-12-12 `/health`
took 120–300 ms to first byte from a laptop (11 ms connect), and edge p99 over
7 days was 3.3 s. The bar is not met, so this is Longhand's decision to make with
a measurement taken inside the machine.

## Other orgs

| Item | Action | Δ / month |
|---|---|---|
| `edit-scope-ledger-uk` api + core | stopped (4 API requests in 7 days) | −$8.89 |
| `talk-run-card-uk` api + core | stopped (3) | −$8.89 |
| `saved-ledger` api + core | stopped (0), restarted 12-13 | $0 |
| `sponsor-ledger-uk` api + core | stopped (0) | −$8.89 |
| `wolventech-billing-test` api + core + 1 GB volume | app deleted | −$9.04 |
| `ready-play-days` api-preview + core-preview + 3 GB volume + web preview | apps deleted | −$16.85 |
| 3 unattached 1 GB volumes in `aplaceahead-core` and `aplaceahead-recovery` | deleted | −$0.45 |

Stopping them broke the paid path. The web and app surfaces are static Dioxus
WASM and work offline, but checkout, checkout verification and entitlement go
API → Core. Each API reached its Core at `<app>-core.internal`, which bypasses
the Fly proxy, so a stopped Core never woke; edit-scope's API auto-started on
2026-12-13 and failed `/ready` every 31 s against it.

Fixed on 2026-12-13 for the three UK ledger stacks: Core got a private Flycast
TCP service (autostart, stop on idle) and the API calls `<app>-core.flycast`
with `min_machines_running = 0`. A request to a fully stopped stack answered in
about 3 s; idle, the stack bills only volumes and root filesystems. Config is in
wolven-tech/edit-scope-ledger-uk#56, talk-run-card-uk#38 and
sponsor-ledger-uk#33.

saved-ledger is not local-first: its nginx proxies every API route to
`saved-ledger-api.internal`, and `GET /mcp` on savedledger.com was returning 502.
Its API and Core were started again on 2026-12-13 and stay always-on (+$8.89 a
month back), until its nginx config is rebuilt to use Flycast. That rebuild is
wolven-tech/saved-ledger#46: nginx and the API reach their upstreams over
Flycast, and all three machines stop when idle (a cold `/mcp` answered in 1.9 s).

Later on 2026-12-13:

- **edit-scope-ledger-uk and sponsor-ledger-uk are parked on Cloudflare
  Workers.** No payment was ever taken on either. Their apex, `www` and `app`
  hosts are served by a static Worker built from the live Fly image (`app` links
  redirect to a `/paused` notice), and no route returns `fly-request-id`. The
  Fly stacks and Core volumes still exist, scaled to zero, so the saving lands
  only when they are destroyed after a quiet period. The Core data is exported.
  Configuration: wolven-tech/edit-scope-ledger-uk#57 and sponsor-ledger-uk#34.
- **talk-run-card-uk caches HTML, 404s and redirects at the edge** (release v34,
  wolven-tech/talk-run-card-uk#39), so repeat page loads and bot probes no longer
  wake its web machine. `runmytalk.com` and `talktiming.com` are not proxied by
  Cloudflare, so their redirects still reach Fly.

## Sources

- **Prometheus:**
  - `increase(fly_edge_http_responses_count[7d])` by app for each org.
  - `max_over_time((fly_instance_memory_mem_total - fly_instance_memory_mem_available)[7d:5m])`.
  - `rate(fly_instance_cpu{mode!="idle",mode!="steal"}[7d])`.
  - `max_over_time(allsource_process_resident_bytes[1d] offset Nd)` for N = 0–3.
  - `increase(fly_edge_data_out[7d])`.
- **Machines and volumes:** `fly machines list`, `fly volumes list`, `fly ips list`,
  `fly certs list`, `fly volumes snapshots list` per app.
- **GitHub:** `gh api /orgs/all-source-os/settings/billing/usage` for November and
  December.

## Not checked

- The Fly invoice. Every figure is list price × what runs.
- Third-party services billed outside Fly: Nylas, Resend, Lemon Squeezy and Stripe
  fees, domains.
- How often the scale-to-zero stacks wake, so the real saving is unmeasured.
