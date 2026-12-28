import { type NextRequest, NextResponse } from "next/server";
import { carriesLegacyApiKey } from "@/lib/server/session-token";

// Session validation must hit the Query Service, which serves /api/auth/me.
// NEXT_PUBLIC_API_URL is the branded gateway (api.all-source.xyz) and does NOT
// route /api/auth/* — fetching /api/auth/me there 404s, which this route treats
// as an invalid token and DELETES the auth_token cookie, silently logging the
// user out on every dashboard load. Hit the QS directly.
function getApiUrl(): string {
  return (
    process.env.QUERY_SERVICE_URL ||
    (process.env.NODE_ENV === "production"
      ? "https://allsource-query.fly.dev"
      : "http://localhost:3902")
  );
}

const ANALYTICS_ID = /^t_[a-z2-7]{26}$/;

/**
 * The workspace's pseudonymous PostHog id. Only the control plane holds the
 * secret it is derived from. Any failure leaves the session anonymous to
 * analytics; it never fails the session.
 */
interface AnalyticsIdentityResult {
  id?: string;
  /** The workspace was erased from analytics; the browser must forget it. */
  erased?: boolean;
  /** The control plane refused this session on an email-slug workspace it is not a member of. */
  unclaimed?: boolean;
}

async function fetchAnalyticsId(token: string): Promise<AnalyticsIdentityResult> {
  try {
    const controlPlane = process.env.CONTROL_PLANE_INTERNAL_URL || "http://localhost:3901";
    const response = await fetch(`${controlPlane}/api/v1/growth/analytics-id`, {
      headers: { Authorization: `Bearer ${token}` },
      cache: "no-store",
      signal: AbortSignal.timeout(3_000),
    });
    if (response.status === 410) return { erased: true };
    if (response.status === 401) {
      const refusal = (await response.json()) as { error?: unknown };
      return refusal.error === "legacy_workspace_unclaimed" ? { unclaimed: true } : {};
    }
    if (!response.ok) return {};
    const body = (await response.json()) as { analytics_id?: unknown };
    return typeof body.analytics_id === "string" && ANALYTICS_ID.test(body.analytics_id)
      ? { id: body.analytics_id }
      : {};
  } catch {
    return {};
  }
}

// GET /api/auth/session - Get current user session
export async function GET(request: NextRequest) {
  const token = request.cookies.get("auth_token")?.value;

  if (!token) {
    return NextResponse.json(
      { error: { code: "not_authenticated", message: "No session found" } },
      { status: 401 }
    );
  }

  // Old human session JWTs embedded a long-lived API key. Force one fresh
  // sign-in so that secret cannot reach browser storage or the WebSocket bridge.
  if (carriesLegacyApiKey(token)) {
    const response = NextResponse.json(
      {
        error: {
          code: "session_refresh_required",
          message: "Sign in again to refresh this session securely",
        },
      },
      { status: 401 }
    );
    response.cookies.delete("auth_token");
    return response;
  }

  try {
    const apiUrl = getApiUrl();

    const requestOptions = {
      headers: { Authorization: `Bearer ${token}` },
      cache: "no-store" as const,
    };

    // These reads are independent. Running them together removes one backend
    // round trip from every cold dashboard load.
    const [meResponse, tenantResponse, analytics] = await Promise.all([
      fetch(`${apiUrl}/api/auth/me`, requestOptions),
      fetch(`${apiUrl}/api/tenant`, requestOptions),
      fetchAnalyticsId(token),
    ]);

    if (analytics.unclaimed) {
      const response = NextResponse.json(
        {
          error: {
            code: "legacy_workspace_unclaimed",
            message: "This session is not a recorded member of its workspace",
          },
        },
        { status: 401 }
      );
      response.cookies.delete("auth_token");
      return response;
    }

    if (!meResponse.ok) {
      if (meResponse.status !== 401 && meResponse.status !== 403) {
        return NextResponse.json(
          {
            error: {
              code: "session_unavailable",
              message: "Session service is temporarily unavailable",
            },
          },
          { status: 503 }
        );
      }

      const response = NextResponse.json(
        { error: { code: "invalid_session", message: "Session expired" } },
        { status: 401 }
      );
      response.cookies.delete("auth_token");
      return response;
    }

    const userData = await meResponse.json();

    let tenantData = null;
    if (tenantResponse.ok) {
      tenantData = await tenantResponse.json();
    }

    return NextResponse.json({
      data: {
        user: userData.data?.user || userData.data,
        tenant: tenantData?.data || null,
        ...(analytics.id && { analytics_id: analytics.id }),
        ...(analytics.erased && { analytics_erased: true }),
      },
    });
  } catch {
    return NextResponse.json(
      { error: { code: "session_error", message: "Failed to fetch session" } },
      { status: 500 }
    );
  }
}

// DELETE /api/auth/session - Logout
export async function DELETE(request: NextRequest) {
  const token = request.cookies.get("auth_token")?.value;

  if (token) {
    // Call backend logout to revoke token
    try {
      await fetch(`${getApiUrl()}/api/auth/logout`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
        },
      });
    } catch {
      // Ignore errors, we'll clear the cookie anyway
    }
  }

  // Clear the auth cookie. Write an explicit expired Set-Cookie with the SAME
  // attributes the callback used to set it (path:"/", sameSite:lax, secure in
  // prod). `cookies.delete(name)` alone can emit an attribute-mismatched
  // Set-Cookie that some browsers refuse to apply, leaving the user logged in
  // after "Log out".
  const response = NextResponse.json({ data: { success: true } });
  response.cookies.set("auth_token", "", {
    httpOnly: true,
    secure: process.env.NODE_ENV === "production",
    sameSite: "lax",
    path: "/",
    maxAge: 0,
    expires: new Date(0),
  });
  return response;
}
