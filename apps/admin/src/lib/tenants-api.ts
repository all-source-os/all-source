/**
 * Tenants API client for the admin dashboard.
 *
 * Fetches data from the Control Plane admin endpoint:
 *   GET /api/v1/admin/tenants?search=&plan=&status=&page=&per_page=
 */

function getApiUrl(): string {
  if (typeof window !== "undefined") {
    // Client-side: hit the same-origin BFF proxy (src/app/api/v1/[...path]/route.ts),
    // which attaches the admin_token Bearer and forwards to the Control Plane.
    return "";
  }
  return process.env.NEXT_PUBLIC_API_URL || "http://localhost:3902";
}

/**
 * Coerce a possibly-wrapped API response into an array (the shared §6 pattern —
 * see security-api.ts:26 / billing-api.ts:84). The Control Plane wraps list
 * responses inconsistently ({members:[…]}, {items}, {data}, or a bare array, and
 * sometimes a null); a non-array reaching a page's `.map` crashes the whole route
 * ("x.map is not a function"). Always resolve to an array.
 */
export function asList<T>(data: unknown, ...keys: string[]): T[] {
  if (Array.isArray(data)) return data as T[];
  if (data && typeof data === "object") {
    for (const k of [...keys, "items", "data"]) {
      const v = (data as Record<string, unknown>)[k];
      if (Array.isArray(v)) return v as T[];
    }
  }
  return [];
}

// Canonical subscription tiers (Control Plane authority — subscription.go).
// The CP filters the tenant list by exact case-insensitive match against these
// stored tier strings, so the admin filter MUST use the same names. The retired
// 010 aliases (starter/pro/growth/team) match nothing and are gone.
export type TenantPlan = "free" | "indie" | "studio" | "scale" | "enterprise";
export type TenantStatus = "active" | "suspended" | "archived";

// The CP list DTO emits `plan` as a bare tier string ("studio"); the DETAIL DTO
// emits it as an object {name, tier} (and `subscription.plan` may be either, or
// null). Rendering the object directly as a React child throws Minified React
// error #31 ("objects are not valid as a React child, found object with keys
// {name, tier}") — which crashed the whole tenant 360 page. Every plan render
// site MUST go through planLabel(); never render a plan value raw (resilience §6).
export type PlanLike = TenantPlan | { name?: string; tier?: string } | string | null | undefined;

export function planLabel(plan: PlanLike): string {
  if (plan == null) return "—";
  if (typeof plan === "string") return plan;
  // tier is the canonical id (matches TenantPlan + the `capitalize` styling); name is the fallback.
  return plan.tier ?? plan.name ?? "—";
}

export interface Tenant {
  id: string;
  name: string;
  plan: PlanLike;
  status: TenantStatus;
  // Per-tenant counts emitted by the CP list/detail DTOs under the SINGULAR
  // canonical field names `event_count` / `member_count` (prompt 033). The
  // earlier plural `events_count`/`members_count` never deserialized and always
  // rendered 0. Optional + guarded with `?? 0` at every render site (§6).
  event_count?: number;
  member_count?: number;
  created_at: string;
}

export interface TenantsResponse {
  tenants: Tenant[];
  total: number;
  page: number;
  per_page: number;
  _links: {
    self: string;
    next?: string;
    prev?: string;
  };
}

export interface FetchTenantsParams {
  search?: string;
  plan?: TenantPlan | "";
  status?: TenantStatus | "";
  page?: number;
  per_page?: number;
}

// ── Detail types ──────────────────────────────────────────────────────

export interface TenantMember {
  id: string;
  email: string;
  role: string;
  joined_at: string;
}

export interface TenantSubscription {
  plan: PlanLike;
  started_at: string;
  current_period_end: string;
  // Optional billing-state fields the 360 surfaces when the CP detail carries
  // them (admin_tenant_dto.go SubscriptionInfo). All optional + guarded.
  status?: string;
  provider?: string;
  renews_at?: string;
  dunning_state?: string;
  grandfathered?: boolean;
  grandfather_until?: string;
}

