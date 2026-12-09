import { expect, it } from "vitest";
import { currencyForRequest } from "@/lib/billing-geolocation";

it("uses the Fly client address and maps its country to billing currency", async () => {
  const headers = new Headers({ "fly-client-ip": "8.8.8.8", "x-vercel-ip-country": "US" });
  expect(await currencyForRequest(headers, async () => "GB")).toBe("GBP");
  expect(await currencyForRequest(headers, async () => "PT")).toBe("EUR");
  expect(await currencyForRequest(headers, async () => "US")).toBe("USD");
});

it("defaults to USD when IP or country is unavailable", async () => {
  expect(await currencyForRequest(new Headers(), async () => "GB")).toBe("USD");
  expect(
    await currencyForRequest(new Headers({ "fly-client-ip": "invalid" }), async () => "GB")
  ).toBe("USD");
  expect(
    await currencyForRequest(new Headers({ "fly-client-ip": "8.8.8.8" }), async () => undefined)
  ).toBe("USD");
});

it.runIf(Boolean(process.env.BILLING_GEOIP_DIR))(
  "resolves real IPv4 and IPv6 addresses from the local database",
  async () => {
    expect(await currencyForRequest(new Headers({ "fly-client-ip": "81.2.69.142" }))).toBe("GBP");
    expect(await currencyForRequest(new Headers({ "fly-client-ip": "194.65.3.21" }))).toBe("EUR");
    expect(await currencyForRequest(new Headers({ "fly-client-ip": "2001:4860:4860::8888" }))).toBe(
      "USD"
    );
  }
);

it("withholds prices when country lookup fails", async () => {
  const headers = new Headers({ "fly-client-ip": "8.8.8.8" });
  expect(
    await currencyForRequest(headers, async () => {
      throw new Error("lookup failed");
    })
  ).toBeNull();
});
