import { expect, test } from "@playwright/test";
import {
  chooseConsent,
  distinctId,
  fakePostHog,
  posthogStorage,
  presetConsent,
  waitForAnalytics,
} from "./posthog-fake";

// ADR-027 §1: one consent choice, two PostHog modes.

// posthog-js drops every capture from a HeadlessChrome user agent as a bot.
test.use({
  userAgent:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
});

test("a visitor who has not chosen is counted cookieless, with no storage and no flags", async ({
  page,
}) => {
  const traffic = await fakePostHog(page);
  await page.goto("/pricing");
  await waitForAnalytics(page);

  await expect.poll(() => traffic.events.some((e) => e.event === "$pageview")).toBe(true);
  const storage = await posthogStorage(page);
  expect(storage.cookies).toEqual([]);
  expect(storage.localKeys).toEqual([]);
  expect(traffic.flagRequests()).toEqual([]);
});

test("a visitor who declines is still counted; PostHog keeps only its opt-out flag", async ({
  page,
}) => {
  await presetConsent(page, "denied");
  const traffic = await fakePostHog(page);
  await page.goto("/pricing");
  await waitForAnalytics(page);

  await expect.poll(() => traffic.events.some((e) => e.event === "$pageview")).toBe(true);
  const storage = await posthogStorage(page);
  expect(storage.cookies).toEqual([]);
  expect(storage.localKeys).toHaveLength(1);
  expect(storage.localKeys[0]).toMatch(/^__ph_opt_in_out_/);
  expect(traffic.flagRequests()).toEqual([]);
});

test("allowing analytics keeps a persistent id without a reload and loads flags", async ({
  page,
}) => {
  const traffic = await fakePostHog(page);
  await page.goto("/pricing");
  await waitForAnalytics(page);
  expect(traffic.flagRequests()).toEqual([]);

  await chooseConsent(page, "granted");
  await expect.poll(() => traffic.flagRequests().length).toBeGreaterThan(0);
  await expect.poll(async () => (await posthogStorage(page)).localKeys.length).toBeGreaterThan(1);

  const before = await distinctId(page);
  expect(before).toBeTruthy();
  expect(before).not.toBe("$posthog_cookieless");
  await page.reload();
  await waitForAnalytics(page);
  expect(await distinctId(page)).toBe(before);
  // Channels that carry the distinct id outside before_send stay off.
  expect(traffic.urls.filter((url) => /\/logs|conversations/.test(new URL(url).pathname))).toEqual(
    []
  );
});

// The route proxy only checks that a session cookie is present; the page itself
// renders the onboarding wizard without a backend.
async function signedIn(page: import("@playwright/test").Page) {
  await page
    .context()
    .addCookies([{ name: "auth_token", value: "e2e-session", url: "http://127.0.0.1:4319" }]);
}

for (const consent of [null, "granted"] as const) {
  test(`no query string reaches PostHog (consent ${consent ?? "pending"})`, async ({ page }) => {
    if (consent) await presetConsent(page, consent);
    const traffic = await fakePostHog(page);
    await page.goto("/verify-email?token=e2e-token-9c1d&email=ada%40example.com");
    await waitForAnalytics(page);
    await page.evaluate(() =>
      (
        window as { __allsourceAnalytics?: { client?: { capture(e: string): void } | null } }
      ).__allsourceAnalytics?.client?.capture("e2e_probe")
    );

    await expect.poll(() => traffic.events.some((e) => e.event === "e2e_probe")).toBe(true);
    await expect.poll(() => traffic.events.some((e) => e.event === "$pageview")).toBe(true);
    for (const body of traffic.bodies) {
      expect(body).not.toContain("token=");
      expect(body).not.toContain("e2e-token-9c1d");
      expect(body).not.toContain("ada%40example.com");
      expect(body).not.toContain("ada@example.com");
    }
    const urlProps = traffic.events.flatMap((e) =>
      [
        e.properties.$current_url,
        e.properties.$initial_current_url,
        e.properties.$session_entry_url,
        e.$set?.$current_url,
        e.$set_once?.$initial_current_url,
      ].filter((v): v is string => typeof v === "string")
    );
    expect(urlProps.length).toBeGreaterThan(0);
    for (const value of urlProps) expect(value).not.toContain("?");
  });
}

test("a declared flag variant reaches only a consented visitor", async ({ page }) => {
  await fakePostHog(page, { "homepage-hero-cta": "docs-first" });
  await page.goto("/");
  await waitForAnalytics(page);
  await expect(page.getByRole("link", { name: /Build your first harness/ })).toBeVisible();

  await chooseConsent(page, "granted");
  await expect(page.getByRole("link", { name: /Read the docs/ })).toBeVisible();
});

test("replay records a consented visitor on onboarding only, with snippets blocked", async ({
  page,
}) => {
  await presetConsent(page, "granted");
  const traffic = await fakePostHog(page);

  await page.goto("/pricing");
  await waitForAnalytics(page);
  await page.waitForTimeout(1_500);
  expect(traffic.recorderLoads()).toEqual([]);
  expect(traffic.snapshotRequests()).toEqual([]);

  await signedIn(page);
  await page.goto("/onboarding?sdk=typescript&step=2");
  await expect(page).toHaveURL(/\/onboarding/);
  await waitForAnalytics(page);
  await expect.poll(() => traffic.recorderLoads().length, { timeout: 15_000 }).toBeGreaterThan(0);
  await expect
    .poll(
      () =>
        page.evaluate(
          () =>
            (
              window as {
                __allsourceAnalytics?: { client?: { sessionRecordingStarted(): boolean } | null };
              }
            ).__allsourceAnalytics?.client?.sessionRecordingStarted() === true
        ),
      { timeout: 15_000 }
    )
    .toBe(true);

  const unblocked = await page.evaluate(
    () =>
      Array.from(document.querySelectorAll("pre, code")).filter(
        (element) => !element.closest(".ph-no-capture")
      ).length
  );
  expect(unblocked).toBe(0);
});

test("replay never starts without consent, even on onboarding", async ({ page }) => {
  await presetConsent(page, "denied");
  const traffic = await fakePostHog(page);
  await signedIn(page);
  await page.goto("/onboarding");
  await expect(page).toHaveURL(/\/onboarding/);
  await waitForAnalytics(page);
  await page.waitForTimeout(2_000);
  expect(traffic.recorderLoads()).toEqual([]);
  expect(traffic.snapshotRequests()).toEqual([]);
});
