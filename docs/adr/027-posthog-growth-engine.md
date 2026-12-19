# ADR-027: PostHog as the Growth Instrument, Fed by a Core Outbox

**Status:** Accepted, implemented and deployed (2026-12-19)
**Date:** 2026-12-18
**Builds on:** [ADR-005](005-postgresql-removal-event-sourced-metadata.md) (event-sourced system metadata) · [ADR-021](021-views-folded-by-query-service.md) (event feed and read models) · `docs/runbooks/POSTHOG_ANALYTICS.md` (privacy contract) · `docs/runbooks/GEO_MEASUREMENT.md` (AI-referral capture)

## Decision

PostHog EU project 405546 becomes the place where a visit, its signup and its
tenant's later outcomes are read as one funnel, and where homepage, pricing and
onboarding changes are tested against activation. Four parts:

1. **Consent-gated browser identity.** The existing analytics consent choice
   governs PostHog as well as GA4. Until a visitor clicks "Allow analytics",
   PostHog runs as today: cookieless, no person profile, no storage, no replay,
   no flags, no surveys. A visitor who declines gets the same, plus the one
   opt-out flag PostHog stores to remember the refusal. After they allow it,
   PostHog keeps a persistent anonymous id and, once they are signed in,
   identifies them with the tenant's **analytics id**, an HMAC of the tenant id
   that only the control plane computes.
2. **Server-side account outcomes through a Core outbox.** The control plane
   appends `growth.*` events to a dedicated Core tenant: `growth.signup` at each
   signup path, `growth.milestone.trial_expired` beside the trial sweep's own
   write, and `first_event`, `first_query` and `paid` found by a scheduled sweep
   over tenant metadata. Each is written at most once per tenant. A forwarder
   in the control plane reads the growth tenant through Core's event feed and
   relays it to PostHog's batch capture API under the analytics id, keeping its
   position in a Core read model. Core stays the authority; PostHog is a derived
   view that can be replayed.
3. **Attribution.** The allowlisted campaign fields and the AI-referral surface
   travel with the browser's events in both modes. They reach the signup
   event, and through it every later outcome, only when the visitor allowed
   analytics; the self-reported discovery source the visitor typed travels
   either way. One contract file defines every allowlist for both services.
4. **Experiments and qualitative signal, consented visitors only.** A closed set
   of feature-flag keys drives page variants; a visitor without consent always
   sees `control`. Onboarding gets a choice-only survey rendered by our own
   component, and session replay with every input and every secret-bearing
   element masked.

## Context

As of 2026-12-16 (`docs/reports/2026-12-16-analytics-and-seo-audit.md`), PostHog
recorded 474 pageviews from 348 visitors in 28 days and no custom event since
2026-09-26. The browser client, `apps/web/src/lib/product-analytics.ts:122-173`,
initialises with `cookieless_mode: "always"` and `person_profiles: "never"`, so
no visit can be joined to a later signup. Its `before_send` rewrites only
`$current_url` and `$referrer` (`:146`); posthog-js also sends
`$initial_current_url`, `$session_entry_url`, `$initial_referrer` and nested
`$set_once` URLs, which today carry no persistence but would once a visitor is
persistent. Thirteen `trackProductEvent` call sites exist; `posthog-analytics.tsx`
sends `$pageview` per route.

Outcomes happen in the control plane, which has no analytics client:

| Outcome | Site |
|---|---|
| Self-serve API signup | `apps/control-plane/onboard.go:72` `OnboardHandler`, tenant id `onboard-<slug(email)>` at `:80`, sample events `:127-135`. No web caller; used by programmatic signups |
| Email signup | `auth.go:845` `RegisterHandler` → `auth_email_service.go:82` returns `(tenantID, isNewUser)` |
| OAuth signup | `oauth.go:254` callback → `auth.go:619` `completeOAuthSignIn` → `oauth_workspace.go:32` returns `(tenantID, isNew)`; an invited user joining an existing tenant is not a new workspace (`auth.go:629-636`) |
| Agent anonymous trial | `main.go:676` `AgentAnonymousTrialHandler` mints a trial tenant |
| Events ingested | Core's all-time count, synced every 5 minutes into `metadata.quotas.events_used` (`sync_events_usage.go:13-25,66-80`; field `internal/domain/entities/subscription.go:105`) |
| Queries run | `query_meter.go:23` `recordQueryUsage`, mirrored as `metadata.quotas.queries_used` (`subscription.go:106`) |
| Paid | Stripe `internal/application/usecases/stripe_subscription.go:82` and Lemon Squeezy `internal/application/usecases/webhook_lemonsqueezy.go:93`; both land in tenant metadata read by `tenantHasActivePaidSubscription` (`internal/application/usecases/expire_trials.go`) |
| Trial expired | `expire_trials.go:103-129` decides and suspends, `:153-165` writes `billing.trial.expired` |