export interface TenantQuotas {
  event_limit: number;
  query_limit: number;
  storage_limit_mb: number;
}

/**
 * An API key surfaced on the tenant 360 (Pillar A — API keys section). The CP
 * detail may include the tenant's keys; the canonical role string MUST be
 * `serviceaccount` (no underscore) — a drifted `service_account` silently 403s
 * every key (MEMORY: API-key role string contract). All fields optional/guarded.
 */
export interface ApiKeyInfo {
  id: string;
  name?: string;
  role?: string;
  created_at?: string;
  last_used_at?: string;
}

export interface TenantDetail extends Tenant {
  description?: string;
  home_region?: string;
  quotas: TenantQuotas;
  members: TenantMember[];
  api_keys?: ApiKeyInfo[];
  subscription: TenantSubscription;
  audit_log: AuditEntry[];
}

export interface AuditEntry {
  id: string;
  action: string;
  actor: string;
  timestamp: string;
  details?: string;
}

// ── Usage types ───────────────────────────────────────────────────────

export interface DailyUsagePoint {
  date: string;
  events: number;
}

export interface TenantUsage {
  events_ingested: number;
  queries_run: number;
  storage_used_mb: number;
  event_limit: number;
  query_limit: number;
  storage_limit_mb: number;
  daily: DailyUsagePoint[];
}

// ── Detail fetchers ───────────────────────────────────────────────────

export async function fetchTenantDetail(id: string): Promise<TenantDetail> {
  const url = `${getApiUrl()}/api/v1/admin/tenants/${id}`;
  const res = await fetch(url, { credentials: "include" });
  if (!res.ok) {
    throw new Error(`Failed to fetch tenant detail: ${res.status}`);
  }
  const data = (await res.json()) ?? {};
  // Guard every list field so a wrapped/null payload can't crash the 360's .map (§6).
  return {
    ...data,
    members: asList<TenantMember>(data, "members"),
    api_keys: asList<ApiKeyInfo>(data, "api_keys", "keys"),
    audit_log: asList<AuditEntry>(data, "audit_log", "audit", "events"),
  };
}

export interface TenantMembersView {
  count: number;
  rows: TenantMember[];
  /** The CP counted members but could not list them (Core unreachable). */
  listUnavailable: boolean;
}

/**
 * One member count for the Identity row and the Members card. The CP detail
 * lists `members` beside `member_count`; when Core could not answer, the count
 * falls back to the metadata mirror and the list comes back empty.
 */
export function tenantMembersView(
  tenant: Pick<TenantDetail, "members" | "member_count">
): TenantMembersView {
  const rows = asList<TenantMember>(tenant.members);
  const count = tenant.member_count ?? rows.length;
  return { count, rows, listUnavailable: rows.length === 0 && count > 0 };
}

// ── Per-tenant invoices (Pillar A — Subscription/billing section) ─────────
// Same-origin BFF read of the existing admin billing endpoint, filtered to this
// tenant. Mirrors billing-api.ts fetchInvoices but scoped + array-guarded so the
// 360 can show the tenant's recent invoices without importing the billing page.

export interface TenantInvoice {
  id: string;
  amount: number;
  currency: string;
  status: string;
  created_at: string;
}

export async function fetchTenantInvoices(id: string): Promise<TenantInvoice[]> {
  const url = `${getApiUrl()}/api/v1/admin/billing/invoices?tenant_id=${encodeURIComponent(id)}`;
  const res = await fetch(url, { credentials: "include" });
  if (!res.ok) {
    throw new Error(`Failed to fetch tenant invoices: ${res.status}`);
  }
  const data = (await res.json()) ?? {};
  return asList<TenantInvoice>(data, "invoices");
}

