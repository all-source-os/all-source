// @vitest-environment node
import { NextRequest } from "next/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DELETE, GET, POST, PUT } from "@/app/api/client-keys/[[...path]]/route";

const KID = "NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs";
const origin = "https://www.all-source.xyz";

function session(extra = {}) {
  return `header.${Buffer.from(JSON.stringify({ sub: "oauth:google:one", tenant_id: "acme", exp: Math.floor(Date.now() / 1000) + 300, ...extra })).toString("base64url")}.signature`;
}
function request(path: string, method = "POST", headers = {}, body = "{}") {
  return new NextRequest(`${origin}/api/client-keys${path}`, {
    method,
    headers: {
      cookie: `auth_token=${session()}`,
      origin,
      "content-type": "application/json",
      ...headers,
    },
    ...(method === "GET" || method === "DELETE" ? {} : { body }),
  });
}
function context(path?: string[]) {
  return { params: Promise.resolve({ path }) };
}

describe("client-keys browser session boundary", () => {
  beforeEach(() => {
    vi.stubEnv("NEXT_PUBLIC_APP_URL", origin);
    vi.stubEnv("CONTROL_PLANE_INTERNAL_URL", "http://cp.test");
  });
  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
  });

  it("takes the tenant from the session claim and forwards the cookie as bearer only", async () => {
    const fetcher = vi
      .fn()
      .mockResolvedValue(Response.json({ tenant_id: "acme", event_count: 2, client_keys: [] }));
    vi.stubGlobal("fetch", fetcher);
    const req = request("", "GET");
    const response = await GET(req, context());
    expect(response.status).toBe(200);
    expect(response.headers.get("cache-control")).toBe("no-store");
    expect(fetcher.mock.calls[0]?.[0]).toBe("http://cp.test/api/v1/tenants/acme/client-keys");
    expect(fetcher.mock.calls[0]?.[1]).toMatchObject({
      method: "GET",
      redirect: "error",
      cache: "no-store",
      headers: { authorization: `Bearer ${req.cookies.get("auth_token")?.value}` },
    });
    expect(fetcher.mock.calls[0]?.[1].headers.cookie).toBeUndefined();
  });

  it.each([
    ["DELETE", `/${KID}?cascade=false`, [KID], `client-keys/${KID}?cascade=false`],
    ["DELETE", `/${KID}`, [KID], `client-keys/${KID}`],
    ["PUT", "/source", ["source"], "client-key-source"],
    ["DELETE", "/source", ["source"], "client-key-source"],
    ["POST", "/source/sync", ["source", "sync"], "client-key-source/sync"],
  ])("maps %s %s onto the session tenant", async (method, url, path, upstream) => {
    const fetcher = vi.fn().mockResolvedValue(Response.json({ ok: true }));
    vi.stubGlobal("fetch", fetcher);
    const handler = { DELETE, PUT, POST }[method as "DELETE" | "PUT" | "POST"];
    const response = await handler(request(url, method), context(path));
    expect(response.status).toBe(200);
    expect(fetcher.mock.calls[0]?.[0]).toBe(`http://cp.test/api/v1/tenants/acme/${upstream}`);
  });

  it.each([
    { origin: "https://evil.test" },
    { origin: "" },
    { "sec-fetch-site": "cross-site" },
    { authorization: "Bearer other" },
    { cookie: "" },
    { cookie: "auth_token=header.bnVsbA.signature" },
    { cookie: `auth_token=${session({ core_api_key: "ask_legacy" })}` },
    { cookie: `auth_token=${session({ is_api_key: true })}` },
    { cookie: `auth_token=${session({ view_as: "other" })}` },
    { cookie: `auth_token=${session({ is_demo: true })}` },
    { cookie: `auth_token=${session({ tenant_id: undefined })}` },
    { cookie: `auth_token=${session({ tenant_id: "../admin" })}` },
  ])("refuses before any upstream call: %j", async (headers) => {
    const fetcher = vi.fn();
    vi.stubGlobal("fetch", fetcher);
    const response = await POST(request("", "POST", headers), context());
    expect([401, 403]).toContain(response.status);
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("refuses off-list paths, bad kids and cascade values", async () => {
    const fetcher = vi.fn();
    vi.stubGlobal("fetch", fetcher);
    const cases: [typeof GET, string, string, string[] | undefined][] = [
      [DELETE, "DELETE", "", undefined],
      [PUT, "PUT", "", undefined],
      [GET, "GET", `/${KID}`, [KID]],
      [DELETE, "DELETE", "/short", ["short"]],
      [DELETE, "DELETE", `/${KID}?cascade=yes`, [KID]],
      [DELETE, "DELETE", `/${KID}/extra`, [KID, "extra"]],
      [GET, "GET", "/source/sync", ["source", "sync"]],
      [GET, "GET", "/other-tenant/client-keys", ["other-tenant", "client-keys"]],
    ];
    for (const [handler, method, url, path] of cases) {
      expect((await handler(request(url, method), context(path))).status).toBe(404);
    }
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("refuses bodies over 16 KiB and non-JSON bodies", async () => {
    const fetcher = vi.fn();
    vi.stubGlobal("fetch", fetcher);
    expect((await POST(request("", "POST", {}, "x".repeat(16_385)), context())).status).toBe(413);
    expect(
      (await POST(request("", "POST", { "content-type": "text/plain" }), context())).status
    ).toBe(415);
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("passes the Control Plane's error code, not its message text", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockResolvedValue(
          Response.json(
            { error: "authority_unavailable", message: "core said no" },
            { status: 503, headers: { "retry-after": "5" } }
          )
        )
    );
    const response = await GET(request("", "GET"), context());
    expect(response.status).toBe(503);
    expect(response.headers.get("retry-after")).toBe("5");
    expect((await response.json()).error.code).toBe("authority_unavailable");
  });

  it("fails closed on upstream outage, redirect and oversized response", async () => {
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("private upstream detail")));
    const unavailable = await GET(request("", "GET"), context());
    expect(unavailable.status).toBe(502);
    expect(await unavailable.text()).not.toContain("private upstream detail");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response("x".repeat(262_145))));
    expect((await GET(request("", "GET"), context())).status).toBe(502);
  });
});