UTM fields are parsed by `acquisitionAttributionForUrl`
(`apps/web/src/lib/acquisition-attribution.ts:35`) and sent only to GA4
(`google-analytics.tsx:69`). AI referrals are classified by
`apps/web/src/lib/geo-referrers.ts` into surface ids such as `chatgpt.com`
(`:56`); the GEO tracker keeps the raw arrival in sessionStorage
(`geo-referral-tracker.tsx:29-41`). The self-reported discovery source uses a
different vocabulary, the ids in `docs/contracts/geo-events/discovery-sources.json`
(`chatgpt`, `search`, ...).

The consent choice already exists for GA4: `apps/web/src/lib/analytics-consent.ts`
stores `granted | denied` under `allsource.analytics-consent.v1` and dispatches
`allsource:analytics-consent`. New users land on `/onboarding` after signup
(`apps/web/src/lib/auth-redirect.ts:11`, `apps/web/src/app/api/auth/callback/route.ts:81`),
outside the dashboard layout.

Core already offers what an outbox consumer needs: `GET /api/v1/event-feed`
returns a tenant's events with an `(epoch, position)` cursor, and
`PUT /api/v1/read-models/{name}` stores rows with a revision CAS
(`docs/contracts/latest-state/README.md` §3). Both honour a `tenant_id`
parameter for the service principal (role admin, tenant `system`).

## Design

### Terms

- **Analytics id (aid).** `t_` followed by the first 26 characters of the
  lowercase base32 of `HMAC-SHA256(GROWTH_ID_SECRET, tenant_id)`. Computed only
  in the control plane. It is the PostHog `distinct_id` for a tenant's server
  events and the id the browser identifies with. The unit is the workspace: two
  people in one tenant are one PostHog person.
- **Growth tenant.** The Core tenant the outbox stream lives in,
  `GROWTH_TENANT_ID`, default `growth`. Never a customer tenant, for the reason
  the GEO stream has its own (`geo_selfreport.go:80-90`).
- **Tracked tenant.** A tenant with a `growth.signup` event. Only tracked
  tenants get milestones, so system, GEO, demo and growth tenants never enter
  the funnel.
- **Milestone.** One of `first_event`, `first_query`, `paid`, `trial_expired`.
- **Attribution contract.** `docs/contracts/growth-attribution/attribution.json`:
  the allowed `campaign_source`, `campaign_medium`, `campaign_name` pattern,
  `campaign_content`, `ai_referral` surface ids (generated from `AI_SURFACES`),
  and a reference to `discovery-sources.json` for `discovery_source`. The web
  and the control plane both load it, and each has a parity test against it,
  as the GEO list does.

### 1. Browser: one consent, two modes

`analytics-consent.ts` stays the single store. The banner copy names PostHog
alongside Google Analytics.

`initProductAnalytics` initialises posthog-js once with
`cookieless_mode: "on_reject"`, `opt_out_capturing_by_default: true`,
`person_profiles: "identified_only"`, `advanced_disable_feature_flags_on_first_load: true`,
`disable_surveys_automatic_display: true` and `disable_session_recording: true`.
The installed posthog-js 1.434.2 typings state that `on_reject` captures a
visitor who is opted out by default in cookieless mode
(`module.no-external.d.ts:5155`). On the consent event:

| Consent | Calls | Effect |
|---|---|---|
| `null` (pending) | none | cookieless capture; no cookie, no localStorage; no `/flags` request; no surveys, no replay |
| `denied` | `opt_out_capturing()` | cookieless capture; PostHog stores its opt-out flag in localStorage (`posthog-config.d.ts:1574-1578`) and nothing else |
| `granted` | `opt_in_capturing()`, `reloadFeatureFlags()`, `startSessionRecording()` on replay routes | persistent anonymous id; flags, survey, replay enabled |

**Assumption, sand:** `opt_in_capturing()` switches persistence on in the same
page load. The first Plan test settles it against 1.434.2; if it needs a reload,
the consent handler performs one same-path navigation.

**URL scrubbing.** `before_send` runs `scrubUrls` on every event in both modes:
it walks `properties`, the top-level `$set` and `$set_once` of the capture
result (where posthog-js puts person properties,
`@posthog/types/dist/capture.d.ts:16-24`), and `properties.$set` and
`properties.$set_once` when present; every
string value that parses as an absolute `http:` or `https:` URL becomes
`origin + pathname`. `mask_personal_data_properties: true` is also set. The
`/flags` request sends posthog-js's persisted properties without passing
through `before_send`, so the same scrub also walks every property in the
posthog-js persistence store (not a fixed key list, at any depth) in
`before_send`, on consent grant, and after `identify` and `reset`; flags
stay disabled until consent is granted, so no `/flags` request precedes the
first scrub. Then it
adds `bet`, `tracking_schema`, `traffic_role`, `analytics_test` (as today) and
the attribution fields.