export async function fetchTenantUsage(id: string): Promise<TenantUsage> {
  const url = `${getApiUrl()}/api/v1/admin/tenants/${id}/usage`;
  const res = await fetch(url, { credentials: "include" });
  if (!res.ok) {
    throw new Error(`Failed to fetch tenant usage: ${res.status}`);
  }
  // The CP /usage payload uses Core-side names (event_count, query_count,
  // storage_bytes, daily_usage) and bytes; the UI type expects events_ingested /
  // queries_run / storage_used_mb / event_limit / daily. Map them here — passing
  // the raw payload through (the old behaviour) left every field undefined, which
  // is why the Usage-trends cards rendered 0 despite real metered counts (§6).
  const raw = (await res.json()) ?? {};
  const BYTES_PER_MB = 1024 * 1024;
  const dailySrc = Array.isArray(raw.daily_usage) ? raw.daily_usage : [];
  return {
    events_ingested: raw.event_count ?? 0,
    queries_run: raw.query_count ?? 0,
    storage_used_mb: Math.round((raw.storage_bytes ?? 0) / BYTES_PER_MB),
    event_limit: raw.event_limit ?? 0,
    query_limit: raw.query_limit ?? 0,
    storage_limit_mb: raw.storage_limit_mb ?? 0,
    daily: dailySrc.map((d: { date?: string; events_ingested?: number }) => ({
      date: d?.date ?? "",
      events: d?.events_ingested ?? 0,
    })),
  };
}

export async function updateTenantQuotas(id: string, quotas: TenantQuotas): Promise<void> {
  const url = `${getApiUrl()}/api/v1/admin/tenants/${id}/quotas`;
  const res = await fetch(url, {
    method: "PUT",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(quotas),
  });
  if (!res.ok) {
    throw new Error(`Failed to update quotas: ${res.status}`);
  }
}

// ── Operator plan assignment ──────────────────────────────────────────
// Route: apps/control-plane/tenant_plan_admin.go. Core funds egress from the
// plan for free/indie/studio/scale only; enterprise needs an explicit allowance.

export const PLAN_TIERS: TenantPlan[] = ["free", "indie", "studio", "scale", "enterprise"];

export function planNeedsEgressAllowance(tier: TenantPlan): boolean {
  return tier === "enterprise";
}

/** Core's configure limit, in bytes. */
export const MAX_EGRESS_BYTES = 100_000_000_000_000;

/** Whole gigabytes (10^9 bytes) to bytes, or an error message. */
export function egressGbToBytes(text: string): number | string {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) return "Egress allowance must be a whole number of GB.";
  const bytes = Number(trimmed) * 1_000_000_000;
  if (bytes <= 0) return "Egress allowance must be at least 1 GB.";
  if (bytes > MAX_EGRESS_BYTES) return "Egress allowance must be at most 100,000 GB.";
  return bytes;
}

export interface SetTenantPlanRequest {
  tier: TenantPlan;
  egressIncludedBytes?: number;
}

export async function setTenantPlan(id: string, request: SetTenantPlanRequest): Promise<void> {
  const res = await fetch(`${getApiUrl()}/api/v1/admin/tenants/${encodeURIComponent(id)}/plan`, {
    method: "PUT",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      tier: request.tier,
      ...(request.egressIncludedBytes !== undefined
        ? { egress_included_bytes: request.egressIncludedBytes }
        : {}),
    }),
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "set plan"));
  }
}

