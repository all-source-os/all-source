import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";
import { initProductAnalytics, scrubUrls } from "@/lib/product-analytics";

const posthog = vi.hoisted(() => ({
  get_property: vi.fn((_key: string): unknown => "anonymous"),
  get_distinct_id: vi.fn(() => "anon-1"),
  init: vi.fn(),
  opt_in_capturing: vi.fn(),
  opt_out_capturing: vi.fn(),
  clear_opt_in_out_capturing: vi.fn(),
  reloadFeatureFlags: vi.fn(),
  set_config: vi.fn(),
  persistence: {
    props: {} as Record<string, unknown>,
    register: vi.fn((props: Record<string, unknown>) => {
      Object.assign(posthog.persistence.props, props);
      return true;
    }),
  },
  get_explicit_consent_status: vi.fn(() => "pending"),
  sessionRecordingStarted: vi.fn(() => false),
  startSessionRecording: vi.fn(),
  stopSessionRecording: vi.fn(),
}));
vi.mock("posthog-js", () => ({ posthog }));

function stubStorage(initial: Record<string, string> = {}) {
  const store = new Map(Object.entries(initial));
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  });
}

function initConfig() {
  return posthog.init.mock.calls[0]?.[1];
}

describe("PostHog consent modes", () => {
  beforeEach(() => {
    vi.stubEnv("NODE_ENV", "production");
    vi.stubEnv("NEXT_PUBLIC_POSTHOG_KEY", "phc_test");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    stubStorage();
  });

  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    vi.clearAllMocks();
    window.__allsourceAnalytics = undefined;
  });

  it("starts cookieless, opted out by default, with flags, surveys and replay off", async () => {
    await initProductAnalytics();
    expect(initConfig()).toMatchObject({
      cookieless_mode: "on_reject",
      opt_out_capturing_by_default: true,
      person_profiles: "identified_only",
      advanced_disable_feature_flags: true,
      advanced_disable_feature_flags_on_first_load: true,
      disable_surveys_automatic_display: true,
      disable_session_recording: true,
      mask_personal_data_properties: true,
      disable_conversations: true,
      remote_config_refresh_interval_ms: 0,
      logs: { captureConsoleLogs: false },
      session_recording: { maskAllInputs: true, blockSelector: ".ph-no-capture" },
      enable_recording_console_log: false,
    });
  });

  it("makes no opt calls while the choice is pending", async () => {
    await initProductAnalytics();
    expect(posthog.opt_in_capturing).not.toHaveBeenCalled();
    expect(posthog.opt_out_capturing).not.toHaveBeenCalled();
    expect(posthog.reloadFeatureFlags).not.toHaveBeenCalled();
  });

  it("opts out when the visitor declines", async () => {
    await initProductAnalytics();
    writeAnalyticsConsent("denied");
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: true });
    expect(posthog.opt_out_capturing).toHaveBeenCalledTimes(1);
    expect(posthog.opt_in_capturing).not.toHaveBeenCalled();
    expect(posthog.reloadFeatureFlags).not.toHaveBeenCalled();
  });

  it("opts in and reloads flags when the visitor allows analytics", async () => {
    await initProductAnalytics();
    writeAnalyticsConsent("granted");
    expect(posthog.opt_in_capturing).toHaveBeenCalledTimes(1);
    expect(posthog.reloadFeatureFlags).toHaveBeenCalledTimes(1);
    expect(posthog.set_config).toHaveBeenLastCalledWith({ advanced_disable_feature_flags: false });
    expect(posthog.set_config.mock.invocationCallOrder.at(-1)).toBeLessThan(
      posthog.reloadFeatureFlags.mock.invocationCallOrder[0] ?? 0
    );
    expect(posthog.opt_in_capturing.mock.invocationCallOrder[0]).toBeLessThan(
      posthog.reloadFeatureFlags.mock.invocationCallOrder[0] ?? 0
    );
  });

  it("starts replay after opting in on an onboarding route, never elsewhere", async () => {
    await initProductAnalytics();
    window.history.pushState({}, "", "/pricing");
    writeAnalyticsConsent("granted");
    expect(posthog.startSessionRecording).not.toHaveBeenCalled();

    window.history.pushState({}, "", "/onboarding");
    writeAnalyticsConsent("granted");
    expect(posthog.startSessionRecording).toHaveBeenCalledTimes(1);
    expect(posthog.opt_in_capturing.mock.invocationCallOrder[0]).toBeLessThan(
      posthog.startSessionRecording.mock.invocationCallOrder[0] ?? 0
    );
    window.history.pushState({}, "", "/");
  });

  it("scrubs the persisted person properties /flags sends before reloading flags", async () => {
    posthog.persistence.props = {
      $initial_person_info: { r: "https://news.test/a?ref=x", u: "https://w.test/v?token=1" },
      $stored_person_properties: { $current_url: "https://w.test/v?token=1" },
    };
    await initProductAnalytics();
    writeAnalyticsConsent("granted");
    expect(posthog.persistence.props).toEqual({
      $initial_person_info: { r: "https://news.test/a", u: "https://w.test/v" },
      $stored_person_properties: { $current_url: "https://w.test/v" },
    });
    expect(posthog.persistence.register.mock.invocationCallOrder.at(-1)).toBeLessThan(
      posthog.reloadFeatureFlags.mock.invocationCallOrder.at(-1) ?? 0
    );
  });

  it("scrubs persisted person properties on every capture", async () => {
    await initProductAnalytics();
    posthog.persistence.props = {
      $initial_person_info: { r: "$direct", u: "https://w.test/v?t=1" },
    };
    initConfig().before_send({ event: "$pageview", properties: {} });
    expect(posthog.persistence.props).toEqual({
      $initial_person_info: { r: "$direct", u: "https://w.test/v" },
    });
  });

  it("scrubs every persisted property at any depth, leaving non-URL values alone", async () => {
    posthog.persistence.props = {
      $initial_referrer_info: {
        referrer: "https://ref.test/p?token=a",
        referring_domain: "ref.test",
      },
      $initial_campaign_params: { utm_source: "github" },
      $initial_referrer: "https://ref.test/p?token=b",
      distinct_id: "anon-1",
      deep: { a: { b: { c: { d: { e: { url: "https://deep.test/x?token=c#frag" } } } } } },
    };
    await initProductAnalytics();
    writeAnalyticsConsent("granted");
    expect(posthog.persistence.props).toEqual({
      $initial_referrer_info: { referrer: "https://ref.test/p", referring_domain: "ref.test" },
      $initial_campaign_params: { utm_source: "github" },
      $initial_referrer: "https://ref.test/p",
      distinct_id: "anon-1",
      deep: { a: { b: { c: { d: { e: { url: "https://deep.test/x" } } } } } },
    });
  });

  it("applies a stored grant at start-up", async () => {
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
    await initProductAnalytics();
    expect(posthog.opt_in_capturing).toHaveBeenCalledTimes(1);
    expect(posthog.reloadFeatureFlags).toHaveBeenCalledTimes(1);
  });

  it("returns to the default when the choice is cleared", async () => {
    await initProductAnalytics();
    posthog.get_explicit_consent_status.mockReturnValue("granted");
    writeAnalyticsConsent(null);
    expect(posthog.clear_opt_in_out_capturing).toHaveBeenCalledTimes(1);
  });
});

