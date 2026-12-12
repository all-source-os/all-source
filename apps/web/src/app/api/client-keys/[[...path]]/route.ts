import { type NextRequest, NextResponse } from "next/server";
import { boundedText, privateHeaders, sameOrigin } from "@/lib/server/customer-agent-http";
import { carriesLegacyApiKey, decodeJwtPayload } from "@/lib/server/session-token";

const KID = /^[A-Za-z0-9_-]{43}$/;
const TENANT = /^[A-Za-z0-9_.:-]{1,128}$/;
const BODY_LIMIT = 16_384;

function failure(status: number, code: string, message: string, extra: HeadersInit = {}) {
  return NextResponse.json(
    { error: { code, message } },
    { status, headers: { ...privateHeaders, ...extra } }
  );
}

// The browser names an operation; the tenant segment is added from the session
// claim, so a browser path can never address another tenant.
function targetPath(method: string, path: string[], search: URLSearchParams): string | null {
  if (path.length === 0 && ["GET", "POST"].includes(method)) return "client-keys";
  if (path[0] === "source") {
    if (path.length === 1 && ["GET", "PUT", "DELETE"].includes(method)) return "client-key-source";
    if (path.length === 2 && path[1] === "sync" && method === "POST")
      return "client-key-source/sync";
    return null;
  }
  if (path.length === 1 && method === "DELETE" && KID.test(path[0] ?? "")) {
    const cascade = search.get("cascade");
    if (cascade !== null && cascade !== "true" && cascade !== "false") return null;
    return `client-keys/${path[0]}${cascade === null ? "" : `?cascade=${cascade}`}`;
  }
  return null;
}

async function proxy(request: NextRequest, path: string[]) {
  const target = targetPath(request.method, path, request.nextUrl.searchParams);
  if (!target) return failure(404, "not_found", "Client key route not found.");
  const token = request.cookies.get("auth_token")?.value;
  // Browser sessions only; services call the Control Plane with their own key.
  if (!token || request.headers.has("authorization"))
    return failure(401, "session_required", "Sign in again to manage client keys.");
  const claims = decodeJwtPayload(token);
  if (
    !claims ||
    typeof claims !== "object" ||
    Array.isArray(claims) ||
    typeof claims.sub !== "string" ||
    carriesLegacyApiKey(token)
  )
    return failure(401, "session_required", "Sign in again to manage client keys.");
  if (claims.is_api_key || claims.view_as || claims.is_demo)
    return failure(403, "owner_required", "A personal workspace session is required.");
  const tenant = claims.tenant_id;
  if (typeof tenant !== "string" || !TENANT.test(tenant))
    return failure(403, "owner_required", "This session has no workspace.");
  if (request.method !== "GET" && !sameOrigin(request))
    return failure(403, "cross_origin", "Open this action from your workspace.");
  let body: string | undefined;
  if (["POST", "PUT"].includes(request.method) && target !== "client-key-source/sync") {
    if (request.headers.get("content-type")?.split(";")[0]?.trim() !== "application/json")
      return failure(415, "invalid_request", "JSON is required.");
    try {
      body = await boundedText(request.body, BODY_LIMIT, AbortSignal.timeout(10_000));
    } catch {
      return failure(413, "invalid_request", "Request is too large or incomplete.");
    }
  }
  try {
    const deadline = AbortSignal.timeout(35_000);
    const response = await fetch(
      new URL(
        `/api/v1/tenants/${encodeURIComponent(tenant)}/${target}`,
        process.env.CONTROL_PLANE_INTERNAL_URL || "http://localhost:3903"
      ).toString(),
      {
        method: request.method,
        headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
        body,
        cache: "no-store",
        redirect: "error",
        signal: deadline,
      }
    );
    if (response.status === 204)
      return new NextResponse(null, { status: 204, headers: privateHeaders });
    const data = JSON.parse(await boundedText(response.body, 262_144, deadline));
    if (!response.ok) {
      const code = typeof data?.error === "string" ? data.error : "request_failed";
      const message =
        typeof data?.message === "string" ? data.message : "Client key request failed.";
      const retry = response.headers.get("retry-after");
      return failure(response.status, code, message, retry ? { "Retry-After": retry } : {});
    }
    return NextResponse.json(data, { status: response.status, headers: privateHeaders });
  } catch {
    return failure(502, "unavailable", "Client key service is unavailable. Retry the operation.");
  }
}

type Context = { params: Promise<{ path?: string[] }> };
export async function GET(request: NextRequest, { params }: Context) {
  return proxy(request, (await params).path ?? []);
}
export async function POST(request: NextRequest, { params }: Context) {
  return proxy(request, (await params).path ?? []);
}
export async function PUT(request: NextRequest, { params }: Context) {
  return proxy(request, (await params).path ?? []);
}
export async function DELETE(request: NextRequest, { params }: Context) {
  return proxy(request, (await params).path ?? []);
}
