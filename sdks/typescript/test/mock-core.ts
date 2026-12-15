import type { Server, ServerWebSocket } from "bun";

/** One request the mock server received. */
export interface Received {
  method: string;
  url: URL;
  headers: Headers;
  body: unknown;
}

/** Answers a request, or `undefined` to fall through to the next route. */
export type Responder = (req: Received) => Response | undefined | Promise<Response | undefined>;

interface Route {
  method: string;
  path: string;
  respond: Responder;
  /** Answers left before the route stops matching; `Infinity` for every request. */
  remaining: number;
}

export interface SocketScript {
  /** Called once the socket opened; send frames with `ws.send`. */
  open?: (ws: ServerWebSocket<SocketData>) => void;
  /** Called with each text frame the client sends. */
  message?: (ws: ServerWebSocket<SocketData>, text: string) => void;
}

export interface SocketData {
  url: string;
  authorization: string | null;
}

/** A local HTTP + WebSocket server standing in for Core, like wiremock in the Rust SDK. */
export class MockCore {
  readonly received: Received[] = [];
  readonly upgrades: SocketData[] = [];
  private readonly routes: Route[] = [];
  private socket: SocketScript = {};
  readonly server: Server<SocketData>;

  constructor(port = 0) {
    this.server = Bun.serve<SocketData>({
      port,
      hostname: "127.0.0.1",
      fetch: async (request, server) => {
        const url = new URL(request.url);
        if (url.pathname === "/api/v1/events/stream") {
          const data = { url: request.url, authorization: request.headers.get("authorization") };
          this.upgrades.push(data);
          if (server.upgrade(request, { data })) return undefined;
          return new Response("upgrade failed", { status: 400 });
        }
        const text = await request.text();
        const req: Received = {
          method: request.method,
          url,
          headers: request.headers,
          body: text ? JSON.parse(text) : undefined,
        };
        this.received.push(req);
        for (const route of this.routes) {
          if (route.remaining <= 0 || route.method !== req.method || route.path !== url.pathname) {
            continue;
          }
          const res = await route.respond(req);
          if (res === undefined) continue;
          route.remaining--;
          return res;
        }
        return Response.json({ error: "no_route" }, { status: 404 });
      },
      websocket: {
        open: (ws) => this.socket.open?.(ws),
        message: (ws, message) => this.socket.message?.(ws, String(message)),
      },
    });
  }

  get uri(): string {
    return `http://127.0.0.1:${this.server.port}`;
  }

  /** Answer `method path` with `respond`, at most `times` times. */
  on(method: string, path: string, respond: Responder | Response, times = Infinity): this {
    const responder = typeof respond === "function" ? respond : () => respond.clone();
    this.routes.push({ method, path, respond: responder, remaining: times });
    return this;
  }

  onSocket(script: SocketScript): this {
    this.socket = script;
    return this;
  }

  hits(path?: string): number {
    return path === undefined
      ? this.received.length
      : this.received.filter((r) => r.url.pathname === path).length;
  }

  stop(): void {
    this.server.stop(true);
  }
}

export const json = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });

export function eventJson(id: string, extra: Record<string, unknown> = {}) {
  return {
    id,
    event_type: "auth.org.created",
    entity_id: id,
    payload: {},
    metadata: {},
    timestamp: "2026-01-01T00:00:00Z",
    version: 1,
    tenant_id: "default",
    ...extra,
  };
}