**Identify.** The control plane gains an authenticated
`GET /api/v1/growth/analytics-id` returning `{analytics_id}` for the caller's
tenant, so `GROWTH_ID_SECRET` lives in one service. The web session route
(`apps/web/src/app/api/auth/session/route.ts:56-57`) fetches `/api/auth/me` and
`/api/tenant` from the Query Service (`:9-16`); it fetches the analytics id from
the control plane at `CONTROL_PLANE_INTERNAL_URL`, the base the auth proxy
already uses (`apps/web/src/app/api/v1/auth/[...path]/route.ts:17`), with the
same bearer, and returns it. An `AnalyticsIdentity` client
component, mounted in the dashboard layout and on `/onboarding`, reads the
session and calls `identifyAnalytics(aid, {plan_tier})`. That function calls
`posthog.identify` only when consent is `granted`; when the stored identity
differs from `aid` it calls `posthog.reset()` first. It also runs when consent
changes to `granted` on one of those pages. Logout calls `posthog.reset()`. The
raw tenant id, email and name never reach posthog-js. The endpoint answers
`410` for a workspace with a `growth.erased` event and `503` when it cannot
read that state; on `410` the session route returns `analytics_erased: true`
and no id.

**Workspace verdict.** A browser identified as a workspace sends under that
workspace's id only while the current page load holds a confirmation, at most
10 minutes old, that the live session's analytics id is that same id. Until
then `before_send` holds its events (up to 50; replay snapshots are dropped)
and flags stay disabled. `verifyWorkspace` reads the session and then re-reads consent and the
browser's current id; if either changed while the session was being read, it
releases nothing and drops the held events. Otherwise the same id confirms,
and the held events are sent and flags load; anything else (an
erased workspace, an ended or rejected session, another workspace's id, an
unreadable session) calls `posthog.reset()` and drops the held events. It runs
when posthog-js starts with consent granted, on every client navigation once
the confirmation is stale, from the site-wide `AnalyticsIdentity` mount, and
before a survey answer is captured (its `$set` makes posthog-js call `/flags`
with the distinct id before `before_send` runs). When a confirmation lapses a
timer switches flags off again, and posthog-js's background flag refresh is
disabled (`remote_config_refresh_interval_ms: 0`). A reset also empties
posthog-js's retry and request queues, which would otherwise resend requests
made under the old id. Together these keep any browser from recreating a
PostHog person the owner deleted. posthog-js channels that send the distinct
id outside `before_send` are off: conversations (`disable_conversations:
true`) and console-log capture (`logs.captureConsoleLogs: false` locally; the
remote switch is the project's console-log setting, which stays off). A failed fetch leaves
the visitor anonymous.

**Attribution in the browser.** On the landing page view the campaign fields
from `acquisitionAttributionForUrl` and the `ai_referral` surface id from the
GEO classifier are validated against the contract and kept in
`allsource.attribution.v1` in sessionStorage (enum values, no identifier,
tab-scoped like the GEO tracker's keys). `before_send` adds them to every event.
With consent, the first values are set once on the person (`$set_once`) by
the `identify` call, so no anonymous person is created for them.

### 2. Signup carries attribution

The signup requests gain optional `attribution` and `analytics_test` fields:

- the email register body that `apps/web/src/app/api/v1/auth/[...path]/route.ts`
  forwards to `RegisterHandler`;
- the OAuth authorize request, as query parameters that the control plane
  validates and stores in a short-lived httpOnly `oauth_attribution` cookie,
  beside the `redirect_to` and `invite_token` cookies it already sets
  (`oauth.go:209-218`), and reads back in the callback;
- `POST /api/v1/onboard/start`, `POST /api/v1/agents/anonymous-trial` and the
  agent self-registration request (`RegisterAgentUseCase`,
  `internal/application/usecases/register_agent.go:72-95`) bodies, for
  programmatic callers.

The web sends the campaign fields and `ai_referral` only when consent is
`granted`; it always sends `discovery_source` when the visitor answered the
signup question, and `analytics_test` from the same test-traffic flag
`commonProperties` uses. The control plane validates every field against the
contract in a new `growth_attribution.go`. A value outside the contract is
dropped, never an error.

### 3. Outbox writes

All writes go to the growth tenant with `IngestEvent`, fire-and-log in the
style of `onboard.go:140-150`, and pass `VERIFY(growth_event_shape)` first.

**Signup.** After a signup path has created a new workspace (onboard after the
API key and sample events; email and OAuth when the workspace call returns
`isNew == true` and the user is not joining by invite; the agent trial after
the tenant exists):

```json
{
  "tenant_id": "growth",
  "event_type": "growth.signup",
  "entity_id": "growth-signup:<aid>",
  "expected_version": 0,
  "payload": {
    "aid": "<aid>",
    "method": "onboard | email | oauth_github | oauth_google | agent_trial | agent_register",
    "plan_tier": "trial",
    "events_baseline": 7,
    "attribution": { "...validated fields..." },
    "occurred_at": "<RFC3339 UTC>",
    "traffic_role": "production | test",
    "backfilled": false
  }
}
```

`events_baseline` is the number of sample events actually ingested
(`ingestedCount` in `onboard.go`), 0 for paths that seed none. Method
`agent_register` covers self-registered agents. `traffic_role`
is `test` when the request's `analytics_test` was true, the control plane's
environment is not production, or the tenant id is in `GROWTH_TEST_TENANTS`.
`expected_version: 0` turns a retried signup into a 409, read as already
written. The demo start handler is not a signup and writes nothing.

**Trial expired.** `ExpireTrialsUseCase.evaluate`, immediately after its
`billing.trial.expired` write, asks the milestone
sweep to record `growth.milestone.trial_expired`, so only the trial sweep's own
decision counts and an admin suspension never does. The sweep applies the
same rule as every milestone: the tenant must be tracked and not erased, the
event is written at most once, and it carries the signup's `traffic_role` and
`backfilled` flag. A suspension the sweep cannot record (feed or append
failure) is kept in memory with its time and retried at the start of every
milestone sweep, because the trial sweep never offers a suspended tenant
again; a control-plane restart before the retry loses it.

**Milestone sweep.** A new `TrackGrowthMilestonesUseCase` runs on the
`OperationScheduler` (`internal/application/usecases/scheduler.go`) every 10
minutes. It keeps an in-memory index built at start from one full read of the
growth tenant's feed: tracked tenants (aid, tenant id, `events_baseline`,
`traffic_role`) and milestones already written. Each run it adds signups seen
since, then for each tracked tenant without that milestone evaluates:

| Milestone | True when |
|---|---|
| `first_event` | `metadata.quotas.events_used > events_baseline` |
| `first_query` | `metadata.quotas.queries_used > 0` |
| `paid` | `tenantHasActivePaidSubscription(metadata)` |

A true milestone appends `growth.milestone.<name>` on entity
`growth-<name>:<aid>` with `expected_version: 0` and enters the index; a 409
enters the index too. A milestone already in the index is never re-sent, so the
steady state makes no Core writes. The sweep adds nothing to the ingest or
query path.

**Erasure.** An erasure request appends `growth.erased` on entity
`growth-erased:<aid>`. The sweep drops the aid from its index and writes
nothing more for it. The forwarder skips every event of an erased aid, and it
learns the erased set before it forwards anything (§4), so a replay from any
position never restores an erased aid to PostHog. The PostHog person is deleted
11 minutes after the erasure, once every browser's workspace confirmation
(10 minutes at most) has lapsed and the forwarder has run, by the existing
erasure procedure.

**Backfill.** A one-shot `growth-backfill` subcommand of the control plane
writes `growth.signup` with `backfilled: true`, `occurred_at` = the tenant's
creation time and `events_baseline: 0` for every tenant that existed before
the release and is a customer signup. Every rule below is one predicate in
code, shared with the signup paths that already recognise the same ids.

| Class | Matches when | `method` |
|---|---|---|
| Onboard | `metadata.email` present (`onboard.go:98`) | `onboard` |
| Self-registered agent | `metadata.agent_type` present (`internal/application/usecases/register_agent.go:85-89`) | `agent_register` |
| Anonymous agent trial | id is `trial-` plus 16 hex and `metadata.is_trial` is true (`internal/application/usecases/register_trial_agent.go:140,159-166`) | `agent_trial` |
| Registered OAuth workspace | id matches `workspaceIDPattern`, `ws-` plus 32 hex (`oauth_workspace.go:24`) | omitted (provider not recoverable) |
| Registered email workspace | id is `email-` plus an id matching `authUserIDPattern` and contains no `-at-`, the predicate at `owner_invitations.go:105` | `email` |
| Legacy OAuth or email workspace | id is an email slug containing `-at-` (`TenantSlug(email)`, the scheme before 2026-09-27, still served by `oauth_workspace.go:44-58`) and `metadata.subscription` is present | omitted |

Excluded before any rule is read: the growth, GEO and `system` tenants, Core's
default tenant (id `default`), and any tenant whose Core-level `is_demo` flag is
set (`TenantResponse.IsDemo`, a tenant field, not metadata; the demo start
handler uses the same email-slug scheme). The rules are tried top to bottom
and the first match sets the class, so an onboard tenant, whose id is also an
email slug, is classed Onboard and never Legacy, and an agent whose name
contains `@` (its id then contains `-at-`) is classed Agent. A matched tenant gets `traffic_role: test`
when its id is in `GROWTH_TEST_TENANTS` or its `metadata.email` ends in a
domain listed in `GROWTH_TEST_EMAIL_DOMAINS` (default `test.all-source.xyz`,
the domain the production smoke scripts sign up with,
`tooling/scripts/smoke-test-auth-billing.sh:54`, `tooling/scripts/verify-x402-flow.sh:56`);
the same rule sets `traffic_role` on live signups. `--dry-run` prints the
count and the ids per class, and the excluded ids per reason, so the owner
reviews the set before the real run. A trial later claimed by a workspace
counts as two signups; the claim links them in Core, not in PostHog.

The sweep then records their milestones, carrying
`backfilled: true`. Insights exclude `backfilled = true` from time-based
funnels.

### 4. Forwarder

`growthForwarder` runs as a goroutine owned by the control plane's lifecycle,
modelled on `heartbeatEmitter.run` (`heartbeat.go:219`), every 60 seconds:

0. **Erased set first.** At the start of every tick, before every page it
   forwards, and whenever the feed's epoch changes, read the whole
   `prefixes=growth.erased` feed of the
   growth tenant from position 0 to its head into an in-memory set of aids. No
   event is forwarded until this read completes, so an erasure recorded while
   the forwarder is behind is honoured before that workspace's queued events.
   `growth.erased` events met in step 2 are also added to the set before
   their batch is mapped.
1. Read the read model `growth_forwarder` in the growth tenant: row `cursor`
   holds `{epoch, position}`, and the response gives its `revision`. A missing
   model means start at position 0 with `expected_revision: 0`.
2. `GET /api/v1/event-feed?tenant_id=<growth>&prefixes=growth.signup,growth.milestone.,growth.erased&epoch=&position=&limit=100`.
   On `409 version_conflict` (a new feed generation, which Core can mint on its
   own after a restart or eviction) rebuild the erased set (step 0), restart
   from position 0 of the new epoch and mark the next commit as a reset;
   PostHog deduplicates the resend. The next position is the last element of
   the response's `positions`.
3. Skip the batch's events whose aid is in the erased set. Map each remaining event to a PostHog event built
   from the allowlist, never by copying the payload: `event` = `signup` or the
   milestone name, `distinct_id` = `payload.aid`, `uuid` = the Core event id,
   `timestamp` = `payload.occurred_at`, properties `bet`, `tracking_schema`,
   `traffic_role`, `analytics_test` (`traffic_role == "test"`), `source:
   "server"`, `method`, `plan_tier`, `backfilled`, the attribution fields, and on
   `signup` a `$set_once` of the attribution fields. An event that fails the
   shape check is skipped and logged.
4. When the batch is non-empty, `POST https://eu.i.posthog.com/batch/` with
   `api_key` = `POSTHOG_PROJECT_TOKEN`, 10 second timeout.
5. On 2xx, `PUT /api/v1/read-models/growth_forwarder` with
   `expected_revision`, the new checkpoint, `changes: {cursor: {...}}`, and
   `reset: true` on the first commit after an epoch restart (Core refuses a
   regressing checkpoint without it, `apps/core/src/store_read_model.rs:634-643`).
   A 400 on the PUT is logged and the tick ends; the next tick retries with
   the same reset flag. On a
   PostHog failure, log and leave the cursor. A `409` on the PUT means another
   forwarder advanced it; this one re-reads on the next tick. An empty batch
   writes nothing.

The cursor is outside the stream it reads, so the forwarder never consumes its
own writes. A crash between step 4 and step 5 resends the batch with the same
uuids, which PostHog deduplicates.

**Assumption, sand:** the control plane's Core credential is the service
principal (role admin, tenant `system`) that Core requires for `tenant_id` on
the feed and read-model routes. The Plan's first control-plane test confirms
it; otherwise the forwarder uses a growth-tenant API key held as
`GROWTH_CORE_API_KEY`.

Unset `POSTHOG_PROJECT_TOKEN` or `GROWTH_ID_SECRET` disables the outbox writes,
the sweep and the forwarder with one startup log line, as `resend.NewFromEnv`
does (`internal/infrastructure/clients/emailprovider/resend/resend.go:63`).

### 5. Experiments

`apps/web/src/lib/growth-flags.ts` declares the closed set of flag keys and their
variants. `useGrowthFlag(key)` returns the PostHog variant only when consent is
`granted`, flags have loaded and the variant is in the declared set, and
`"control"` otherwise. The first flag is `homepage-hero-cta` (`control`,
`docs-first`), wired into the homepage hero. Each experiment is created in
PostHog with `first_event` as its primary metric. The identify merge in §1 joins
the anonymous exposure to the server outcome.

### 6. Survey and replay

An `OnboardingSurvey` component on `/onboarding` calls
`getActiveMatchingSurveys` when consent is `granted`, renders only
`single_choice`, `multiple_choice` and `rating` questions, ignores every other
question type, and captures `survey sent` with `$survey_id` and, per question,
only a value that is one of that question's configured choices or an integer
within the rating scale.

Session replay runs only with consent and only on `/onboarding` and
`/dashboard/demo/onboarding`: `startSessionRecording()` is called on those
routes and `stopSessionRecording()` on leaving them. The recording config is a
constant: `maskAllInputs: true`, `maskTextSelector: "[data-ph-mask]"`,
`blockSelector: ".ph-no-capture"`, network and console capture off. Every element
that shows an API key, a tenant id, a curl command or an email address carries
`ph-no-capture`.

### 7. Content Security Policy

`apps/web/next.config.mjs:25,30` already allow `eu.i.posthog.com` and
`eu-assets.i.posthog.com`. The replay recorder and survey code load from
`eu-assets`; the Plan confirms on production that no other PostHog host is
blocked.

### 8. Rollout

1. No tenant registration is needed: Core accepts writes to a tenant id it has
   no record of (`apps/core/src/infrastructure/web/api.rs:262`), and the
   growth tenant exists from its first event.
2. Fly secrets on `allsource-control-plane`: `GROWTH_ID_SECRET` (32 random bytes,
   generated into `fly secrets import` from stdin) and `POSTHOG_PROJECT_TOKEN`
   (the public token in `apps/web/fly.toml`); `GROWTH_TEST_TENANTS` for internal
   tenants.
3. Deploy the control plane, run `growth-backfill` once, then deploy the web
   app.
4. Create in PostHog: the `homepage-hero-cta` experiment, the onboarding survey
   (choice questions only), and the activation funnel
   `$pageview → signup → first_event → first_query → paid` filtered to
   `bet=allsource`, `traffic_role=production`, `analytics_test=false`,
   `backfilled != true`.

## Alternatives

- **Direct capture from each outcome site.** Simplest, but a PostHog outage or
  a restart between outcome and capture loses the event, and nothing can be
  replayed into a new project.
- **Derive everything from existing streams on a schedule.** No new writes, but
  signup method and attribution exist only in the request.
- **First-event detection on the ingest path.** Exact timestamps, at the cost
  of a Core read or per-tenant state on the hottest path. The sweep's
  resolution (10 minutes plus the 5-minute usage sync) is enough for a funnel.
- **A `(timestamp, id)` cursor kept as an event in the growth stream.** The
  forwarder would read its own cursor writes, and equal timestamps have no
  order; the event feed's position and the read model's CAS have neither
  problem.
- **Identity for every visitor without consent.** Rejected by the owner.
- **Raw tenant id as distinct_id.** Tenant ids embed an email slug
  (`onboard.go:80`).
- **PostHog's built-in survey popover.** It renders any configured question
  type, including open text; our component enforces choice-only in code.

## Security and privacy

- **Leaves the machine for PostHog EU, every visitor:** pageviews, web vitals,
  product events with scrubbed URLs, the attribution enums of the current tab,
  under a cookieless hash.
- **Every tenant (account outcomes):** signup method, plan tier, the
  self-reported discovery source, milestone names and times, under the aid.
  Campaign and AI-referral fields only when the person allowed analytics.
- **With consent only:** a persistent anonymous id, its merge with the aid,
  flag exposures, choice-only survey answers, masked replay of the two
  onboarding routes.
- **Never sent:** tenant id, email, name, API keys, event payloads, query
  strings or fragments in any URL property, free text.
- **Stored in Core:** the growth tenant's `growth.*` events and the
  `growth_forwarder` read model; no email or tenant name in any payload. The aid
  is not reversible without `GROWTH_ID_SECRET`.
- **Secrets:** `GROWTH_ID_SECRET` is server-only. `POSTHOG_PROJECT_TOKEN` is the
  write-only public token already in the web bundle.
- **Erasure:** `growth.erased` stops new writes and replays for the aid; the
  PostHog person is deleted; the stream keeps the record of the erasure.
- **Privacy page:** section 8 names PostHog, the two modes, the opt-out flag and
  replay; section 2.2 states that account milestones are recorded for every
  account under a pseudonymous id; section 2.4 states that consented onboarding
  sessions may be recorded with inputs masked.

## Consequences

- A funnel from first visit to payment, split by channel and AI-referral
  surface, can be read for every consented visitor; account outcomes can be read
  for every tenant.
- Experiments are measured on activation instead of clicks; their sample is
  consented visitors only, so they need more traffic to reach significance.
- Non-consented visitors still count in pageview totals but cannot appear in
  experiments, the visit-to-signup join, or replay.
- The growth stream can be replayed into a new PostHog project, or another tool,
  by resetting the read-model cursor.
- A transient session outage de-identifies a consented browser (the workspace
  verdict fails closed); it is identified again on its next dashboard or
  onboarding visit. Events held during the check are sent late or dropped.
- Milestone times lag by up to about 15 minutes, and milestones of tenants from
  before the release carry `backfilled: true`.
- A new outcome is a new outbox write or milestone row plus a forwarder
  mapping; it never needs a PostHog SDK in Go.

## Semantic ISA

### Side-effect inventory

| Capability | System | Reversible? | Affected if it misfires |
|---|---|---|---|
| Create the growth tenant | Core, via control-plane admin API | suspendable | none |
| Append `growth.signup`, `growth.milestone.*`, `growth.erased` | Core, growth tenant | append-only | owner's funnel numbers |
| `PUT /read-models/growth_forwarder` | Core, growth tenant | yes, CAS-superseded | duplicate or skipped forwarding |
| POST `/batch/` | PostHog EU | per-person delete | owner's analytics; privacy if a forbidden field leaks |
| Browser capture, identify, flag calls, survey answers | PostHog EU | per-person delete | visitor privacy |
| `/flags` request body (persisted person properties) | PostHog EU | per-person delete | visitor privacy if a persisted URL keeps its query |
| Session recording upload | PostHog EU | per-recording delete | visitor privacy if a secret is unmasked |
| PostHog opt-out flag in localStorage | visitor browser | clear site data | none |
| sessionStorage `allsource.attribution.v1` | visitor browser | tab close | none |
| `oauth_attribution` cookie | visitor browser, control-plane domain | expires in 600 s | none |
| `GET /api/v1/growth/analytics-id` | control-plane response | yes (code) | the signed-in user only |
| `growth-backfill` run | Core, growth tenant | append-only | owner's funnel numbers |
| Fly secrets, deploys | Fly | yes | production availability |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(tenant_metadata)` | Memory | deterministic read | no |
| `LOAD(growth_feed)` | Memory | deterministic read, positioned | no |
| `VERIFY(attribution_in_contract)` | Normative | closed enums from one file | no |
| `VERIFY(consent_granted)` | Normative | reads the stored choice | no |
| `VERIFY(growth_event_shape)` | Normative | closed schema, no tenant id/email/name | no |
| `VERIFY(urls_scrubbed)` | Normative | every absolute URL value reduced to origin+path | no |
| `VERIFY(survey_answer_in_choices)` | Normative | value within the question's choices or scale | no |
| `TOOL_CALL(core.append_growth)` | Execution | `expected_version: 0`, at most once | **yes** |
| `TOOL_CALL(core.put_cursor)` | Execution | revision CAS | **yes** |
| `TOOL_CALL(posthog.batch)` | Execution | uuid-deduplicated | **yes** |
| `TOOL_CALL(posthog.capture)` (browser) | Execution | scrubbed in `before_send` | **yes** |
| `TOOL_CALL(posthog.flags)` (browser) | Execution | consent-gated, persisted URLs scrubbed | **yes** |
| `TOOL_CALL(posthog.identify)` | Execution | consent-gated | **yes** |
| `TOOL_CALL(posthog.survey_sent)` | Execution | consent-gated, choice-only | **yes** |
| `TOOL_CALL(posthog.record_session)` | Execution | consent- and route-gated, constant mask | **yes** |

Bindings, closed schemas:

```json
{
  "instruction": "TOOL_CALL(core.append_growth)",
  "input_schema": {
    "type": "object", "additionalProperties": false,
    "required": ["event_type", "entity_id", "expected_version", "payload"],
    "properties": {
      "event_type": { "enum": ["growth.signup", "growth.milestone.first_event", "growth.milestone.first_query", "growth.milestone.paid", "growth.milestone.trial_expired", "growth.erased"] },
      "entity_id": { "type": "string", "pattern": "^growth-(signup|first_event|first_query|paid|trial_expired|erased):t_[a-z2-7]{26}$" },
      "expected_version": { "const": 0 },
      "payload": {
        "type": "object", "additionalProperties": false,
        "required": ["aid", "occurred_at"],
        "properties": {
          "aid": { "type": "string", "pattern": "^t_[a-z2-7]{26}$" },
          "method": { "enum": ["onboard", "email", "oauth_github", "oauth_google", "agent_trial", "agent_register"] },
          "plan_tier": { "type": "string", "pattern": "^[a-z_]{1,32}$" },
          "events_baseline": { "type": "integer", "minimum": 0 },
          "attribution": { "$ref": "docs/contracts/growth-attribution/attribution.json" },
          "occurred_at": { "type": "string", "format": "date-time" },
          "traffic_role": { "enum": ["production", "test"] },
          "backfilled": { "type": "boolean" }
        }
      }
    }
  },
  "output_schema": { "enum": ["written", "already_written", "failed"] }
}
```

```json
{
  "instruction": "TOOL_CALL(core.put_cursor)",
  "input_schema": {
    "type": "object", "additionalProperties": false,
    "required": ["expected_revision", "checkpoint", "ready", "changes"],
    "properties": {
      "expected_revision": { "type": "integer", "minimum": 0 },
      "reset": { "type": "boolean" },
      "checkpoint": { "type": "object", "additionalProperties": false, "required": ["epoch", "position"], "properties": { "epoch": { "type": "integer" }, "position": { "type": "integer" } } },
      "ready": { "const": true },
      "changes": { "type": "object", "additionalProperties": false, "required": ["cursor"], "properties": { "cursor": { "type": "object", "additionalProperties": false, "properties": { "epoch": { "type": "integer" }, "position": { "type": "integer" } } } } }
    }
  },
  "output_schema": { "enum": ["advanced", "conflict", "failed"] }
}
```

```json
{
  "instruction": "TOOL_CALL(posthog.batch)",
  "input_schema": {
    "type": "object", "additionalProperties": false,
    "required": ["api_key", "batch"],
    "properties": {
      "api_key": { "type": "string", "pattern": "^phc_" },
      "batch": { "type": "array", "minItems": 1, "maxItems": 100, "items": {
        "type": "object", "additionalProperties": false,
        "required": ["event", "distinct_id", "uuid", "timestamp", "properties"],
        "properties": {
          "event": { "enum": ["signup", "first_event", "first_query", "paid", "trial_expired"] },
          "distinct_id": { "type": "string", "pattern": "^t_[a-z2-7]{26}$" },
          "uuid": { "type": "string" },
          "timestamp": { "type": "string", "format": "date-time" },
          "properties": { "type": "object", "additionalProperties": false, "properties": {
            "bet": { "const": "allsource" }, "tracking_schema": { "type": "integer" },
            "traffic_role": { "enum": ["production", "test"] }, "analytics_test": { "type": "boolean" },
            "source": { "const": "server" }, "method": {}, "plan_tier": {}, "backfilled": { "type": "boolean" },
            "campaign_source": {}, "campaign_medium": {}, "campaign_name": {}, "campaign_content": {},
            "ai_referral": {}, "discovery_source": {},
            "$set_once": { "type": "object" }
          } }
        } } }
    }
  },
  "output_schema": { "enum": ["accepted", "retry"] }
}
```

`posthog.identify` takes `{distinct_id: aid, plan_tier}`; `posthog.survey_sent`
takes `{$survey_id, answers}`; `posthog.record_session` takes the route, which
must be one of the two onboarding paths. Every value the empty `{}` schemas
above accept is a value from the attribution contract or the closed `method`
enum, already cleared upstream.

### Taint

- **Sources:** signup request bodies, OAuth query parameters and the
  `oauth_attribution` cookie, the landing URL and referrer, every URL posthog-js
  reads from the page, tenant metadata (partly written from billing webhooks),
  growth feed results read by the sweep and the forwarder, PostHog survey
  definitions, the DOM recorded by replay.
- **Sinks:** the eight `TOOL_CALL` rows above.

### VERIFY before every sink

| Sink | Cleared by | Check |
|---|---|---|
| `core.append_growth` | `VERIFY(attribution_in_contract)` + `VERIFY(growth_event_shape)` | each attribution value is in the contract or dropped; payload keys are exactly the schema's; `aid` matches `^t_[a-z2-7]{26}$`; no string value equals the tenant id or contains `@`; the request's `tenant_id` equals `GROWTH_TENANT_ID` |
| `core.put_cursor` | revision CAS + reset rule | `expected_revision` is the revision read in step 1 of the same tick; `reset` is true exactly when the checkpoint's epoch differs from the stored one |
| `posthog.batch` | `VERIFY(growth_event_shape)` on each mapped event, erased-aid filter | properties rebuilt from the allowlist; a failing event is skipped and logged; the erased set was fully read for the current epoch before the batch, and erased aids are never sent |
| `posthog.capture` | `VERIFY(urls_scrubbed)` in `before_send` | every absolute URL in `properties`, the top-level `$set` and `$set_once`, and `properties.$set`/`$set_once` reduced to origin+path, both modes; an event under a workspace id without a fresh verdict for this page load is held, then sent on confirmation or dropped on reset |
| `posthog.flags` | `VERIFY(consent_granted)` + `VERIFY(urls_scrubbed)` over persisted properties | flags stay disabled until consent is `granted`; persisted person properties are scrubbed before each reload; flags stay disabled for a workspace id without a fresh verdict |
| `posthog.identify` | `VERIFY(consent_granted)` + workspace verdict | `readAnalyticsConsent() === "granted"` at call time and the id matches the aid pattern; the id comes only from `GET /api/v1/growth/analytics-id` through the live session, which answers `410` for an erased workspace and `503` when that state is unreadable |
| `posthog.survey_sent` | `VERIFY(consent_granted)` + `VERIFY(survey_answer_in_choices)` | consent granted; question type in the three allowed; each value in the question's choices or the integer scale |
| `posthog.record_session` | `VERIFY(consent_granted)` + route check | consent granted and `pathname` is one of the two onboarding routes; the mask config is a constant |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| attribution value outside contract | debug counter only (the value may be junk) | field dropped; signup proceeds |
| growth event fails shape check before append | log with event type and failing key name, no value | not written; signup proceeds |
| mapped event fails shape check in forwarder | log with Core event id and failing key | skipped; cursor advances past it |
| Core append returns 409 | none | treated as already written; enters the sweep index |
| cursor PUT returns 409 | log line | re-read next tick; PostHog dedupes any resend |
| cursor PUT returns 400 (regressing checkpoint without reset) | log with stored and sent epoch | retried next tick with `reset: true`; no events lost, PostHog dedupes the resend |
| feed returns `409 version_conflict` | log with old and new epoch | rebuild the erased set, restart at position 0 of the new epoch, next commit carries `reset: true` |
| PostHog 4xx/5xx or timeout | log with status | cursor unchanged; retried next tick |
| identify, survey or replay attempted without consent | none | call not made |
| event under a workspace id the session no longer confirms | none (the event is not sent) | `posthog.reset()`; held events dropped |
| survey question of a disallowed type, or answer outside choices | none | question not rendered; answer not sent |
| missing `GROWTH_ID_SECRET` or `POSTHOG_PROJECT_TOKEN` | one startup log line | outbox, sweep and forwarder disabled; product unaffected |
