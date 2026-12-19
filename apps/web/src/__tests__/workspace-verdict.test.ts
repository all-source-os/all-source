import { readFileSync } from "node:fs";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";
import {
  initProductAnalytics,
  verifyWorkspace,
  WORKSPACE_VERDICT_TTL_MS,
} from "@/lib/product-analytics";

const AID = "t_abcdefghijklmnopqrstuvwxyz";

const posthog = vi.hoisted(() => ({
  init: vi.fn(),
  capture: vi.fn(),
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
  persistence: { props: {} as Record<string, unknown>, register: vi.fn(() => true) },
  _retryQueue: { _queue: [] as unknown[] },
  _requestQueue: { _queue: [] as unknown[] },
}));
vi.mock("posthog-js", () => ({ posthog }));

function stubStorage(initial: Record<string, string>) {
  const store = new Map(Object.entries(initial));
  const storage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  };
  vi.stubGlobal("localStorage", storage);
  vi.stubGlobal("sessionStorage", { ...storage, getItem: () => null });
}

function session(body: unknown, status = 200) {
  return vi.fn((input: string) =>
    Promise.resolve(
      input === "/api/auth/session" ? Response.json(body, { status }) : new Response(null)
    )
  );
}

function beforeSend() {
  return posthog.init.mock.calls[0]?.[1].before_send as (e: unknown) => unknown;
}

function pageview() {
  return { event: "$pageview", properties: { $current_url: "https://www.all-source.xyz/" } };
}

function identifiedAs(aid: string) {
  posthog.get_property.mockReturnValue("identified");
  posthog.get_distinct_id.mockReturnValue(aid);
}

