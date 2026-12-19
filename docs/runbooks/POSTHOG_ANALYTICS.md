# AllSource PostHog analytics

Design: [ADR-027](../adr/027-posthog-growth-engine.md). This runbook is the
operating contract: what is sent, under which consent, how to verify it and how
to recover the server-side stream.

## Production authority

AllSource web acquisition and product-UX analytics use PostHog Cloud EU,
project 405546. Fly builds compile the public write-only project token and EU
ingestion host from `apps/web/fly.toml`.

AllSource Core remains the authority for durable product outcomes, customer
event history and AI-referral provenance. Account outcomes reach PostHog from a
Core outbox (the growth tenant), so PostHog is a derived view that can be
replayed; it is not a second product database.

## Two browser modes, one consent choice

The analytics consent banner (`allsource.analytics-consent.v1` in localStorage)
governs Google Analytics and PostHog together. posthog-js starts with
`cookieless_mode: "on_reject"`, `opt_out_capturing_by_default: true`,
`person_profiles: "identified_only"`, flags disabled, surveys not shown
automatically and session recording off.

| Choice | PostHog behaviour | Browser storage |
|---|---|---|
| none yet | cookieless capture under a server-side hash; no `/flags` request, no survey, no replay | nothing |
| Decline | same as none, via `opt_out_capturing()` | one `__ph_opt_in_out_<token>` key in localStorage |
| Allow analytics | `opt_in_capturing()`, flags enabled and reloaded; persistent anonymous id; identify when signed in; survey and replay on onboarding | posthog-js persistence (`ph_<token>_posthog` and its cookie) |

`opt_in_capturing()` switches persistence on in the same page load; no reload is
needed (verified by the analytics e2e suite: the distinct id survives a reload
after opting in). Clearing the choice ("Change analytics choice" on `/privacy`)
returns posthog-js to its opted-out default.

Flags stay disabled in config (`advanced_disable_feature_flags`) until the
visitor allows analytics, because posthog-js reloads flags by itself whenever a
captured event carries `$set`.

## Privacy contract

- `bet=allsource`, `tracking_schema=1` on every event
- `traffic_role=production` only on `all-source.xyz` and `www.all-source.xyz`
- `analytics_test=false` only on canonical production hosts without a QA flag
- autocapture disabled; `mask_personal_data_properties: true`
- URLs reduced to origin plus pathname: `before_send` walks `properties`, the
  top-level `$set` and `$set_once`, and nested `$set`/`$set_once`; the persisted
  `$initial_person_info` and `$stored_person_properties`, which posthog-js sends
  with each `/flags` request outside `before_send`, are reduced in place too
- attribution is contract enums only (`docs/contracts/growth-attribution/attribution.json`)
- never sent: tenant id, email, name, API keys, event payloads, form bodies,
  free text, query strings or fragments

## Identity

The control plane derives the **analytics id** (`t_` + 26 base32 characters of
an HMAC-SHA256 of the tenant id under `GROWTH_ID_SECRET`) and serves the
caller's own id at `GET /api/v1/growth/analytics-id` (401 unauthenticated, 503
`growth_disabled` when the outbox is off). The web session route
(`apps/web/src/app/api/auth/session/route.ts`) fetches it from
`CONTROL_PLANE_INTERNAL_URL` with the session bearer and returns
`analytics_id`; any failure leaves the session valid and the visitor anonymous.

`AnalyticsIdentity` (dashboard layout and `/onboarding`) calls `identify` only
for a visitor who allowed analytics, with `plan_tier` and the tab's attribution
as `$set_once`. A different workspace triggers `reset()` first, then opt-in
again (reset clears posthog-js consent). Logout resets PostHog. The unit is the
workspace: two people in one tenant are one PostHog person.

## Attribution

The first page view of a tab stores the validated campaign fields
(`campaign_source`, `campaign_medium`, `campaign_name`, `campaign_content`) and
the AI-referral surface (`ai_referral`) in sessionStorage
`allsource.attribution.v1`. `before_send` adds them to every event in both
modes. Signup requests carry them only with consent: the email register body as
`attribution` plus `analytics_test`, the OAuth authorize URL as flat query
parameters that the web OAuth proxy forwards to the control plane, which keeps
them in the short-lived `oauth_attribution` cookie. `discovery_source` (the
"How did you find us?" answer) is sent with or without consent.

