import { afterEach, describe, expect, test } from "bun:test";
import {
  CLIENT_KEY_SCOPES,
  type ClientKey,
  clientKeyState,
  createTenant,
  deleteClientKeySource,
  egressGbToBytes,
  fetchClientKeySource,
  fetchClientKeys,
  fetchTenantDetail,
  issueOwnerInvitation,
  parsePublicJwk,
  registerClientKey,
  revokeClientKey,
  setClientKeySource,
  setTenantPlan,
  syncClientKeySource,
  tenantIdProblem,
  tenantMembersView,
  withdrawOwnerInvitations,
} from "./tenants-api";

const X = "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU";
const Y = "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0";
const PUBLIC_JWK = { kty: "EC", crv: "P-256", x: X, y: Y };

interface Call {
  url: string;
  init?: RequestInit;
}

const realFetch = globalThis.fetch;
let calls: Call[] = [];

function stubFetch(status: number, body: unknown) {
  calls = [];
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response(typeof body === "string" ? body : JSON.stringify(body), {
      status,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
}

afterEach(() => {
  globalThis.fetch = realFetch;
});

describe("parsePublicJwk", () => {
  test("keeps only the public members of a P-256 key", () => {
    const jwk = parsePublicJwk(JSON.stringify({ ...PUBLIC_JWK, kid: "ignored", use: "sig" }));
    expect(jwk).toEqual({ kty: "EC", crv: "P-256", x: X, y: Y });
  });

  test("refuses a private JWK before it leaves the browser", () => {
    expect(() => parsePublicJwk(JSON.stringify({ ...PUBLIC_JWK, d: "secret" }))).toThrow(
      "private JWK"
    );
  });

  test("refuses non-JSON, non-objects, other curves and malformed coordinates", () => {
    expect(() => parsePublicJwk("not json")).toThrow("not valid JSON");
    expect(() => parsePublicJwk("[]")).toThrow("JSON object");
    expect(() => parsePublicJwk(JSON.stringify({ ...PUBLIC_JWK, crv: "P-384" }))).toThrow("P-256");
    expect(() => parsePublicJwk(JSON.stringify({ ...PUBLIC_JWK, kty: "RSA" }))).toThrow("P-256");
    expect(() => parsePublicJwk(JSON.stringify({ ...PUBLIC_JWK, x: `${X}=` }))).toThrow("32 bytes");
    expect(() => parsePublicJwk(JSON.stringify({ ...PUBLIC_JWK, y: 42 }))).toThrow("32 bytes");
  });
});

describe("clientKeyState", () => {
  const base: ClientKey = { kid: "k", revoked: false, invalid: false, active: true };
  test("revoked wins over invalid, invalid over active", () => {
    expect(clientKeyState(base)).toBe("active");
    expect(clientKeyState({ ...base, active: false })).toBe("inactive");
    expect(clientKeyState({ ...base, invalid: true, active: false })).toBe("invalid");
    expect(clientKeyState({ ...base, revoked: true, invalid: true, active: false })).toBe(
      "revoked"
    );
  });
});

describe("client key fetchers", () => {
  test("lists the tenant's keys from the client_keys wrapper", async () => {
    stubFetch(200, {
      tenant_id: "acme",
      event_count: 7,
      client_keys: [
        { kid: "abc", revoked: false, invalid: false, active: true, descendants: ["def"] },
      ],
    });
    const { keys, eventCount } = await fetchClientKeys("acme");
    expect(keys).toHaveLength(1);
    expect(keys[0]?.kid).toBe("abc");
    expect(keys[0]?.descendants).toEqual(["def"]);
    expect(eventCount).toBe(7);
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/acme/client-keys");
  });

  test("a null list body resolves to an empty array", async () => {
    stubFetch(200, { tenant_id: "acme", client_keys: null });
    expect(await fetchClientKeys("acme")).toEqual({ keys: [], eventCount: null });
  });

  test("register posts exactly {client_id, jwk, scopes}", async () => {
    stubFetch(201, { kid: "abc", tenant_id: "acme", client_id: "worker" });
    const result = await registerClientKey("acme", {
      client_id: "worker",
      jwk: parsePublicJwk(JSON.stringify(PUBLIC_JWK)),
      scopes: ["events:read"],
    });
    expect(result.kid).toBe("abc");
    expect(calls[0]?.init?.method).toBe("POST");
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({
      client_id: "worker",
      jwk: PUBLIC_JWK,
      scopes: ["events:read"],
    });
  });

  test("register surfaces the Control Plane's message", async () => {
    stubFetch(409, {
      error: "kid_revoked",
      kid: "abc",
      message: "this key was revoked; generate a new keypair",
    });
    await expect(
      registerClientKey("acme", {
        client_id: "worker",
        jwk: parsePublicJwk(JSON.stringify(PUBLIC_JWK)),
        scopes: ["events:read"],
      })
    ).rejects.toThrow(
      "Failed to register client key: this key was revoked; generate a new keypair"
    );
  });

  test("revoke sends DELETE to the encoded kid", async () => {
    stubFetch(200, { kid: "a/b", tenant_id: "acme", revoked_at: "2026-11-07T00:00:00Z" });
    await revokeClientKey("acme", "a/b");
    expect(calls[0]?.init?.method).toBe("DELETE");
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/acme/client-keys/a%2Fb");
  });

  test("revoke passes the cascade parameter and returns the cascaded kids", async () => {
    stubFetch(200, { kid: "abc", already_revoked: true, cascaded: ["def", "ghi"] });
    const result = await revokeClientKey("acme", "abc", true);
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/acme/client-keys/abc?cascade=true");
    expect(result.cascaded).toEqual(["def", "ghi"]);
    stubFetch(200, { kid: "abc", revoked_at: "2026-12-11T00:00:00Z" });
    expect((await revokeClientKey("acme", "abc", false)).cascaded).toEqual([]);
    expect(calls[0]?.url).toEndWith("/client-keys/abc?cascade=false");
  });

  test("a non-JSON error body falls back to the status", async () => {
    stubFetch(503, "upstream down");
    await expect(revokeClientKey("acme", "abc")).rejects.toThrow(
      "Failed to revoke client key: 503"
    );
  });

  test("the scope list matches the Control Plane's managed scopes", () => {
    expect([...CLIENT_KEY_SCOPES].sort()).toEqual([
      "events:read",
      "events:write",
      "projections:read",
      "projections:write",
      "queries:execute",
      "schemas:read",
      "schemas:write",
    ]);
  });
});

describe("owner invitation", () => {
  test("issue posts the lower-cased email and returns the one-time token", async () => {
    stubFetch(201, {
      token: "t".repeat(32),
      email: "owner@example.com",
      expires_at: "2026-12-14T00:00:00Z",
    });
    const invitation = await issueOwnerInvitation("onboard-acme", " Owner@Example.com ");
    expect(invitation.token).toBe("t".repeat(32));
    expect(calls[0]?.init?.method).toBe("POST");
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/onboard-acme/owner-invitations");
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({ email: "owner@example.com" });
  });

  test("issue surfaces team_has_admin", async () => {
    stubFetch(409, { error: "team_has_admin", message: "this tenant already has an owner" });
    await expect(issueOwnerInvitation("acme", "a@b.co")).rejects.toThrow(
      "Failed to issue owner invitation: this tenant already has an owner"
    );
  });

  test("issue refuses an answer without a token", async () => {
    stubFetch(201, { email: "a@b.co" });
    await expect(issueOwnerInvitation("acme", "a@b.co")).rejects.toThrow("no token");
  });

  test("withdraw sends DELETE and returns the count", async () => {
    stubFetch(200, { withdrawn: 2 });
    expect(await withdrawOwnerInvitations("acme")).toBe(2);
    expect(calls[0]?.init?.method).toBe("DELETE");
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/acme/owner-invitations");
  });
});

describe("tenant members", () => {
  const owner = {
    id: "oauth:google:owner",
    email: "owner@example.test",
    role: "admin",
    joined_at: "2026-12-12T00:00:00Z",
  };

  test("the detail keeps the members list the Control Plane counts", async () => {
    stubFetch(200, { id: "t", member_count: 1, members: [owner] });
    const view = tenantMembersView(await fetchTenantDetail("t"));
    expect(view).toEqual({ count: 1, rows: [owner], listUnavailable: false });
  });

  test("a count without a list is unavailable, not an empty team", () => {
    expect(tenantMembersView({ member_count: 2, members: [] })).toEqual({
      count: 2,
      rows: [],
      listUnavailable: true,
    });
    expect(tenantMembersView({ member_count: 0, members: [] }).listUnavailable).toBe(false);
  });
});

describe("create tenant", () => {
  test("posts id, name and description to the operator tenants route", async () => {
    stubFetch(201, { id: "ready-play-days", name: "Ready Play Days", status: "active" });
    const tenant = await createTenant({
      id: "ready-play-days",
      name: "Ready Play Days",
      description: "prod",
    });
    expect(tenant.id).toBe("ready-play-days");
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants");
    expect(calls[0]?.init?.method).toBe("POST");
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({
      id: "ready-play-days",
      name: "Ready Play Days",
      description: "prod",
    });
  });

  test("names a taken id", async () => {
    stubFetch(409, { error: "tenant already exists" });
    await expect(createTenant({ id: "acme", name: "Acme" })).rejects.toThrow(
      "a tenant with id acme already exists"
    );
  });

  test("surfaces the Control Plane's error", async () => {
    stubFetch(400, { error: "invalid home region" });
    await expect(createTenant({ id: "acme", name: "Acme" })).rejects.toThrow(
      "Failed to create tenant: invalid home region"
    );
  });

  test("checks the id like the Control Plane does", () => {
    expect(tenantIdProblem("ready-play-days")).toBeNull();
    expect(tenantIdProblem("")).not.toBeNull();
    expect(tenantIdProblem("a b")).not.toBeNull();
    expect(tenantIdProblem("a/b")).not.toBeNull();
    expect(tenantIdProblem("x".repeat(129))).not.toBeNull();
    for (const id of ["acme.io", "svc:prod", "-lead", "_lead", "é".repeat(100)]) {
      expect(tenantIdProblem(id)).not.toBeNull();
    }
    expect(tenantIdProblem("Tenant_1-a")).toBeNull();
    expect(tenantIdProblem("x".repeat(128))).toBeNull();
  });
});

describe("JWKS client key source", () => {
  const source = {
    jwks_uri: "https://readyplaydays.com/api/.well-known/jwks.json",
    client_id: "ready-play-days-api",
    scopes: ["events:read", "events:write", "projections:read", "projections:write"],
    revoke_missing: true,
  };

  test("load reads source and status from the operator route", async () => {
    stubFetch(200, {
      tenant_id: "ready-play-days",
      source: { ...source, updated_by: "operator:op-1" },
      status: { next_due_at: "2026-12-17T10:00:00Z", last: { outcome: "ok", kids: ["k1"] } },
    });
    const view = await fetchClientKeySource("ready-play-days");
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/ready-play-days/client-key-source");
    expect(view.source?.updated_by).toBe("operator:op-1");
    expect(view.status?.last?.outcome).toBe("ok");
  });

  test("load of a tenant without a source answers nulls", async () => {
    stubFetch(200, { tenant_id: "t", source: null, status: null });
    expect(await fetchClientKeySource("t")).toEqual({ source: null, status: null });
  });

  test("set sends exactly the four fields with PUT", async () => {
    stubFetch(200, {
      tenant_id: "t",
      source: { ...source, version: 1, updated_by: "operator:op-1" },
    });
    const saved = await setClientKeySource("t", source);
    expect(saved.updated_by).toBe("operator:op-1");
    expect(calls[0]?.init?.method).toBe("PUT");
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual(source);
  });

  test("set surfaces the validation message", async () => {
    stubFetch(400, { error: "invalid_source", message: "jwks_uri must use https" });
    await expect(setClientKeySource("t", source)).rejects.toThrow(
      "Failed to save JWKS source: jwks_uri must use https"
    );
  });

  test("sync posts to the sync route and returns the status", async () => {
    stubFetch(200, {
      tenant_id: "t",
      status: { next_due_at: "x", last: { outcome: "ok", registered: ["k1"] } },
    });
    const status = await syncClientKeySource("t");
    expect(calls[0]?.url).toEndWith("/client-key-source/sync");
    expect(calls[0]?.init?.method).toBe("POST");
    expect(status.last?.registered).toEqual(["k1"]);
  });

  test("sync surfaces the spacing refusal", async () => {
    stubFetch(429, { error: "sync_too_soon", message: "sync at most once a minute" });
    await expect(syncClientKeySource("t")).rejects.toThrow("sync at most once a minute");
  });

  test("stop sends DELETE", async () => {
    stubFetch(200, { tenant_id: "t", deleted: true });
    await deleteClientKeySource("t");
    expect(calls[0]?.init?.method).toBe("DELETE");
  });
});

describe("setTenantPlan", () => {
  afterEach(() => {
    globalThis.fetch = realFetch;
  });

  test("puts the tier and the allowance to the operator plan route", async () => {
    stubFetch(200, { tenant_id: "ready-play-days" });
    await setTenantPlan("ready-play-days", {
      tier: "enterprise",
      egressIncludedBytes: 100_000_000_000,
    });
    expect(calls[0]?.url).toEndWith("/api/v1/admin/tenants/ready-play-days/plan");
    expect(calls[0]?.init?.method).toBe("PUT");
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({
      tier: "enterprise",
      egress_included_bytes: 100_000_000_000,
    });
  });

  test("omits the allowance for a plan Core funds", async () => {
    stubFetch(200, {});
    await setTenantPlan("acme", { tier: "studio" });
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({ tier: "studio" });
  });

  test("surfaces the server's message", async () => {
    stubFetch(400, { error: "invalid_plan", message: "set egress_included_bytes" });
    await expect(setTenantPlan("acme", { tier: "enterprise" })).rejects.toThrow(
      "Failed to set plan: set egress_included_bytes"
    );
  });
});

describe("egressGbToBytes", () => {
  test("converts whole gigabytes", () => {
    expect(egressGbToBytes("100")).toBe(100_000_000_000);
  });
  test("refuses fractions, zero and over Core's limit", () => {
    expect(typeof egressGbToBytes("1.5")).toBe("string");
    expect(typeof egressGbToBytes("0")).toBe("string");
    expect(typeof egressGbToBytes("100001")).toBe("string");
    expect(typeof egressGbToBytes("")).toBe("string");
  });
});
