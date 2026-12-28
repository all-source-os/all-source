import { NextRequest } from "next/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GET } from "@/app/api/auth/session/route";

function tokenWith(payload: Record<string, unknown>): string {
  const encoded = Buffer.from(JSON.stringify(payload)).toString("base64url");
  return `header.${encoded}.signature`;
}

function sessionRequest(token?: string): NextRequest {
  return new NextRequest("http://localhost/api/auth/session", {
    headers: token ? { cookie: `auth_token=${token}` } : undefined,
  });
}

describe("GET /api/auth/session", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("rejects requests without a session cookie", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);

    const response = await GET(sessionRequest());

    expect(response.status).toBe(401);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("keeps the cookie when the backend is unavailable", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockResolvedValueOnce(new Response("unavailable", { status: 503 }))
        .mockResolvedValueOnce(new Response("unavailable", { status: 503 }))
    );

    const response = await GET(sessionRequest(tokenWith({ sub: "user-1" })));

    expect(response.status).toBe(503);
    expect(response.headers.get("set-cookie")).toBeNull();
    await expect(response.json()).resolves.toMatchObject({
      error: { code: "session_unavailable" },
    });
  });

  it("clears a cookie only when the backend rejects the token", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockResolvedValueOnce(new Response("unauthorized", { status: 401 }))
        .mockResolvedValueOnce(new Response("unauthorized", { status: 401 }))
    );

    const response = await GET(sessionRequest(tokenWith({ sub: "user-1" })));

    expect(response.status).toBe(401);
    expect(response.headers.get("set-cookie")).toContain("auth_token=");
  });

  function backend(analyticsId: () => Promise<Response>) {
    return vi.fn((input: string, _init?: RequestInit) => {
      if (input.endsWith("/api/auth/me")) {
        return Promise.resolve(Response.json({ data: { user: { id: "user-1", name: "Ada" } } }));
      }
      if (input.endsWith("/api/tenant")) {
        return Promise.resolve(Response.json({ data: { id: "tenant-1", name: "Acme" } }));
      }
      return analyticsId();
    });
  }

  it("returns user, tenant and analytics id without exposing a credential", async () => {
    vi.stubEnv("CONTROL_PLANE_INTERNAL_URL", "http://cp.internal:3901");
    const token = tokenWith({ sub: "user-1" });
    const fetchMock = backend(() =>
      Promise.resolve(Response.json({ analytics_id: "t_abcdefghijklmnopqrstuvwxyz" }))
    );
    vi.stubGlobal("fetch", fetchMock);

    const response = await GET(sessionRequest(token));

    expect(response.status).toBe(200);
    await expect(response.json()).resolves.toEqual({
      data: {
        user: { id: "user-1", name: "Ada" },
        tenant: { id: "tenant-1", name: "Acme" },
        analytics_id: "t_abcdefghijklmnopqrstuvwxyz",
      },
    });
    expect(fetchMock).toHaveBeenCalledTimes(3);
    const [url, init] = fetchMock.mock.calls.find(([u]) => u.includes("/growth/")) ?? [];
    expect(url).toBe("http://cp.internal:3901/api/v1/growth/analytics-id");
    expect(init?.headers).toMatchObject({ Authorization: `Bearer ${token}` });
    vi.unstubAllEnvs();
  });

  it("keeps the session valid without an analytics id when the control plane fails", async () => {
    for (const failure of [
      () => Promise.resolve(Response.json({ error: "growth_disabled" }, { status: 503 })),
      () => Promise.reject(new Error("connect ECONNREFUSED")),
      () => Promise.resolve(Response.json({ analytics_id: "onboard-ada-example-com" })),
    ]) {
      vi.stubGlobal("fetch", backend(failure));
      const response = await GET(sessionRequest(tokenWith({ sub: "user-1" })));
      expect(response.status).toBe(200);
      expect(response.headers.get("set-cookie")).toBeNull();
      const body = await response.json();
      expect(body.data.user).toEqual({ id: "user-1", name: "Ada" });
      expect(body.data).not.toHaveProperty("analytics_id");
    }
  });

  it("reports an erased workspace without an analytics id", async () => {
    vi.stubGlobal(
      "fetch",
      backend(() => Promise.resolve(Response.json({ error: "growth_erased" }, { status: 410 })))
    );
    const response = await GET(sessionRequest(tokenWith({ sub: "user-1" })));
    expect(response.status).toBe(200);
    const body = await response.json();
    expect(body.data.analytics_erased).toBe(true);
    expect(body.data).not.toHaveProperty("analytics_id");
  });

  it("clears a session the control plane refuses on an unclaimed email-slug workspace", async () => {
    vi.stubGlobal(
      "fetch",
      backend(() =>
        Promise.resolve(
          Response.json(
            { error: "legacy_workspace_unclaimed", message: "sign in again" },
            { status: 401 }
          )
        )
      )
    );
    const response = await GET(sessionRequest(tokenWith({ sub: "oauth:google:lookalike" })));
    expect(response.status).toBe(401);
    expect(response.headers.get("set-cookie")).toContain("auth_token=");
    await expect(response.json()).resolves.toMatchObject({
      error: { code: "legacy_workspace_unclaimed" },
    });
  });

  it("rejects legacy sessions that embedded an API key", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);

    const response = await GET(
      sessionRequest(tokenWith({ sub: "user-1", core_api_key: "legacy-secret" }))
    );

    expect(response.status).toBe(401);
    expect(response.headers.get("set-cookie")).toContain("auth_token=");
    await expect(response.json()).resolves.toMatchObject({
      error: { code: "session_refresh_required" },
    });
    expect(fetchMock).not.toHaveBeenCalled();
  });
});
