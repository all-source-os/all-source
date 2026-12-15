import { type CredentialProvider, resolveBearer } from "./credentials";
import { type Event, WebSocketError, type WebSocketConstructor, type WebSocketLike } from "./types";

/** `replay` while Core catches a consumer up (positions known), `live` after. */
export type StreamMode = "replay" | "live";

/** One event from the stream. `position` is the WAL offset during replay, `null` live. */
export interface StreamedEvent {
  type: "event";
  position: number | null;
  event: Event;
  mode: StreamMode;
}

/**
 * An item from the stream: an event, the end of catch-up (`replay_complete`),
 * or `lagged` when Core's broadcast overflowed and dropped `missed` events;
 * reconnect to catch up from the consumer's acked position.
 */
export type StreamItem =
  | StreamedEvent
  | { type: "replay_complete"; replayed: number }
  | { type: "lagged"; missed: number };

/** `ws(s)://<host>/api/v1/events/stream?consumer_id=<id>` from an http(s) or ws(s) base URL. */
export function eventStreamUrl(baseUrl: string, consumerId: string): string {
  let end = baseUrl.length;
  while (end > 0 && baseUrl.charCodeAt(end - 1) === 47) end--;
  const trimmed = baseUrl.slice(0, end);
  const split = trimmed.indexOf("://");
  if (split < 0) throw new WebSocketError(`invalid base_url (missing scheme): ${baseUrl}`);
  const scheme = trimmed.slice(0, split);
  const ws = { http: "ws", https: "wss", ws: "ws", wss: "wss" }[scheme];
  if (!ws) {
    throw new WebSocketError(`unsupported scheme '${scheme}' (expected http/https/ws/wss)`);
  }
  const host = trimmed.slice(split + 3);
  return `${ws}://${host}/api/v1/events/stream?consumer_id=${encodeSegment(consumerId)}`;
}

