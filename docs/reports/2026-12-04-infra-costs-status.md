# Infrastructure costs status (2026-12-04)

Measured 2026-12-04 ~23:45Z against Fly's managed Prometheus for the `allsource` org
(`api.fly.io/prometheus/allsource`), using the queries of the dashboards in
`deploy/grafana/dashboards/` with `$__range = 7d`. Compared with the
[2026-11-28 report](2026-11-28-infra-costs-status.html) and the
[2026-11-08 report](2026-11-08-infra-costs-status.html).

Fly's Prometheus holds about 11.5 days (nothing before 2026-11-23 ~00:00Z), so every
trend below starts there. Earlier figures come from the two earlier reports.

## Summary

- **The Fly bill is Core's RAM.** Machines and volumes are about **$126.18/month** at
  list price, $103.02 of it `allsource-core` and $96 of that its 16 GB. Egress across
  every app is **$0.58 for the last 7 days**, projected **$2.48 per 30 days**.
- **Core now meets the 11-28 report's downsize criterion.** Process RSS peaked at
  **9.57 GB (8.91 GiB)** over 7 days of uptime since the 11-28 01:53Z deploy, under
  the ~10 GiB bar. 16 GB → 12 GB saves **$24.00/month** (19% of the bill).
- **One tenant is 94.5% of the gateway's bytes and 90% of its event queries:**
  `onboard-control-plane-at-technical-leaders-com` (Longhand). It costs about
  $1.59/month in egress, so the issue is request volume, not dollars.
- **The operation producing the most work is `lh.member_access`**: 1.44M event
  queries in the last 24 h (16.6/s), small `auth-member` entity reads, 6.89 GB in 7 days.
- **The ETag release raised 304s from ~0.2% to 7–12% of event queries** from the day
  ending 11-30, but the bytes it targets (`better_auth.session`) did not fall.

## Fly bill, list price

| Item | 11-28 | 12-04 | Δ |
|---|---|---|---|
| Machines + volumes | $127.68 | $126.18 | −$1.50 |
| of which `allsource-core` (shared-cpu-8x, 16 GB, 10 GB volume) | $103.02 | $103.02 | 0 |
| `allsource-core-rehearsal` | $1.50 | gone (not in `fly apps list`) | −$1.50 |
| Egress, all apps, projected 30 days | ≈ $1.35 (gateway only) | $2.48 | +$1.13 |

Machine inventory (`fly machine list --json`, all apps): auth 2 × 256 MB, prime 2 × 256 MB
+ 2 × 1 GB volumes, control-plane 2 × 256 MB, query 1 × 512 MB, web 1 × 512 MB,
bandwidth-alerts 1 × 256 MB + 1 GB volume, admin 1 × 512 MB stopped (app suspended),
core 1 × shared-cpu-8x 16 GB + 10 GB volume. Same as 11-28 apart from the rehearsal app.

## Effect of the latest releases and measures

| Measure | Shipped | Measured effect |
|---|---|---|
| 11-08 machine cuts (auth, prime → 256 MB; remote builder and stray volume removed) | 11-08 | Held. All sizes unchanged since. |
| `allsource-core-rehearsal` removed | after 11-28 | −$1.50/month volume, plus its stopped root filesystem |
| Longhand read reductions (egress) | before 11-28 | Gateway edge output held at **2.2–4.7 GB/day** (11-23 → 12-04, mean 3.1) vs 16.3 GB/day on 11-08 and 33.7 at the peak. No day crossed the 10 GB warning. |
| `X-Allsource-Caller` attribution in Longhand | first seen day ending 11-26 | 98.6% of Longhand's event-query bytes now carry a caller (0.23 GB of 16.0 GB unattributed) |
| better-auth adapter: caller attribution + ETag revalidation (`f3af07cf`) | committed 11-28 12:44; first seen day ending 11-30 | 304 share of event queries: 0.13–0.27% before, **6.7–12.5%** after. `better_auth.session` bytes 0.19 → 0.37 → 0.26 GB/day: no fall. |
| Core memory bound (v0.29.0 resident ledger, v0.30.x, `ebe96857` refuse hydrating small-event tenants) | 11-26 – 11-28 | RSS peak **9.57 GB** (8.91 GiB) vs 12.64 GiB on 11-08. **0** hydration refusals in 7 days. Heap live 7.64 GB, of which event structures 4.87 GB. |
| Core restarts | — | 7 in the retained window: 2 (day ending 11-25), 4 (11-26), 1 (11-28 deploy). **None since 11-28.** |

