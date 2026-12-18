# ADR-027: PostHog as the Growth Instrument, Fed by a Core Outbox

**Status:** Proposed
**Date:** 2026-12-18
**Builds on:** [ADR-005](005-postgresql-removal-event-sourced-metadata.md) (event-sourced system metadata) · `docs/runbooks/POSTHOG_ANALYTICS.md` (privacy contract) · `docs/runbooks/GEO_MEASUREMENT.md` (AI-referral capture)

## Decision

PostHog EU project 405546 becomes the place where a visit, its signup and its
tenant's later outcomes are read as one funnel, and where homepage, pricing and
onboarding changes are tested against activation. Four parts:

1. **Consent-gated identity.** The existing analytics consent choice governs
   PostHog as well as GA4. Until a visitor clicks "Allow analytics", and after
   they decline, PostHog runs exactly as today: cookieless, no person profile,
   no replay, no flags, no surveys. After they allow it, PostHog keeps a
   persistent anonymous id and, once the visitor is signed in, identifies them
   with the tenant's **analytics id**, an HMAC of the tenant id that the
   control plane computes and the browser never derives.
2. **Server-side outcomes through a Core outbox.** The control plane appends
   `growth.*` events to a dedicated Core tenant: `growth.signup` at each signup
   path, and milestone events (`first_event`, `first_query`, `paid`,
   `trial_expired`) found by a scheduled sweep over tenant metadata. Each is
   written at most once per tenant by Core's optimistic concurrency. A
   forwarder in the control plane relays the stream to PostHog's batch capture
   API under the analytics id, with a cursor kept in Core. Core stays the
   authority; PostHog is a derived view that can be replayed.
3. **Attribution on every event.** The allowlisted campaign fields and the
   AI-referral source travel with the browser's events and with the signup
   request, so `growth.signup` and therefore every later outcome carry the
   channel.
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
no visit can be joined to a later signup. Thirteen `trackProductEvent` call
sites exist (`signup/page.tsx:85,95,120`, the onboarding wizard
`dashboard/demo/onboarding/page.tsx:214,388,534,620`, the changelog form, the
tracked CTA and the create-event dialog); `posthog-analytics.tsx` sends
`$pageview` per route.

Outcomes happen in the control plane, which has no analytics client:

| Outcome | Site |
|---|---|
| Self-serve signup | `apps/control-plane/onboard.go:72` `OnboardHandler`, tenant id `onboard-<slug(email)>` at `:80` |
| Email signup | `auth.go:845` `RegisterHandler` → `auth_email_service.go:82` returns `(tenantID, isNewUser)` |
| OAuth signup | `oauth.go:254` callback → `auth.go:619` `completeOAuthSignIn` → `oauth_workspace.go:32` returns `(tenantID, isNew)` |
| Events ingested | `delegation.go:414` `proxyIngest`; usage mirrored as `events_used` in tenant metadata (`internal/domain/entities/subscription.go:105`) |
| Queries run | `query_meter.go:23` `recordQueryUsage`, mirrored as `queries_used` (`subscription.go:106`) |
| Paid | Stripe `stripe_subscription.go:82` and Lemon Squeezy `webhook_lemonsqueezy.go:93`; both land in tenant metadata read by `tenantHasActivePaidSubscription` (`internal/application/usecases/expire_trials.go`) |
| Trial expired | `expire_trials.go:129` suspends, `:138` writes `billing.trial.expired` |

UTM fields are parsed by `acquisitionAttributionForUrl`
(`apps/web/src/lib/acquisition-attribution.ts:35`, allowlisted sources, media
and campaign pattern) and sent only to GA4 (`google-analytics.tsx:69`). The AI
referral is held in sessionStorage by `geo-referral-tracker.tsx:29-31` and
reaches the control plane only as the onboard body's `discovery_source`.

The consent choice already exists for GA4: `apps/web/src/lib/analytics-consent.ts`
stores `granted | denied` under `allsource.analytics-consent.v1` and dispatches
`allsource:analytics-consent`; `analytics-consent-banner.tsx` asks for it.

## Design

### Terms

- **Analytics id (aid).** `t_` followed by the first 26 characters of the
  lowercase base32 of `HMAC-SHA256(GROWTH_ID_SECRET, tenant_id)`. Computed only
  in the control plane. It is the PostHog `distinct_id` for a tenant's server
  events and the id the browser identifies with. The unit is the workspace: two
  people in one tenant are one PostHog person.
- **Growth tenant.** The Core tenant the outbox stream lives in,
  `GROWTH_TENANT_ID`, default `growth`. Never a customer tenant, for the same
  reason the GEO stream has its own (`geo_selfreport.go:80-90`).
