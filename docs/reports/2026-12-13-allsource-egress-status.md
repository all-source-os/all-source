# AllSource egress status (2026-12-13)

Measured 2026-12-13 between 02:00Z and 03:30Z. The numbers come from the queries
in the repo's Grafana dashboards, run against Fly's managed Prometheus for the
`allsource` org (`api.fly.io/prometheus/allsource`), and from the live
`allsource-bandwidth-alerts` evaluator. Prices are Fly's public egress list rates,
the same ones the dashboards use: $0.02/GB in North America and Europe, $0.04/GB
in South America and Asia-Pacific, $0.12/GB in Africa and India.

## Summary

- **Egress is about $2.59 a month at list price, against $115.02 for October 1–21.**
  All AllSource apps sent 30.1 GB at the edge in the last 7 days. The October
  incident sent 5.748 TB from the control plane alone, with a peak day of 935 GB.
  The worst day in the current window was 4.59 GB.
- **The trend is up, from a very low base.** Control-plane output was 0.97 GB on
  12-03 and 2.68–4.59 GB a day since 12-08. The last hour projects 7.15 GB a day
  ($4.29 per 30 days). The 10 GB a day warning has twice the current peak as
  headroom.
- **One caller still sends most of the bytes, through the same read patterns.**
  Longhand's tenant received
  17.4 GB of the 18.8 GB of metered responses in 7 days (93%). Its top callers are
  `lh.skill_catalog` (4.68 GB) and `lh.member_access` (3.98 GB). These are fix
  sites 4 and 2 in the [2026-10-24 RCA](2026-10-24-control-plane-egress-rca.md).
  At list price that is about $1.50 a month.
- **Alerting is live and quiet.** All 19 rules on the evaluator are loaded,
  healthy and inactive, including the four bandwidth rules. Alertmanager has sent
  no email and failed none since the machine restarted on 2026-12-12 09:08Z.
- **Two dashboards in Grafana are older than the repo.** Egress Attribution lacks
  the "Wire bytes by caller" panel added on 2026-11-23 (`2e716eee`). Business
  Questions still counts each tenant's plan price once per series rather than once
  per tenant, the fix from 2026-12-05 (`2cc245d6`). The caller figures above come
  from running the repo's query directly.

No further egress work on AllSource's side pays for itself at current traffic.
Re-import the two dashboards. Widening the alert to every public app is optional.

## Before and after

| | October incident | Now (7 days to 12-13 03:00Z) |
|---|---|---|
| Control-plane edge output | 5.748 TB in Oct 1–21; 86–935 GB a day on 10-15 to 10-22 | 23.4 GB; 0.97–4.59 GB a day |
| All AllSource apps, edge output | not separately recorded | 30.1 GB (control plane 23.4, web 6.7, auth 0.02) |
| Egress cost | $115.02 IAD line for Oct 1–21 (control plane $114.95) | $2.59 a month projected (Business Questions query, all apps, 7-day window) |
| Bytes per successful query | 120,871 before the 10-21 fix | not re-measured |
| 429 share of control-plane responses | 190–880 per 10 minutes on 10-24 | 0.003% (25 `pool_full` refusals in 7 days) |
| Polls answered `304 Not Modified` | did not exist | 14.9% of event queries |

The October figures are from the [2026-10-21 audit](2026-10-21-fly-egress-cost-audit.md)
and the [2026-10-24 RCA](2026-10-24-control-plane-egress-rca.md). Fly's
Prometheus keeps about 10 days of `fly_edge_data_out` (the oldest sample is from
2026-12-03), so the October series cannot be re-run; the reports are the record.

### Daily edge output

Each figure is the 24 hours ending at 00:00Z on the date shown, in GB.

| | 12-03 | 12-04 | 12-05 | 12-06 | 12-07 | 12-08 | 12-09 | 12-10 | 12-11 | 12-12 | 12-13 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| control plane | 0.97 | 2.60 | 3.10 | 1.73 | 1.30 | 2.77 | 4.59 | 4.48 | 3.11 | 4.13 | 2.68 |
| web | 0.14 | 0.86 | 1.21 | 0.48 | 0.47 | 1.44 | 1.33 | 0.99 | 1.44 | 0.46 | 0.54 |

### Where the bytes go (7 days)

By edge region, all apps: iad 25.34 GB, fra 3.15, ams 0.94, lhr 0.55, everything
else under 0.02 each. All of it bills at $0.02/GB; jnb sent 92 KB.

By route (metered response bytes): `/api/v1/events/query` 14.41 GB,
`/api/v1/read-models/:name` 3.66, `/api/v1/views/:view/entities` 0.58,
`/api/v1/event-feed` 0.15. Metered bytes cover 80% of control-plane edge output.

By tenant: Longhand 17.42 GB, a second onboarded tenant 1.21 GB (all
unattributed to a caller), a third 0.16 GB, everyone else
under 0.02 GB.

By caller, Longhand's tenant: `lh.skill_catalog` 4.68 GB, `lh.member_access` 3.98,
`lh.team` 1.32, `better_auth.session` 0.66, `lh.unscoped` 0.50, `lh.workflow` 0.45,
`lh.team_queue` 0.44, `lh.skin` 0.31, `lh.skill` 0.25.

## Risk vectors checked

- **Core is not public.** `allsource-core` has no `[[services]]` and is reached only
  over 6PN from iad. It sent 77.6 GB of HTTP response bodies in 7 days
  (`allsource_http_response_bytes_total`) and 31.3 GB on the wire
  (`fly_instance_net_sent_bytes`), all inside iad, which Fly does not bill.
