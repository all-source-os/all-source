import { NextRequest } from "next/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GET } from "@/app/api/billing/portal/route";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("billing portal route", () => {
  it("forwards the session token and returns the control-plane portal URL", async () => {
    const fetch = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ portal_url: "https://billing.stripe.com/p/session_1" }), {
        headers: { "content-type": "application/json" },
      })
    );
    vi.stubGlobal("fetch", fetch);
    const response = await GET(
      new NextRequest("https://example.com/api/billing/portal?tenant_id=tenant-other", {
        headers: { cookie: "auth_token=test" },
      })
    );
    const [url, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toMatch(/\/api\/v1\/billing\/portal$/);
    expect(url).not.toContain("tenant_id");
    expect((init.headers as Record<string, string>).authorization).toBe("Bearer test");
    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({
      portal_url: "https://billing.stripe.com/p/session_1",
    });
    expect(response.headers.get("cache-control")).toBe("private, no-store");
  });

  it("passes the control-plane no-subscription 404 through with its generic body", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ error: "no billing subscription to manage" }), {
          status: 404,
          headers: { "content-type": "application/json" },
        })
      )
    );
    const response = await GET(new NextRequest("https://example.com/api/billing/portal"));
    expect(response.status).toBe(404);
    expect(await response.json()).toEqual({ error: "no billing subscription to manage" });
  });

  it("returns 502 when the control plane is unreachable", async () => {
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("fetch failed")));
    const response = await GET(new NextRequest("https://example.com/api/billing/portal"));
    expect(response.status).toBe(502);
  });
});