## Server events

The control plane appends to the growth tenant (`GROWTH_TENANT_ID`, default
`growth`) with `expected_version: 0`, so each is written at most once per
workspace:

| Core event | PostHog event | Meaning |
|---|---|---|
| `growth.signup` | `signup` | a new workspace was created: `method` = `onboard`, `email`, `oauth_github`, `oauth_google`, `agent_trial` or `agent_register`; invite joins and demo starts write nothing |
| `growth.milestone.first_event` | `first_event` | `quotas.events_used` exceeded the sample events seeded at signup (`events_baseline`) |
| `growth.milestone.first_query` | `first_query` | `quotas.queries_used > 0` |
| `growth.milestone.paid` | `paid` | an active paid subscription (Stripe or Lemon Squeezy) |
| `growth.milestone.trial_expired` | `trial_expired` | the trial sweep itself expired the trial; an admin suspension never counts |
| `growth.erased` | none | stop writing and forwarding for this analytics id |

The milestone sweep (`growth_milestones` on the operation scheduler) runs every
10 minutes over tracked tenants only. Usage quotas sync every 5 minutes, so a
milestone reaches PostHog within about 16 minutes (sync, sweep, 60-second
forwarder tick). Events of workspaces that existed before the release carry
`backfilled: true`.

Every server event has `source: "server"`, `traffic_role` (`test` when the
signup sent `analytics_test`, the control plane is not production, the
tenant is in `GROWTH_TEST_TENANTS`, or the signup email is on a
`GROWTH_TEST_EMAIL_DOMAINS` domain) and `analytics_test`.

## Forwarder and cursor

`growthForwarder` in the control plane runs every 60 seconds. It reads the
`growth.erased` set first, then the growth tenant's event feed from the cursor
row in the Core read model `growth_forwarder`, maps each event from an
allowlist (the Core payload is never copied), posts to
`https://eu.i.posthog.com/batch/` with `POSTHOG_PROJECT_TOKEN` and the Core
event id as `uuid`, and commits the cursor with a revision CAS.

- PostHog 4xx/5xx or timeout: the cursor stays; the batch is retried next tick.
- Cursor PUT 409: another forwarder advanced it; this one re-reads next tick.
- Cursor PUT 400 (regressing checkpoint): the next commit carries `reset: true`.
- Feed `409 version_conflict` (new feed epoch after a Core restart or
  eviction): the erased set is rebuilt and the forwarder restarts at position 0
  of the new epoch.

**Replay into PostHog or a new project:** commit the `growth_forwarder` cursor
back to position 0 of the current epoch with `reset: true` (Core
`PUT /api/v1/read-models/growth_forwarder?tenant_id=<growth>` as the service
principal). The forwarder resends from the start; erased workspaces stay
excluded because the erased set is read before anything is forwarded.

**Deduplication is eventual.** PostHog deduplicates resent events by `uuid`,
but not instantly: a resend after a crash or cursor reset can show duplicates
in insights for a while before PostHog's merge removes them. Do not read a
short-lived spike right after a replay as real activity.

## Backfill

`growth-backfill` is a one-shot control-plane subcommand. It writes
`growth.signup` with `backfilled: true`, the tenant's creation time and
`events_baseline: 0` for every pre-existing customer tenant, classed by the
first rule that matches (ADR-027 §3):

| Class | Rule | `method` |
|---|---|---|
| `onboard` | `metadata.email` present | `onboard` |
| `agent` | `metadata.agent_type` present | `agent_register` |
| `trial` | id `trial-` + 16 hex and `metadata.is_trial` | `agent_trial` |
| `oauth_workspace` | id `ws-` + 32 hex | omitted |
| `email_workspace` | id `email-` + auth user id, no `-at-` | `email` |
| `legacy_workspace` | id contains `-at-` and `metadata.subscription` present | omitted |

The growth, GEO, `system` and `default` tenants and every tenant with Core's
`is_demo` flag are excluded first. `--dry-run` writes nothing and prints the
totals, then the tenant ids per class and per exclusion reason: read them
before the real run (admin-created tenants can match `onboard` or
`legacy_workspace`; add any internal ones to `GROWTH_TEST_TENANTS`). A second
run writes nothing (each signup is already written). Run it once after the
first deploy with the secrets set.

