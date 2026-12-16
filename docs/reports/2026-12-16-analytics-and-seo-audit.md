# AllSource analytics and SEO audit

Captured 2026-12-16. Scope: every place AllSource collects data about visitors,
search, or growth, what each one shows today, and what to change. SEO checks
of the hosts themselves are in
[2026-12-16-seo-fanout.md](2026-12-16-seo-fanout.md).

## The claim

**Two of the five measurement paths work: Search Console and PostHog.**
Search Console shows 12 clicks from 4,015 impressions in 28 days, and PostHog
shows 474 pageviews from 348 visitors. Each of the other three records
nothing because of a missing setting:

- **GA4 has recorded 0 sessions in 28 days.** The tag loads and sends hits,
  but consent defaults to `denied` and the site has no control to grant it.
- **AI-referral and self-report events are dropped in production.**
  `ALLSOURCE_API_KEY` is not set on `allsource-web`, so the route returns 503.
- **The weekly `seo-evidence` workflow is green and measures almost
  nothing.** Its last run (2026-12-15) logged `8 observed, 14 awaiting setup`.
  The repo's only Actions secret is `FLY_API_TOKEN`.
- **PostHog EU is live and is the only site-behaviour data.** It recorded 474
  pageviews from 348 visitors in 28 days. No custom event has fired since
  2026-09-26: `/signup` got 8 views in 90 days. AllSource events share the
  "ChargeWindow Production" project, kept apart only by a `bet=allsource`
  property.

About 350 people a month visit, most arriving direct, and almost none reach
signup. Measurement past the search results page is thin. Fix it before
spending on growth. No new analytics platform is needed for that.

## Inventory

| Platform | Where wired | Production state | What it shows |
|---|---|---|---|
| Google Search Console | property `https://www.all-source.xyz/`, read through treg tool `google-search-console-2` | ✅ live | 12 clicks, 4,015 impressions, CTR 0.30%, position 31.5 over 28 days |
| GA4 `G-3347JLG51K` (property `551578074`) | `apps/web/src/components/google-analytics.tsx:32-101`, root layout | ⚠️ tag loads, consent denied | 0 sessions over 28 days; stream says "no data received in past 48 hours" |
| PostHog Cloud EU | `apps/web/src/lib/product-analytics.ts:122-173`, cookieless | ✅ sending to `/e/` | 474 pageviews, 348 visitors over 28 days; 0 custom events since 2026-09-26 |
| GEO layer 1, AI referrals into Core | `apps/web/src/app/api/geo/referral/route.ts` | ❌ 503, `ALLSOURCE_API_KEY` unset | nothing recorded |
| GEO layer 4, self-report | web route is unreachable (`GeoDiscoveryQuestion` is mounted nowhere); control-plane onboarding path | ⚠️ control-plane path only | not read |
| Control-plane growth events into Core | `changelog.*`, `design_partner.*`, `email.*` (Resend webhooks) | wired | not read in this audit |
| Bing Webmaster | `NEXT_PUBLIC_BING_SITE_VERIFICATION` | ❌ unset; no `msvalidate` tag | nothing |
| Cloudflare | Turnstile only, allowed in the CSP | ❌ site key not in `apps/web/fly.toml`, so it is off | no analytics |
| PageSpeed, CrUX | `seo-evidence` sources | ❌ no keys | nothing |
| Admin, query service, core, auth | Prometheus, OTEL and Grafana for operations | ops only | no product analytics |

**Cloudflare is not in the request path.** DNS for `all-source.xyz` is on
Unstoppable Domains (`ns1/ns2.unstoppabledomains.com`). Every host answers
`server: Fly` with no `cf-ray`. A Cloudflare account exists (wrangler is
logged in with read-only scopes), but it fronts nothing of AllSource's.
Cloudflare Web Analytics or Radar have no AllSource data to show.

Searched for and not found in code: Vercel Analytics, Plausible, Umami,
Fathom, Segment, Mixpanel, Amplitude, Hotjar, Clarity, Sentry, a Datadog SDK,
the Cloudflare Insights beacon, Meta, LinkedIn, X and Reddit pixels, and a
consent banner.

## Search Console

28 days, 2026-11-17..2026-12-14.

| Query | Clicks | Impressions | Position |
|---|---|---|---|
| allsource | 2 | 214 | 12.5 |
| all source | 0 | 152 | 8.9 |
| all sources | 1 | 34 | 5.1 |

| Page | Clicks | Impressions | Position |
|---|---|---|---|
| `/` | 6 | 498 | 9.5 |
| `/event-sourcing/patterns/projections-read-models` | 2 | 376 | 30.5 |
| `/blog` | 0 | 164 | 52.2 |
| `/docs/api` | 2 | 102 | 28.9 |