/** Percent-encodes every byte outside `[A-Za-z0-9-._~]`. */
export function encodeSegment(text: string): string {
  return encodeURIComponent(text).replace(
    /[!'()*]/g,
    (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`
  );
}

/** Parses one text frame; `null` for frames that carry nothing (subscribe echo, unknown types). */
export function parseStreamFrame(text: string, mode: StreamMode): StreamItem | null {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch (error) {
    throw new WebSocketError(`invalid JSON frame: ${(error as Error).message}`);
  }
  if (typeof value !== "object" || value === null) {
    throw new WebSocketError("frame is not a JSON object");
  }
  const frame = value as Record<string, unknown>;
  if (typeof frame.type !== "string") {
    return { type: "event", position: null, event: frame as unknown as Event, mode };
  }
  switch (frame.type) {
    case "replay": {
      if (typeof frame.position !== "number") {
        throw new WebSocketError("replay frame missing position");
      }
      if (typeof frame.event !== "object" || frame.event === null) {
        throw new WebSocketError("replay frame missing event");
      }
      return { type: "event", position: frame.position, event: frame.event as Event, mode: "replay" };
    }
    case "replay_complete":
      return { type: "replay_complete", replayed: numberOr0(frame.replayed) };
    case "lagged":
      return { type: "lagged", missed: numberOr0(frame.missed) };
    default:
      return null;
  }
}

function numberOr0(value: unknown): number {
  return typeof value === "number" ? value : 0;
}

type Credential = string | CredentialProvider;

/** Opens subscriptions on Core's `/api/v1/events/stream`. */
export class EventStreamClient {
  private readonly webSocket: WebSocketConstructor;

  constructor(
    private readonly baseUrl: string,
    private readonly credential: Credential,
    webSocket?: WebSocketConstructor
  ) {
    const ctor = webSocket ?? (globalThis as { WebSocket?: unknown }).WebSocket;
    if (typeof ctor !== "function") {
      throw new WebSocketError("no WebSocket in this runtime; pass one as `webSocket`");
    }
    this.webSocket = ctor as WebSocketConstructor;
  }

  /**
   * Subscribe as the durable consumer `consumerId`: Core replays every event
   * since its last ack, sends `replay_complete`, then delivers live events.
   * `filters` are event-type prefixes such as `asset.*`.
   */
  async connect(consumerId: string, filters: readonly string[] = []): Promise<EventStream> {
    const url = eventStreamUrl(this.baseUrl, consumerId);
    const bearer =
      typeof this.credential === "string" ? this.credential : await resolveBearer(this.credential);
    const socket = new this.webSocket(url, { headers: { Authorization: `Bearer ${bearer}` } });
    const stream = new EventStream(socket);
    await stream.opened;
    socket.send(JSON.stringify({ type: "subscribe", filters }));
    return stream;
  }
}

type Waiter = {
  resolve: (result: IteratorResult<StreamItem>) => void;
  reject: (error: unknown) => void;
};

/** The parsed items of one WebSocket connection. Starts in `replay` mode. */
export class EventStream implements AsyncIterableIterator<StreamItem> {
  private currentMode: StreamMode = "replay";
  private readonly buffer: Array<{ item: StreamItem } | { error: unknown }> = [];
  private readonly waiters: Waiter[] = [];
  private ended = false;
  /** Resolves once the socket opened; rejects if it failed first. */
  readonly opened: Promise<void>;

  constructor(private readonly socket: WebSocketLike) {
    let open = false;
    this.opened = new Promise<void>((resolve, reject) => {
      socket.addEventListener("open", () => {
        open = true;
        resolve();
      });
      socket.addEventListener("error", (event: { message?: string }) => {
        const error = new WebSocketError(
          open ? `read failed: ${event.message ?? "socket error"}` : `connect failed: ${event.message ?? "socket error"}`
        );
        if (!open) reject(error);
        else this.push({ error });
      });
      socket.addEventListener("close", (event: { code?: number; reason?: string }) => {
        if (!open) reject(new WebSocketError(`connect failed: closed (${event.code ?? "no code"})`));
        this.finish();
      });
    });
    socket.addEventListener("message", (event: { data: unknown }) => this.onMessage(event.data));
  }

  /** `replay` until `replay_complete` arrives, then `live`. */
  get mode(): StreamMode {
    return this.currentMode;
  }

  private onMessage(data: unknown): void {
    if (typeof data !== "string") return;
    try {
      const item = parseStreamFrame(data, this.currentMode);
      if (item === null) return;
      if (item.type === "replay_complete") this.currentMode = "live";
      this.push({ item });
    } catch (error) {
      this.push({ error });
    }
  }

  private push(entry: { item: StreamItem } | { error: unknown }): void {
    if (this.ended) return;
    const waiter = this.waiters.shift();
    if (!waiter) {
      this.buffer.push(entry);
    } else if ("item" in entry) {
      waiter.resolve({ value: entry.item, done: false });
    } else {
      waiter.reject(entry.error);
    }
  }

  private finish(): void {
    if (this.ended) return;
    this.ended = true;
    for (const waiter of this.waiters.splice(0)) waiter.resolve({ value: undefined, done: true });
  }

  next(): Promise<IteratorResult<StreamItem>> {
    const entry = this.buffer.shift();
    if (entry) {
      return "item" in entry
        ? Promise.resolve({ value: entry.item, done: false })
        : Promise.reject(entry.error);
    }
    if (this.ended) return Promise.resolve({ value: undefined, done: true });
    return new Promise((resolve, reject) => this.waiters.push({ resolve, reject }));
  }

  async return(): Promise<IteratorResult<StreamItem>> {
    this.close();
    return { value: undefined, done: true };
  }

  [Symbol.asyncIterator](): AsyncIterableIterator<StreamItem> {
    return this;
  }

  /** Close the connection; pending and later `next()` calls end the iteration. */
  close(): void {
    try {
      this.socket.close(1000);
    } catch {
      // Already closed: nothing to release.
    }
    this.buffer.length = 0;
    this.finish();
  }
}