## Experiments

`apps/web/src/lib/growth-flags.ts` holds the closed set of flag keys.
`useGrowthFlag` returns a PostHog variant only with consent, after flags load,
and only if the variant is declared; everyone else sees `control`. The first
flag is `homepage-hero-cta` (`control`, `docs-first`) on the homepage hero.
Create each experiment in PostHog with `first_event` as the primary metric.

Experiments sample consented visitors only. At current traffic (about 350
visitors in 28 days, consented share unknown) significance is a measurement
limit, not a build risk: expect weeks per test.

## Onboarding survey

`OnboardingSurvey` on `/onboarding` asks PostHog for active surveys only with
consent and renders `single_choice`, `multiple_choice` and `rating` questions;
every other type, including open text, is ignored. It captures `survey sent`
with `$survey_id` and `$survey_response_<question id>` (the key PostHog's
results read), each value one of the question's choices or an integer on its
rating scale. Create the survey in PostHog as an API survey with choice
questions only.

## Session replay

Replay runs only with consent and only on `/onboarding` and
`/dashboard/demo/onboarding`; it stops on leaving them or withdrawing consent.
The recorder config is a constant (`apps/web/src/lib/session-replay.ts`): all
inputs masked, `[data-ph-mask]` text masked, `.ph-no-capture` blocked, no
request headers or bodies, no console. Every element that shows an API key, a
tenant id, a curl command, an email address, the created event id or a query
result carries `ph-no-capture`; so do the dashboard's user menu and workspace
label. Enable recordings for the project in PostHog; the code gates which
sessions start.

Masking completeness is confirmed by inspecting one recorded production
onboarding session for any key, tenant id or email.

## Funnel

Activation funnel: `$pageview → signup → first_event → first_query → paid`,
filtered to `bet=allsource`, `traffic_role=production`, `analytics_test=false`
and `backfilled != true`. Break down by `campaign_source`, `ai_referral` or
`discovery_source`. The visit-to-signup join exists only for consented visitors;
server outcomes exist for every workspace.

Every production insight must filter `bet=allsource`,
`traffic_role=production` and `analytics_test=false`.

## Erasure

1. `POST /api/v1/admin/tenants/<tenant id>/growth-erasure` (admin) appends
   `growth.erased` for the workspace's analytics id. The sweep stops writing for
   it, and the forwarder, which re-reads every erasure at the start of each
   tick, never sends its events again, including queued ones and after a
   replay. `GET /api/v1/growth/analytics-id` answers `410` for the workspace
   from then on, so a signed-in browser is never re-identified with it. A
   repeat call is answered as already erased.
2. Wait 11 minutes (the browser's 10-minute workspace confirmation plus one
   forwarder tick), then delete the PostHog person whose distinct id is that
   analytics id (PostHog persons UI or API), which removes its events and
   recordings. A browser confirmed just before the erasure can send under the
   id until its confirmation lapses.
3. The growth stream keeps the `growth.erased` record as proof of the erasure.

## Secrets and configuration

