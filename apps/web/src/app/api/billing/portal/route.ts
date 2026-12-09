import { type NextRequest, NextResponse } from "next/server";

// Billing portal session for the signed-in tenant. The control plane derives the
// tenant from the JWT, so no tenant id is forwarded from the client.
function controlPlaneUrl(): string {
  return process.env.CONTROL_PLANE_INTERNAL_URL || "http://localhost:3901";
}

export async function GET(request: NextRequest): Promise<NextResponse> {
  const token = request.cookies.get("auth_token")?.value;
  const headers: Record<string, string> = {};
  if (token) {
    headers.authorization = `Bearer ${token}`;
  }

  try {
    const res = await fetch(`${controlPlaneUrl()}/api/v1/billing/portal`, {
      method: "GET",
      headers,
      cache: "no-store",
    });
    const text = await res.text();
    return new NextResponse(text, {
      status: res.status,
      headers: {
        "content-type": res.headers.get("content-type") || "application/json",
        "cache-control": "private, no-store",
      },
    });
  } catch {
    return NextResponse.json({ error: "Failed to reach billing service" }, { status: 502 });
  }
}