export async function suspendTenant(id: string): Promise<void> {
  const url = `${getApiUrl()}/api/v1/admin/tenants/${id}/suspend`;
  const res = await fetch(url, {
    method: "POST",
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(`Failed to suspend tenant: ${res.status}`);
  }
}

export async function unsuspendTenant(id: string): Promise<void> {
  const url = `${getApiUrl()}/api/v1/admin/tenants/${id}/unsuspend`;
  const res = await fetch(url, {
    method: "POST",
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(`Failed to unsuspend tenant: ${res.status}`);
  }
}

// ── Registered client keys (operator-only ES256 registration) ─────────
// Routes: apps/control-plane/client_keys_admin.go. The tenant owner manages the
// same stream from the dashboard (ADR-022); these are the operator override.

/** The managed key scopes the Control Plane accepts (managed_keys.go validKeyScopes). */
export const CLIENT_KEY_SCOPES = [
  "events:read",
  "events:write",
  "queries:execute",
  "projections:read",
  "projections:write",
  "schemas:read",
  "schemas:write",
] as const;

export type ClientKeyScope = (typeof CLIENT_KEY_SCOPES)[number];

export interface PublicJwk {
  kty: "EC";
  crv: "P-256";
  x: string;
  y: string;
}

export interface ClientKey {
  kid: string;
  revoked: boolean;
  invalid: boolean;
  active: boolean;
  client_id?: string;
  alg?: string;
  role?: string;
  scopes?: string[];
  created_at?: string;
  created_by?: string;
  revoked_at?: string;
  revoked_by?: string;
  jwk?: PublicJwk;
  source?: "operator" | "owner" | "key" | "jwks";
  registered_by_kid?: string;
  cascade_of?: string;
  /** Active kids reachable through registered_by_kid, revoked links included. */
  descendants?: string[];
}

export interface ClientKeyList {
  keys: ClientKey[];
  eventCount: number | null;
}

export type ClientKeyState = "active" | "revoked" | "invalid" | "inactive";

export function clientKeyState(key: ClientKey): ClientKeyState {
  if (key.revoked) return "revoked";
  if (key.invalid) return "invalid";
  return key.active ? "active" : "inactive";
}

export interface RegisterClientKeyRequest {
  client_id: string;
  jwk: PublicJwk;
  scopes: string[];
}

export interface RegisterClientKeyResult {
  kid: string;
  tenant_id: string;
  client_id: string;
  already_registered?: boolean;
  alg?: string;
  role?: string;
  scopes?: string[];
}

export interface RevokeClientKeyResult {
  kid: string;
  tenant_id: string;
  revoked_at?: string;
  already_revoked?: boolean;
  cascaded: string[];
}

const BASE64URL_32_BYTES = /^[A-Za-z0-9_-]{43}$/;

/**
 * Parse an operator-pasted JWK into the public members the register route
 * takes. Refuses a private JWK (one with `d`) before it leaves the browser.
 * The Control Plane still checks the point is on the curve.
 */
export function parsePublicJwk(text: string): PublicJwk {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error("The JWK is not valid JSON.");
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new Error("The JWK must be a JSON object.");
  }
  const jwk = value as Record<string, unknown>;
  if ("d" in jwk) {
    throw new Error("This is a private JWK. Paste the public key only (no d member).");
  }
  if (jwk.kty !== "EC" || jwk.crv !== "P-256") {
    throw new Error("The JWK must be a P-256 key: kty EC, crv P-256.");
  }
  if (
    typeof jwk.x !== "string" ||
    typeof jwk.y !== "string" ||
    !BASE64URL_32_BYTES.test(jwk.x) ||
    !BASE64URL_32_BYTES.test(jwk.y)
  ) {
    throw new Error("The JWK x and y must each be 32 bytes, base64url without padding.");
  }
  return { kty: "EC", crv: "P-256", x: jwk.x, y: jwk.y };
}

/** Prefer the Control Plane's `{error, message}` body over the bare status. */
async function clientKeyError(res: Response, action: string): Promise<string> {
  try {
    const data = await res.json();
    if (data && typeof data === "object") {
      if (typeof data.message === "string" && data.message) {
        return `Failed to ${action}: ${data.message}`;
      }
      if (typeof data.error === "string" && data.error) {
        return `Failed to ${action}: ${data.error}`;
      }
    }
  } catch {
    // non-JSON body: fall through to the status-only message
  }
  return `Failed to ${action}: ${res.status}`;
}

function clientKeysUrl(tenantId: string, kid?: string): string {
  const base = `${getApiUrl()}/api/v1/admin/tenants/${encodeURIComponent(tenantId)}/client-keys`;
  return kid ? `${base}/${encodeURIComponent(kid)}` : base;
}

export async function fetchClientKeys(tenantId: string): Promise<ClientKeyList> {
  const res = await fetch(clientKeysUrl(tenantId), { credentials: "include" });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "load client keys"));
  }
  const data = (await res.json()) ?? {};
  return {
    keys: asList<ClientKey>(data, "client_keys").map((key) => ({
      ...key,
      descendants: asList<string>(key.descendants).filter((kid) => typeof kid === "string"),
    })),
    eventCount: typeof data.event_count === "number" ? data.event_count : null,
  };
}

