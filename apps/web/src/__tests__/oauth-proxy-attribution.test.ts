import { NextRequest } from "next/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GET } from "@/app/api/v1/auth/oauth/[...path]/route";

describe("OAuth proxy carries signup attribution to the control plane", () => {
  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
  });

  it("forwards the attribution query and the control plane's cookies", async () => {
    vi.stubEnv("CONTROL_PLANE_INTERNAL_URL", "http://cp.internal:3901");
    vi.stubEnv("AUTH_SERVICE_URL", "http://auth.internal:3903");
    const upstream = new Response(null, {
      status: 302,
      headers: [
        ["location", "https://github.com/login/oauth/authorize?state=s"],
        ["set-cookie", "oauth_state=s; HttpOnly"],
        ["set-cookie", "oauth_attribution=abc; HttpOnly; Max-Age=600"],
      ],
    });
    const fetchMock = vi.fn().mockResolvedValue(upstream);
    vi.stubGlobal("fetch", fetchMock);

    const request = new NextRequest(
      "https://www.all-source.xyz/api/v1/auth/oauth/github?campaign_source=github&ai_referral=chatgpt.com&discovery_source=search&analytics_test=true"
    );
    const response = await GET(request, { params: Promise.resolve({ path: ["github"] }) });

    const forwarded = new URL(fetchMock.mock.calls[0]?.[0] as string);
    expect(forwarded.origin).toBe("http://cp.internal:3901");
    expect(forwarded.pathname).toBe("/api/v1/auth/oauth/github");
    expect(Object.fromEntries(forwarded.searchParams)).toEqual({
      campaign_source: "github",
      ai_referral: "chatgpt.com",
      discovery_source: "search",
      analytics_test: "true",
    });
    expect(response.status).toBe(302);
    expect(response.headers.getSetCookie()).toContain(
      "oauth_attribution=abc; HttpOnly; Max-Age=600"
    );
  });
});
