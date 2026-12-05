"use client";

import { Button } from "@allsource/ui";
import { useCallback, useEffect, useState } from "react";
import {
  type Currency,
  catalogStatus,
  priceLabel,
  type RegionalCatalog,
  regionalPrices,
  type Tier,
} from "@/lib/regional-pricing";

const currencies: Currency[] = ["GBP", "EUR", "USD"];
const tiers: Tier[] = ["indie", "studio", "scale"];
const regions: Record<Currency, string> = {
  GBP: "United Kingdom",
  EUR: "European Union",
  USD: "Rest of world",
};
const labels = {
  matches: "Matches approved prices",
  different: "Prices differ",
  incomplete: "Provider catalog incomplete",
  stale: "Verification is stale",
  unavailable: "Provider prices unavailable",
};

async function readCatalog(currency: Currency): Promise<RegionalCatalog> {
  const response = await fetch(`/api/v1/admin/billing/stripe-catalog?currency=${currency}`, {
    cache: "no-store",
    signal: AbortSignal.timeout(10_000),
  });
  if (!response.ok) throw new Error("Catalog unavailable");
  return response.json() as Promise<RegionalCatalog>;
}

export default function RegionalPricingView() {
  const [catalogs, setCatalogs] = useState<Partial<Record<Currency, RegionalCatalog>>>({});
  const [loading, setLoading] = useState(true);
  const refresh = useCallback(async () => {
    setLoading(true);
    const results = await Promise.allSettled(currencies.map(readCatalog));
    const next: Partial<Record<Currency, RegionalCatalog>> = {};
    results.forEach((result, index) => {
      const currency = currencies[index];
      if (currency && result.status === "fulfilled") next[currency] = result.value;
    });
    setCatalogs(next);
    setLoading(false);
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  return (
    <div className="space-y-8">
      <header className="flex flex-col gap-5 border-b border-border pb-7 md:flex-row md:items-end md:justify-between">
        <div className="max-w-2xl space-y-2">
          <p className="text-sm font-medium text-muted-foreground">Billing / Stakeholder view</p>
          <h1 className="text-3xl font-semibold tracking-tight">Regional pricing</h1>
          <p className="text-muted-foreground">
            Approved list prices and their current provider status. Share this page with
            stakeholders who have admin access.
          </p>
        </div>
        <Button variant="outline" onClick={() => void refresh()} disabled={loading}>
          {loading ? "Checking prices…" : "Refresh provider prices"}
        </Button>
      </header>

      <section aria-labelledby="migration-title" className="rounded-lg border border-border p-5">
        <h2 id="migration-title" className="font-semibold">
          Stripe migration
        </h2>
        <p className="mt-2 text-sm text-muted-foreground">
          Lemon Squeezy stops processing payments on 31 March 2027. Provider checks below show
          Stripe prices when configured. Checkout activation requires migration verification.
        </p>
      </section>

      <section aria-labelledby="availability-title" className="space-y-4">
        <div>
          <h2 id="availability-title" className="text-xl font-semibold">
            Provider status
          </h2>
          <p className="text-sm text-muted-foreground">
            Prices are checked against the Stripe billing catalog. Unavailable does not mean a store
            is absent.
          </p>
        </div>
        <div className="grid gap-3 md:grid-cols-3">
          {currencies.map((currency) => {
            const catalog = catalogs[currency];
            const status = catalogStatus(currency, catalog ?? null);
            return (
              <div key={currency} className="rounded-lg border border-border p-4">
                <div className="flex justify-between gap-3">
                  <h3 className="font-semibold">{regions[currency]}</h3>
                  <span className="text-sm text-muted-foreground">{currency}</span>
                </div>
                <p className="mt-3 text-sm font-medium">
                  {loading ? "Checking provider…" : labels[status]}
                </p>
                <p className="mt-1 text-xs text-muted-foreground">
                  {catalog?.fetched_at
                    ? `Last checked ${new Date(catalog.fetched_at).toLocaleString()}`
                    : "No provider check available"}
                </p>
              </div>
            );
          })}
        </div>
      </section>

      <section aria-labelledby="prices-title" className="space-y-4">
        <div>
          <h2 id="prices-title" className="text-xl font-semibold">
            Approved prices
          </h2>
          <p className="text-sm text-muted-foreground">
            Annual prices are billed once per year. Provider checkout confirms the actual amount and
            applicable tax.
          </p>
        </div>
        <div className="overflow-x-auto rounded-lg border border-border">
          <table className="w-full min-w-[640px] text-left text-sm">
            <thead className="bg-muted/40 text-muted-foreground">
              <tr>
                <th scope="col" className="p-4 font-medium">
                  Plan
                </th>
                {currencies.map((currency) => (
                  <th key={currency} scope="col" className="p-4 font-medium">
                    {regions[currency]} · {currency}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {tiers.map((tier) => (
                <tr key={tier} className="border-t border-border">
                  <th scope="row" className="p-4 font-semibold capitalize">
                    {tier}
                  </th>
                  {currencies.map((currency) => {
                    const catalog = catalogs[currency];
                    const provider =
                      catalog?.currency === currency
                        ? catalog.tiers.find((item) => item.tier === tier)
                        : undefined;
                    const approved = regionalPrices[currency][tier];
                    const different =
                      provider &&
                      (provider.monthly?.cents !== approved[0] ||
                        provider.annual?.cents !== approved[1]);
                    return (
                      <td key={currency} className="p-4">
                        <div className="font-medium tabular-nums">
                          {priceLabel(approved[0], currency)} / month
                        </div>
                        <div className="mt-1 text-muted-foreground tabular-nums">
                          {priceLabel(approved[1], currency)} / year
                        </div>
                        {different && (
                          <p className="mt-2 text-xs text-muted-foreground">
                            Provider:{" "}
                            {provider.monthly
                              ? priceLabel(provider.monthly.cents, currency)
                              : "unavailable"}{" "}
                            / month ·{" "}
                            {provider.annual
                              ? priceLabel(provider.annual.cents, currency)
                              : "unavailable"}{" "}
                            / year
                          </p>
                        )}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p className="text-sm text-muted-foreground">
          Enterprise pricing is negotiated. Geographic selection uses visitor country; existing
          subscribers remain in their original billing store.
        </p>
      </section>
    </div>
  );
}
