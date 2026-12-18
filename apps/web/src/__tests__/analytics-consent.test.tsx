import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GoogleAnalytics } from "@/components/google-analytics";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";

vi.mock("next/navigation", () => ({ usePathname: () => "/pricing" }));
vi.mock("next/script", () => ({ default: () => null }));

function consentCalls() {
  return (window.dataLayer ?? [])
    .map((args) => Array.from(args as ArrayLike<unknown>))
    .filter((args) => args[0] === "consent");
}

describe("GA4 consent banner", () => {
  beforeEach(() => {
    vi.stubEnv("NEXT_PUBLIC_GA_MEASUREMENT_ID", "G-TEST");
    // Node's own experimental localStorage shadows jsdom's and is undefined
    // without --localstorage-file.
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => store.set(k, v),
      removeItem: (k: string) => store.delete(k),
    });
    window.dataLayer = undefined;
    window.gtag = undefined;
    window.__gaConfigured = undefined;
  });

  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
  });

  it("asks a first-time visitor and keeps analytics denied until they answer", () => {
    render(<GoogleAnalytics />);

    expect(screen.getByRole("region", { name: "Analytics consent" })).toBeInTheDocument();
    const calls = consentCalls();
    expect(calls[0]).toEqual([
      "consent",
      "default",
      expect.objectContaining({ analytics_storage: "denied", ad_storage: "denied" }),
    ]);
    expect(
      calls.some((c) => (c[2] as Record<string, string>).analytics_storage === "granted")
    ).toBe(false);
  });

  it("names both analytics tools the choice governs", () => {
    render(<GoogleAnalytics />);
    const banner = screen.getByRole("region", { name: "Analytics consent" });
    expect(banner).toHaveTextContent("Google Analytics");
    expect(banner).toHaveTextContent("PostHog");
  });

  it("grants analytics storage only, and remembers the choice", () => {
    const { unmount } = render(<GoogleAnalytics />);
    fireEvent.click(screen.getByRole("button", { name: "Allow analytics" }));

    expect(screen.queryByRole("region", { name: "Analytics consent" })).toBeNull();
    const update = consentCalls().at(-1);
    expect(update).toEqual(["consent", "update", { analytics_storage: "granted" }]);
    unmount();

    render(<GoogleAnalytics />);
    expect(screen.queryByRole("region", { name: "Analytics consent" })).toBeNull();
  });

  it("stays denied on decline and asks again after the choice is cleared", () => {
    render(<GoogleAnalytics />);
    fireEvent.click(screen.getByRole("button", { name: "Decline" }));

    expect(consentCalls().at(-1)).toEqual(["consent", "update", { analytics_storage: "denied" }]);
    expect(screen.queryByRole("region", { name: "Analytics consent" })).toBeNull();

    act(() => writeAnalyticsConsent(null));
    expect(screen.getByRole("region", { name: "Analytics consent" })).toBeInTheDocument();
  });
});