- **Milestone.** One of `first_event`, `first_query`, `paid`, `trial_expired`.
- **Attribution.** The object
  `{campaign_source, campaign_medium, campaign_name, campaign_content, discovery_source}`,
  every field optional, every value from a closed allowlist.

### 1. Browser: one consent, two modes

`analytics-consent.ts` stays the single store. The banner copy names PostHog
alongside Google Analytics.

`initProductAnalytics` initialises posthog-js once with
`cookieless_mode: "on_reject"` and `opt_out_capturing_by_default: true`, so a
visitor with no choice or a declined choice is captured cookielessly (the
server-side hash mode project 405546 already has), and
`person_profiles: "identified_only"`. On the consent event:

| Consent | Calls | Effect |
|---|---|---|
| `null` (pending) | none | cookieless capture, no storage, no flags, no surveys, no replay |
| `denied` | `opt_out_capturing()` | same as pending |
| `granted` | `opt_in_capturing()`, `startSessionRecording()` on replay routes, `reloadFeatureFlags()` | persistent anonymous id; flags, surveys, replay enabled |

**Assumption, sand:** `on_reject` with opt-out by default captures pending
visitors cookielessly rather than dropping their events, and opt-in switches
persistence on in the same page load. The Plan's first test settles it against
the pinned posthog-js version; if opt-in needs a reload, the consent handler
performs one soft navigation to the same path.

`before_send` keeps its current scrubbing (origin+path URLs, type-only
exceptions, the `bet`/`tracking_schema`/`traffic_role`/`analytics_test`
properties) for both modes and adds the attribution fields.

**Identify.** The control plane gains an authenticated
`GET /api/v1/growth/analytics-id`, which returns `{analytics_id}` for the
caller's tenant, so `GROWTH_ID_SECRET` lives in one service. The web session
route (`apps/web/src/app/api/auth/session/route.ts:56-57`, which today fetches
`/api/auth/me` and `/api/tenant`) fetches it alongside and returns it; the
dashboard layout's `fetchSession` (`apps/web/src/app/dashboard/layout.tsx:26`)
passes it to `identifyAnalytics(aid, {plan_tier})`, which calls
`posthog.identify` only when consent is `granted`. A failed fetch leaves the
visitor anonymous. Logout calls `posthog.reset()`. The raw tenant id,
email and name never reach posthog-js.

