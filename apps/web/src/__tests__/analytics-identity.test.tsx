import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AnalyticsIdentity } from "@/components/analytics-identity";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";
import { identifyAnalytics, initProductAnalytics, resetAnalytics } from "@/lib/product-analytics";
import { useAuthStore } from "@/lib/stores/auth-store";

const AID = "t_abcdefghijklmnopqrstuvwxyz";
const OTHER = "t_zyxwvutsrqponmlkjihgfedcba";

const posthog = vi.hoisted(() => ({
  init: vi.fn(),
  identify: vi.fn(),
  reset: vi.fn(),
  opt_in_capturing: vi.fn(),
  opt_out_capturing: vi.fn(),
  clear_opt_in_out_capturing: vi.fn(),
  reloadFeatureFlags: vi.fn(),
  set_config: vi.fn(),
  get_explicit_consent_status: vi.fn(() => "granted"),
  get_distinct_id: vi.fn(() => "anon-1"),
  get_property: vi.fn((_key: string): unknown => "anonymous"),
  sessionRecordingStarted: vi.fn(() => false),
  startSessionRecording: vi.fn(),
  stopSessionRecording: vi.fn(),
  persistence: {
    props: {} as Record<string, unknown>,
    register: vi.fn((props: Record<string, unknown>) => {
      Object.assign(posthog.persistence.props, props);
      return true;
    }),
  },
}));
vi.mock("posthog-js", () => ({ posthog }));

function stubStorage(initial: Record<string, string> = {}) {
  const store = new Map(Object.entries(initial));
  const storage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  };
  vi.stubGlobal("localStorage", storage);
  vi.stubGlobal("sessionStorage", { ...storage, getItem: () => null });
}

const GRANTED = { "allsource.analytics-consent.v1": "granted" };

beforeEach(() => {
  vi.stubEnv("NODE_ENV", "production");
  vi.stubEnv("NEXT_PUBLIC_POSTHOG_KEY", "phc_test");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  posthog.get_distinct_id.mockReturnValue("anon-1");
  posthog.get_property.mockReturnValue("anonymous");
  window.__allsourceAnalytics = undefined;
});

describe("identifyAnalytics", () => {
  it("never identifies without consent", async () => {
    for (const initial of [{}, { "allsource.analytics-consent.v1": "denied" }] as Array<
      Record<string, string>
    >) {
      stubStorage(initial);
      vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
      await identifyAnalytics(AID, { plan_tier: "trial" });
      expect(posthog.identify).not.toHaveBeenCalled();
    }
  });

  it("identifies a consented visitor once with the analytics id", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    await identifyAnalytics(AID, { plan_tier: "trial" });
    expect(posthog.identify).toHaveBeenCalledTimes(1);
    expect(posthog.identify).toHaveBeenCalledWith(AID, { plan_tier: "trial" }, {});
    expect(posthog.reset).not.toHaveBeenCalled();
  });

  it("scrubs persisted URLs right after identify, before its flag reload", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    posthog.identify.mockImplementationOnce(() => {
      posthog.persistence.props.$stored_person_properties = {
        $current_url: "https://www.all-source.xyz/verify-email?token=secret",
      };
    });
    await identifyAnalytics(AID, { plan_tier: "trial" });
    expect(posthog.persistence.props.$stored_person_properties).toEqual({
      $current_url: "https://www.all-source.xyz/verify-email",
    });
    posthog.persistence.props = {};
  });

  it("refuses anything that is not an analytics id", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    await identifyAnalytics("onboard-ada-example-com", {});
    expect(posthog.identify).not.toHaveBeenCalled();
  });

  it("resets, then opts back in, before identifying a different workspace", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    posthog.get_property.mockReturnValue("identified");
    posthog.get_distinct_id.mockReturnValue(OTHER);
    posthog.get_explicit_consent_status.mockReturnValue("pending");
    posthog.reset.mockImplementation(() => {
      posthog.get_property.mockReturnValue("anonymous");
      posthog.get_distinct_id.mockReturnValue("anon-2");
    });
    await identifyAnalytics(AID, {});
    // No live session confirms the old workspace, so it is forgotten, and
    // identify starts from the reset browser with consent re-applied.
    expect(posthog.reset).toHaveBeenCalled();
    const resetAt = posthog.reset.mock.invocationCallOrder.at(-1) ?? 0;
    expect(posthog.opt_in_capturing.mock.invocationCallOrder.at(-1)).toBeGreaterThan(resetAt);
    expect(posthog.identify).toHaveBeenCalledWith(AID, {}, {});
    expect(posthog.identify.mock.invocationCallOrder[0]).toBeGreaterThan(resetAt);
    posthog.reset.mockReset();
    posthog.get_explicit_consent_status.mockReturnValue("granted");
  });

  it("does nothing more for a visitor already identified as this workspace", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    posthog.get_property.mockReturnValue("identified");
    posthog.get_distinct_id.mockReturnValue(AID);
    await identifyAnalytics(AID, {});
    expect(posthog.reset).not.toHaveBeenCalled();
    expect(posthog.identify).not.toHaveBeenCalled();
  });
});

