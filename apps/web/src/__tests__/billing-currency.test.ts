import { describe, expect, it } from "vitest";
import { currencyForCountry } from "@/lib/billing-currency";

describe("currencyForCountry", () => {
  it("uses sterling for the UK and euros for EU members", () => {
    expect(currencyForCountry("GB")).toBe("GBP");
    expect(currencyForCountry("pt")).toBe("EUR");
    expect(currencyForCountry("PL")).toBe("EUR");
    expect(currencyForCountry("IE")).toBe("EUR");
  });

  it("defaults to dollars outside the EU or when location is unavailable", () => {
    expect(currencyForCountry("US")).toBe("USD");
    expect(currencyForCountry("CH")).toBe("USD");
    expect(currencyForCountry(undefined)).toBe("USD");
  });
});
