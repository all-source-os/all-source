import { afterEach, expect, test } from "bun:test";
import { fetchInvoices, formatProviderRevenue, type RevenueSummary } from "./billing-api";

const originalFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = originalFetch;
});

test("invoices request the selected store and render provider totals in major units", async () => {
  let requested = "";
  globalThis.fetch = (async (input: string | URL | Request) => {
    requested = String(input);
    return Response.json({
      invoices: [
        {
          id: "1",
          tenant_id: "tenant",
          total: 2299,
          currency: "EUR",
          status: "paid",
          created_at: "2026-11-11",
        },
      ],
      total: 1,
      page: 1,
    });
  }) as typeof fetch;
  const result = await fetchInvoices({ currency: "EUR" });
  expect(requested).toContain("currency=EUR");
  expect(result.invoices[0]?.amount).toBe(22.99);
  expect(result.invoices[0]?.currency).toBe("EUR");
});

test("provider revenue lines are labelled by provider and carry the revenue currency", () => {
  const revenue = {
    mrr: 98,
    arr: 1176,
    growth_rate: 0,
    churn_rate: 0,
    currency: "GBP",
    basis: "list_price",
    by_provider: {
      stripe: { mrr: 19, arr: 228, subscribers: 1 },
      lemonsqueezy: { mrr: 79, arr: 948, subscribers: 1 },
    },
    trend: [],
  } satisfies RevenueSummary;
  expect(formatProviderRevenue(revenue)).toEqual(["Lemon Squeezy £79.00", "Stripe £19.00"]);
});

test("provider revenue lines are empty when the control plane sends no split", () => {
  const revenue = {
    mrr: 0,
    arr: 0,
    growth_rate: 0,
    churn_rate: 0,
    currency: "USD",
    basis: "list_price",
    trend: [],
  } satisfies RevenueSummary;
  expect(formatProviderRevenue(revenue)).toEqual([]);
});
