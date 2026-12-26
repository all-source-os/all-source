// Browser client for /api/client-keys (ADR-022 owner routes). The Next route
// adds the tenant from the session; nothing here names a tenant.

export const CLIENT_KEY_SCOPES = [
  "events:read",
  "events:write",
  "queries:execute",
  "projections:read",
  "projections:write",
  "schemas:read",
  "schemas:write",
] as const;

export const HISTORY_BUDGET = 900;

export type KeySource = "operator" | "owner" | "key" | "jwks";

export interface ClientKey {
  kid: string;
  active: boolean;
  revoked: boolean;
  invalid: boolean;
  client_id?: string;
  scopes?: string[];
  created_at?: string;
  created_by?: string;
  revoked_at?: string;
  revoked_by?: string;
  source?: KeySource;
  registered_by_kid?: string;
  cascade_of?: string;
  descendants?: string[];
}

export interface ClientKeyList {
  eventCount: number;
  keys: ClientKey[];
}

export interface PublicJwk {
  kty: "EC";
  crv: "P-256";
  x: string;
  y: string;
  kid?: string;
}

export interface RegisterResult {
  kid: string;
  client_id: string;
  scopes?: string[];
  already_registered?: boolean;
}

export interface RevokeResult {
  kid: string;
  revoked_at?: string;
  already_revoked?: boolean;
  cascaded: string[];
}

export interface JwksSource {
  jwks_uri: string;
  client_id: string;
  scopes: string[];
  revoke_missing: boolean;
  updated_at?: string;
}

export interface SyncStatus {
  at?: string;
  outcome?: string;
  registered: string[];
  revoked: string[];
  deferred: string[];
  skipped: number;
  nextDueAt?: string;
}

export interface SourceState {
  source: JwksSource | null;
  status: SyncStatus | null;
}

export class ClientKeyError extends Error {
  constructor(
    readonly code: string,
    readonly status: number,
    message: string
  ) {
    super(message);
  }
}

// Plain-English copy per Control Plane code. Unmapped codes get a fixed
// sentence: the upstream text is never shown.
const MESSAGES: Record<string, string> = {
  owner_required:
    "Only this workspace's team administrator can manage client keys. If the workspace has no administrator, a platform operator can send you an owner invitation.",
  session_required: "Your session has ended. Sign in again to manage client keys.",
  cross_origin: "Open this page from your workspace and try again.",
  invalid_jwk: "The public key is not a valid P-256 JWK.",
  private_key_refused: "That JWK contains a private key. Paste the public key only.",
  invalid_client_id: "The client id is not valid. Use 1 to 200 letters, digits or . _ @ : / -",
  invalid_scopes: "Choose at least one supported scope.",
  invalid_source: "The JWKS URL must be an https address with a host name.",
  invalid_request: "The request was not accepted. Check the form and try again.",
  kid_revoked:
    "This key was revoked before and cannot be registered again. Generate a new keypair.",
  kid_conflict:
    "This key is already registered with a different client or scopes. Generate a new keypair.",
  key_history_full:
    "This workspace has reached its client-key history limit. Revocations still work; contact support to raise the limit.",
  key_write_rate: "Too many key changes in the last 24 hours. Try again later.",
  authority_conflict: "Another change to these keys landed at the same time. Try again.",
  authority_invalid:
    "The key history for this workspace could not be read. Contact support; registered keys are unaffected.",
  authority_unavailable: "The key service is briefly unavailable. Try again in a few seconds.",
  source_limit: "The JWKS source service is full. Contact support.",
  sync_too_soon: "A sync ran less than a minute ago. Wait a minute and sync again.",
  sync_in_progress: "A sync of this source is already running. Try again in a minute.",
  unavailable: "The key service could not be reached. Try again.",
  not_found: "That action is not available.",
};

export function errorMessage(code: string): string {
  return MESSAGES[code] ?? "The request could not be completed. Try again, or contact support.";
}

async function call<T>(path: string, init: RequestInit = {}): Promise<T> {
  let response: Response;
  try {
    response = await fetch(`/api/client-keys${path}`, {
      ...init,
      credentials: "same-origin",
      headers: init.body ? { "content-type": "application/json" } : undefined,
    });
  } catch {
    throw new ClientKeyError("unavailable", 0, errorMessage("unavailable"));
  }
  if (response.status === 204) return undefined as T;
  const data = await response.json().catch(() => null);
  if (!response.ok) {
    const code = typeof data?.error?.code === "string" ? data.error.code : "request_failed";
    throw new ClientKeyError(code, response.status, errorMessage(code));
  }
  return data as T;
}

const strings = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : [];