describe("scrubUrls", () => {
  const dirty = "https://www.all-source.xyz/verify-email?token=x#frag";
  const clean = "https://www.all-source.xyz/verify-email";

  it("reduces every absolute URL in properties and person properties to origin and path", () => {
    const event = scrubUrls({
      event: "$pageview",
      properties: {
        $current_url: dirty,
        $initial_current_url: dirty,
        $session_entry_url: dirty,
        $set: { $current_url: dirty },
        $set_once: { $initial_current_url: dirty },
      },
      $set: { $current_url: dirty },
      $set_once: { $initial_current_url: dirty, $initial_referrer: "http://x.test/a?email=b" },
    });
    expect(JSON.stringify(event)).not.toContain("token=");
    expect(JSON.stringify(event)).not.toContain("email=");
    expect(event.properties.$initial_current_url).toBe(clean);
    expect(event.properties.$session_entry_url).toBe(clean);
    expect(event.properties.$set.$current_url).toBe(clean);
    expect(event.properties.$set_once.$initial_current_url).toBe(clean);
    expect(event.$set_once?.$initial_current_url).toBe(clean);
    expect(event.$set_once?.$initial_referrer).toBe("http://x.test/a");
    expect(event.$set?.$current_url).toBe(clean);
  });

  it("leaves non-URL strings and clean URLs unchanged", () => {
    const event = scrubUrls({
      event: "x",
      properties: { page_title: "Pricing ? token", $current_url: clean, other: "ftp://x/y?z" },
    });
    expect(event.properties).toEqual({
      page_title: "Pricing ? token",
      $current_url: clean,
      other: "ftp://x/y?z",
    });
  });

  it("adds the tab's landing attribution to every event", async () => {
    vi.stubEnv("NODE_ENV", "production");
    vi.stubEnv("NEXT_PUBLIC_POSTHOG_KEY", "phc_test");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    stubStorage();
    const session = new Map([
      ["allsource.attribution.v1", JSON.stringify({ campaign_source: "github", ai_referral: "x" })],
    ]);
    vi.stubGlobal("sessionStorage", {
      getItem: (k: string) => session.get(k) ?? null,
      setItem: (k: string, v: string) => session.set(k, v),
      removeItem: (k: string) => session.delete(k),
    });
    await initProductAnalytics();
    const sent = initConfig().before_send({ event: "$pageview", properties: {} });
    expect(sent.properties.campaign_source).toBe("github");
    expect(sent.properties.ai_referral).toBeUndefined();
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    window.__allsourceAnalytics = undefined;
  });

  it("runs inside before_send in every mode", async () => {
    vi.stubEnv("NODE_ENV", "production");
    vi.stubEnv("NEXT_PUBLIC_POSTHOG_KEY", "phc_test");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null)));
    stubStorage();
    await initProductAnalytics();
    const sent = initConfig().before_send({
      event: "$pageview",
      properties: { $session_entry_url: dirty },
      $set_once: { $initial_current_url: dirty },
    });
    expect(JSON.stringify(sent)).not.toContain("token=");
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    window.__allsourceAnalytics = undefined;
  });
});
