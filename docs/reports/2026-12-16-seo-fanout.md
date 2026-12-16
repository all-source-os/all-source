# SEO fan-out across AllSource hosts

Captured 2026-12-16 with `seo-evidence fanout` and `seo-evidence matrix`
(`tooling/seo-evidence`, manifest `tooling/seo-evidence/sites.json`). The final
run cost $0.80 of Claude and $0.00 of treg; Search Console calls through a
connected account are free.

## The claim

**No host has a defect that stops indexing.** `www.all-source.xyz` returns
200 on all 8 probed pages, with no `noindex` and no blanket `Disallow`, and
has a sitemap with entries. The apex redirects to `www` with a permanent 308.
`api` returns 401. `admin` now marks every page `noindex, nofollow`.

**The site is not ranking for its own name.** Over 28 days
(2026-11-17..2026-12-14) Search Console reports **12 clicks from 4,015
impressions**: a CTR of 0.30% at an average position of 31.5. The query
`allsource` drew 214 impressions at position 12.5 and 2 clicks. Neither the
homepage title (`From Terminal to Work Delivered | AllSource`) nor the H1
names a product category.

## Fixed during this audit

| Host | Before | After | Commit |
|---|---|---|---|
| admin | 307 to `/login`, which returned 200 with no robots meta, no `X-Robots-Tag` and no `Disallow`, so it could be indexed | `<meta name="robots" content="noindex, nofollow"/>` from the root layout, on every page | `8ffbb8af`, deployed to `allsource-admin` |

## Matrix

| Host | Expect | Fail | Warn | Setup required | Agent |
|---|---|---|---|---|---|
| www.all-source.xyz | indexable | 1 | 7 | 3 | claude $0.80, treg $0.00 |
| all-source.xyz | redirect | 0 | 0 | 0 | not needed |
| admin.all-source.xyz | private | 0 | 0 | 0 | not needed |
| api.all-source.xyz | private | 0 | 0 | 0 | not needed |

## Search Console, top rows (28 days)

| Query | Clicks | Impressions | Position |
|---|---|---|---|
| allsource | 2 | 214 | 12.5 |
| all source | 0 | 152 | 8.9 |
| all sources | 1 | 34 | 5.1 |
| all souce | 0 | 18 | 5.7 |

`all source` and `all sources` may be generic searches and not the brand;
only `allsource` is unambiguous.

| Page | Clicks | Impressions | Position |
|---|---|---|---|
| `/` | 6 | 498 | 9.5 |
| `/event-sourcing/patterns/projections-read-models` | 2 | 376 | 30.5 |
| `/blog` | 0 | 164 | 52.2 |
| `/docs/api` | 2 | 102 | 28.9 |

## Findings on www, most severe first

| Severity | Check | Evidence |
|---|---|---|
| High | `brand-query-ctr` | `allsource`: 214 impressions, 2 clicks, position 12.5. The homepage title and H1 name no category (event store, agent memory) |
| Medium | `homepage-high-impressions-low-ctr` | `/`: 498 impressions, 6 clicks, CTR 1.2%, position 9.5 |
| Medium | `projections-page-low-ctr` | 376 impressions, 2 clicks, position 30.5. This page was not in the probed set, so its title was not reviewed |
| Low | `blog-index-zero-clicks` | `/blog`: 164 impressions, 0 clicks, position 52.2 |
| Low | `blog-meta-description` | The hybrid-recall post's description ends in `…` and opens with internal names (`prime_context`, `L2 tier`) |
| Low | `docs-api-low-ctr` | `/docs/api`: 102 impressions, 2 clicks, position 28.9 |
| Low | `titles-missing-brand` | `/pricing`, `/platform/event-sourcing`, `/what-is-an-event-store` and the blog post carry no `AllSource` in the title |

The query and page numbers were re-read from `raw/gsc-*.json` and match.
CTR and title findings say what is observed; that a title change would lift
clicks is inferred, not measured.

## Setup required

| Gap | Unblock |
|---|---|
| JSON-LD validation | The run found 8–12 `application/ld+json` occurrences per page, possibly duplicated into the RSC payload. Run the blocks through a schema validator |
| Internal link graph | `seo-evidence collect --source render`, or a crawl |
| Live SERP competitors | A paid treg SERP call; this run made none |

## Credentials

Search Console runs through the treg CLI, not the treg MCP. The MCP key has
expired: it fails both in interactive sessions and in headless runs. The team
holds two Search Console tools. Only `google-search-console-2` can read
`https://www.all-source.xyz/`; `google-search-console` gets a 403 from Google
for this property. A treg call that names neither fails with HTTP 409, so
`sites.json` names the tool.

## Reproduce

```bash
cargo run --manifest-path tooling/seo-evidence/Cargo.toml -- fanout
cargo run --manifest-path tooling/seo-evidence/Cargo.toml -- matrix
```

Raw responses, `probe.json`, `agent.json` and the run's `report.md` for each
host are in `.seo-cache/fanout/<host>/`, which is gitignored.

## Not checked

The run did not check the rendered DOM, Core Web Vitals, backlinks, or the
GA4 and GTM wiring. Pages are probed only when listed in the manifest. The
Search Console tables show the top 10 rows by clicks.