export async function registerClientKey(
  tenantId: string,
  request: RegisterClientKeyRequest
): Promise<RegisterClientKeyResult> {
  const res = await fetch(clientKeysUrl(tenantId), {
    method: "POST",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      client_id: request.client_id,
      jwk: request.jwk,
      scopes: request.scopes,
    }),
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "register client key"));
  }
  return res.json();
}

/**
 * `cascade` omitted lets the Control Plane default it: true for an active kid,
 * false for a revoked one.
 */
export async function revokeClientKey(
  tenantId: string,
  kid: string,
  cascade?: boolean
): Promise<RevokeClientKeyResult> {
  const query = cascade === undefined ? "" : `?cascade=${cascade}`;
  const res = await fetch(`${clientKeysUrl(tenantId, kid)}${query}`, {
    method: "DELETE",
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "revoke client key"));
  }
  const data = (await res.json()) ?? {};
  return { ...data, cascaded: asList<string>(data, "cascaded") };
}

// ── Owner invitation (ADR-022 §4) ─────────────────────────────────────
// For a tenant with no team administrator. The token is shown once and handed
// to the new owner out of band; it is accepted through the dashboard join flow.

export interface OwnerInvitation {
  token: string;
  email: string;
  expires_at: string;
}

function ownerInvitationsUrl(tenantId: string): string {
  return `${getApiUrl()}/api/v1/admin/tenants/${encodeURIComponent(tenantId)}/owner-invitations`;
}

export async function issueOwnerInvitation(
  tenantId: string,
  email: string
): Promise<OwnerInvitation> {
  const res = await fetch(ownerInvitationsUrl(tenantId), {
    method: "POST",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email: email.trim().toLowerCase() }),
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "issue owner invitation"));
  }
  const data = (await res.json()) ?? {};
  if (typeof data.token !== "string" || !data.token) {
    throw new Error("Failed to issue owner invitation: no token returned");
  }
  return {
    token: data.token,
    email: String(data.email ?? ""),
    expires_at: String(data.expires_at ?? ""),
  };
}

/** Removes every pending operator-issued invitation; answers how many went. */
export async function withdrawOwnerInvitations(tenantId: string): Promise<number> {
  const res = await fetch(ownerInvitationsUrl(tenantId), {
    method: "DELETE",
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "withdraw owner invitations"));
  }
  if (res.status === 204) return 0;
  const data = (await res.json().catch(() => null)) ?? {};
  return typeof data.withdrawn === "number" ? data.withdrawn : 0;
}

// ── JWKS client key source (ADR-022 §3) ───────────────────────────────
// Routes: apps/control-plane/client_key_jwks.go. The Control Plane fetches the
// tenant service's JWKS on a schedule and registers its keys; the operator
// routes share validation, storage and sync spacing with the owner routes.

export interface ClientKeySource {
  jwks_uri: string;
  client_id: string;
  scopes: string[];
  revoke_missing: boolean;
  updated_by?: string;
  updated_at?: string;
}

export interface ClientKeySyncResult {
  at?: string;
  outcome?: string;
  /** Every kid the document carried on this sync. */
  kids?: string[];
  registered?: string[];
  revoked?: string[];
  deferred?: string[];
  skipped?: { kid?: string; reason?: string }[];
}

export interface ClientKeySourceStatus {
  next_due_at?: string;
  running_until?: string;
  last?: ClientKeySyncResult | null;
}

export interface ClientKeySourceView {
  source: ClientKeySource | null;
  status: ClientKeySourceStatus | null;
}

function clientKeySourceUrl(tenantId: string, sync = false): string {
  const base = `${getApiUrl()}/api/v1/admin/tenants/${encodeURIComponent(tenantId)}/client-key-source`;
  return sync ? `${base}/sync` : base;
}

