/**
 * The visitor's choice about Google Analytics storage. Advertising storage is
 * never offered: it stays denied whatever is chosen here.
 *
 * Kept in localStorage, not a cookie, so recording the choice does not itself
 * set a cookie. Unreadable storage (private window, blocked site data) reads as
 * "no choice", which keeps GA denied and shows the banner again.
 */
export type AnalyticsConsent = "granted" | "denied";

const STORAGE_KEY = "allsource.analytics-consent.v1";
export const ANALYTICS_CONSENT_EVENT = "allsource:analytics-consent";

export function readAnalyticsConsent(): AnalyticsConsent | null {
  try {
    const value = window.localStorage.getItem(STORAGE_KEY);
    return value === "granted" || value === "denied" ? value : null;
  } catch {
    return null;
  }
}

/** Records the choice (`null` clears it) and tells listeners on this page. */
export function writeAnalyticsConsent(consent: AnalyticsConsent | null): void {
  try {
    if (consent) {
      window.localStorage.setItem(STORAGE_KEY, consent);
    } else {
      window.localStorage.removeItem(STORAGE_KEY);
    }
  } catch {
    // Storage blocked: the choice still applies to this page view below.
  }
  window.dispatchEvent(
    new CustomEvent<AnalyticsConsent | null>(ANALYTICS_CONSENT_EVENT, { detail: consent })
  );
}
