import type { NextRequest } from "next/server";
import { currencyForRequest } from "@/lib/billing-geolocation";
import { fetchCatalog } from "@/lib/pricing-catalog";

// Client-facing proxy for the control-plane pricing catalog. The dashboard
// billing page (a client component) can't read CONTROL_PLANE_INTERNAL_URL, so it
// fetches here; the marketing /pricing page fetches `fetchCatalog()` directly in
// its server component. Do not cache an empty result after a control-plane failure.
export async function GET(request: NextRequest) {
  const regional = process.env.BILLING_REGIONAL_PRICING_ENABLED === "true";
  let currency = regional ? await currencyForRequest(request.headers) : undefined;
  let provider: string | undefined;
  let hasSubscription = false;
  if (request.nextUrl.searchParams.get("subscriber") === "1") {
    const token = request.cookies.get("auth_token")?.value;
    if (!token) return Response.json({ error: "Sign in to view billing prices" }, { status: 401 });
    try {
      const base = process.env.CONTROL_PLANE_INTERNAL_URL || "http://localhost:3901";
      const res = await fetch(`${base}/api/v1/billing/subscription-currency`, {
        headers: { authorization: `Bearer ${token}` },
        cache: "no-store",
        signal: AbortSignal.timeout(2_000),
      });
      if (!res.ok) return Response.json({ error: "Billing prices unavailable" }, { status: 503 });
      const current = (await res.json()) as {
        currency?: string;
        provider?: string;
        has_subscription?: boolean;
      };
      hasSubscription = current.has_subscription === true;
      if (current.currency) {
        if (!["GBP", "EUR", "USD"].includes(current.currency)) {
          return Response.json({ error: "Billing currency unavailable" }, { status: 503 });
        }
        currency = current.currency as typeof currency;
        provider = current.provider;
      }
    } catch {
      return Response.json({ error: "Billing prices unavailable" }, { status: 503 });
    }
  }
  if (currency === null)
    return Response.json({ error: "Billing prices unavailable" }, { status: 503 });
  const catalog = await fetchCatalog(
    currency,
    provider === "lemonsqueezy" || provider === "stripe" ? provider : undefined
  );
  return Response.json(
    { ...(catalog ?? { currency, tiers: [] }), has_subscription: hasSubscription },
    {
      headers: {
        "Cache-Control": "private, no-store",
      },
    }
  );
}