function sourceView(data: unknown): ClientKeySourceView {
  const body = (data && typeof data === "object" ? data : {}) as Record<string, unknown>;
  const source =
    body.source && typeof body.source === "object" ? (body.source as ClientKeySource) : null;
  const status =
    body.status && typeof body.status === "object" ? (body.status as ClientKeySourceStatus) : null;
  return {
    source: source ? { ...source, scopes: asList<string>(source.scopes) } : null,
    status,
  };
}

export async function fetchClientKeySource(tenantId: string): Promise<ClientKeySourceView> {
  const res = await fetch(clientKeySourceUrl(tenantId), { credentials: "include" });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "load JWKS source"));
  }
  return sourceView(await res.json());
}

export async function setClientKeySource(
  tenantId: string,
  source: Pick<ClientKeySource, "jwks_uri" | "client_id" | "scopes" | "revoke_missing">
): Promise<ClientKeySource> {
  const res = await fetch(clientKeySourceUrl(tenantId), {
    method: "PUT",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      jwks_uri: source.jwks_uri,
      client_id: source.client_id,
      scopes: source.scopes,
      revoke_missing: source.revoke_missing,
    }),
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "save JWKS source"));
  }
  const view = sourceView(await res.json());
  if (!view.source) {
    throw new Error("Failed to save JWKS source: no source returned");
  }
  return view.source;
}

export async function syncClientKeySource(tenantId: string): Promise<ClientKeySourceStatus> {
  const res = await fetch(clientKeySourceUrl(tenantId, true), {
    method: "POST",
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "sync JWKS source"));
  }
  return sourceView(await res.json()).status ?? {};
}

/** Stops syncing. Keys the source registered stay until revoked. */
export async function deleteClientKeySource(tenantId: string): Promise<void> {
  const res = await fetch(clientKeySourceUrl(tenantId), {
    method: "DELETE",
    credentials: "include",
  });
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "stop JWKS source"));
  }
}

// ── Create ────────────────────────────────────────────────────────────
// POST /api/v1/admin/tenants, the tenant create handler on the operator group.
// The plan is not part of creation; a new tenant starts without a subscription.

export interface CreateTenantRequest {
  id: string;
  name: string;
  description?: string;
}

/** Mirrors the Control Plane's teamTenantPattern, which the admin create route enforces. */
const TENANT_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;

export function tenantIdProblem(id: string): string | null {
  if (id === "") return "Tenant id is required.";
  if (id.length > 128) return "Tenant id must be at most 128 characters.";
  if (!TENANT_ID_PATTERN.test(id)) {
    return "Tenant id may use letters, digits, - and _, and must start with a letter or digit.";
  }
  return null;
}

export async function createTenant(request: CreateTenantRequest): Promise<Tenant> {
  const res = await fetch(`${getApiUrl()}/api/v1/admin/tenants`, {
    method: "POST",
    credentials: "include",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      id: request.id,
      name: request.name,
      ...(request.description ? { description: request.description } : {}),
    }),
  });
  if (res.status === 409) {
    throw new Error(`Failed to create tenant: a tenant with id ${request.id} already exists`);
  }
  if (!res.ok) {
    throw new Error(await clientKeyError(res, "create tenant"));
  }
  return res.json();
}

// ── List fetcher ──────────────────────────────────────────────────────

export async function fetchTenants(params: FetchTenantsParams = {}): Promise<TenantsResponse> {
  const searchParams = new URLSearchParams();

  if (params.search) searchParams.set("search", params.search);
  if (params.plan) searchParams.set("plan", params.plan);
  if (params.status) searchParams.set("status", params.status);
  if (params.page) searchParams.set("page", String(params.page));
  if (params.per_page) searchParams.set("per_page", String(params.per_page));

  const qs = searchParams.toString();
  const url = `${getApiUrl()}/api/v1/admin/tenants${qs ? `?${qs}` : ""}`;

  const res = await fetch(url, { credentials: "include" });
  if (!res.ok) {
    throw new Error(`Failed to fetch tenants: ${res.status}`);
  }
  return res.json();
}
