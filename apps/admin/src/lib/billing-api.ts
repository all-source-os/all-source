/**
 * Billing API client for the admin billing dashboard.
 *
 * Endpoints on the Control Plane:
 *   GET  /api/v1/admin/billing/revenue?range=30d|90d|1y
 *   GET  /api/v1/admin/billing/invoices?tenant_id=&status=&page=
 *   POST /api/v1/admin/billing/refund
 *   GET  /api/v1/admin/billing/dunning
 */

function getApiUrl(): string {
  if (typeof window !== "undefined") {
    // Client-side: hit the same-origin BFF proxy (src/app/api/v1/[...path]/route.ts),
    // which attaches the admin_token Bearer and forwards to the Control Plane.
    return "";
  }
  return process.env.NEXT_PUBLIC_API_URL || "http://localhost:3902";
}

// ---------------------------------------------------------------------------
// Revenue types
// ---------------------------------------------------------------------------

export type RevenueRange = "30d" | "90d" | "1y";

export interface RevenueSummary {
  mrr: number;
  arr: number;
  growth_rate: number;
  churn_rate: number;
  // MRR and ARR are list-price estimates valued in `currency`, not billed amounts.
  currency: string;
  basis: string;
  by_provider?: Record<string, ProviderRevenue>;
  trend: RevenueTrendPoint[];
}

export interface ProviderRevenue {
  mrr: number;
  arr: number;
  subscribers: number;
}

export interface RevenueTrendPoint {
  date: string;
  mrr: number;
}

// ---------------------------------------------------------------------------
// Invoice types
// ---------------------------------------------------------------------------

export type InvoiceStatus = "paid" | "pending" | "failed";

export interface Invoice {
  id: string;
  tenant_id: string;
  tenant_name: string;
  amount: number;
  currency: string;
  status: InvoiceStatus;
  created_at: string;
}

export interface InvoicesResponse {
  invoices: Invoice[];
  total: number;
  page: number;
  per_page: number;
}

// ---------------------------------------------------------------------------
// Dunning types
// ---------------------------------------------------------------------------

export interface DunningEntry {
  tenant_id: string;
  tenant_name: string;
  retry_count: number;
  last_attempt: string;
  amount_due: number;
  currency: string;
}

// ---------------------------------------------------------------------------
// Revenue API
// ---------------------------------------------------------------------------

/**
 * Coerce a possibly-wrapped API response into an array (see security-api). The
 * Control Plane wraps list responses inconsistently; a non-array makes the page's
 * `.map` crash the whole route. Always resolve to an array.
 */
function asList<T>(data: unknown, ...keys: string[]): T[] {
  if (Array.isArray(data)) return data as T[];
  if (data && typeof data === "object") {
    for (const k of [...keys, "items", "data"]) {
      const v = (data as Record<string, unknown>)[k];
      if (Array.isArray(v)) return v as T[];
    }
  }
  return [];
}

export async function fetchRevenue(range: RevenueRange): Promise<RevenueSummary> {
  const res = await fetch(`${getApiUrl()}/api/v1/admin/billing/revenue?range=${range}`, {
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(`Failed to fetch revenue: ${res.status}`);
  }
  return res.json();
}

// ---------------------------------------------------------------------------
// Invoices API
// ---------------------------------------------------------------------------

export async function fetchInvoices(params: {
  currency?: "GBP" | "EUR" | "USD";
  tenant_id?: string;
  status?: InvoiceStatus;
  page?: number;
}): Promise<InvoicesResponse> {
  const searchParams = new URLSearchParams();
  if (params.currency) searchParams.set("currency", params.currency);
  if (params.tenant_id) searchParams.set("tenant_id", params.tenant_id);
  if (params.status) searchParams.set("status", params.status);
  if (params.page) searchParams.set("page", String(params.page));

  const res = await fetch(
    `${getApiUrl()}/api/v1/admin/billing/invoices?${searchParams.toString()}`,
    { credentials: "include" }
  );
  if (!res.ok) {
    throw new Error(`Failed to fetch invoices: ${res.status}`);
  }
  const data = (await res.json()) ?? {};
  const invoices = asList<{
    id: string;
    tenant_id?: string;
    total: number;
    currency: string;
    status: InvoiceStatus;
    created_at: string;
  }>(data, "invoices").map((invoice) => ({
    ...invoice,
    tenant_id: invoice.tenant_id ?? "",
    tenant_name: invoice.tenant_id ?? "Unknown tenant",
    amount: invoice.total / 100,
  }));
  return { ...data, invoices };
}

// ---------------------------------------------------------------------------
// Refund API
// ---------------------------------------------------------------------------

export async function processRefund(invoiceId: string): Promise<void> {
  const res = await fetch(`${getApiUrl()}/api/v1/admin/billing/refund`, {
    method: "POST",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ invoice_id: invoiceId }),
  });
  if (!res.ok) {
    throw new Error(`Failed to process refund: ${res.status}`);
  }
}

// ---------------------------------------------------------------------------
// Dunning API
// ---------------------------------------------------------------------------

export async function fetchDunning(): Promise<DunningEntry[]> {
  const res = await fetch(`${getApiUrl()}/api/v1/admin/billing/dunning`, {
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(`Failed to fetch dunning entries: ${res.status}`);
  }
  const data = await res.json();
  return asList<DunningEntry>(data, "entries");
}

// ---------------------------------------------------------------------------
// Catalog API (drives the tenants plan filter so it can't drift — gap #4)
// ---------------------------------------------------------------------------

export interface CatalogTier {
  // The canonical tier id (e.g. "indie"). Matches subscription.go and the value
  // the tenant-list `plan=` filter compares against.
  tier: string;
  name?: string;
  monthly_price?: number;
  annual_price?: number;
}

/**
 * Fetch the billing catalog (canonical PAID tiers) from the Control Plane,
 * same-origin via the BFF. The `/billing/catalog` endpoint returns the
 * configured paid tiers (indie/studio/scale); the admin plan filter caps these
 * with the static `enterprise` end so it can never drift from the catalog again.
 * There is no `free` end — the product no longer sells a free plan and the
 * catalog already excludes it. Always returns an array via asList; on any
 * failure the caller falls back to the canonical static list.
 */
export async function fetchCatalog(): Promise<CatalogTier[]> {
  const res = await fetch(`${getApiUrl()}/api/v1/billing/catalog`, {
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(`Failed to fetch catalog: ${res.status}`);
  }
  const data = await res.json();
  return asList<CatalogTier>(data, "tiers", "catalog", "plans");
}

// ---------------------------------------------------------------------------
// Formatters
// ---------------------------------------------------------------------------

export function formatCurrency(amount: number, currency = "USD"): string {
  return new Intl.NumberFormat("en-US", {
    style: "currency",
    currency,
    minimumFractionDigits: 2,
  }).format(amount);
}

export function formatPercent(value: number): string {
  return `${value >= 0 ? "+" : ""}${value.toFixed(1)}%`;
}

const PROVIDER_LABELS: Record<string, string> = {
  stripe: "Stripe",
  lemonsqueezy: "Lemon Squeezy",
  comp: "Comp",
  unknown: "Unknown provider",
};

/** One "Provider $MRR" entry per payment provider, in the revenue's own currency. */
export function formatProviderRevenue(revenue: RevenueSummary): string[] {
  return Object.entries(revenue.by_provider ?? {})
    .sort(([a], [b]) => a.localeCompare(b))
    .map(
      ([provider, row]) =>
        `${PROVIDER_LABELS[provider] ?? provider} ${formatCurrency(row.mrr, revenue.currency)}`
    );
}
