import {
  EventRejected,
  InvalidQueueInput,
  OutcomeUnknown,
  PayloadTooLarge,
  QuotaExceeded,
} from "./queue-errors";
import {
  backoffMs,
  formatRank,
  isPlainObject,
  LANE,
  monotonicUlid,
  OPEN_STATES,
  PAYLOAD_LIMIT,
  QUEUE_NAME,
  queueRetryAfter,
  REF_LIMIT,
  secureRandom,
  serialize,
  TERMINAL_STATES,
  ULID,
  utf8Length,
} from "./queue-wire";
import { AllSourceError, InvalidViewError } from "./types";

/** One queue request, sent once: no client retry, circuit breaker neither consulted nor fed. */
export interface DirectRequest {
  method: string;
  /** Path with its query string. */
  path: string;
  headers?: Record<string, string>;
  /** Pre-serialized JSON body, sent unchanged. */
  body?: string;
  timeoutMs?: number;
}

/** Any answer, `2xx` or not. A request with no answer throws `NoAnswer`. */
export interface DirectAnswer {
  status: number;
  headers: Headers;
  body: unknown;
}

/** The request got no answer (connection error, timeout). */
export class NoAnswer extends Error {
  constructor(public readonly cause: unknown) {
    super(cause instanceof Error ? cause.message : String(cause));
    this.name = "NoAnswer";
  }
}

/** State shared by every `Queue` of one name on one client: one view check, one long-poll. */
export class QueueShared {
  viewReady: Promise<void> | undefined;
  readonly watcher = new ChangesWatcher();
}

export interface QueueTransport {
  send(request: DirectRequest): Promise<DirectAnswer>;
  shared(name: string): QueueShared;
}

/**
 * One held `changes` request per client per queue. A loop asking while one is
 * held joins it; a loop whose cursor is behind the held one rescans instead.
 */
export class ChangesWatcher {
  private inflight: { after: number; answer: Promise<DirectAnswer> } | undefined;

  poll(after: number, start: () => Promise<DirectAnswer>): Promise<DirectAnswer> | "advanced" {
    const current = this.inflight;
    if (current) return current.after > after ? "advanced" : current.answer;
    const entry = { after, answer: start() };
    this.inflight = entry;
    const clear = () => {
      if (this.inflight === entry) this.inflight = undefined;
    };
    entry.answer.then(clear, clear);
    return entry.answer;
  }
}

/** Options of `client.queue(name, options)`. Durations are milliseconds. */
export interface QueueOptions {
  /** Ordered lanes, served first to last. Defaults to `["default"]`. */
  lanes?: string[];
  /** Lease a claim holds. Defaults to 5 minutes. */
  lease?: number;
  /** Age at which `sweep` expires an item. Defaults to 14 days. */
  maxAge?: number;
  /** Attempts before an item is dead-lettered. Defaults to 5. */
  maxAttempts?: number;
  /** Base retry delay, doubled per attempt and capped at `lease`. Defaults to 30 seconds. */
  retryBackoff?: number;
  /** Allowed disagreement between worker clocks. Defaults to 5 seconds. */
  clockSkew?: number;
  /** Define the view when it is missing. Defaults to `true`; needs `projections:write`. */
  defineView?: boolean;
  /** Rows per `work()` page. Defaults to 20. */
  pageLimit?: number;
  /** Pages read per lane per scan. Defaults to 5. */
  maxPagesPerScan?: number;
  /** Test seam: the clock. Defaults to the system clock. */
  clock?: () => Date;
  /** Test seam: waits. Defaults to a real timer. */
  sleep?: (ms: number) => Promise<void>;
  /** Test seam: item ids, 26 Crockford base32 characters. Defaults to monotonic ULIDs. */
  newId?: () => string;
  /** Test seam: where among the first `min(n, 4)` claimable rows a worker starts. */
  startOffset?: (n: number) => number;
  /** Test seam: a float in `[0, 1)`. Defaults to `crypto.getRandomValues`. */
  random?: () => number;
}