The brand query sits at position 12.5. No category query (event store, agent
memory, MCP memory) appears in the top 10. The projections pattern page earns
impressions on a category topic at position 30.5, so the content can reach
category searches but has not yet ranked for them.

## GA4

The property, stream and tag match. The stream is `G-3347JLG51K`, and
`docs/ANALYTICS_ACCURACY.md` already records the IDs. A browser visit on
2026-12-16 showed:

- `gtag/js?id=G-3347JLG51K` loaded, with one collect request.
- `dataLayer[0]` = `consent default` with `analytics_storage`, `ad_storage`,
  `ad_user_data` and `ad_personalization` all `denied`.
- No accept control on the page. The only element matching cookie or
  consent selectors is the newsletter fine print.

With consent denied, GA4 receives cookieless pings and keeps them out of
standard reports. Behavioral modelling needs far more traffic than this site
has. The traffic acquisition report for the last 28 days is empty, while
Search Console counts 12 clicks in the same window.
`docs/ANALYTICS_ACCURACY.md` leaves "GA4 Data API returns production
traffic" unchecked. That item is still open.

## PostHog

Read on 2026-12-16 through HogQL against PostHog EU project `244095`. Every
query filters `properties.bet = 'allsource'`; window is the last 28 days
unless stated.

**Project placement.** The site's token `phc_mGVy…` belongs to project
"ChargeWindow Production" (org WolvenTechAdvisory). AllSource rows are kept
apart only by the `bet` property. An insight built without that filter mixes
in ChargeWindow traffic. A dedicated AllSource project would remove the risk.

| Measure | Value |
|---|---|
| Pageviews | 474 (all `traffic_role=production`, none flagged `analytics_test`) |
| Sessions / visitors | 356 / 348, about 1.3 pageviews per session |
| Devices | 440 desktop, 34 mobile |
| Country | null for every row; cookieless mode records no geo |
| LCP p75 | 2,996 ms, above the 2,500 ms "good" threshold |
| INP p75 / CLS p75 | 40 ms / 0.003, both good |

Weekly pageviews since the first event (2026-09-20) run from 46 to 161, with
no upward trend: 86, 74, 46, 56, 98, 129, 159, 161, 93, 98, 98, 160, 92. The
last week is partial.

| Referrer | Pageviews |
|---|---|
| direct | 388 |
| www.all-source.xyz | 21 |
| www.google.com | 19 |
| accounts.google.com | 13 |
| duckduckgo.com | 11 |
| github.com | 7 |
| www.linkedin.com | 7 |
| t.co | 6 |

| Page | Pageviews |
|---|---|
| `/` | 54 |
| `/docs/api` | 31 |
| `/docs/chronis` | 29 |
| `/docs/prime/mcp`, `/docs/prime/concepts`, `/docs/prime/quickstart`, `/docs/prime/http`, `/docs/mcp`, `/docs/prime/embedded` | 26–28 each |
| `/pricing` | 17 |
| `/blog` | 14 |

The `/docs/prime/*` pages each sit at 26–28 views, all from Chrome. That
uniformity suggests one automated visitor, such as a monitor or an agent
run, and not readers. This is inferred, not verified. If it is right, the
human share of the 474 is smaller.

**Custom events, all time:** `signup_started` 5, `marketing_cta_clicked` 2,
`signup_accepted` 1. The last one fired on 2026-09-26. No commit has touched
the tracking path since 2026-09-21. Over 90 days, `/signup` got 8 views,
`/login` 20 and `/dashboard` 21. So the silence is consistent with almost no
one reaching signup, not with broken tracking. A live signup in production
would settle it; this audit did not run one. `TrackedMarketingLink` has one
call site, so `marketing_cta_clicked` covers a single CTA.

Configuration from `apps/web/src/lib/product-analytics.ts`: `cookieless_mode`,
autocapture off, session recording off, `person_profiles: never`, manual
`$pageview`, `$pageleave` and web vitals, and query strings stripped before
send. Custom events are `signup_started`, `signup_accepted`,
`marketing_cta_clicked`, `changelog_signup_*`, `dashboard_event_created` and
`onboarding_*`. UTM campaign properties go to GA4 only, never to PostHog, so
PostHog cannot attribute a signup to a campaign.

## Gaps found in code

1. The privacy page (`apps/web/src/app/(marketing)/privacy/page.tsx`) names
   GA4 and does not mention PostHog, which is live.
2. `api_key_minted` is a declared GEO conversion that nothing emits, so the
   funnel stops at `signup_started`.
3. `GeoDiscoveryQuestion` is defined and never mounted. Web self-report
   (layer 4) is unreachable.
