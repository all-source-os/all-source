# Infrastructure costs status (2026-12-08)

Measured 2026-12-08 ~20:10Z against Fly's managed Prometheus for the `allsource` org
(`api.fly.io/prometheus/allsource`, read-only org token), with a 7-day window unless
stated. Compared with the [2026-12-04 report](2026-12-04-infra-costs-status.md). Prices
are the iad list rates of the [2026-11-08 report](2026-11-08-infra-costs-status.html):
extra RAM $6.00/GB, shared vCPU $0.69 (derived), volume $0.15/GB, NA egress $0.02/GB.

## Summary

- **Core is now 12 GB, and the bill falls from about $126.18 to about $100.80 a month**
  at list price. `allsource-core` moved from shared-cpu-8x 16 GB to shared-cpu-6x 12 GB
  at 20:23Z (`502c59eb`): its line goes from $103.02 to $77.64, −$25.38. Fly allows
  2 GB per shared vCPU, so 12 GB takes 6 vCPUs and the CPU line falls with it.
- **The basis was the resident peak.** 9,627,951,104 B (8.97 GiB) over the 7 days to the
  downsize, under the ~10 GiB bar the 11-28 and 12-04 reports set; no hydration refusal
  in 7 days; minimum available memory 6.42 GB of 16.77 GB.
- **The day's other releases moved no dollars, but the trim freed memory.** Read-model
  commit retention removed 19,860 archived rows (about 330 MB) from a volume billed by
  size; from the first restart after its pass, Core's resident event ledger is 1.98 GB
  smaller (7.26 → 5.28 GB), headroom on the 12 GB machine. SDK work queues
  save Core read work only once Longhand moves onto them; the Alpine package upgrade
  is a security fix.
- **Egress stays negligible**: $0.56 for 7 days, $2.39 projected per 30 days.

## Fly bill, list price

| Item | 12-04 | 12-08 | Δ |
|---|---|---|---|
| Machines + volumes | $126.18 | $100.80 | −$25.38 |
| of which `allsource-core` | $103.02 (shared-cpu-8x, 16 GB, 10 GB volume) | $77.64 (shared-cpu-6x, 12 GB, 10 GB volume) | −$25.38 |
| Egress, all apps, projected 30 days | $2.48 | $2.39 | −$0.09 |

`allsource-core` is 6 × $0.69 + 12 × $6.00 + 10 GB × $0.15. Every other app is as in the
12-04 inventory (`fly apps list -o allsource`: admin suspended, auth, bandwidth-alerts,
control-plane, core, prime, query, web); `allsource-query` was redeployed today on the
same single 512 MB machine.

## Releases and measures since 12-04