export interface QueueSettings {
  name: string;
  view: string;
  caller: string;
  lanes: string[];
  lease: number;
  maxAge: number;
  maxAttempts: number;
  retryBackoff: number;
  clockSkew: number;
  defineView: boolean;
  pageLimit: number;
  maxPagesPerScan: number;
  clock: () => Date;
  sleep: (ms: number) => Promise<void>;
  /** `false` when `sleep` is an injected seam rather than a real timer. */
  realTimers: boolean;
  newId: () => string;
  startOffset: (n: number) => number;
  random: () => number;
}

/** An open item as its view row shows it. Rows never carry `data`. */
export interface QueueRow {
  key: string;
  /** The item's 26-character ULID. */
  id: string;
  entity_id: string;
  lane: string;
  rank: number;
  status: "enqueued" | "claimed" | "released" | "retry_scheduled";
  /** The item entity's version, as the SDK stamped it. */
  seq: number;
  attempts: number;
  expires_at: string;
  ref?: string;
  worker?: string;
  lease_until?: string;
  not_before?: string;
  last_error?: string;
  enqueued_at?: string;
  updated_at?: string;
}

export interface QueuePage {
  rows: QueueRow[];
  next: string | null;
  revision: number;
  etag: string | null;
}

/** An event as `GET /api/v1/events/query` returns it. `entity_version` is never read. */
export interface QueueEvent {
  event_type: string;
  entity_id: string;
  payload: Record<string, unknown>;
  version?: number;
  timestamp?: string;
}

export interface Write {
  id: string;
  entityId: string;
  eventType: string;
  seq: number;
  body: string;
  /** Whether a read-back event at `seq` is this write (ambiguous outcome). */
  matches: (event: QueueEvent) => boolean;
  enqueue?: boolean;
}

export type AppendResult = { ok: true; version: number } | { ok: false };

export interface ItemCoordinates {
  id: string;
  entityId: string;
  lane: string;
  rank: number;
}

const DEFAULTS = {
  lanes: ["default"],
  lease: 5 * 60_000,
  maxAge: 14 * 24 * 60 * 60_000,
  maxAttempts: 5,
  retryBackoff: 30_000,
  clockSkew: 5_000,
  pageLimit: 20,
  maxPagesPerScan: 5,
};

/** Append refusals Core or the gateway answer before anything is appended. */
const REFUSAL_CODES = new Set([
  "archive_index_incomplete",
  "archive_hydration_refused",
  "archive_budget_exceeded",
  "not_ready",
]);

const MAX_SENDS = 3;

export function errorCode(body: unknown): string | undefined {
  return isPlainObject(body) && typeof body.error === "string" ? body.error : undefined;
}

function isRefusal(status: number, code: string | undefined): boolean {
  if (status === 503) return code !== undefined && REFUSAL_CODES.has(code);
  return status === 429 && code !== "quota_exceeded";
}

function isSchemaViolation(body: unknown): boolean {
  if (!isPlainObject(body)) return false;
  if (body.error === "schema_violation") return true;
  return isPlainObject(body.error) && body.error.code === "schema_violation";
}

function positive(value: number | undefined, fallback: number, field: string): number {
  if (value === undefined) return fallback;
  if (!Number.isFinite(value) || value <= 0) throw new InvalidQueueInput(field);
  return value;
}

function nonNegative(value: number | undefined, fallback: number, field: string): number {
  if (value === undefined) return fallback;
  if (!Number.isFinite(value) || value < 0) throw new InvalidQueueInput(field);
  return value;
}

function positiveInt(value: number | undefined, fallback: number, field: string): number {
  const n = positive(value, fallback, field);
  if (!Number.isInteger(n)) throw new InvalidQueueInput(field);
  return n;
}

