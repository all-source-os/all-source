import { readFileSync } from "node:fs";
import path from "node:path";
import { gunzipSync } from "node:zlib";
import type { BrowserContext, Page, Request } from "@playwright/test";

const POSTHOG = /^https:\/\/eu(-assets)?\.i\.posthog\.com\//;
const RECORDER = readFileSync(
  path.resolve(import.meta.dirname, "../../../../node_modules/posthog-js/dist/lazy-recorder.js")
);

export interface CapturedEvent {
  event: string;
  properties: Record<string, unknown>;
  $set?: Record<string, unknown>;
  $set_once?: Record<string, unknown>;
}

export interface PostHogTraffic {
  urls: string[];
  events: CapturedEvent[];
  /** Raw decoded request bodies, for whole-payload searches. */
  bodies: string[];
  flagRequests(): string[];
  snapshotRequests(): string[];
  recorderLoads(): string[];
}

function decodeBody(request: Request): string {
  const buffer = request.postDataBuffer();
  if (!buffer || buffer.length === 0) return "";
  let text: string;
  if (buffer[0] === 0x1f && buffer[1] === 0x8b) {
    text = gunzipSync(buffer).toString("utf8");
  } else {
    text = buffer.toString("utf8");
  }
  if (text.startsWith("data=")) {
    const encoded = decodeURIComponent(text.slice(5).split("&")[0] ?? "");
    text = Buffer.from(encoded, "base64").toString("utf8");
  }
  return text;
}

function eventsIn(body: string): CapturedEvent[] {
  try {
    const parsed = JSON.parse(body) as unknown;
    const list = Array.isArray(parsed)
      ? parsed
      : Array.isArray((parsed as { batch?: unknown }).batch)
        ? (parsed as { batch: unknown[] }).batch
        : [parsed];
    return list.filter(
      (item): item is CapturedEvent =>
        typeof item === "object" &&
        item !== null &&
        typeof (item as CapturedEvent).event === "string"
    );
  } catch {
    return [];
  }
}

/**
 * Serves every PostHog request locally. Nothing reaches the real project.
 * `flags` is returned to /flags so experiments can be exercised; remote config
 * enables replay so the recorder's gating is ours, not the project's.
 */
export async function fakePostHog(
  target: Page | BrowserContext,
  flags: Record<string, string> = {}
): Promise<PostHogTraffic> {
  const traffic: PostHogTraffic = {
    urls: [],
    events: [],
    bodies: [],
    flagRequests: () =>
      traffic.urls.filter((url) => new URL(url).pathname.replace(/\/$/, "") === "/flags"),
    snapshotRequests: () => traffic.urls.filter((url) => new URL(url).pathname.startsWith("/s/")),
    recorderLoads: () => traffic.urls.filter((url) => url.includes("recorder")),
  };

  // posthog-js drops every capture from an automated browser as a bot
  // (navigator.webdriver, HeadlessChrome brands); look like a visitor instead.
  await target.addInitScript(() => {
    Object.defineProperty(Navigator.prototype, "webdriver", { get: () => false });
    Object.defineProperty(Navigator.prototype, "userAgentData", { get: () => undefined });
  });

  await target.route(POSTHOG, async (route) => {
    const request = route.request();
    const url = request.url();
    traffic.urls.push(url);
    const pathname = new URL(url).pathname;

    if (pathname.includes("recorder")) {
      await route.fulfill({ status: 200, contentType: "application/javascript", body: RECORDER });
      return;
    }

    if (pathname.endsWith(".js")) {
      await route.fulfill({ status: 200, contentType: "application/javascript", body: "" });
      return;
    }

    const body = decodeBody(request);
    if (body) {
      traffic.bodies.push(body);
      traffic.events.push(...eventsIn(body));
    }

    const remote = {
      sessionRecording: { endpoint: "/s/" },
      supportedCompression: [],
      featureFlags: flags,
      featureFlagPayloads: {},
      flags: Object.fromEntries(
        Object.entries(flags).map(([key, variant]) => [
          key,
          { key, enabled: true, variant, reason: { code: "condition_match" }, metadata: {} },
        ])
      ),
      errorsWhileComputingFlags: false,
    };
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(remote),
    });
  });

  return traffic;
}

export async function presetConsent(page: Page, consent: "granted" | "denied"): Promise<void> {
  await page.addInitScript((value) => {
    window.localStorage.setItem("allsource.analytics-consent.v1", value);
  }, consent);
}

export async function chooseConsent(page: Page, consent: "granted" | "denied"): Promise<void> {
  await page.evaluate((value) => {
    window.localStorage.setItem("allsource.analytics-consent.v1", value);
    window.dispatchEvent(new CustomEvent("allsource:analytics-consent", { detail: value }));
  }, consent);
}

export async function waitForAnalytics(page: Page): Promise<void> {
  await page.waitForFunction(
    () =>
      (window as { __allsourceAnalytics?: { initialized?: boolean } }).__allsourceAnalytics
        ?.initialized === true
  );
}

export async function posthogStorage(page: Page) {
  const cookies = (await page.context().cookies()).filter((cookie) =>
    /^ph_|posthog/i.test(cookie.name)
  );
  const localKeys = await page.evaluate(() =>
    Object.keys(window.localStorage).filter((key) => /^(ph_|__ph)|posthog/i.test(key))
  );
  return { cookies, localKeys };
}

export async function distinctId(page: Page): Promise<string | undefined> {
  return page.evaluate(() =>
    (
      window as {
        __allsourceAnalytics?: { client?: { get_distinct_id(): string } | null };
      }
    ).__allsourceAnalytics?.client?.get_distinct_id()
  );
}
