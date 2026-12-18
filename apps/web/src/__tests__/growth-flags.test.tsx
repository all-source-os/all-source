import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";
import { GROWTH_FLAGS, resolveGrowthVariant, useGrowthFlag } from "@/lib/growth-flags";

const flags = vi.hoisted(() => ({
  value: undefined as string | boolean | undefined,
  listeners: [] as Array<() => void>,
}));
const posthog = vi.hoisted(() => ({
  getFeatureFlag: vi.fn(() => flags.value),
  onFeatureFlags: vi.fn((callback: () => void) => {
    flags.listeners.push(callback);
    return () => {};
  }),
}));
vi.mock("@/lib/product-analytics", () => ({
  initProductAnalytics: () => Promise.resolve(posthog),
}));

function stubStorage(initial: Record<string, string> = {}) {
  const store = new Map(Object.entries(initial));
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  });
}

function loadFlags(value: string | boolean | undefined) {
  flags.value = value;
  for (const listener of flags.listeners) listener();
}

describe("resolveGrowthVariant", () => {
  it("declares homepage-hero-cta with control and docs-first", () => {
    expect(GROWTH_FLAGS["homepage-hero-cta"]).toEqual(["control", "docs-first"]);
  });

  it("returns control without consent, whatever PostHog says", () => {
    expect(resolveGrowthVariant("homepage-hero-cta", null, "docs-first")).toBe("control");
    expect(resolveGrowthVariant("homepage-hero-cta", "denied", "docs-first")).toBe("control");
  });

  it("returns control for an undeclared or missing variant", () => {
    expect(resolveGrowthVariant("homepage-hero-cta", "granted", "red-button")).toBe("control");
    expect(resolveGrowthVariant("homepage-hero-cta", "granted", true)).toBe("control");
    expect(resolveGrowthVariant("homepage-hero-cta", "granted", undefined)).toBe("control");
  });

  it("returns a declared variant with consent", () => {
    expect(resolveGrowthVariant("homepage-hero-cta", "granted", "docs-first")).toBe("docs-first");
  });
});

describe("useGrowthFlag", () => {
  beforeEach(() => {
    flags.value = undefined;
    flags.listeners = [];
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  it("stays control until flags load, then shows the declared variant", async () => {
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
    const { result } = renderHook(() => useGrowthFlag("homepage-hero-cta"));
    await act(async () => {});
    expect(result.current).toBe("control");
    act(() => loadFlags("docs-first"));
    expect(result.current).toBe("docs-first");
  });

  it("never reads a flag for a visitor without consent", async () => {
    stubStorage();
    const { result } = renderHook(() => useGrowthFlag("homepage-hero-cta"));
    await act(async () => {});
    act(() => loadFlags("docs-first"));
    expect(result.current).toBe("control");
    expect(posthog.getFeatureFlag).not.toHaveBeenCalled();
  });

  it("falls back to control when consent is withdrawn", async () => {
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
    const { result } = renderHook(() => useGrowthFlag("homepage-hero-cta"));
    await act(async () => {});
    act(() => loadFlags("docs-first"));
    act(() => writeAnalyticsConsent("denied"));
    expect(result.current).toBe("control");
  });
});