export function settings(name: string, options: QueueOptions): QueueSettings {
  if (typeof name !== "string" || !QUEUE_NAME.test(name)) throw new InvalidQueueInput("name");
  const lanes = options.lanes ?? DEFAULTS.lanes;
  if (
    !Array.isArray(lanes) ||
    lanes.length === 0 ||
    new Set(lanes).size !== lanes.length ||
    !lanes.every((lane) => typeof lane === "string" && LANE.test(lane))
  ) {
    throw new InvalidQueueInput("lanes");
  }
  const clock = options.clock ?? (() => new Date());
  const pageLimit = positiveInt(options.pageLimit, DEFAULTS.pageLimit, "pageLimit");
  if (pageLimit > 500) throw new InvalidQueueInput("pageLimit");
  return {
    name,
    view: `queue_${name}`,
    caller: `queue.${name}`,
    lanes: [...lanes],
    lease: positive(options.lease, DEFAULTS.lease, "lease"),
    maxAge: positive(options.maxAge, DEFAULTS.maxAge, "maxAge"),
    maxAttempts: positiveInt(options.maxAttempts, DEFAULTS.maxAttempts, "maxAttempts"),
    retryBackoff: positive(options.retryBackoff, DEFAULTS.retryBackoff, "retryBackoff"),
    clockSkew: nonNegative(options.clockSkew, DEFAULTS.clockSkew, "clockSkew"),
    defineView: options.defineView ?? true,
    pageLimit,
    maxPagesPerScan: positiveInt(
      options.maxPagesPerScan,
      DEFAULTS.maxPagesPerScan,
      "maxPagesPerScan"
    ),
    clock,
    sleep: options.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms))),
    realTimers: options.sleep === undefined,
    newId: options.newId ?? monotonicUlid(clock),
    startOffset: options.startOffset ?? ((n) => Math.floor(secureRandom() * Math.min(n, 4))),
    random: options.random ?? secureRandom,
  };
}

export function withQuery(path: string, params: Record<string, string | number | undefined>) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined) query.set(key, String(value));
  }
  const qs = query.toString();
  return qs ? `${path}?${qs}` : path;
}

/** Everything `Queue` and `Job` share: the wire, the answer classes, the payload rules. */
export class QueueCore {
  readonly shared: QueueShared;

  constructor(
    readonly s: QueueSettings,
    private readonly transport: QueueTransport
  ) {
    this.shared = transport.shared(s.name);
  }

  now(): number {
    return this.s.clock().getTime();
  }

  entityId(id: string): string {
    return `queue:${this.s.name}:item:${id}`;
  }

  eventType(state: string): string {
    return `queue.${this.s.name}.item.${state}`;
  }

  /** The state a queue event type names, or `undefined` for a foreign type. */
  stateOf(eventType: string): string | undefined {
    const prefix = `queue.${this.s.name}.item.`;
    if (!eventType.startsWith(prefix)) return undefined;
    const state = eventType.slice(prefix.length);
    const known: readonly string[] = [...OPEN_STATES, ...TERMINAL_STATES];
    return known.includes(state) ? state : undefined;
  }

  request(request: DirectRequest): Promise<DirectAnswer> {
    return this.transport.send({
      ...request,
      headers: { "X-Allsource-Caller": this.s.caller, ...request.headers },
    });
  }

  retryAfter(answer: DirectAnswer): number | undefined {
    return queueRetryAfter(answer.headers.get("Retry-After"), this.now());
  }

  apiError(answer: DirectAnswer): AllSourceError {
    const message = `AllSource API error: ${answer.status}`;
    if (answer.status === 400 && errorCode(answer.body) === "invalid_view") {
      const detail = isPlainObject(answer.body) ? String(answer.body.detail ?? "") : "";
      return new InvalidViewError(message, answer.status, answer.body, detail);
    }
    return new AllSourceError(message, answer.status, answer.body, this.retryAfter(answer));
  }

  /** A read: `2xx` and `accept` come back; quota refusals and every other status raise. */
  async read(request: DirectRequest, accept: readonly number[] = []): Promise<DirectAnswer> {
    const answer = await this.request(request);
    const code = errorCode(answer.body);
    if (answer.status === 402 || (answer.status === 429 && code === "quota_exceeded")) {
      throw new QuotaExceeded(answer.status);
    }
    if ((answer.status >= 200 && answer.status < 300) || accept.includes(answer.status)) {
      return answer;
    }
    throw this.apiError(answer);
  }

  checkRef(ref: unknown): string | undefined {
    if (ref === undefined) return undefined;
    if (typeof ref !== "string" || utf8Length(ref) > REF_LIMIT) throw new InvalidQueueInput("ref");
    return ref;
  }

  checkData(data: unknown): Record<string, unknown> | undefined {
    if (data === undefined) return undefined;
    if (!isPlainObject(data)) throw new InvalidQueueInput("data");
    return data;
  }

