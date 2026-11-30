import { existsSync } from "node:fs";
import { isIP } from "node:net";
import { join } from "node:path";
import { type BillingCurrency, currencyForCountry } from "./billing-currency";

type CountryLookup = (ip: string) => Promise<string | undefined>;
let lookupPromise: Promise<CountryLookup | null> | undefined;

async function localLookup(): Promise<CountryLookup | null> {
  const directory = process.env.BILLING_GEOIP_DIR ?? "/app/geoip-data";
  const files = ["4-1.dat", "4-2.dat", "4-3.dat", "6-1.dat", "6-2.dat", "6-3.dat"];
  if (!files.every((file) => existsSync(join(directory, "g", file)))) return null;
  process.env.ILA_SKIP_INITIAL_RELOAD = "true";
  process.env.ILA_AUTO_UPDATE = "false";
  const geo = await import("ip-location-api");
  await geo.reload({ dataDir: directory, autoUpdate: false, ipLocationDb: "user" }, true);
  return async (ip) => (await geo.lookup(ip))?.country;
}

export async function currencyForRequest(
  headers: Headers,
  suppliedLookup?: CountryLookup
): Promise<BillingCurrency | null> {
  const ip = headers.get("fly-client-ip")?.trim();
  if (!ip || !isIP(ip)) return "USD";
  if (!suppliedLookup) lookupPromise ??= localLookup();
  const result = await Promise.allSettled([
    suppliedLookup ? Promise.resolve(suppliedLookup) : lookupPromise,
  ]);
  const lookup = result[0]?.status === "fulfilled" ? result[0].value : null;
  if (!lookup) {
    lookupPromise = undefined;
    return null;
  }
  const country = await Promise.allSettled([lookup(ip)]);
  if (country[0]?.status !== "fulfilled") return null;
  return currencyForCountry(country[0].value);
}