describe("workspace verdict", () => {
  beforeEach(() => {
    vi.stubEnv("NODE_ENV", "production");
    vi.stubEnv("NEXT_PUBLIC_POSTHOG_KEY", "phc_test");
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
  });

  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    vi.clearAllMocks();
    vi.useRealTimers();
    posthog.get_property.mockReturnValue("anonymous");
    posthog.get_distinct_id.mockReturnValue("anon-1");
    window.__allsourceAnalytics = undefined;
  });

  it("holds events under a workspace id until this page load confirms it, then sends them", async () => {
    identifiedAs(AID);
    vi.stubGlobal("fetch", session({ data: { analytics_id: AID } }));
    await initProductAnalytics();
    expect(beforeSend()(pageview())).toBeNull();
    await verifyWorkspace();
    expect(posthog.capture).toHaveBeenCalledWith(
      "$pageview",
      expect.objectContaining({ $current_url: "https://www.all-source.xyz/" }),
      expect.anything()
    );
    expect(beforeSend()(pageview())).not.toBeNull();
  });

  it.each([
    ["an erased workspace", { data: { analytics_erased: true } }, 200],
    ["an ended session", { error: { code: "invalid_session" } }, 401],
    ["another workspace", { data: { analytics_id: "t_zyxwvutsrqponmlkjihgfedcba" } }, 200],
    ["an unavailable session", { error: { code: "session_unavailable" } }, 503],
  ])("forgets the workspace and drops held events for %s", async (_name, body, status) => {
    identifiedAs(AID);
    vi.stubGlobal("fetch", session(body, status));
    await initProductAnalytics();
    expect(beforeSend()(pageview())).toBeNull();
    await verifyWorkspace();
    expect(posthog.reset).toHaveBeenCalledTimes(1);
    expect(posthog.capture).not.toHaveBeenCalled();
  });

  it("holds again once the verdict is stale", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    identifiedAs(AID);
    vi.stubGlobal("fetch", session({ data: { analytics_id: AID } }));
    await initProductAnalytics();
    await verifyWorkspace();
    expect(beforeSend()(pageview())).not.toBeNull();
    vi.setSystemTime(Date.now() + 11 * 60_000);
    expect(beforeSend()(pageview())).toBeNull();
  });

  it("keeps flags off for an unconfirmed workspace and loads them on confirmation", async () => {
    identifiedAs(AID);
    vi.stubGlobal("fetch", session({ data: { analytics_id: AID } }));
    await initProductAnalytics();
    expect(posthog.reloadFeatureFlags).not.toHaveBeenCalled();
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: true });
    await verifyWorkspace();
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: false });
    expect(posthog.reloadFeatureFlags).toHaveBeenCalledTimes(1);
  });

  it("switches flags off again when the verdict lapses", async () => {
    vi.useFakeTimers();
    identifiedAs(AID);
    vi.stubGlobal("fetch", session({ data: { analytics_id: AID } }));
    await initProductAnalytics();
    await verifyWorkspace();
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: false });
    vi.advanceTimersByTime(10 * 60_000 + 1);
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: true });
  });

  it("drops requests posthog-js queued under the old id when it resets", async () => {
    identifiedAs(AID);
    vi.stubGlobal("fetch", session({}, 401));
    await initProductAnalytics();
    posthog._retryQueue._queue = [{ url: "https://eu.i.posthog.com/e/" }];
    posthog._requestQueue._queue = [{ url: "https://eu.i.posthog.com/e/" }];
    await verifyWorkspace();
    expect(posthog.reset).toHaveBeenCalled();
    expect(posthog._retryQueue._queue).toEqual([]);
    expect(posthog._requestQueue._queue).toEqual([]);
  });

  it("releases nothing when consent is withdrawn while the check is in flight", async () => {
    identifiedAs(AID);
    let answer: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((input: string) =>
        input === "/api/auth/session"
          ? new Promise<Response>((resolve) => {
              answer = resolve;
            })
          : Promise.resolve(new Response(null))
      )
    );
    await initProductAnalytics();
    expect(beforeSend()(pageview())).toBeNull();
    const pending = verifyWorkspace();
    writeAnalyticsConsent("denied");
    answer(Response.json({ data: { analytics_id: AID } }));
    await pending;
    expect(posthog.capture).not.toHaveBeenCalled();
    expect(posthog.reloadFeatureFlags).not.toHaveBeenCalled();
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: true });
  });

  it("releases nothing when the browser changed identity while the check was in flight", async () => {
    identifiedAs(AID);
    let answer: (r: Response) => void = () => {};
    vi.stubGlobal(
      "fetch",
      vi.fn((input: string) =>
        input === "/api/auth/session"
          ? new Promise<Response>((resolve) => {
              answer = resolve;
            })
          : Promise.resolve(new Response(null))
      )
    );
    await initProductAnalytics();
    expect(beforeSend()(pageview())).toBeNull();
    const pending = verifyWorkspace();
    posthog.get_distinct_id.mockReturnValue("t_zyxwvutsrqponmlkjihgfedcba");
    answer(Response.json({ data: { analytics_id: AID } }));
    await pending;
    expect(posthog.capture).not.toHaveBeenCalled();
    expect(posthog.reloadFeatureFlags).not.toHaveBeenCalled();
  });

  it("never holds an anonymous visitor's events or reads the session for them", async () => {
    const fetchMock = session({ data: {} });
    vi.stubGlobal("fetch", fetchMock);
    await initProductAnalytics();
    expect(beforeSend()(pageview())).not.toBeNull();
    await verifyWorkspace();
    expect(fetchMock).not.toHaveBeenCalledWith("/api/auth/session", expect.anything());
  });
});

describe("erasure runbook", () => {
  it("waits past every browser's workspace confirmation before deleting the person", () => {
    const runbook = readFileSync(
      path.resolve(import.meta.dirname, "../../../../docs/runbooks/POSTHOG_ANALYTICS.md"),
      "utf8"
    );
    const wait = Number(/Wait (\d+) minutes/.exec(runbook)?.[1]);
    // One forwarder tick (60 s) on top of the confirmation window.
    expect(wait * 60_000).toBeGreaterThanOrEqual(WORKSPACE_VERDICT_TTL_MS + 60_000);
  });
});
