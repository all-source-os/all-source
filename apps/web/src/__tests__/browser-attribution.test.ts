import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  captureLandingAttribution,
  eventAttribution,
  oauthAuthorizePath,
  readStoredAttribution,
  registerBody,
  rememberDiscoverySource,
  signupAttribution,
} from "@/lib/browser-attribution";

const CAMPAIGN =
  "https://www.all-source.xyz/?utm_source=github.com&utm_medium=community&utm_campaign=allsource_2026-12";

function stubSessionStorage() {
  const store = new Map<string, string>();
  vi.stubGlobal("sessionStorage", {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  });
  return store;
}

describe("landing attribution", () => {
  let store: Map<string, string>;
  beforeEach(() => {
    store = stubSessionStorage();
  });
  afterEach(() => vi.unstubAllGlobals());

  it("keeps in-contract campaign fields and the AI surface", () => {
    captureLandingAttribution(CAMPAIGN, "https://chatgpt.com/");
    expect(readStoredAttribution()).toEqual({
      campaign_source: "github",
      campaign_medium: "community",
      campaign_name: "allsource_2026-12",
      ai_referral: "chatgpt.com",
    });
    expect(store.has("allsource.attribution.v1")).toBe(true);
  });

  it("drops out-of-contract utm values", () => {
    captureLandingAttribution(
      "https://www.all-source.xyz/?utm_source=evil.com&utm_medium=cpc&utm_campaign=spring",
      "https://news.example/"
    );
    expect(readStoredAttribution()).toEqual({});
  });

  it("keeps the first landing for the tab", () => {
    captureLandingAttribution(CAMPAIGN, "");
    captureLandingAttribution("https://www.all-source.xyz/pricing", "https://perplexity.ai/");
    expect(readStoredAttribution().campaign_source).toBe("github");
    expect(readStoredAttribution().ai_referral).toBeUndefined();
  });

  it("refuses tampered storage values", () => {
    store.set(
      "allsource.attribution.v1",
      JSON.stringify({ campaign_source: "evil.com", email: "a@b.c", ai_referral: "claude.ai" })
    );
    expect(readStoredAttribution()).toEqual({ ai_referral: "claude.ai" });
  });

  it("adds campaign and AI fields, never the self-reported source, to events", () => {
    captureLandingAttribution(CAMPAIGN, "https://claude.ai/");
    rememberDiscoverySource("search");
    expect(eventAttribution()).toEqual({
      campaign_source: "github",
      campaign_medium: "community",
      campaign_name: "allsource_2026-12",
      ai_referral: "claude.ai",
    });
  });
});

describe("signup attribution", () => {
  beforeEach(() => {
    stubSessionStorage();
    captureLandingAttribution(CAMPAIGN, "https://chatgpt.com/");
  });
  afterEach(() => vi.unstubAllGlobals());

  it("is absent without consent", () => {
    expect(signupAttribution(null)).toEqual({});
    expect(signupAttribution("denied")).toEqual({});
  });

  it("carries campaign and AI fields with consent", () => {
    expect(signupAttribution("granted")).toEqual({
      campaign_source: "github",
      campaign_medium: "community",
      campaign_name: "allsource_2026-12",
      ai_referral: "chatgpt.com",
    });
  });

  it("always carries an answered discovery source", () => {
    rememberDiscoverySource("search");
    rememberDiscoverySource("not-a-source");
    expect(signupAttribution("denied")).toEqual({ discovery_source: "search" });
  });

  it("puts the fields on the OAuth authorize URL", () => {
    rememberDiscoverySource("search");
    const path = oauthAuthorizePath("github", "granted", true);
    const url = new URL(path, "https://www.all-source.xyz");
    expect(url.pathname).toBe("/api/v1/auth/oauth/github");
    expect(Object.fromEntries(url.searchParams)).toEqual({
      campaign_source: "github",
      campaign_medium: "community",
      campaign_name: "allsource_2026-12",
      ai_referral: "chatgpt.com",
      discovery_source: "search",
      analytics_test: "true",
    });
  });

  it("adds attribution to the register body only with consent", () => {
    const base = { name: "A", email: "a@b.c", password: "pw" };
    expect(registerBody(base, null, false)).toEqual({ ...base, analytics_test: false });
    expect(registerBody(base, "denied", true)).toEqual({ ...base, analytics_test: true });
    expect(registerBody(base, "granted", false)).toEqual({
      ...base,
      analytics_test: false,
      attribution: {
        campaign_source: "github",
        campaign_medium: "community",
        campaign_name: "allsource_2026-12",
        ai_referral: "chatgpt.com",
      },
    });
  });

  it("leaves the OAuth URL bare without consent or test traffic", () => {
    expect(oauthAuthorizePath("google", null, false)).toBe("/api/v1/auth/oauth/google");
  });
});
