import { acquisitionAttributionForUrl } from "@/lib/acquisition-attribution";
import type { AnalyticsConsent } from "@/lib/analytics-consent";
import { classifyArrival } from "@/lib/geo-referrers";
import { type GrowthAttribution, validateAttribution } from "@/lib/growth-attribution";

/** Tab-scoped like the GEO tracker's keys; holds contract enums only, never an identifier. */
const STORAGE_KEY = "allsource.attribution.v1";

function readRaw(): unknown {
  try {
    const value = window.sessionStorage.getItem(STORAGE_KEY);
    return value === null ? null : JSON.parse(value);
  } catch {
    return null;
  }
}

function write(attribution: GrowthAttribution): void {
  try {
    window.sessionStorage.setItem(STORAGE_KEY, JSON.stringify(attribution));
  } catch {
    // Blocked storage loses attribution for this tab; it must not break the page.
  }
}

/** Records the landing page's campaign fields and AI surface, once per tab. */
export function captureLandingAttribution(url: string, referrer: string): void {
  if (readRaw() !== null) return;
  write(
    validateAttribution({
      ...acquisitionAttributionForUrl(url),
      ai_referral: classifyArrival({ referrer, url })?.surface,
    })
  );
}

export function readStoredAttribution(): GrowthAttribution {
  return validateAttribution(readRaw());
}

/** Keeps the visitor's answer to "How did you find us?" for the signup request. */
export function rememberDiscoverySource(id: string): void {
  const discovery = validateAttribution({ discovery_source: id }).discovery_source;
  if (!discovery) return;
  write({ ...readStoredAttribution(), discovery_source: discovery });
}

/** The attribution `before_send` adds to every PostHog event, in both consent modes. */
export function eventAttribution(): GrowthAttribution {
  const { discovery_source: _selfReported, ...rest } = readStoredAttribution();
  return rest;
}

/**
 * What a signup request carries: campaign and AI-referral fields only when the
 * visitor allowed analytics; the self-reported discovery source either way.
 */
export function signupAttribution(consent: AnalyticsConsent | null): GrowthAttribution {
  const stored = readStoredAttribution();
  if (consent === "granted") return stored;
  return stored.discovery_source ? { discovery_source: stored.discovery_source } : {};
}

export function registerBody<T extends object>(
  body: T,
  consent: AnalyticsConsent | null,
  analyticsTest: boolean
): T & { analytics_test: boolean; attribution?: GrowthAttribution } {
  const attribution = signupAttribution(consent);
  return {
    ...body,
    analytics_test: analyticsTest,
    ...(Object.keys(attribution).length > 0 && { attribution }),
  };
}

export function oauthAuthorizePath(
  provider: "google" | "github",
  consent: AnalyticsConsent | null,
  analyticsTest: boolean
): string {
  const query = new URLSearchParams(
    Object.entries(signupAttribution(consent)) as Array<[string, string]>
  );
  if (analyticsTest) query.set("analytics_test", "true");
  const search = query.toString();
  return `/api/v1/auth/oauth/${provider}${search ? `?${search}` : ""}`;
}
