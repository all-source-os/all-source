# SEO fan-out across AllSource hosts

Captured 2026-12-16 with `seo-evidence fanout` and `seo-evidence matrix`
(`tooling/seo-evidence`, manifest `tooling/seo-evidence/sites.json`). The run
cost $0.79 of Claude and $0.00 of treg.

## The claim

**No host has a defect that stops indexing.** `www.all-source.xyz` returns 200
on all 8 probed pages, with no `noindex` and no blanket `Disallow`, and has a
sitemap with entries. The apex redirects to `www` with a permanent 308. `api`
returns 401.

There is one deterministic finding. **`admin.all-source.xyz` sends a 307 to
`/login`, and that page can be indexed:** it returns 200 with no robots meta,
no `x-robots-tag`, and a `robots.txt` with no `Disallow` line.

Search Console data was **not collected**. Three causes are listed under
Setup required, and all three need the owner.

## Matrix

| Host | Expect | Fail | Warn | Setup required | Agent |
|---|---|---|---|---|---|
| www.all-source.xyz | indexable | 0 | 5 | 4 | claude $0.79, treg $0.00 |
| all-source.xyz | redirect | 0 | 0 | 0 | not needed |
| admin.all-source.xyz | private | 0 | 1 | 0 | not needed |
| api.all-source.xyz | private | 0 | 0 | 0 | not needed |

## Findings, most severe first

| Severity | Host | Check | Evidence |
|---|---|---|---|
| Medium | admin | `private_not_indexable` | first hop 307, landing 200, no noindex, no `Disallow` |
| Medium | www | `homepage-title-category-terms` | `<title>From Terminal to Work Delivered \| AllSource</title>` has no category term (event store, agent memory, MCP). Ranking impact is inferred, not measured |
| Low | www | `install-cursor-title-intent` | `Cursor + AllSource Prime` names no task (install, setup, MCP) |
| Low | www | `meta-description-length-root` | homepage description is 167 characters; the heuristic is 50–160 |
| Low | www | `title-length-docs` | 65 characters; the heuristic is 15–60 |
| Low | www | `title-length-blog-hybrid-recall` | 73 characters; the heuristic is 15–60 |

The homepage title, the `/docs` and `/install/cursor` titles, and the
167-character description were re-read from the saved responses and match.
The two length findings are heuristics. The 2026-10-20 baseline showed that
metadata length does not explain the traffic.

## Setup required

| Gap | Cause | Unblock |
|---|---|---|
| Search Console, 28-day coverage and top pages | The treg MCP key has expired. It fails the same way in an interactive session, so headless mode is not the cause. | Run `/mcp` in Claude Code and authenticate treg |
| Search Console property | Connection `11678` lists only `sc-domain:readyplaydays.com`; the connected Google account has no all-source.xyz property | Grant that account access to `https://www.all-source.xyz/`, or reconnect with the account that owns it |
| Property selection | Connection `11678` has `selected: ""` | `treg connections use 11678` with the property |
| JSON-LD validation, rendered DOM, CWV | The headless run reads static HTML only | `seo-evidence collect --source render --source psi` |

## Reproduce

```bash
cargo run --manifest-path tooling/seo-evidence/Cargo.toml -- fanout
cargo run --manifest-path tooling/seo-evidence/Cargo.toml -- matrix
```

Raw responses, `probe.json`, `agent.json` and the run's `report.md` for each
host are in `.seo-cache/fanout/<host>/`, which is gitignored.

## Not checked

The run did not check the rendered DOM, Core Web Vitals, backlinks, ranked
keywords, or the GA4 and GTM wiring. It did not crawl beyond the 8 pages in
the manifest.