4. The GA4 ID is a hard-coded fallback, so unsetting the env var does not
   turn GA4 off on production hosts.
5. `apps/web/.env.example` lists the GA ID and `ALLSOURCE_API_KEY` only. The
   PostHog, Turnstile and Bing variables are missing.

## Actions, in order

| # | Action | Why | Who | Confidence |
|---|---|---|---|---|
| 1 | `fly secrets set --app allsource-web ALLSOURCE_API_KEY=<ingest key>` | AI referrals are dropped with a 503 today | owner (the key is a secret) | rock |
| 2 | Decide GA4: add a consent banner with a grant path, or remove GA4 and rely on cookieless PostHog plus Search Console | A tag that can never record is cost with no data | owner decision, then code | rock once decided |
| 3 | Set the six `seo-evidence` secrets in GitHub Actions (`GSC_SERVICE_ACCOUNT_JSON`, `GA4_SERVICE_ACCOUNT_JSON`, `GA4_PROPERTY_ID`, `PAGESPEED_API_KEY`, `CRUX_API_KEY`, `BING_WEBMASTER_API_KEY`) | The weekly ledger records 14 sources as awaiting setup and still goes green | owner (Google Cloud service account) | rock |
| 4 | Add `NEXT_PUBLIC_BING_SITE_VERIFICATION` to `apps/web/fly.toml` and verify in Bing Webmaster Tools; submit the sitemap | Bing feeds ChatGPT search and Copilot. It is free and unclaimed | owner for the token, then code | rock |
| 5 | Name PostHog on the privacy page | It is live and not disclosed | code | rock |
| 6 | Emit `api_key_minted`; mount `GeoDiscoveryQuestion` on signup or onboarding | The funnel stops at signup, and self-report has no web entry point | code | sand |
| 7 | Send UTM campaign properties to PostHog as well as GA4 | Campaign-to-signup attribution exists nowhere today | code | rock |
| 8 | Rewrite the homepage title and H1 to name the category (event store, agent memory) | The brand query sits at position 12.5 and no category query ranks | content | sand: impact inferred, not measured |
| 9 | Wrap every signup and docs CTA in `TrackedMarketingLink`; run one real signup in production and confirm `signup_started` lands in PostHog | One CTA is tracked, and signup tracking has not been seen working since 2026-09-26 | code, then owner | rock |
| 10 | Move AllSource to its own PostHog project | It shares "ChargeWindow Production"; any insight missing `bet=allsource` is wrong | owner (new project token), then code | rock |
| 11 | Find the automated visitor behind the uniform `/docs/prime/*` views and exclude it | It may be a large share of the 474 pageviews | code | sand |
| 12 | Bring LCP p75 under 2,500 ms | It is 2,996 ms in the field | code | sand |
| 13 | Run GEO layer 3 (share-of-voice probes) once | It shows whether assistants name AllSource for the category question; LLM calls cost money | code, paid | sand |

## More platforms or not

**Do not add another analytics platform yet.** The current set covers every
question that matters at this stage, once it is configured:

| Question | Covered by |
|---|---|
| What do people search, and do we show up | Search Console (live), Bing Webmaster (action 4) |
| What do visitors do on the site | PostHog (live) |
| Do assistants send people, and do those people convert | GEO layers 1 and 4 into Core (action 1, action 6) |
| Do assistants name us | GEO layer 3 (action 9) |
| Page speed in the field | CrUX and PageSpeed (action 3) |

A second web-analytics tool such as Plausible, Fathom or Cloudflare Web
Analytics would measure the same pageviews PostHog already counts. Cloudflare
would also need the DNS moved off Unstoppable Domains to be in the path.

**Growth surfaces outside the site are the real gap.** None of these is
measured anywhere today:

- **GitHub**: stars, clones and referrers for the repo and SDKs. They are
  free from the GitHub traffic API, which keeps 14 days, so it needs a weekly
  pull into Core to keep history.
- **Package registries**: crates.io, npm, PyPI and Go module downloads for
  the four SDKs. These count developers who install, which is the adoption
  signal for an infrastructure product.
- **MCP directories and product directories**: listings and referrals. The
  `product_directory` campaign already exists in the UTM allowlist.

These belong in Core as events, through the same seo-evidence or geo tooling,
so one timeline answers "did this launch move anything". They are a better
next investment than another pageview counter.

## Not checked

- Control-plane growth events (`changelog.subscribed`, `design_partner.*`,
  `email.*`) were not counted. That needs a Core query with an operator key.
- Resend open and click tracking settings live in the Resend dashboard, which
  was not opened.
- GA4 realtime was not watched during a consent-granted visit, because the
  site has no way to grant consent.