**Attribution in the browser.** On the landing page view,
`acquisitionAttributionForUrl` and the GEO tracker's referral source are read
into `allsource.attribution.v1` in sessionStorage (enum values only, no
identifier; tab-scoped like the GEO tracker's keys). `before_send` adds them to
every event. With consent, the first values are also set once on the person
(`$set_once`).

### 2. Signup carries attribution

The three signup requests gain an optional `attribution` object:

- `POST /api/v1/onboard/start` body;
- the email register body that `apps/web/src/app/api/v1/auth/[...path]/route.ts`
  forwards to `RegisterHandler`;
- the OAuth authorize request, as query parameters that the control plane
  validates and stores in a short-lived httpOnly `oauth_attribution` cookie,
  beside the `redirect_to` and `invite_token` cookies it already sets
  (`oauth.go:209-218`), and reads back in the callback.

The control plane validates every field against the allowlists in a new
`growth_attribution.go`, which mirrors `acquisition-attribution.ts` and the GEO
discovery-source list (`docs/contracts/geo-events/discovery-sources.json`).
A value outside the allowlist is dropped, never an error.

### 3. Outbox writes

After a signup path has created the tenant (onboard after the API key and
sample events, `onboard.go:130`; email and OAuth after the workspace call
returns `isNew == true`), the control plane appends, fire-and-log in the style
of `onboard.go:140-150`:

```json
{
  "tenant_id": "growth",
  "event_type": "growth.signup",
  "entity_id": "growth-signup:<aid>",
  "expected_version": 0,
  "payload": {
    "aid": "<aid>",
    "method": "onboard | email | oauth_github | oauth_google",
    "plan_tier": "trial",
    "attribution": { "...validated fields..." },
    "occurred_at": "<RFC3339 UTC>",
    "traffic_role": "production | test"
  }
}
```

`expected_version: 0` makes a retried or duplicated signup a 409, which the
writer treats as already written.

**Milestone sweep.** A new `TrackGrowthMilestonesUseCase` runs on the existing
`OperationScheduler` (`internal/application/usecases/scheduler.go`) every 10
minutes. For each tenant from `tenantRepo.FindAll` it evaluates, from metadata
only:

| Milestone | True when |
|---|---|
| `first_event` | `events_used` exceeds the sample events seeded at signup: `len(buildSampleEvents)` for onboard tenants (`onboard.go:131`), 0 for email and OAuth workspaces, which seed none |
| `first_query` | `queries_used > 0` |
| `paid` | `tenantHasActivePaidSubscription(metadata)` |
| `trial_expired` | tenant suspended and its trial window elapsed (`trialExpiresAt`) |

For each true milestone it appends `growth.milestone.<name>` on entity
`growth-<name>:<aid>` with `expected_version: 0`; a 409 means already recorded.
The sweep makes no call on the ingest or query path. Tenants that existed before
the first run get their milestones with `backfilled: true` and `occurred_at` set
to the run time; insights exclude `backfilled = true` from time-based funnels.
**Assumption, sand:** sample events count toward `events_used`; the Plan reads
Core's usage increment for the onboard path to confirm the baseline.

### 4. Forwarder

`growthForwarder` runs as a goroutine owned by the control plane's lifecycle,
modelled on `heartbeatEmitter.run` (`heartbeat.go:219`), every 60 seconds:

1. Read the cursor: `GET /api/v1/entities/growth-forwarder/state` in the growth
   tenant, `{last_timestamp, last_event_id}`.
2. Query `growth.` events in the growth tenant since `last_timestamp`, ascending,
   limit 100, skipping ids up to and including `last_event_id` at that timestamp.
3. Map each to a PostHog event: `event` = `signup` or the milestone name,
   `distinct_id` = `payload.aid`, `uuid` = the Core event id, `timestamp` =
   `payload.occurred_at`, properties = `bet`, `tracking_schema`,
   `traffic_role`, `analytics_test`, `source: "server"`, `method`, `plan_tier`,
   the attribution fields, `backfilled`, and `$set_once` of the attribution
   fields on `signup`.
4. `POST https://eu.i.posthog.com/batch/` with `api_key` = `POSTHOG_PROJECT_TOKEN`,
   10 second timeout.
5. On 2xx, append `growth.forwarder.cursor` on entity `growth-forwarder`. On any
   failure, log, leave the cursor, and retry on the next tick. PostHog
   deduplicates on `uuid`, so a resend after a crash between steps 4 and 5 is
   harmless.

Unset `POSTHOG_PROJECT_TOKEN` or `GROWTH_ID_SECRET` disables the forwarder and the
outbox writes with one startup log line, as `resend.NewFromEnv` does
(`internal/infrastructure/clients/emailprovider/resend/resend.go:63`).
`traffic_role` is `test` when the control plane's environment is not production
or the tenant id is listed in `GROWTH_TEST_TENANTS`.

### 5. Experiments

`apps/web/src/lib/growth-flags.ts` declares the closed set of flag keys and their
variants. `useGrowthFlag(key)` returns the PostHog variant only when consent is
`granted` and flags have loaded, and `"control"` otherwise. The first flag is
`homepage-hero-cta` (`control`, `docs-first`), wired into the homepage hero.
Each experiment is created in PostHog with `growth.milestone.first_event`
(PostHog event `first_event`) as its primary metric. The identify merge in
§1 joins the anonymous exposure to the server outcome.

### 6. Survey and replay

posthog-js runs with `disable_surveys: true`. An `OnboardingSurvey` component
fetches `getActiveMatchingSurveys` when consent is `granted`, renders only
`single_choice`, `multiple_choice` and `rating` questions, ignores any other
question type, and captures `survey sent` with the chosen option values.
Free text never reaches PostHog.

Session replay runs only with consent and only on `/onboarding` and
`/dashboard/demo/onboarding`, with `maskAllInputs: true`, `maskTextSelector:
"[data-ph-mask]"` and `blockSelector: ".ph-no-capture"`. Every element that shows
an API key, a tenant id, a curl command or an email address carries
`ph-no-capture`. Network and console capture stay off.

### 7. Content Security Policy

`apps/web/next.config.mjs:25,30` already allow `eu.i.posthog.com` and
`eu-assets.i.posthog.com`. The replay recorder and survey scripts load from
`eu-assets`; the Plan confirms no further host appears in the browser's
blocked-request list on production.

### 8. Rollout

1. Fly secrets on `allsource-control-plane`: `GROWTH_ID_SECRET` (32 random bytes,
   generated into `fly secrets import` from stdin) and `POSTHOG_PROJECT_TOKEN`
   (the public token from `apps/web/fly.toml`).
2. Deploy the control plane, then the web app.
3. Create in PostHog: the `homepage-hero-cta` experiment, the onboarding survey
   (choice questions only), and an activation funnel
   `$pageview → signup → first_event → first_query → paid` filtered to
   `bet=allsource`, `traffic_role=production`, `analytics_test=false`,
   `backfilled != true`.

## Alternatives

- **Direct capture from each outcome site.** Simplest, but a PostHog outage or
  a restart between outcome and capture loses the event, and there is no way to
  backfill or replay into a new project.
- **Derive everything from existing streams on a schedule.** No new writes, but
  signup method and attribution exist only in the request, and the first-event
  and first-query moments are recorded nowhere else.
- **First-event detection on the ingest path.** Exact timestamps, but a Core
  read or a per-tenant cache on the hottest path in the product. The sweep's
  10-minute resolution is enough for a funnel.
- **Identity for every visitor without consent.** Rejected by the owner; it
  breaks the contract the privacy page states and the banner exists to honour.
- **Raw tenant id as distinct_id.** Tenant ids embed an email slug
  (`onboard.go:80`), which would put personal data in PostHog.
- **PostHog's built-in survey popover.** It would render whatever question
  types are configured in PostHog, including open text; our component enforces
  choice-only in code.

## Security and privacy

- **Leaves the machine for PostHog EU:** pageviews, web vitals, product events,
  the attribution enums, plan tier, signup method, milestone names and times,
  all keyed by the aid or by a cookieless hash. With consent only: a persistent
  anonymous id, flag exposures, choice-only survey answers, and masked replay of
  the two onboarding routes.
- **Never sent:** tenant id, email, name, API keys, event payloads, query
  strings, free text.
- **Stored in Core:** the growth tenant's `growth.*` events and the forwarder
  cursor; no email or tenant name in any payload. The aid is not reversible
  without `GROWTH_ID_SECRET`.
- **Secrets:** `GROWTH_ID_SECRET` is server-only. `POSTHOG_PROJECT_TOKEN` is the
  write-only public token already compiled into the web bundle.
- **Erasure:** an erasure request deletes the PostHog person for the tenant's aid
  (the control plane can compute it) and is handled with the existing
  procedure for the GEO and changelog streams.
- **Privacy page:** section 8 names PostHog, the two modes and replay; section
  2.4 states that consented sessions on onboarding may be recorded with inputs
  masked.

## Consequences

- A funnel from first visit to payment, split by channel and AI-referral
  source, can be read for every consented visitor and every tenant.
- Experiments are measured on activation instead of clicks; their sample is
  consented visitors only, so they need more traffic to reach significance.
- Non-consented visitors still count in pageview totals but cannot appear in
  experiments, retention or replay.
- The growth stream can be replayed into a new PostHog project, or another tool,
  by resetting the cursor.
- Milestone times have 10-minute resolution, and milestones for tenants that
  predate the sweep carry `backfilled: true`.
- A new outcome is a new milestone row or a new outbox write plus a forwarder
  mapping; it never needs a PostHog SDK in Go.

## Semantic ISA

### Side-effect inventory

| Capability | System | Reversible? | Affected if it misfires |
|---|---|---|---|
| Append `growth.signup` | Core, growth tenant | append-only; superseded, not deleted | owner's funnel numbers |
| Append `growth.milestone.*` | Core, growth tenant | append-only | owner's funnel numbers |
| Append `growth.forwarder.cursor` | Core, growth tenant | yes, a new cursor supersedes | duplicate or skipped forwarding |
| POST `/batch/` | PostHog EU | events deletable per person in PostHog | owner's analytics; visitor privacy if a forbidden field leaks |
| Browser capture, identify, flags, survey answers | PostHog EU | per-person delete | visitor privacy |
| Session recording upload | PostHog EU | per-recording delete | visitor privacy if a secret is unmasked |
| sessionStorage `allsource.attribution.v1` | visitor browser | tab close | none |
| `GET /api/v1/growth/analytics-id` | control plane response | yes (code) | the signed-in user only |
| `oauth_attribution` cookie | visitor browser, control-plane domain | expires in 600 s | none |
| Fly secrets set, deploys | Fly | yes | production availability |

### Instructions

| Instruction | Core | Governance property | Sink? |
|---|---|---|---|
| `LOAD(tenant_metadata)` | Memory | deterministic read | no |
| `LOAD(growth_events_since_cursor)` | Memory | deterministic read | no |
| `VERIFY(attribution_allowlisted)` | Normative | closed enums | no |
| `VERIFY(consent_granted)` | Normative | reads the stored choice | no |
| `VERIFY(growth_event_shape)` | Normative | closed payload schema, no tenant id/email/name | no |
| `TOOL_CALL(core.append_growth)` | Execution | `expected_version: 0` at most once | **yes** |
| `TOOL_CALL(posthog.batch)` | Execution | uuid-deduplicated | **yes** |
| `TOOL_CALL(posthog.identify)` | Execution | consent-gated | **yes** |
| `TOOL_CALL(posthog.record_session)` | Execution | consent- and route-gated, masked | **yes** |

Bindings, closed schemas:

```json
{
  "instruction": "TOOL_CALL(core.append_growth)",
  "input_schema": {
    "type": "object", "additionalProperties": false,
    "required": ["event_type", "entity_id", "expected_version", "payload"],
    "properties": {
      "event_type": { "enum": ["growth.signup", "growth.milestone.first_event", "growth.milestone.first_query", "growth.milestone.paid", "growth.milestone.trial_expired", "growth.forwarder.cursor"] },
      "entity_id": { "type": "string", "pattern": "^growth-(signup|first_event|first_query|paid|trial_expired):t_[a-z2-7]{26}$|^growth-forwarder$" },
      "expected_version": { "type": "integer" },
      "payload": {
        "type": "object", "additionalProperties": false,
        "properties": {
          "aid": { "type": "string", "pattern": "^t_[a-z2-7]{26}$" },
          "method": { "enum": ["onboard", "email", "oauth_github", "oauth_google"] },
          "plan_tier": { "type": "string", "pattern": "^[a-z_]{1,32}$" },
          "attribution": { "$ref": "#/attribution" },
          "occurred_at": { "type": "string", "format": "date-time" },
          "traffic_role": { "enum": ["production", "test"] },
          "backfilled": { "type": "boolean" },
          "last_timestamp": { "type": "string", "format": "date-time" },
          "last_event_id": { "type": "string" }
        }
      }
    }
  },
  "output_schema": { "enum": ["written", "already_written", "failed"] }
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
      "batch": { "type": "array", "maxItems": 100, "items": {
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
            "campaign_source": {}, "campaign_medium": {}, "campaign_name": {}, "campaign_content": {}, "discovery_source": {},
            "$set_once": { "type": "object" }
          } }
        } } }
    }
  },
  "output_schema": { "enum": ["accepted", "retry"] }
}
```

`posthog.identify` takes `{distinct_id: aid, plan_tier}`; `posthog.record_session`
takes the route, which must be one of the two onboarding paths.

### Taint

- **Sources:** signup request bodies, OAuth query parameters and the
  `oauth_attribution` cookie read back in the callback (attribution, discovery
  source), the landing URL and referrer in the browser, tenant
  metadata (written partly from billing webhooks), Core query results read by
  the forwarder, the DOM recorded by replay.
- **Sinks:** `core.append_growth`, `posthog.batch`, `posthog.identify`,
  `posthog.record_session`, and browser `capture`.

### VERIFY before every sink

| Sink | Cleared by | Check |
|---|---|---|
| `core.append_growth` | `VERIFY(attribution_allowlisted)` + `VERIFY(growth_event_shape)` | every attribution value is in its allowlist or dropped; payload keys are exactly the schema's; `aid` matches `^t_[a-z2-7]{26}$`; no key named or valued as the tenant id, an email (`@`) or the tenant name |
| `posthog.batch` | `VERIFY(growth_event_shape)` re-run on each mapped event | the forwarder rebuilds properties from the allowlist, never copies the payload map; an event that fails is skipped and logged, the cursor advances past it |
| `posthog.identify` | `VERIFY(consent_granted)` | `readAnalyticsConsent() === "granted"` at call time, and the id matches the aid pattern |
| `posthog.record_session` | `VERIFY(consent_granted)` + route check | consent granted and `pathname` is one of the two onboarding routes; masking config is a constant, not a parameter |
| browser `capture` | `before_send` | URL scrubbing and property allowlist run on every event in both modes |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| attribution value outside allowlist | none beyond a debug counter (the value may be junk input) | field dropped; signup proceeds |
| growth event fails shape check before append | log line with event type and failing key name, no value | event not written; signup proceeds |
| mapped event fails shape check in forwarder | log line with Core event id and failing key | event skipped, cursor advances, PostHog never receives it |
| Core append returns 409 | none | treated as already written |
| PostHog 4xx/5xx or timeout | log line with status | cursor unchanged; retried next tick |
| identify or replay attempted without consent | none | call not made |
| missing `GROWTH_ID_SECRET` or `POSTHOG_PROJECT_TOKEN` | one startup log line | outbox and forwarder disabled; product unaffected |