| Variable | Service | Purpose |
|---|---|---|
| `NEXT_PUBLIC_POSTHOG_KEY` | web (build arg) | public project token; analytics stays off without it |
| `NEXT_PUBLIC_POSTHOG_HOST` | web (build arg) | ingestion host, default `https://eu.i.posthog.com` |
| `CONTROL_PLANE_INTERNAL_URL` | web (runtime) | control plane base for the analytics id and auth proxies |
| `GROWTH_ID_SECRET` | control plane (Fly secret) | HMAC key for analytics ids; 32 random bytes, server-only |
| `POSTHOG_PROJECT_TOKEN` | control plane (Fly secret) | same public `phc_` token as the web build |
| `GROWTH_TENANT_ID` | control plane | growth tenant id, default `growth` |
| `GROWTH_TEST_TENANTS` | control plane | comma-separated tenant ids whose events are `traffic_role=test` |
| `GROWTH_TEST_EMAIL_DOMAINS` | control plane | comma-separated email domains whose signups are `traffic_role=test`, default `test.all-source.xyz` (the production smoke scripts' domain); set empty to disable |
| `GIN_MODE` | control plane | anything but `release` marks every server event `traffic_role=test` |
| `CORE_SERVICE_URL` | control plane | Core base URL the `growth-backfill` subcommand writes to |
| `JWT_SECRET` | control plane (Fly secret) | signs the service token `growth-backfill` uses against Core |

Unset `GROWTH_ID_SECRET` or `POSTHOG_PROJECT_TOKEN` disables the outbox, the
sweep and the forwarder with one startup log line; the product is unaffected
and the analytics id endpoint answers 503.

## QA traffic

For production QA, open the first page with `?analytics_test=1` (or `true`).
This marks subsequent same-tab, same-origin navigation as test traffic using a
sessionStorage boolean, including clean CTA URLs. No identifier is stored.
Close the QA tab when finished; `analytics_test=0` does not clear its sticky QA
flag. A signup from such a tab sends `analytics_test`, so its server events are
`traffic_role=test` as well.

## Verification

1. Automated: `bunx playwright test -c playwright.analytics.config.ts` from
   `tooling/e2e` against a production build of `apps/web` compiled with
   `NEXT_PUBLIC_POSTHOG_KEY` set. It covers the three consent modes, query
   strings in every posted body, flags, and replay gating, against a local
   PostHog fake.
2. Deploy `allsource-web` from the repository root with
   `fly deploy . --config apps/web/fly.toml --remote-only --ha=false`.
3. Open `https://www.all-source.xyz/?analytics_test=1`: no `ph_` cookie or
   localStorage key before choosing; after "Allow analytics",
   `posthog.get_distinct_id()` persists across a reload.
4. Confirm browser requests reach `eu.i.posthog.com` and `eu-assets.i.posthog.com`
   without CSP errors, including the recorder on `/onboarding`.
5. Sign up from the QA tab: one `growth.signup` in the growth tenant, one
   `signup` in PostHog under `t_…` with `traffic_role=test` and no tenant id or
   email; `first_event` follows within about 20 minutes of ingesting one event.
6. After a quiet minute the `growth_forwarder` cursor position equals the feed
   head.
7. Keep dashboard URLs or exports in dated evidence; the public project token
   does not grant read access.

## Project settings that must stay off

posthog-js sends these channels with the distinct id outside `before_send`, so
the scrubbing and the workspace verdict cannot reach them. The code turns them
off locally; the project must not turn them back on remotely:

- **Console log capture** (project settings, Logs). Turning it on would make
  posthog-js record `console.*` calls under the visitor's id whatever the code
  says.
- **Conversations.** The client sets `disable_conversations: true`.

## Production setup (2026-12-19)

What is configured, so a change can be checked against it.

- **Control plane Fly secrets:** `GROWTH_ID_SECRET`, `POSTHOG_PROJECT_TOKEN`,
  `GROWTH_TEST_EMAIL_DOMAINS=test.all-source.xyz,example.com`, and
  `GROWTH_TEST_TENANTS` listing the owner's own accounts.
- **Growth tenant:** `growth`, never registered; Core keeps its events from
  the first write.
- **Backfill:** run once on 2026-12-19, 23 signups written. Not backfilled by
  the rules: two anonymous trials whose metadata lacks `is_trial` and two
  legacy email-slug workspaces without subscription metadata.
- **Project 405546 settings:** session recording on; console logs and network
  timing in recordings off (`capture_console_log_opt_in`,
  `capture_performance_opt_in` false); logs product and conversations off.
- **Activation funnel:** insight `RH8Bsixn`.
- **Experiment:** 129122, flag `homepage-hero-cta` (control / docs-first,
  50/50), metric `first_event`, started 2026-12-19.
- **Survey:** `01a28e4e-1688-0000-8b83-a4941bfca934`, API type, `/onboarding`,
  three choice and rating questions, started 2026-12-19.

The forwarder logs one line on its first tick after start and one per page it
forwards: `[growth] forwarder: tenant=… events=… cursor=…/… head=…/… erased=…`.
A cursor equal to the head with events in Core means everything was handed to
PostHog. PostHog makes events queryable a few minutes after it accepts them,
so query by `created_at` and wait before concluding events are missing.