describe("logout", () => {
  it("resets PostHog when the auth store logs out", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    await initProductAnalytics();
    try {
      useAuthStore.getState().logout();
    } catch {
      // zustand persist bound Node's undefined localStorage at import; only the reset matters here.
    }
    expect(posthog.reset).toHaveBeenCalledTimes(1);
  });

  it("is a no-op before analytics has started", () => {
    resetAnalytics();
    expect(posthog.reset).not.toHaveBeenCalled();
  });
});

describe("AnalyticsIdentity", () => {
  function sessionFetch(analyticsId?: string, erased = false) {
    return vi.fn((input: string) =>
      Promise.resolve(
        input === "/api/auth/session"
          ? Response.json({
              data: {
                user: { id: "u" },
                tenant: { subscription_tier: "trial" },
                ...(analyticsId && { analytics_id: analyticsId }),
                ...(erased && { analytics_erased: true }),
              },
            })
          : new Response(null)
      )
    );
  }

  it("forgets a browser still identified as an erased workspace", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", sessionFetch(undefined, true));
    posthog.get_property.mockReturnValue("identified");
    posthog.get_distinct_id.mockReturnValue(AID);
    render(<AnalyticsIdentity />);
    await act(async () => {});
    await act(async () => {});
    expect(posthog.reset).toHaveBeenCalledTimes(1);
    expect(posthog.identify).not.toHaveBeenCalled();
  });

  it("checks an already identified browser even outside the app routes", async () => {
    stubStorage(GRANTED);
    const anonymous = sessionFetch(AID);
    vi.stubGlobal("fetch", anonymous);
    render(<AnalyticsIdentity onlyIfIdentified />);
    await act(async () => {});
    await act(async () => {});
    expect(anonymous).not.toHaveBeenCalledWith("/api/auth/session", expect.anything());

    const erased = sessionFetch(undefined, true);
    vi.stubGlobal("fetch", erased);
    posthog.get_property.mockReturnValue("identified");
    posthog.get_distinct_id.mockReturnValue(AID);
    render(<AnalyticsIdentity onlyIfIdentified />);
    await act(async () => {});
    await act(async () => {});
    expect(erased).toHaveBeenCalledWith("/api/auth/session", expect.anything());
    expect(posthog.reset).toHaveBeenCalledTimes(1);
  });

  it("reads nothing and identifies no one without consent", async () => {
    stubStorage();
    const fetchMock = sessionFetch(AID);
    vi.stubGlobal("fetch", fetchMock);
    render(<AnalyticsIdentity />);
    await act(async () => {});
    expect(fetchMock).not.toHaveBeenCalledWith("/api/auth/session", expect.anything());
    expect(posthog.identify).not.toHaveBeenCalled();
  });

  it("identifies with the session's analytics id and plan tier", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", sessionFetch(AID));
    render(<AnalyticsIdentity />);
    await act(async () => {});
    await act(async () => {});
    expect(posthog.identify).toHaveBeenCalledWith(AID, { plan_tier: "trial" }, {});
  });

  it("identifies when consent turns granted on the page", async () => {
    stubStorage();
    vi.stubGlobal("fetch", sessionFetch(AID));
    render(<AnalyticsIdentity />);
    await act(async () => {});
    await act(async () => writeAnalyticsConsent("granted"));
    await act(async () => {});
    await act(async () => {});
    expect(posthog.identify).toHaveBeenCalledTimes(1);
  });

  it("stays anonymous when the session has no analytics id", async () => {
    stubStorage(GRANTED);
    vi.stubGlobal("fetch", sessionFetch());
    render(<AnalyticsIdentity />);
    await act(async () => {});
    await act(async () => {});
    expect(posthog.identify).not.toHaveBeenCalled();
  });
});