  /** Serializes the envelope after measuring `payload`; over the cap nothing is built. */
  envelope(
    eventType: string,
    entityId: string,
    expectedVersion: number | undefined,
    payload: Record<string, unknown>
  ): string {
    const bytes = utf8Length(serialize(payload));
    if (bytes > PAYLOAD_LIMIT) throw new PayloadTooLarge(bytes, PAYLOAD_LIMIT);
    return expectedVersion === undefined
      ? serialize({ event_type: eventType, entity_id: entityId, payload })
      : serialize({
          event_type: eventType,
          entity_id: entityId,
          expected_version: expectedVersion,
          payload,
        });
  }

  /**
   * An append conditional on `expected`, writing `seq = expected + 1` with the
   * item's `lane` and `rank` first in the payload.
   */
  itemWrite(
    state: string,
    item: ItemCoordinates,
    expected: number,
    extra: Record<string, unknown>,
    matches: (event: QueueEvent) => boolean = () => true
  ): Write {
    const seq = expected + 1;
    const eventType = this.eventType(state);
    const payload = { lane: item.lane, rank: formatRank(item.rank), seq, ...extra };
    return {
      id: item.id,
      entityId: item.entityId,
      eventType,
      seq,
      body: this.envelope(eventType, item.entityId, expected, payload),
      matches,
    };
  }

  /** Sends one conditional append and classifies its answers (design, "Answers to an append"). */
  async append(write: Write): Promise<AppendResult> {
    let sends = 0;
    let resent = false;
    for (;;) {
      sends += 1;
      let answer: DirectAnswer | undefined;
      try {
        answer = await this.request({ method: "POST", path: "/api/v1/events", body: write.body });
      } catch (error) {
        if (!(error instanceof NoAnswer)) throw error;
      }
      if (answer) {
        const { status } = answer;
        const code = errorCode(answer.body);
        if (status >= 200 && status < 300) {
          return { ok: true, version: this.ackVersion(answer.body, write) };
        }
        if (status === 409 && code === "version_conflict") {
          if (write.enqueue && resent) throw new OutcomeUnknown(write.id);
          return { ok: false };
        }
        if (status === 402 || (status === 429 && code === "quota_exceeded")) {
          throw new QuotaExceeded(status);
        }
        if (isRefusal(status, code)) {
          if (sends >= MAX_SENDS) throw this.apiError(answer);
          await this.s.sleep(this.retryAfter(answer) ?? backoffMs(sends - 1, this.s.random));
          continue;
        }
        if (status === 422 && isSchemaViolation(answer.body)) throw new EventRejected(answer.body);
        if (status >= 400 && status < 500) throw this.apiError(answer);
      }
      if (write.enqueue && resent) throw new OutcomeUnknown(write.id);
      const events = await this.readBack(write);
      if (write.enqueue) {
        if (events.length > 0) return { ok: true, version: write.seq };
        resent = true;
        continue;
      }
      const mine = events.find((event) => event.version === write.seq && write.matches(event));
      return mine ? { ok: true, version: write.seq } : { ok: false };
    }
  }

  private ackVersion(body: unknown, write: Write): number {
    const ack = isPlainObject(body) && isPlainObject(body.data) ? body.data : body;
    const version = isPlainObject(ack) ? ack.version : undefined;
    if (typeof version !== "number") return write.seq;
    if (version !== write.seq) {
      console.warn(
        `allsource queue: ${write.entityId} acknowledged version ${version}, expected ${write.seq}`
      );
    }
    return version;
  }

  /** The ambiguous-outcome read: one strong read of the sent event type. */
  private async readBack(write: Write): Promise<QueueEvent[]> {
    try {
      return await this.events(
        { entity_id: write.entityId, event_type: write.eventType, limit: 5, order: "desc" },
        true
      );
    } catch (error) {
      if (error instanceof QuotaExceeded) throw error;
      throw new OutcomeUnknown(write.id);
    }
  }

  /** The item's newest event among the three newest by `(timestamp, version)`, by version. */
  async newest(entityId: string): Promise<QueueEvent | undefined> {
    const events = await this.events({ entity_id: entityId, limit: 3, order: "desc" }, true);
    let best: QueueEvent | undefined;
    for (const event of events) {
      if (typeof event.version !== "number") continue;
      if (!best || event.version > (best.version ?? 0)) best = event;
    }
    return best;
  }