- **No cross-region private traffic.** Every AllSource machine runs in iad, so
  Fly's inter-region private networking charge does not apply.
- **Query Service, Prime and admin send almost nothing at the edge** (17 KB,
  under 1 KB and 0.87 MB in 24 hours).
- **The control-plane egress guard still has one global pool of 16 response slots**
  (`apps/control-plane/egress_guard.go:44`); only the long-poll lane is per
  tenant. It refused 25 requests in 7 days, so it is not starving anyone at this
  load. The per-tenant ledger lease (`7e08966d`) and egress budgets
  (v0.27.0) bound what one tenant can pull.
- **No CDN or Cloudflare in front of `allsource-web`.** It sent 6.7 GB in 7 days
  ($0.57 a month). A CDN would save cents.

## Monitoring

| Piece | State on 2026-12-13 | Gap |
|---|---|---|
| `deploy/prometheus/bandwidth.rules.yml` | Identical to `tooling/monitor-stack/rules/bandwidth.rules.yml`; `provision_tests.rs` enforces that, and CI runs `promtool test rules` on `bandwidth.rules.test.yml` | Closed 2026-12-13: `FleetDailyBandwidthWarning` and `FleetDailyBandwidthCritical` sum `fly_edge_data_out` over every `allsource-*` app at the same 10 GB and 50 GB per 24 h thresholds |
| Evaluator (`allsource-bandwidth-alerts`, iad) | Machine started 2026-12-12 09:08Z. 19 rules, all `health: ok`, `state: inactive`, last evaluated 03:01Z. Warning at 10 GB/24 h, critical at 50 GB/24 h and at 1 MB/s for 10 minutes, plus a missing-metrics rule | Closed 2026-12-13: the evaluator now federates `fly_edge_data_out` for every `allsource-*` app, so web, auth and admin are scraped. Redeployed; 21 rules, all `health: ok`, `state: inactive`. The fleet daily window fills over the first 24 hours after the deploy |
| Alert delivery | Email through Alertmanager; 0 notifications and 0 failures since the restart | Delivery not re-proven since the restart. `src/probe.rs` holds a synthetic firing-and-recovery rule for this |
| Grafana dashboards (Fly managed Grafana, org 1483699) | All six uids present. Availability, Engineering Detail, Traffic & Outage Report and Work Queues match the repo's panel counts | Closed 2026-12-13: both re-imported from main (`2cc245d6`). Egress Attribution is v5 with "Wire bytes by caller"; Business Questions is v7 with plan revenue counted once per tenant. Panel titles and queries match the repo JSON |
| History | Fly Prometheus keeps about 10 days; the evaluator's own TSDB keeps 2 days | Month-over-month comparison depends on the dated reports and the Fly invoice |

## Recommended actions

1. **Re-import Egress Attribution and Business Questions from the repo** (done 2026-12-13).
   The JSON is reviewed and current; Grafana is behind. Without it, the
   bandwidth-alert email links to a dashboard that cannot name the caller.
2. **Sum the daily bandwidth rules over every public app** (done 2026-12-13). At
   today's volumes the control-plane rule covers the realistic failure. A web
   regression would have to send more than 10 GB a day before it cost $6 a month.
3. **Longhand's `skill_catalog` and `member_access` reads** stay with Longhand,
   as the RCA set out. At about $1.50 a month on AllSource's bill they do not
   justify work on AllSource's side.

## Sources

- Fly Prometheus, `allsource` org, with the queries taken from
  `deploy/grafana/dashboards/egress-attribution.json`,
  `traffic-outage-report.json` and `business-overview.json`:
  - `sum by (app)(increase(fly_edge_data_out[7d]))`, `[30d]`, `[24h]`, and by
    `(app, region)`.
  - `sum(increase(fly_edge_data_out{app=…}[1d]))` as a range query, step 1 day,
    2026-10-14 to 2026-12-13 (data starts 12-03).
  - Daily pace and projected 30-day cost panels from Egress Attribution.
  - Projected 30-day egress cost panel from Business Questions, 7-day window.
  - `control_plane_tenant_response_bytes_total` by tenant and by route,
    `control_plane_tenant_event_query_caller_bytes_total` by tenant and caller,
    `control_plane_egress_refusals_total` by reason,
    `control_plane_tenant_event_query_conditional_total`.
  - `allsource_http_response_bytes_total` and `fly_instance_net_sent_bytes` by app.
- `fly machines list --json` and `fly ips list --json` for every AllSource app.
- Evaluator, through `fly ssh console -a allsource-bandwidth-alerts`:
  `/api/v1/rules?type=alert` on its Prometheus and `/metrics` on its Alertmanager.
- Grafana HTTP API from a signed-in browser session:
  `/api/dashboards/uid/<uid>` and `/api/search` for org 1483699, compared with the
  repo JSON by panel titles and the plan-revenue expression.

## Not checked

- The Fly invoice for December. Every dollar figure is list price × measured bytes.
- Whether Fly bills the 6–20% of edge bytes that response metering does not cover
  differently (headers, TLS, 304 bodies).
- Alert email delivery end to end since 2026-12-12. No alert fired and the probe
  was not run.
- Alerts that fired between 2026-11-28 and 2026-12-12: the evaluator keeps 2 days.
- Who sends the second tenant's 1.21 GB; its reads carry no
  caller label.
- Egress for the personal and other Fly orgs.
