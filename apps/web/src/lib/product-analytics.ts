"use client";

import {
  ANALYTICS_CONSENT_EVENT,
  type AnalyticsConsent,
  readAnalyticsConsent,
} from "@/lib/analytics-consent";
import { eventAttribution } from "@/lib/browser-attribution";
import { REPLAY_RECORDING_CONFIG, syncSessionReplay } from "@/lib/session-replay";

type PostHogClient = typeof import("posthog-js").posthog;

type AnalyticsValue = boolean | number | string | null | undefined;
type AnalyticsProperties = Record<string, AnalyticsValue>;

interface AnalyticsState {
  client: PostHogClient | null;
  exceptionTrackingInstalled: boolean;
  initialization: Promise<PostHogClient | null> | null;
  initialized: boolean;
  testTraffic?: boolean;
  /** When this page load last confirmed the identified workspace id. */
  workspaceVerdict?: { aid: string; at: number } | null;
  heldEvents?: HeldEvent[];
  verifying?: Promise<void> | null;
  verdictExpiry?: ReturnType<typeof setTimeout> | null;
}

interface HeldEvent {
  event: string;
  properties: Record<string, unknown>;
  timestamp?: Date;
}

declare global {
  interface Window {
    __allsourceAnalytics?: AnalyticsState;
  }
}

const BET = "allsource";
const TRACKING_SCHEMA = 1;
const PRODUCTION_HOSTS = new Set(["all-source.xyz", "www.all-source.xyz"]);
const TEST_TRAFFIC_KEY = "allsource-analytics-test";

export function isAnalyticsTest(hostname: string, search: string, previousTest = false): boolean {
  return (
    previousTest ||
    !PRODUCTION_HOSTS.has(hostname) ||
    new URLSearchParams(search)
      .getAll("analytics_test")
      .some((value) => value === "1" || value === "true")
  );
}

function analyticsState(): AnalyticsState | null {
  if (typeof window === "undefined") return null;
  window.__allsourceAnalytics ??= {
    client: null,
    exceptionTrackingInstalled: false,
    initialization: null,
    initialized: false,
  };
  return window.__allsourceAnalytics;
}

function installExceptionTracking(key: string, apiHost: string): void {
  const state = analyticsState();
  if (!state || state.exceptionTrackingInstalled) return;

  const capture = (mechanism: string) => {
    void fetch(`${apiHost.replace(/\/$/, "")}/i/v0/e/`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      credentials: "omit",
      referrerPolicy: "no-referrer",
      keepalive: true,
      body: JSON.stringify({
        api_key: key,
        event: "$exception",
        properties: {
          distinct_id: `exception:${BET}:${crypto.randomUUID()}`,
          ...commonProperties(),
          $exception_type: "ClientError",
          $exception_mechanism: mechanism,
          $geoip_disable: true,
          $process_person_profile: false,
          exception_contract: "type-only",
        },
      }),
    }).catch(() => {});
  };

  window.addEventListener("error", () => capture("window.error"));
  window.addEventListener("unhandledrejection", () => capture("window.unhandledrejection"));
  state.exceptionTrackingInstalled = true;
}

export function cleanAnalyticsUrl(value: unknown, fallbackOrigin?: string): string | undefined {
  if (typeof value !== "string" || value.length === 0) return undefined;
  try {
    const url = new URL(value, fallbackOrigin);
    return `${url.origin}${url.pathname}`;
  } catch {
    return undefined;
  }
}

