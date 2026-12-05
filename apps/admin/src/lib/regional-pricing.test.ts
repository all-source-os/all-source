import { describe, expect, test } from "bun:test";
import { catalogStatus, priceLabel, regionalPrices } from "./regional-pricing";

describe("regional pricing status", () => {
  const valid = {
    currency: "GBP",
    fetched_at: "2026-11-28T12:00:00Z",
    tiers: ["indie", "studio", "scale"].map((tier) => {
      const prices = regionalPrices.GBP[tier as keyof typeof regionalPrices.GBP];
      return { tier, monthly: { cents: prices[0] }, annual: { cents: prices[1] } };
    }),
  };
  test("confirms only complete matching provider prices", () => {
    expect(catalogStatus("GBP", valid)).toBe("matches");
    expect(catalogStatus("EUR", valid)).toBe("unavailable");
    expect(catalogStatus("GBP", { ...valid, tiers: valid.tiers.slice(0, 2) })).toBe("incomplete");
    expect(catalogStatus("GBP", { ...valid, fetched_at: undefined })).toBe("unavailable");
    expect(catalogStatus("GBP", { ...valid, stale: true })).toBe("stale");
  });
  test("formats approved amounts in their currencies", () => {
    expect(priceLabel(2299, "EUR")).toBe("€22.99");
    expect(priceLabel(100799, "USD")).toBe("$1,007.99");
  });
});
