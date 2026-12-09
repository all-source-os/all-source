export const regionalPrices = {
  GBP: { indie: [1899, 18199], studio: [7899, 75799], scale: [29899, 286999] },
  EUR: { indie: [2299, 21999], studio: [9499, 90999], scale: [35999, 345599] },
  USD: { indie: [2499, 23999], studio: [10499, 100799], scale: [39999, 383999] },
} as const;

export type Currency = keyof typeof regionalPrices;
export type Tier = keyof (typeof regionalPrices)["GBP"];
export type RegionalCatalog = {
  currency: string;
  fetched_at?: string;
  stale?: boolean;
  tiers: { tier: string; monthly?: { cents: number }; annual?: { cents: number } }[];
};

export function catalogStatus(currency: Currency, catalog: RegionalCatalog | null) {
  if (
    !catalog ||
    catalog.currency !== currency ||
    !catalog.tiers?.length ||
    !catalog.fetched_at ||
    !Number.isFinite(Date.parse(catalog.fetched_at))
  )
    return "unavailable";
  if (catalog.stale) return "stale";
  if (
    !(Object.keys(regionalPrices[currency]) as Tier[]).every((tier) => {
      const entry = catalog.tiers.find((item) => item.tier === tier);
      return (
        Number.isSafeInteger(entry?.monthly?.cents) && Number.isSafeInteger(entry?.annual?.cents)
      );
    })
  )
    return "incomplete";
  const matches = (Object.keys(regionalPrices[currency]) as Tier[]).every((tier) => {
    const entry = catalog.tiers.find((item) => item.tier === tier);
    return (
      entry?.monthly?.cents === regionalPrices[currency][tier][0] &&
      entry?.annual?.cents === regionalPrices[currency][tier][1]
    );
  });
  return matches ? "matches" : "different";
}

export function priceLabel(cents: number, currency: Currency): string {
  return new Intl.NumberFormat("en", { style: "currency", currency }).format(cents / 100);
}
