import { afterEach, describe, expect, test } from "bun:test";
import {
  CLIENT_KEY_SCOPES,
  type ClientKey,
  clientKeyState,
  fetchClientKeys,
  fetchTenantDetail,
  issueOwnerInvitation,
  parsePublicJwk,
  registerClientKey,
  revokeClientKey,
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