  async events(
    query: Record<string, string | number | undefined>,
    strong: boolean
  ): Promise<QueueEvent[]> {
    const answer = await this.read({
      method: "GET",
      path: withQuery("/api/v1/events/query", query),
      headers: strong ? { "X-Consistency": "strong" } : undefined,
    });
    const events = isPlainObject(answer.body) ? answer.body.events : undefined;
    if (!Array.isArray(events)) return [];
    return events.filter(
      (event): event is QueueEvent =>
        isPlainObject(event) &&
        typeof event.event_type === "string" &&
        isPlainObject(event.payload) &&
        (event.version === undefined || typeof event.version === "number")
    );
  }

  async page(
    lane: string,
    after: string | undefined,
    limit: number,
    ifNoneMatch?: string
  ): Promise<QueuePage | "not_modified"> {
    const answer = await this.read(
      {
        method: "GET",
        path: withQuery(`/api/v1/views/${this.s.view}/entities`, {
          prefix: `${lane}:`,
          after,
          limit,
        }),
        headers: ifNoneMatch ? { "If-None-Match": ifNoneMatch } : undefined,
      },
      [304]
    );
    if (answer.status === 304) return "not_modified";
    const body = isPlainObject(answer.body) ? answer.body : {};
    const rows: QueueRow[] = [];
    for (const entity of Array.isArray(body.rows) ? body.rows : []) {
      const row = this.parseRow(entity);
      if (row) rows.push(row);
    }
    return {
      rows,
      next: typeof body.next === "string" ? body.next : null,
      revision: typeof body.revision === "number" ? body.revision : 0,
      etag: answer.headers.get("ETag"),
    };
  }

  droppedRows = 0;

  /** A row that fails the binding is dropped and counted, never coerced. */
  parseRow(entity: unknown): QueueRow | undefined {
    const row = this.bindRow(entity);
    if (!row) this.droppedRows += 1;
    return row;
  }

  private bindRow(entity: unknown): QueueRow | undefined {
    if (!isPlainObject(entity) || typeof entity.key !== "string") return undefined;
    const state = entity.state;
    if (!isPlainObject(state)) return undefined;
    const marker = `queue:${this.s.name}:item:`;
    const at = entity.key.lastIndexOf(marker);
    const id = at < 0 ? "" : entity.key.slice(at + marker.length);
    if (!ULID.test(id)) return undefined;
    const { seq, lane, rank, status, attempts, expires_at } = state;
    if (typeof seq !== "number" || !Number.isInteger(seq) || seq < 1) return undefined;
    if (typeof lane !== "string" || !LANE.test(lane)) return undefined;
    if (typeof rank !== "string" || !/^[0-9]{9}$/.test(rank)) return undefined;
    if (typeof status !== "string" || !(OPEN_STATES as readonly string[]).includes(status)) {
      return undefined;
    }
    if (typeof attempts !== "number" || !Number.isInteger(attempts) || attempts < 0) {
      return undefined;
    }
    if (typeof expires_at !== "string" || Number.isNaN(Date.parse(expires_at))) return undefined;
    const optional = (key: string, time = false): string | undefined | null => {
      const value = state[key];
      if (value === undefined || value === null) return undefined;
      if (typeof value !== "string") return null;
      if (time && Number.isNaN(Date.parse(value))) return null;
      return value;
    };
    const leaseUntil = optional("lease_until", true);
    const notBefore = optional("not_before", true);
    if (leaseUntil === null || notBefore === null) return undefined;
    if (status === "claimed" && leaseUntil === undefined) return undefined;
    const row: QueueRow = {
      key: entity.key,
      id,
      entity_id: this.entityId(id),
      lane,
      rank: Number(rank),
      status: status as QueueRow["status"],
      seq,
      attempts,
      expires_at,
    };
    for (const key of ["ref", "worker", "last_error", "enqueued_at", "updated_at"] as const) {
      const value = optional(key);
      if (typeof value === "string") row[key] = value;
    }
    if (leaseUntil !== undefined) row.lease_until = leaseUntil;
    if (notBefore !== undefined) row.not_before = notBefore;
    return row;
  }
}