## Dashboard questions, answered (7-day window)

### Business Questions

**Are customers getting their data right now?** Yes. Reads answered in the last 15 min:
100.0%; last 24 h: 99.99%. Served vs same time yesterday: 134%.

**Which tenants can't read their data back?**

| Tenant | GET requests | 5xx | Admission refusals |
|---|---|---|---|
| onboard-control-plane-at-technical-leaders-com | 18,914,356 | 73 | 711 |
| decebal-dobrica-at-iproov-com | 1,808,051 | 0 | 1 |
| anonymous | 183,688 | 22 | 0 |
| consumer-access-canary | 40,256 | 2 | 0 |
| onboard-jbt-fit-at-jbt-fit-fly-dev | 7,896 | 2 | 0 |

No tenant is materially failing. Core refused to hydrate nobody (`allsource_hydration_refusals_total` = 0).

**Which tenants cost more than they pay?** Every tenant with metered egress is on
`enterprise` or `free` at a $0 list price, so all show a negative margin, and all of it
is cents. Projected monthly egress: Longhand $1.59, jbt-fit $0.08, iproov $0.01, the rest
under $0.01. The only paying plan, `decebal-dobrica-at-gmail-com` (studio, $79), costs
$0.0013. Egress is not where any tenant is outsized in dollars.

**Which tenants should run their own deployment?** None on cost: the largest is Longhand
at 94.5% of metered bytes and $1.59/month.

**What does traffic cost us, and where is it heading?** $0.58 in 7 days, $2.48 projected
per 30 days. Per day: control-plane $0.062, web $0.024. Control-plane is flat;
`allsource-web` edge output is rising, 0.03 → 1.21 GB/day over the window (still $0.02/day).

The *Plan revenue* panel reads **$158**; the real list total is **$79**. Both
control-plane machines export `control_plane_tenant_plan_monthly_usd`, and the panel
sums them. It needs `sum(max by (tenant) (...))`.

**Can Core hold every tenant it has to serve?** Yes. Minimum available memory over 7 days
6.55 GB of 16.77 GB; RSS peak 9.57 GB; no refusals; no restart since 11-28.

### Egress Attribution

**How much leaves the edge, and how much can we attribute?** Control-plane edge output
23.1 GB in 7 days; current daily pace 2.44 GB. Metered response bytes cover **84.8%**,
under the dashboard's 90% expectation, so ~3.5 GB/week leaves the gateway with no route
attached. Not investigated.

**Which route and which tenant?**

| Route | Bytes (7 d) | Requests | Avg |
|---|---|---|---|
| `/api/v1/events/query` | 17.08 GB | 19.0M | 899 B |
| `/api/v1/read-models/:name` | 2.41 GB | 1.29M | 1.87 KB |
| `/api/v1/event-feed` | 0.10 GB | 483K | 203 B |
| everything else | < 0.02 GB | | |

Read-model bytes are the fastest-growing route: 0.05 GB/day (day ending 11-29) →
0.61 GB/day (12-04), all Longhand.

**Which event read?** Top shapes, all Longhand unless named:

| Namespace | Shape | Bytes (7 d) | Queries | Avg |
|---|---|---|---|---|
| `auth-member` | entity_id, unbounded | 3.56 GB | 6.94M | 512 B |
| `skill` | event_type_prefix, time-bounded, payload-filtered | 2.81 GB | 9.0K | 312 KB |
| `auth` | event_type, payload-filtered | 2.11 GB | 3.34M | 631 B |
| `auth-session` | entity_id, unbounded | 1.51 GB | 59.8K | 25 KB |
| `skill` | entity_id | 1.30 GB | 3.4K | 384 KB |
| `other` (jbt-fit) | event_type, unbounded | 0.91 GB | 3.0K | 306 KB |
| `auth-org` | entity_id | 0.87 GB | 1.63M | 532 B |

Polls answered 304: **8.2%**. Event-query wire bytes are 34.7% of raw (gzip working).

**Which caller?**

| Caller (Longhand) | Bytes (7 d) | Queries | Last 24 h |
|---|---|---|---|
| `lh.member_access` | 6.89 GB | 11.94M | 0.89 GB |
| `lh.skill_catalog` | 4.11 GB | 12.4K | 0.37 GB (range 0.07–1.10/day) |
| `better_auth.session` | 1.43 GB | 29.9K | 0.26 GB |
| `lh.team` | 1.39 GB | 2.02M | 0.14 GB |
| `lh.workflow` | 0.68 GB | 133K | 0.06 GB |
| `lh.unscoped` | 0.46 GB | 738K | 0.07 GB |