export async function listClientKeys(): Promise<ClientKeyList> {
  const data = await call<{ event_count?: unknown; client_keys?: unknown }>("");
  const keys = Array.isArray(data?.client_keys) ? (data.client_keys as ClientKey[]) : [];
  return {
    eventCount: typeof data?.event_count === "number" ? data.event_count : 0,
    keys: keys.map((key) => ({ ...key, descendants: strings(key.descendants) })),
  };
}

export function registerClientKey(body: {
  client_id: string;
  jwk: PublicJwk;
  scopes: string[];
}): Promise<RegisterResult> {
  return call<RegisterResult>("", { method: "POST", body: JSON.stringify(body) });
}

export async function revokeClientKey(kid: string, cascade: boolean): Promise<RevokeResult> {
  const data = await call<RevokeResult>(`/${encodeURIComponent(kid)}?cascade=${cascade}`, {
    method: "DELETE",
  });
  return { ...data, cascaded: strings(data?.cascaded) };
}

function parseStatus(raw: unknown): SyncStatus | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  const last = (record.last ?? record) as Record<string, unknown>;
  return {
    at: typeof last.at === "string" ? last.at : undefined,
    outcome: typeof last.outcome === "string" ? last.outcome : undefined,
    registered: strings(last.registered),
    revoked: strings(last.revoked),
    deferred: strings(last.deferred),
    skipped: Array.isArray(last.skipped) ? last.skipped.length : 0,
    nextDueAt: typeof record.next_due_at === "string" ? record.next_due_at : undefined,
  };
}

function parseSource(raw: unknown): JwksSource | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  if (typeof record.jwks_uri !== "string") return null;
  return {
    jwks_uri: record.jwks_uri,
    client_id: typeof record.client_id === "string" ? record.client_id : "",
    scopes: strings(record.scopes),
    revoke_missing: record.revoke_missing === true,
    updated_at: typeof record.updated_at === "string" ? record.updated_at : undefined,
  };
}

/** Accepts `{source, status}` or the source fields at the top level. */
export function parseSourceState(data: unknown): SourceState {
  if (!data || typeof data !== "object") return { source: null, status: null };
  const record = data as Record<string, unknown>;
  const source = parseSource("source" in record ? record.source : record);
  return { source, status: source ? parseStatus(record.status) : null };
}

export async function getSource(): Promise<SourceState> {
  try {
    return parseSourceState(await call<unknown>("/source"));
  } catch (error) {
    if (error instanceof ClientKeyError && error.status === 404 && error.code !== "not_found")
      return { source: null, status: null };
    throw error;
  }
}

export async function saveSource(source: JwksSource): Promise<SourceState> {
  return parseSourceState(
    await call<unknown>("/source", {
      method: "PUT",
      body: JSON.stringify({
        jwks_uri: source.jwks_uri,
        client_id: source.client_id,
        scopes: source.scopes,
        revoke_missing: source.revoke_missing,
      }),
    })
  );
}

export async function deleteSource(): Promise<void> {
  await call<unknown>("/source", { method: "DELETE" });
}

export async function syncSource(): Promise<SyncStatus | null> {
  const data = await call<Record<string, unknown>>("/source/sync", { method: "POST" });
  return parseStatus(data?.status ?? data);
}

const SYNC_OUTCOMES: Record<string, string> = {
  ok: "Synced",
  not_modified: "Synced, no changes",
  deferred: "Synced in part; the remaining keys are added on a later sync",
  fetch_failed: "Could not download the JWKS document",
  address_refused: "The JWKS host resolves to a private address and was not contacted",
  too_large: "The JWKS document is larger than 64 KiB",
  invalid_document: "The JWKS document is not a valid key set",
  private_key_published: "The JWKS document publishes a private key; nothing was registered",
  key_history_full: "The client-key history limit is reached; nothing was registered",
  key_write_rate: "The daily key-change limit is reached; keys are added on a later sync",
  authority_unavailable: "The key service was unavailable; the next sync retries",
  authority_conflict: "Another change landed at the same time; the next sync retries",
  authority_invalid: "The key history could not be read; contact support",
};

export function syncOutcomeText(outcome?: string): string {
  if (!outcome) return "Not synced yet";
  return SYNC_OUTCOMES[outcome] ?? "The last sync did not finish; the next sync retries";
}

const BASE64URL_32_BYTES = /^[A-Za-z0-9_-]{43}$/;

/** JWK members that carry private or symmetric key material (RFC 7518 §6.2.2, §6.3.2, §6.4). */
export const PRIVATE_JWK_MEMBERS = ["d", "p", "q", "dp", "dq", "qi", "oth", "k"] as const;

/** Refuses a private JWK before it leaves the browser; the Control Plane checks the curve point. */
export function parsePublicJwk(text: string): PublicJwk {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error("The JWK is not valid JSON.");
  }
  return publicJwk(value);
}