| Measure | Shipped | Measured effect | Cost effect |
|---|---|---|---|
| Core image `f12a4b48` (#455, #456, `apk upgrade` in the Alpine runtime) | 12:12Z | Restart from checkpoint, ready 6.5 s after exit | $0 |
| `ALLSOURCE_VIEWS=1` on Core | with the deploy | View routes answer | $0 |
| Read-model trim on (`ALLSOURCE_READ_MODEL_TRIM=1`) | 13:46Z | First pass 13:55:58Z: 8 files rewritten, 19,860 rows removed, 0 refused, 0 errors. Longhand's three read models restore with unchanged digests. From the next restart (20:23Z), Core's resident event ledger is 1.98 GB smaller (below) | $0 on disk (the volume is billed at 10 GB); the memory it frees is headroom on the 12 GB machine |
| Query Service `6110e32f` with view folding and its own `system` key | 19:35Z | Production queue run through the gateway: 9 of 10 cases, 50 jobs over 4 workers in 7.9 s | $0 now; Longhand's queues still poll Core directly |
| Core downsize to 12 GB (`502c59eb`) | 20:23Z | Old process exited 20:23:53Z, ready 20:23:58.8Z (4.9 s); health passing | −$25.38/month |

Core memory around the trim, from `allsource_process_resident_bytes` and
`allsource_resident_structure_bytes{structure="events"}`:

| Window | Resident peak | Event structures |
|---|---|---|
| 7 days before the 12:12Z deploy | 9.63 GB | 5.73 GB peak |
| 6 h after the 13:46Z trim restart | 9.00 GB | 5.71 GB at 20:00Z |
| Same 6 h on 12-07 | 9.53 GB | 5.37 GB |
| 7–22 min after the 20:23Z downsize restart | 6.43 GB (RSS at 17 min) | 3.93 GB |

The trim pass rewrites archive files and releases nothing already resident: the
process hydrated at 13:46Z, before the 13:55:58Z pass, kept every trimmed commit until
the 20:23Z restart. That restart was the first hydration after the pass. Core's own
ledger (`allsource_core_ledger_owner_bytes{owner="events.resident"}`, summed on every
insert, not sampled) went from 7.26 GB before it to 5.28 GB after (−1.98 GB), and
resident event entries from 304,673 to 284,789: the 19,860 trimmed rows, less net
ingest. The two earlier restarts that day (12:12Z, 13:46Z) each settled back at about
303.4k entries and 7.26 GB within 18 minutes, so the drop is the trim, not lazy
rehydration. Comparison and limits:
`docs/reports/data/2026-12-08-resident-commits-prod-measurement.json` (resident-commits
flow). The settled level was 22 minutes old when read; re-read it after a full day.

## Gateway egress

Control-plane edge output per day, ending at the measurement: 3.02, 2.11, 1.32, 2.29 and
4.57 GB (4 days ago to today). 7-day totals: control-plane 21.12 GB, web 6.71 GB, auth
0.02 GB. Today's 4.57 GB includes the production queue runs (two suites, about 50
enqueues and their reads each) and stays under the 10 GB warning.

## Actions, by money at stake

1. **Watch Core on 12 GB for a week.** It holds the 7-day peak with about 3 GB to spare
   and would not hold the 11-08 peak of 12.64 GiB; Core refuses a hydration it cannot
   hold instead of running out of memory, so the signal is
   `allsource_hydration_refusals_total` above 0. Roll back by deploying the previous
   `fly.toml` (`cpus = 8`, `memory_mb = 16384`); snapshot `vs_OlNnKMlJlDLnUzLkPx9GA` was
   taken before the downsize.
2. **Longhand `lh.member_access` and `lh.skill_catalog`.** Unchanged from 12-04: under
   $1/month of egress, but most of Core's read work. A further step down from 12 GB
   needs them first.
3. **Read-model commits out of Core's resident set.** The design draft split from
   retention would remove commit payloads from memory.

The 12-04 report's *Plan revenue* panel finding is fixed on main by `2cc245d6`
(`sum(max by (tenant) (...))`).

## Sources

- Prometheus: `max_over_time(allsource_process_resident_bytes[7d])`,
  `allsource_resident_structure_bytes` now and `offset 1d`,
  `increase(allsource_hydration_refusals_total[7d])`,
  `min_over_time(fly_instance_memory_mem_available[7d])`, the egress cost expression of
  `business-overview.json` with `[7d]`, and `increase(fly_edge_data_out[1d] offset Nd)`
  for N = 0–4.
- Machines: `fly machines list -a allsource-core --json` after the downsize (guest
  shared, 6 CPUs, 12,288 MB; health passing); `fly apps list -o allsource`.
- Core logs for the deploy, trim and downsize timings.

## Not checked

- The Fly invoice; every dollar figure is list price × what is running, and the
  shared-cpu-6x price is derived as the 8x price was.
- Core's memory on 12 GB: the machine restarted at 20:23Z and tenants rehydrate lazily,
  so its resident size has not been seen under a full day's load.
- CPU on 6 shared vCPUs; the 12-04 report measured 1.2% average busy on 8.
- The per-caller and per-tenant egress tables of the 12-04 report were not re-run.
- GitHub Actions spend for December.