**Who is refused?** 1,727 anonymous 4xx on unmatched routes (scanners); Longhand 704 4xx
on event query and 578 on event-feed; 5xx: 53 Longhand event query, 15 read-models.
Shadow admission would refuse 7.50M Longhand and 74K iproov data-lane requests.

## Tenants still producing outsized load

1. **`onboard-control-plane-at-technical-leaders-com` (Longhand)**: 18.5 GB and 17.1M
   event queries in 7 days, 1.9–3.2M/day (~28/s mean). Its four heaviest operations:
   - `lh.member_access` — per-member `auth-member` entity reads, 512 B each, 16.6/s.
     Volume, not size: a cache or a read-model in Longhand removes it.
   - `lh.skill_catalog` — `skill.*` prefix replay, `until=now`, ~312 KB per call. The same
     shape the 2026-10-25 worked example in `docs/runbooks/BUSINESS_DASHBOARD.md` named; it
     is still a full replay each call.
   - `better_auth.session` — `auth-session` entity reads averaging 25 KB, so each session
     stream replays its whole history. ETags have not reduced it.
   - read-models, growing tenfold over the window.
2. **`decebal-dobrica-at-iproov-com`**: 1.81M event queries in 7 days, 516K in the last
   24 h (6/s), 68 B average, so near-zero bytes. Every query is `event_type` with no caller
   header. Cheap in egress, second in request count, 74K shadow refusals.
3. **`onboard-jbt-fit-at-jbt-fit-fly-dev`**: 0.93 GB in 7 days, 0.81 GB of it on the day
   ending 12-02: ~3,000 unbounded `event_type` reads at 306 KB, no caller header. A burst,
   not a steady load.

Core's own read counters (19.5M pages, 2.12B events matched, 5.84M whole reads in 7 days;
~109 events scanned per page) carry no tenant label in Prometheus.

## Actions, by money at stake

1. **Downsize `allsource-core` to 12 GB.** $24.00/month. The 11-28 criterion (VmHWM under
   ~10 GiB after a week) is met: 8.91 GiB over 7 days, no refusals, no restarts. A 12 GB
   machine leaves ~2.4 GB above this peak and would not hold the 11-08 peak of 12.64 GiB;
   the hydration refusal now turns that case into a refused load instead of an OOM. CPU is
   1.2% busy on average and 2.6% in the busiest hour, so the 8 shared vCPUs are only there
   because Fly ties shared RAM to vCPU count.
2. **Fix the *Plan revenue* panel** (`business-overview.json`): sums two machines' gauges.
3. **Longhand `lh.member_access` and `lh.skill_catalog`.** Under $1/month of egress
   between them, but 11.9M queries a week and the bulk of Core's read work. Worth doing
   before any further Core downsizing, not for egress.
4. **Find the unattributed 15% of gateway edge output** before treating the attribution
   tables as complete.

## Sources

- Prometheus: `https://api.fly.io/prometheus/allsource/api/v1/query`, the panel
  expressions of `business-overview.json`, `egress-attribution.json` and
  `engineering-detail.json`, plus per-day `increase(...[1d] offset Nd)` for N = 0–11 and
  `max_over_time(allsource_process_resident_bytes[7d])`.
- Machines and volumes: `fly apps list -o allsource`, `fly machine list -a <app> --json`,
  `fly volumes list -a <app> --json` for all eight apps.
- Prices: the 11-08 report's iad list rates, not re-fetched.

## Not checked

- The Fly invoice; every dollar figure is list price × what is running.
- Whether Fly's list prices or its shared-CPU memory limits changed since 11-08.
- Core's per-tenant read costs (`/api/v1/read-costs`), which need Core admin access; SSH
  into the Core machine was not used, so VmHWM is the `allsource_process_resident_bytes`
  series rather than `/proc`.
- The log-based panels (*Tenants Core refused to load*, *Sampled large responses*):
  VictoriaLogs was not queried. The refusal counter covers the first.
- Anything before 2026-11-23: Fly's Prometheus retention.
- The cause of the rising `allsource-web` egress and of the 15% unattributed gateway bytes.
- GitHub Actions spend for December.