function publicJwk(value: unknown): PublicJwk {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("The JWK must be a JSON object.");
  const jwk = value as Record<string, unknown>;
  const secret = PRIVATE_JWK_MEMBERS.filter((member) => member in jwk);
  if (secret.length > 0)
    throw new Error(
      `This JWK contains private key material (${secret.join(", ")}). Nothing was sent. Paste the public key only, and treat this private key as exposed: generate a new keypair.`
    );
  if (jwk.kty !== "EC" || jwk.crv !== "P-256")
    throw new Error("The JWK must be a P-256 key: kty EC, crv P-256.");
  if (
    typeof jwk.x !== "string" ||
    typeof jwk.y !== "string" ||
    !BASE64URL_32_BYTES.test(jwk.x) ||
    !BASE64URL_32_BYTES.test(jwk.y)
  )
    throw new Error("The JWK x and y must each be 32 bytes, base64url without padding.");
  // A kid that is not the key's thumbprint is refused by the Control Plane, so pass it through.
  return {
    kty: "EC",
    crv: "P-256",
    x: jwk.x,
    y: jwk.y,
    ...(typeof jwk.kid === "string" ? { kid: jwk.kid } : {}),
  };
}

/** The Control Plane's rule (asserted_keys.go validClientID). */
export function validClientId(id: string): boolean {
  return id.length >= 1 && id.length <= 200 && /^[A-Za-z0-9._@:/-]+$/.test(id);
}

export interface KeyProposal {
  kind: "client_key";
  client_id: string;
  scopes: string[];
  jwk: PublicJwk;
}

export interface SourceProposal {
  kind: "jwks_source";
  jwks_uri: string;
  client_id: string;
  scopes: string[];
  revoke_missing: boolean;
}

export type Proposal = KeyProposal | SourceProposal;

export const PROPOSAL_PARAM = "propose";
export const PROPOSAL_MAX_LENGTH = 2048;

/**
 * Parses a `?propose=` link from the MCP propose tools. Format and shared
 * fixtures: docs/contracts/client-key-proposal/README.md. The link only fills
 * the form: every field is validated again here, and the owner still clicks
 * Register or Add source in their own session.
 */
export function parseProposal(param: string): Proposal {
  if (param.length > PROPOSAL_MAX_LENGTH || !/^[A-Za-z0-9_-]+$/.test(param))
    throw new Error("The proposal link is damaged.");
  let value: unknown;
  try {
    const base64 = param.replace(/-/g, "+").replace(/_/g, "/");
    const binary = atob(base64 + "=".repeat((4 - (base64.length % 4)) % 4));
    const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0));
    value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  } catch {
    throw new Error("The proposal link is damaged.");
  }
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("The proposal link is damaged.");
  const record = value as Record<string, unknown>;
  if (record.v !== 1)
    throw new Error("This proposal link is from a newer version. Ask the agent for a new one.");
  const clientId = typeof record.client_id === "string" ? record.client_id : "";
  if (!validClientId(clientId))
    throw new Error("The proposed client id is not valid. Use letters, digits and . _ @ : / -");
  const scopes = proposalScopes(record.scopes);
  if (record.kind === "client_key")
    return { kind: "client_key", client_id: clientId, scopes, jwk: publicJwk(record.jwk) };
  if (record.kind === "jwks_source") {
    const uri = typeof record.jwks_uri === "string" ? record.jwks_uri : "";
    if (!validJwksUri(uri))
      throw new Error("The proposed JWKS URL must be an https address with a host name.");
    return {
      kind: "jwks_source",
      jwks_uri: uri,
      client_id: clientId,
      scopes,
      revoke_missing: record.revoke_missing === true,
    };
  }
  throw new Error("The proposal link is damaged.");
}

function proposalScopes(raw: unknown): string[] {
  const allowed: readonly string[] = CLIENT_KEY_SCOPES;
  if (!Array.isArray(raw) || raw.length === 0 || raw.some((scope) => !allowed.includes(scope)))
    throw new Error(
      `The proposed scopes must be a non-empty subset of: ${CLIENT_KEY_SCOPES.join(", ")}.`
    );
  return CLIENT_KEY_SCOPES.filter((scope) => raw.includes(scope));
}

export function validJwksUri(uri: string): boolean {
  if (uri.length > 2048) return false;
  try {
    const url = new URL(uri);
    return (
      url.protocol === "https:" && url.hostname !== "" && url.username === "" && url.password === ""
    );
  } catch {
    return false;
  }
}

export function keyState(key: ClientKey): "active" | "revoked" | "invalid" | "inactive" {
  if (key.revoked) return "revoked";
  if (key.invalid) return "invalid";
  return key.active ? "active" : "inactive";
}

export function sourceLabel(source?: KeySource): string {
  switch (source) {
    case "owner":
      return "Owner";
    case "key":
      return "Rotation";
    case "jwks":
      return "JWKS";
    default:
      return "Operator";
  }
}
