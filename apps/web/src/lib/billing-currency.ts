export type BillingCurrency = "GBP" | "EUR" | "USD";

const EU_COUNTRIES = new Set([
  "AT",
  "BE",
  "BG",
  "HR",
  "CY",
  "CZ",
  "DK",
  "EE",
  "FI",
  "FR",
  "DE",
  "GR",
  "HU",
  "IE",
  "IT",
  "LV",
  "LT",
  "LU",
  "MT",
  "NL",
  "PL",
  "PT",
  "RO",
  "SK",
  "SI",
  "ES",
  "SE",
]);

export function currencyForCountry(country: string | null | undefined): BillingCurrency {
  const code = country?.trim().toUpperCase();
  if (code === "GB") return "GBP";
  return code && EU_COUNTRIES.has(code) ? "EUR" : "USD";
}
