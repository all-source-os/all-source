import { afterEach, expect, test } from "bun:test";
import { fetchInvoices } from "./billing-api";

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