function scrubValue(value: unknown, depth: number): unknown {
  if (typeof value === "string") {
    if (!/^https?:\/\//i.test(value)) return value;
    try {
      const url = new URL(value);
      return `${url.origin}${url.pathname}`;
    } catch {
      return value;
    }
  }
  if (depth <= 0 || value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map((item) => scrubValue(item, depth - 1));
  const record = value as Record<string, unknown>;
  for (const key of Object.keys(record)) record[key] = scrubValue(record[key], depth - 1);
  return record;
}

interface ScrubbableEvent {
  properties?: Record<string, unknown> | null;
  $set?: Record<string, unknown> | null;
  $set_once?: Record<string, unknown> | null;
}

/**
 * Reduces every absolute http(s) URL string in an event's properties and person
 * properties to origin + path. Persistent visitors make posthog-js send
 * `$initial_current_url`, `$session_entry_url` and `$set_once` URLs that would
 * otherwise carry tokens from query strings.
 */
export function scrubUrls<T extends ScrubbableEvent>(event: T): T {
  for (const key of ["properties", "$set", "$set_once"] as const) {
    const value = event[key];
    if (value && typeof value === "object") scrubValue(value, SCRUB_DEPTH);
  }
  return event;
}

// Deeper than any shape posthog-js persists; the walk is bounded only so a
// pathological value cannot exhaust the stack.
const SCRUB_DEPTH = 32;

/**
 * posthog-js sends persisted properties with every /flags request, outside
 * before_send, and which keys it persists varies by version, so every key in
 * the store is walked and its URLs reduced in place.
 */
function scrubPersistedUrls(posthog: PostHogClient | null | undefined): void {
  const persistence = posthog?.persistence;
  if (!persistence) return;
  const changes: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(persistence.props)) {
    if (value === null || (typeof value !== "object" && typeof value !== "string")) continue;
    let before: string;
    try {
      before = JSON.stringify(value);
    } catch {
      continue;
    }
    const scrubbed = scrubValue(JSON.parse(before), SCRUB_DEPTH);
    if (JSON.stringify(scrubbed) !== before) changes[key] = scrubbed;
  }
  if (Object.keys(changes).length > 0) persistence.register(changes);
}

/** Moves posthog-js to the mode the stored analytics choice allows. */
export function applyAnalyticsConsent(
  posthog: PostHogClient,
  consent: AnalyticsConsent | null
): void {
  // A captured $set makes posthog-js reload flags on its own, so /flags stays
  // switched off entirely until the visitor allows analytics.
  // A workspace id this page load has not confirmed must not reach /flags either.
  const unconfirmed = consent === "granted" && unconfirmedWorkspace(posthog) !== null;
  posthog.set_config({ advanced_disable_feature_flags: consent !== "granted" || unconfirmed });
  if (consent === "granted") {
    if (posthog.get_explicit_consent_status() !== "granted") posthog.opt_in_capturing();
    scrubPersistedUrls(posthog);
    if (unconfirmed) void verifyWorkspace();
    else posthog.reloadFeatureFlags();
  } else if (consent === "denied") {
    if (posthog.get_explicit_consent_status() !== "denied") posthog.opt_out_capturing();
    dropHeldEvents();
  } else {
    if (posthog.get_explicit_consent_status() !== "pending") posthog.clear_opt_in_out_capturing();
    dropHeldEvents();
  }
}

let consentListener: ((event: Event) => void) | null = null;

function listenForConsent(posthog: PostHogClient): void {
  if (consentListener) window.removeEventListener(ANALYTICS_CONSENT_EVENT, consentListener);
  consentListener = (event: Event) => {
    const consent = (event as CustomEvent<AnalyticsConsent | null>).detail;
    applyAnalyticsConsent(posthog, consent);
    syncSessionReplay(posthog, window.location.pathname, consent);
  };
  window.addEventListener(ANALYTICS_CONSENT_EVENT, consentListener);
}

function commonProperties(): AnalyticsProperties {
  const state = analyticsState();
  let previousTest = state?.testTraffic ?? false;
  try {
    previousTest ||= window.sessionStorage.getItem(TEST_TRAFFIC_KEY) === "1";
  } catch {
    // Blocked storage must not break page rendering or lose same-document QA state.
  }
  const testTraffic = isAnalyticsTest(
    window.location.hostname,
    window.location.search,
    previousTest
  );
  if (state) state.testTraffic = testTraffic;
  if (testTraffic) {
    try {
      // Store only a QA flag, never an identifier. Keep it across query-free CTA navigation.
      window.sessionStorage.setItem(TEST_TRAFFIC_KEY, "1");
    } catch {
      // The in-memory flag still protects client-side navigation.
    }
  }
  return {
    analytics_test: testTraffic,
    bet: BET,
    page_path: window.location.pathname,
    surface: window.location.pathname.startsWith("/dashboard") ? "dashboard" : "marketing",
    tracking_schema: TRACKING_SCHEMA,
    traffic_role: testTraffic ? "test" : "production",
  };
}

/** Whether this browser's traffic is QA or non-production, as every event reports it. */
export function analyticsTestTraffic(): boolean {
  return commonProperties().analytics_test === true;
}

export function initProductAnalytics(): Promise<PostHogClient | null> {
  const state = analyticsState();
  const key = process.env.NEXT_PUBLIC_POSTHOG_KEY?.trim();
  if (!state || !key || process.env.NODE_ENV !== "production") return Promise.resolve(null);
  if (state.initialized) return Promise.resolve(state.client);
  if (state.initialization) return state.initialization;

  state.initialization = import("posthog-js").then(({ posthog }) => {
    const apiHost = process.env.NEXT_PUBLIC_POSTHOG_HOST ?? "https://eu.i.posthog.com";
    posthog.init(key, {
      api_host: apiHost,
      autocapture: false,
      capture_exceptions: false,
      advanced_disable_feature_flags: true,
      advanced_disable_feature_flags_on_first_load: true,
      before_send: (event) => {
        if (!event?.properties) return event;
        if (holdForWorkspaceVerdict(event)) return null;
        Object.assign(event.properties, commonProperties(), eventAttribution());

        if (event.event === "$exception") {
          for (const property of Object.keys(event.properties)) {
            if (property.startsWith("$exception_")) delete event.properties[property];
          }
          event.properties.$exception_type = "ClientError";
          event.properties.exception_contract = "type-only";
        }

        for (const property of ["$current_url", "$referrer"]) {
          const value = cleanAnalyticsUrl(event.properties[property], window.location.origin);
          if (value) event.properties[property] = value;
          else delete event.properties[property];
        }
        scrubPersistedUrls(analyticsState()?.client);
        return scrubUrls(event);
      },
      capture_pageleave: true,
      capture_pageview: false,
      capture_performance: {
        web_vitals: true,
        web_vitals_allowed_metrics: ["LCP", "CLS", "FCP", "INP"],
        web_vitals_attribution: false,
      },
      cookieless_mode: "on_reject",
      defaults: "2026-05-30",
      disable_session_recording: true,
      disable_surveys_automatic_display: true,
      mask_personal_data_properties: true,
      // Channels that send the distinct id outside before_send stay off; the
      // background flag refresh would call /flags after a verdict lapsed.
      disable_conversations: true,
      remote_config_refresh_interval_ms: 0,
      logs: { captureConsoleLogs: false },
      opt_out_capturing_by_default: true,
      person_profiles: "identified_only",
      ...REPLAY_RECORDING_CONFIG,
    });
    state.client = posthog;
    state.initialized = true;
    applyAnalyticsConsent(posthog, readAnalyticsConsent());
    listenForConsent(posthog);
    installExceptionTracking(key, apiHost);
    return posthog;
  });

  return state.initialization;
}

const ANALYTICS_ID = /^t_[a-z2-7]{26}$/;

/**
 * Joins a consented visitor to their workspace's analytics id. The raw tenant
 * id, email and name never reach posthog-js.
 */
export async function identifyAnalytics(
  analyticsId: string,
  properties: { plan_tier?: string }
): Promise<void> {
  if (readAnalyticsConsent() !== "granted" || !ANALYTICS_ID.test(analyticsId)) return;
  const posthog = await initProductAnalytics();
  if (!posthog || readAnalyticsConsent() !== "granted") return;
  if (posthog.get_property("$user_state") === "identified") {
    if (posthog.get_distinct_id() === analyticsId) return;
    // reset() also clears posthog-js consent, so opt back in before identifying.
    posthog.reset();
    applyAnalyticsConsent(posthog, "granted");
  }
  // The caller read this id from the live session just now.
  const state = analyticsState();
  if (state) state.workspaceVerdict = { aid: analyticsId, at: Date.now() };
  posthog.identify(analyticsId, properties, eventAttribution());
  // identify stores person properties and schedules a flag reload a few
  // milliseconds later; scrub synchronously so that reload sends clean URLs.
  scrubPersistedUrls(posthog);
}

// A browser identified as a workspace sends under that workspace's id only
// while this page load holds a fresh confirmation, from a live session, that
// the id is still the session's. Anything else (an erased workspace, an ended
// session, another workspace, an unreadable session) forgets the identity, so
// no browser recreates a PostHog person the owner deleted.
export const WORKSPACE_VERDICT_TTL_MS = 10 * 60_000;
const HELD_EVENT_LIMIT = 50;

/** The workspace id this browser is identified as, when not confirmed for this page load. */
function unconfirmedWorkspace(posthog: PostHogClient | null | undefined): string | null {
  if (!posthog || posthog.get_property("$user_state") !== "identified") return null;
  const aid = posthog.get_distinct_id();
  if (!ANALYTICS_ID.test(aid)) return null;
  const verdict = analyticsState()?.workspaceVerdict;
  if (verdict && verdict.aid === aid && Date.now() - verdict.at < WORKSPACE_VERDICT_TTL_MS) {
    return null;
  }
  return aid;
}

function holdForWorkspaceVerdict(event: {
  event: string;
  properties: Record<string, unknown>;
  timestamp?: Date;
}): boolean {
  const state = analyticsState();
  if (!state || !unconfirmedWorkspace(state.client)) return false;
  // Replay snapshots are large and replay restarts on its own; drop them.
  if (event.event !== "$snapshot") {
    state.heldEvents ??= [];
    if (state.heldEvents.length < HELD_EVENT_LIMIT) {
      state.heldEvents.push({
        event: event.event,
        properties: { ...event.properties },
        timestamp: event.timestamp,
      });
    }
  }
  void verifyWorkspace();
  return true;
}

function confirmWorkspace(posthog: PostHogClient, aid: string): void {
  const state = analyticsState();
  if (!state) return;
  state.workspaceVerdict = { aid, at: Date.now() };
  posthog.set_config({ advanced_disable_feature_flags: false });
  posthog.reloadFeatureFlags();
  if (state.verdictExpiry) clearTimeout(state.verdictExpiry);
  // Flags go back off the moment the verdict lapses; the next event re-verifies.
  state.verdictExpiry = setTimeout(() => {
    state.verdictExpiry = null;
    if (unconfirmedWorkspace(posthog)) posthog.set_config({ advanced_disable_feature_flags: true });
  }, WORKSPACE_VERDICT_TTL_MS);
  const held = state.heldEvents ?? [];
  state.heldEvents = [];
  for (const event of held)
    posthog.capture(event.event, event.properties, { timestamp: event.timestamp });
}

/**
 * Confirms or forgets the workspace this browser is identified as, against
 * the live session. A no-op for an anonymous visitor and for a confirmation
 * still fresh in this page load.
 */
export function verifyWorkspace(): Promise<void> {
  const state = analyticsState();
  if (!state) return Promise.resolve();
  state.verifying ??= (async () => {
    try {
      if (readAnalyticsConsent() !== "granted") return;
      const posthog = await initProductAnalytics();
      const aid = unconfirmedWorkspace(posthog);
      if (!posthog || !aid) return;
      let confirmed = false;
      try {
        const response = await fetch("/api/auth/session", { cache: "no-store" });
        if (response.ok) {
          const body = (await response.json()) as { data?: { analytics_id?: unknown } };
          confirmed = body.data?.analytics_id === aid;
        }
      } catch {
        // An unreadable session is not a confirmation.
      }
      // Consent or identity may have changed during the fetch; a verdict about
      // a state the page has left releases nothing.
      if (readAnalyticsConsent() !== "granted" || unconfirmedWorkspace(posthog) !== aid) {
        state.heldEvents = [];
        return;
      }
      if (confirmed) confirmWorkspace(posthog, aid);
      else resetAnalytics();
    } finally {
      state.verifying = null;
    }
  })();
  return state.verifying;
}

/** True when this browser is identified as a workspace analytics id. */
export async function isIdentifiedAsWorkspace(): Promise<boolean> {
  if (readAnalyticsConsent() !== "granted") return false;
  const posthog = await initProductAnalytics();
  return (
    !!posthog &&
    posthog.get_property("$user_state") === "identified" &&
    ANALYTICS_ID.test(posthog.get_distinct_id())
  );
}

/** Held events carry the workspace id; without consent none may be released. */
function dropHeldEvents(): void {
  const state = analyticsState();
  if (state) state.heldEvents = [];
}

interface QueueHolder {
  _retryQueue?: { _queue?: unknown[] };
  _requestQueue?: { _queue?: unknown[] };
}

/**
 * posthog-js retries failed and batched requests later, still carrying the
 * distinct id they were made with; after a reset none of them may go out.
 * These queues are private to posthog-js, so their absence is tolerated.
 */
function dropQueuedRequests(posthog: PostHogClient): void {
  const holder = posthog as unknown as QueueHolder;
  if (Array.isArray(holder._retryQueue?._queue)) holder._retryQueue._queue = [];
  if (Array.isArray(holder._requestQueue?._queue)) holder._requestQueue._queue = [];
}

/** Forgets the identified workspace, keeping the visitor's consent choice. */
export function resetAnalytics(): void {
  const state = analyticsState();
  const posthog = state?.client;
  if (!state || !posthog) return;
  state.heldEvents = [];
  state.workspaceVerdict = null;
  if (state.verdictExpiry) clearTimeout(state.verdictExpiry);
  state.verdictExpiry = null;
  dropQueuedRequests(posthog);
  posthog.reset();
  applyAnalyticsConsent(posthog, readAnalyticsConsent());
}

export function trackProductEvent(event: string, properties: AnalyticsProperties = {}): void {
  if (typeof window === "undefined") return;
  void initProductAnalytics().then((posthog) => {
    posthog?.capture(event, { ...properties, ...commonProperties() });
  });
}
