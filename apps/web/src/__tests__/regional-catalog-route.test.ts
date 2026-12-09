import { NextRequest } from "next/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GET } from "@/app/api/billing/catalog/route";

vi.mock("@/lib/billing-geolocation", () => ({
  currencyForRequest: async (headers: Headers) =>
    headers.get("fly-client-ip") === "1.1.1.1" ? "EUR" : "USD",
}));

beforeEach(() => vi.stubEnv("BILLING_REGIONAL_PRICING_ENABLED", "true"));
afterEach(() => {
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
});

describe("regional catalog route", () => {
  it("keeps legacy subscribers on their provider during a staged cutover", async () => {
    vi.stubEnv("BILLING_REGIONAL_PRICING_ENABLED", "false");
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ currency: "GBP", provider: "lemonsqueezy" }))
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ currency: "GBP", tiers: [{ tier: "indie" }] }))
      );
    vi.stubGlobal("fetch", fetch);
    await GET(
      new NextRequest("https://example.com/api/billing/catalog?subscriber=1", {
        headers: { cookie: "auth_token=test" },
      })
    );
    expect(fetch.mock.calls[1]?.[0]).toContain("provider=lemonsqueezy");
  });
  it("forwards the Stripe provider so a Stripe subscriber gets Stripe prices", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(new Response(JSON.stringify({ currency: "EUR", provider: "stripe" })))
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ currency: "EUR", tiers: [{ tier: "indie" }] }))
      );
    vi.stubGlobal("fetch", fetch);
    await GET(
      new NextRequest("https://example.com/api/billing/catalog?subscriber=1", {
        headers: { cookie: "auth_token=test" },
      })
    );
    expect(fetch.mock.calls[1]?.[0]).toContain("provider=stripe");
    expect(fetch.mock.calls[1]?.[0]).toContain("currency=EUR");
  });
  it("keeps the existing catalog until regional pricing is enabled", async () => {
    vi.stubEnv("BILLING_REGIONAL_PRICING_ENABLED", "false");
    const fetch = vi
      .fn()
      .mockResolvedValue(
        new Response(JSON.stringify({ currency: "GBP", tiers: [{ tier: "indie" }] }))
      );
    vi.stubGlobal("fetch", fetch);
    const response = await GET(new NextRequest("https://example.com/api/billing/catalog"));
    expect(fetch.mock.calls[0]?.[0]).not.toContain("currency=");
    expect((await response.json()).currency).toBe("GBP");
  });
  it("requests the country currency and prevents shared caching", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValue(
        new Response(JSON.stringify({ currency: "EUR", tiers: [{ tier: "indie" }] }))
      );
    vi.stubGlobal("fetch", fetch);
    const response = await GET(
      new NextRequest("https://example.com/api/billing/catalog", {
        headers: { "fly-client-ip": "1.1.1.1" },
      })
    );
    expect(fetch.mock.calls[0]?.[0]).toContain("currency=EUR");
    expect((await response.json()).currency).toBe("EUR");
    expect(response.headers.get("cache-control")).toBe("private, no-store");
  });

  it("uses the active subscription currency instead of visitor location", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(new Response(JSON.stringify({ currency: "GBP" })))
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ currency: "GBP", tiers: [{ tier: "indie" }] }))
      );
    vi.stubGlobal("fetch", fetch);
    const response = await GET(
      new NextRequest("https://example.com/api/billing/catalog?subscriber=1", {
        headers: { "x-vercel-ip-country": "US", cookie: "auth_token=test" },
      })
    );
    expect(fetch.mock.calls[1]?.[0]).toContain("currency=GBP");
    expect((await response.json()).currency).toBe("GBP");
  });
});
