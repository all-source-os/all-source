import {
  type Es256AssertionProvider,
  KEY_PROOF_HEADER,
  type RevokedClientKey,
  type RotatedClientKey,
  type SuccessorKey,
} from "./assertion";
import { CircuitBreaker, type CircuitState } from "./circuit-breaker";
import type {
  ConsumerEvent,
  ConsumerState,
  DetectDuplicatesOptions,
  DetectDuplicatesResponse,
  ListEntitiesParams,
  ListEntitiesResponse,
  ListStreamsResponse,
  ProjectionReplayAnalysis,
  ProjectionReplayRun,
  ProjectionsResponse,
  StreamInfo,
  StreamsParams,
  TenantStats,
} from "./core-types";
import { CredentialError, type CredentialProvider, resolveBearer } from "./credentials";
import { type EventFolder, foldEvents } from "./fold";
import { normalizeEventType } from "./normalize";
import { EntityPaginator, EventPaginator } from "./paginate";
import { Queue } from "./queue";
import {
  type DirectAnswer,
  type DirectRequest,
  NoAnswer,
  type QueueOptions,
  QueueShared,
} from "./queue-core";
import {
  type AllSourceConfig,
  AllSourceError,
  type ConditionalReadOptions,
  type CreatedEvent,
  type EntityState,
  type EntityStateOptions,
  EpochChangedError,
  type Event,
  isCoreRestarting,
  ProtocolError,
  type ResponseMeta,
  type WebSocketConstructor,
  type FeedOptions,
  type FeedPage,
  type HealthResponse,
  type IngestEventInput,
  type IngestOptions,
  InvalidViewError,
  type LatestManyOptions,
  NotModified,
  type PrimeProjection,
  type PrimeProjectionAck,
  type PrimeProvenance,
  type PrimeSnapshot,
  type QueryEventsParams,
  type QueryEventsResponse,
  type ReadModelCommit,
  type ReadModelCommitResult,
  type ReadModelHandle,
  type ReadModelPage,
  type ReadModelPageOptions,
  type RetryConfig,
  VersionConflictError,
  type ViewChangesOptions,
  type ViewChangesPage,
  type ViewDefinition,
  type ViewEntitiesOptions,
  type ViewEntitiesPage,
  type ViewEntity,
  type ViewInfo,
  ViewResetError,
  type ViewRow,
  ViewRowNotFound,
  type ViewSummary,
  type ViewSyncCheckpoint,
  type ViewSyncItem,
  type ViewSyncOptions,
} from "./types";
import {
  DEFAULT_INDEX_BUILDING_RETRY_MS,
  DEFAULT_SEARCH_INDEX_WAIT_MS,
  type HybridSearchParams,
  hybridBody,
  SearchIndexBuildingError,
  type SearchResult,
  type SemanticSearchParams,
  searchError,
  searchResult,
  semanticQuery,
} from "./search";
import {
  type ApproveSignatureRequestParams,
  approveBody,
  type FiledSignatureRequest,
  type FileSignatureRequestParams,
  fileBody,
  type ListSignatureRequestsParams,
  type RejectSignatureRequestParams,
  rejectBody,
  requestPath,
  type SignatureRequest,
  type SignatureRequestPage,
  type SigningKey,
  signingError,
} from "./signing";
import { EventStreamClient, encodeSegment } from "./ws";

const DEFAULT_TIMEOUT = 30_000;

const DEFAULT_RETRY: Required<RetryConfig> = {
  maxRetries: 3,
  baseDelay: 200,
  backoffFactor: 2.0,
  maxDelay: 10_000,
  unavailableWindow: 20_000,
};

const RESTART_FIRST_DELAY_MS = 250;
const RESTART_MAX_DELAY_MS = 2_000;

const RETRYABLE_STATUS_CODES = new Set([408, 429, 500, 502, 503, 504]);

/** Extra time a long-poll request gets on top of the seconds Core may hold it. */
const LONG_POLL_GRACE_MS = 10_000;

/** Pause between `sync` polls when Core answered caught-up without holding the request. */
const IDLE_POLL_MS = 1_000;

interface SendOptions {
  body?: unknown;
  headers?: Record<string, string>;
  /** Non-2xx statuses handed back to the caller instead of thrown. */
  accept?: readonly number[];
  timeoutMs?: number;
  /**
   * Called once per attempt; its bearer replaces the client's credential and
   * its body and headers replace `body` and extend `headers`, so a retry never
   * resends a single-use proof.
   */
  mint?: () => Promise<MintedAttempt>;
}

interface MintedAttempt {
  bearer: string;
  headers?: Record<string, string>;
  body?: unknown;
}

type Credential =
  | { kind: "static"; key: string }
  | { kind: "provider"; provider: CredentialProvider };

interface RawResponse {
  status: number;
  etag: string | null;
  headers: Headers;
  body: unknown;
  bodyBytes: number;
}

function utf8Length(text: string): number {
  return new TextEncoder().encode(text).length;
}

function responseMeta(res: RawResponse): ResponseMeta {
  return {
    etag: res.etag,
    rateLimit: res.headers.get("RateLimit"),
    rateLimitPolicy: res.headers.get("RateLimit-Policy"),
    bodyBytes: res.bodyBytes,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function numberField(body: Record<string, unknown>, key: string): number {
  const value = body[key];
  return typeof value === "number" ? value : Number.NaN;
}

function apiError(
  status: number,
  statusText: string,
  body: unknown,
  retryAfterMs: number | undefined
): AllSourceError {
  const message = `AllSource API error: ${status} ${statusText}`;
  if (isRecord(body)) {
    if (status === 409 && body.error === "version_conflict") {
      return new VersionConflictError(
        message,
        status,
        body,
        numberField(body, "expected_version"),
        numberField(body, "current_version")
      );
    }
    if (status === 409 && body.error === "view_reset") {
      return new ViewResetError(message, status, body, numberField(body, "generation"));
    }
    if (status === 400 && body.error === "invalid_view") {
      return new InvalidViewError(message, status, body, String(body.detail ?? ""));
    }
  }
  return new AllSourceError(message, status, body, retryAfterMs);
}

/** `Retry-After` is either delta-seconds or an HTTP date (RFC 9110 section 10.2.3). */
function parseRetryAfter(value: string | null): number | undefined {
  if (value === null || value.trim() === "") return undefined;
  const seconds = Number(value);
  if (Number.isFinite(seconds)) return Math.max(0, seconds * 1000);
  const date = Date.parse(value);
  return Number.isNaN(date) ? undefined : Math.max(0, date - Date.now());
}

function withQuery(path: string, params: object): string {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null) {
      query.set(key, String(value));
    }
  }
  const qs = query.toString();
  return qs ? `${path}?${qs}` : path;
}

function conditionalHeaders(ifNoneMatch: string | undefined): Record<string, string> | undefined {
  return ifNoneMatch ? { "If-None-Match": ifNoneMatch } : undefined;
}

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal?.aborted) return resolve();
    const timer = setTimeout(done, ms);
    function done() {
      clearTimeout(timer);
      signal?.removeEventListener("abort", done);
      resolve();
    }
    signal?.addEventListener("abort", done, { once: true });
  });
}

const segment = encodeURIComponent;

/** Raw create-ack as returned by the gateway (id keyed as `event_id`). */
interface RawCreatedEvent {
  event_id?: string;
  id?: string;
  timestamp: string;
  version?: number;
  valid_from?: string;
  recorded_at?: string;
}

const CALLER = /^[a-z][a-z0-9_.]{0,63}$/;

function callerHeaders(caller: string | undefined): Record<string, string> | undefined {
  if (caller === undefined) return undefined;
  if (!CALLER.test(caller)) throw new Error(`caller must match ${CALLER}`);
  return { "X-Allsource-Caller": caller };
}

const READ_ID_HEADER = "X-Allsource-Read-Id";

function normalizedInput(event: IngestEventInput): IngestEventInput {
  return { ...event, event_type: normalizeEventType(event.event_type) };
}

/** The listing as Core sends it, before completeness is judged. */
interface RawListStreams {
  streams: StreamInfo[];
  total: number;
  complete?: boolean | null;
  reason?: string | null;
}

function judgeStreams(raw: RawListStreams, withBytes: boolean): ListStreamsResponse {
  const sized = raw.streams.every(
    (s) => typeof s.estimated_bytes === "number" && typeof s.events_last_7d === "number"
  );
  let incomplete: string | null;
  if (withBytes && (typeof raw.complete !== "boolean" || !sized)) {
    incomplete = "bytes_unavailable";
  } else if (raw.complete === true) {
    incomplete = null;
  } else if (raw.complete === false) {
    incomplete = raw.reason ?? "scan_interrupted";
  } else {
    incomplete = "completeness_unknown";
  }
  return { streams: raw.streams, total: raw.total, complete: incomplete === null, incomplete };
}

function parseBody(text: string): unknown {
  if (text === "") return null;
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

function normalizeCreated(raw: RawCreatedEvent): CreatedEvent {
  return {
    id: raw.event_id ?? raw.id ?? "",
    timestamp: raw.timestamp,
    version: raw.version,
    valid_from: raw.valid_from,
    recorded_at: raw.recorded_at,
  };
}

/**
 * Strips trailing slashes in linear time.
 *
 * The previous implementation used `replace(/\/+$/, "")`. That pattern
 * backtracks polynomially: a caller-supplied `baseUrl` ending in a long run of
 * slashes (e.g. "https://x/" + "/".repeat(50_000)) makes the regex engine retry
 * every split point, hanging the thread. `baseUrl` is library input, so a
 * caller passing a value built from user data could stall their own process.
 * A scan from the end has no backtracking to do.
 */
function stripTrailingSlashes(url: string): string {
  let end = url.length;
  while (end > 0 && url.charCodeAt(end - 1) === 47 /* "/" */) end--;
  return url.slice(0, end);
}

export class AllSourceClient {
  private readonly baseUrl: string;
  private readonly credential: Credential;
  private readonly timeout: number;
  private readonly retryConfig: Required<RetryConfig>;
  private readonly circuitBreaker: CircuitBreaker;
  private readonly searchIndexWait: number;
  private readonly fetch: typeof globalThis.fetch;
  private readonly queueShared = new Map<string, QueueShared>();
  private readonly encodingHeader: Record<string, string>;
  private readonly webSocket: WebSocketConstructor | undefined;

  constructor(config: AllSourceConfig) {
    if (!config.baseUrl) throw new Error("baseUrl is required");
    const { apiKey, credentials } = config;
    if (apiKey && credentials) {
      throw new Error("pass either apiKey or credentials, not both");
    }
    if (credentials) {
      this.credential = { kind: "provider", provider: credentials };
    } else if (apiKey) {
      this.credential = { kind: "static", key: apiKey };
    } else {
      throw new Error("apiKey or credentials is required");
    }

    this.baseUrl = stripTrailingSlashes(config.baseUrl);
    this.timeout = config.timeout ?? DEFAULT_TIMEOUT;

    this.retryConfig = {
      maxRetries: config.retry?.maxRetries ?? DEFAULT_RETRY.maxRetries,
      baseDelay: config.retry?.baseDelay ?? DEFAULT_RETRY.baseDelay,
      backoffFactor: config.retry?.backoffFactor ?? DEFAULT_RETRY.backoffFactor,
      maxDelay: config.retry?.maxDelay ?? DEFAULT_RETRY.maxDelay,
      unavailableWindow: config.retry?.unavailableWindow ?? DEFAULT_RETRY.unavailableWindow,
    };

    this.circuitBreaker = new CircuitBreaker(config.circuitBreaker);
    this.searchIndexWait = config.searchIndexWait ?? DEFAULT_SEARCH_INDEX_WAIT_MS;
    this.fetch = config.fetch ?? globalThis.fetch;
    this.encodingHeader = config.gzip === false ? {} : { "Accept-Encoding": "gzip" };
    this.webSocket = config.webSocket;
  }

  /** The circuit breaker's current state. */
  circuitState(): CircuitState {
    return this.circuitBreaker.state;
  }

  /**
   * A client for Core's event stream with this client's base URL and
   * credential. Point the client at Core (`:3900`) to use it.
   */
  eventStream(): EventStreamClient {
    const credential = this.credential.kind === "static" ? this.credential.key : this.credential.provider;
    return new EventStreamClient(this.baseUrl, credential, this.webSocket);
  }

  /**
   * Ingest a single event into AllSource Core.
   *
   * Returns the created event's `id`, `timestamp` and `version`. The gateway
   * wraps the ack in a `{ data }` envelope and keys the id as `event_id`; this
   * unwraps and normalizes it to `id`. The event type is sent through
   * `normalizeEventType`, so `UserCreated` is stored as `user.created`.
   */
  async ingestEvent(event: IngestEventInput, options: IngestOptions = {}): Promise<CreatedEvent> {
    const res = await this.send("POST", "/api/v1/events", {
      body: normalizedInput(event),
      headers: callerHeaders(options.caller),
    });
    const body = res.body as { data?: RawCreatedEvent } & RawCreatedEvent;
    return normalizeCreated(body.data ?? body);
  }

  /**
   * A work queue named `name` (`^[a-z][a-z0-9_]{0,41}$`), on the view
   * `queue_<name>`. Its requests carry `X-Allsource-Caller: queue.<name>` and
   * bypass the client's retries and circuit breaker.
   */
  queue(name: string, options: QueueOptions = {}): Queue {
    return new Queue(name, options, {
      send: (request) => this.sendDirect(request),
      shared: (queueName) => {
        let shared = this.queueShared.get(queueName);
        if (!shared) {
          shared = new QueueShared();
          this.queueShared.set(queueName, shared);
        }
        return shared;
      },
    });
  }

  /**
   * Ingest a batch of events into AllSource Core.
   *
   * Returns how many were ingested and the created events
   * (`id` / `timestamp` / `version`). Event types are normalized as in
   * `ingestEvent`. `expected_version` is honoured per item and items apply in
   * order, so a conflict can leave the batch partly applied.
   */
  async ingestBatch(
    events: IngestEventInput[]
  ): Promise<{ count: number; events: CreatedEvent[] }> {
    const res = await this.request<{ data: RawCreatedEvent[]; count: number }>(
      "POST",
      "/api/v1/events/batch",
      { events: events.map(normalizedInput) }
    );
    return { count: res.count, events: (res.data ?? []).map(normalizeCreated) };
  }

  /**
   * Query events with optional filters.
   *
   * With `ifNoneMatch` set to an earlier response's `etag`, an unchanged
   * result comes back as `NotModified` instead of the events.
   */
  queryEvents(params?: QueryEventsParams): Promise<QueryEventsResponse>;
  queryEvents(
    params: QueryEventsParams,
    options: ConditionalReadOptions
  ): Promise<QueryEventsResponse | NotModified>;
  async queryEvents(
    params: QueryEventsParams = {},
    options: ConditionalReadOptions = {}
  ): Promise<QueryEventsResponse | NotModified> {
    const { caller, read_id, payload_filter, ...filters } = params;
    const path = withQuery("/api/v1/events/query", {
      ...filters,
      payload_filter: payload_filter === undefined ? undefined : JSON.stringify(payload_filter),
    });
    const res = await this.send("GET", path, {
      headers: {
        ...conditionalHeaders(options.ifNoneMatch),
        ...callerHeaders(caller),
        ...(read_id === undefined ? undefined : { [READ_ID_HEADER]: read_id.toString() }),
      },
    });
    if (res.status === 304) return new NotModified(res.etag ?? options.ifNoneMatch ?? null);
    const body = res.body as QueryEventsResponse;
    const meta = responseMeta(res);
    return res.etag === null ? { ...body, meta } : { ...body, etag: res.etag, meta };
  }

  /**
   * Walk `queryEvents` page by page with `limit`/`offset` (`limit` defaults to
   * 100 per page). Every page carries one `X-Allsource-Read-Id`. Throws
   * `ProtocolError` when the server repeats a page instead of honouring
   * `offset`.
   */
  queryEventsPaged(params: QueryEventsParams = {}): EventPaginator {
    return new EventPaginator((p) => this.queryEvents(p), params);
  }

  /** Every event of one entity. */
  getEntityEvents(entityId: string): Promise<QueryEventsResponse> {
    return this.queryEvents({ entity_id: entityId });
  }

  /** Every event of one type. */
  getEventsByType(eventType: string): Promise<QueryEventsResponse> {
    return this.queryEvents({ event_type: eventType });
  }

  /**
   * Distinct entities, most recently active first unless `order: "asc"`.
   * The order is total (ties break on `entity_id`), so offset paging is stable.
   */
  async listEntities(params: ListEntitiesParams = {}): Promise<ListEntitiesResponse> {
    const res = await this.send("GET", withQuery("/api/v1/entities", params));
    return res.body as ListEntitiesResponse;
  }

  /** Walk `listEntities` page by page; see `queryEventsPaged`. */
  listEntitiesPaged(params: ListEntitiesParams = {}): EntityPaginator {
    return new EntityPaginator((p) => this.listEntities(p), params);
  }

  /**
   * Entities sharing values of the payload fields in `groupBy` (comma
   * separated), among those with an event of `eventTypePrefix`.
   */
  async detectDuplicates(
    eventTypePrefix: string,
    groupBy: string,
    options: DetectDuplicatesOptions = {}
  ): Promise<DetectDuplicatesResponse> {
    const path = withQuery("/api/v1/entities/duplicates", {
      event_type_prefix: eventTypePrefix,
      group_by: groupBy,
      limit: options.limit,
      offset: options.offset,
    });
    const res = await this.send("GET", path);
    return res.body as DetectDuplicatesResponse;
  }

  /** Core's projections. */
  async listProjections(): Promise<ProjectionsResponse> {
    const res = await this.send("GET", "/api/v1/projections");
    return res.body as ProjectionsResponse;
  }

  /** Analyze one enabled tenant projection without changing events or state. */
  async analyzeProjectionReplay(projectionName: string): Promise<ProjectionReplayAnalysis> {
    return this.data("POST", "/api/replay/preview", { projection_name: projectionName });
  }

  /** Start an atomic rebuild of one enabled tenant projection. */
  async startProjectionReplay(projectionName: string): Promise<ProjectionReplayRun> {
    return this.data("POST", "/api/replay", { projection_name: projectionName });
  }

  /** The authenticated tenant's replay runs. */
  async listProjectionReplays(): Promise<ProjectionReplayRun[]> {
    return this.data("GET", "/api/replay");
  }

  /** One of the tenant's replay runs. */
  async getProjectionReplay(replayId: string): Promise<ProjectionReplayRun> {
    return this.data("GET", `/api/replay/${segment(replayId)}`);
  }

  /** Cancel a running rebuild without publishing its partial generation. */
  async cancelProjectionReplay(replayId: string): Promise<ProjectionReplayRun> {
    return this.data("POST", `/api/replay/${segment(replayId)}/cancel`, {});
  }

  /**
   * Register a durable consumer. Core tracks its WAL position; reconnecting
   * the event stream with its id replays everything since the last ack.
   */
  async registerConsumer(
    consumerId: string,
    eventTypeFilters: readonly string[] = []
  ): Promise<ConsumerState> {
    const res = await this.send("POST", "/api/v1/consumers", {
      body: { consumer_id: consumerId, event_type_filters: eventTypeFilters },
    });
    return res.body as ConsumerState;
  }

  /** A consumer's cursor position and filters. */
  async getConsumer(consumerId: string): Promise<ConsumerState> {
    const res = await this.send("GET", `/api/v1/consumers/${encodeSegment(consumerId)}`);
    return res.body as ConsumerState;
  }

  /**
   * Events since the consumer's last ack (Core caps a batch at 100 by
   * default). The cursor moves only on `ackConsumer`, so an unacked poll
   * returns the same events again.
   */
  async pollConsumerEvents(consumerId: string, limit?: number): Promise<ConsumerEvent[]> {
    const path = withQuery(`/api/v1/consumers/${encodeSegment(consumerId)}/events`, { limit });
    const res = await this.send("GET", path);
    const events = isRecord(res.body) && Array.isArray(res.body.events) ? res.body.events : [];
    return events.map((raw: Record<string, unknown>) => {
      const { position, ...event } = raw;
      return { position: position as number, event: event as unknown as Event };
    });
  }

  /** Acknowledge events up to `position`; a reconnect replays from `position + 1`. */
  async ackConsumer(consumerId: string, position: number): Promise<void> {
    await this.send("POST", `/api/v1/consumers/${encodeSegment(consumerId)}/ack`, {
      body: { position },
    });
  }

  /** Save a projection worker's checkpoint: `ackConsumer` under the worker's name. */
  saveCheckpoint(workerName: string, position: number): Promise<void> {
    return this.ackConsumer(workerName, position);
  }

  /** A projection worker's last checkpoint, `null` for a fresh worker. */
  async loadCheckpoint(workerName: string): Promise<number | null> {
    return (await this.getConsumer(workerName)).cursor_position ?? null;
  }

  /** The calling tenant's streams, judged for completeness. */
  async listStreams(params: StreamsParams = {}): Promise<ListStreamsResponse> {
    const path = withQuery("/api/v1/streams", {
      with_bytes: params.withBytes ? "true" : undefined,
      sort: params.sort,
      limit: params.limit,
      offset: params.offset,
    });
    const res = await this.send("GET", path);
    return judgeStreams(res.body as RawListStreams, params.withBytes === true);
  }

  /**
   * Per-event-type counts and the time range of the calling tenant's events.
   * Throws `ProtocolError` when the reply has no census, rather than report
   * an empty one.
   */
  async tenantStats(): Promise<TenantStats> {
    const res = await this.send("GET", "/api/v1/stats");
    const body = res.body;
    if (!isRecord(body) || !isRecord(body.event_types)) {
      throw new ProtocolError("GET /api/v1/stats answered without `event_types`");
    }
    return {
      event_types: body.event_types as Record<string, number>,
      oldest: (body.oldest_event as string | null | undefined) ?? null,
      newest: (body.newest_event as string | null | undefined) ?? null,
    };
  }

  /**
   * Hybrid (semantic plus keyword) search over the calling tenant's resident
   * events. The first search enrolls the tenant; while its index builds, Core
   * answers `503 index_building`, which this waits out for `searchIndexWait`.
   */
  async searchHybrid(params: HybridSearchParams): Promise<SearchResult> {
    const res = await this.searchSend("POST", "/api/v1/search/hybrid", hybridBody(params));
    return searchResult(res.body, res.headers);
  }

  /** Semantic search over the calling tenant's resident events; same waiting rule as `searchHybrid`. */
  async searchSemantic(params: SemanticSearchParams): Promise<SearchResult> {
    const path = withQuery("/api/v1/search/semantic", semanticQuery(params));
    const res = await this.searchSend("GET", path);
    return searchResult(res.body, res.headers);
  }

  /**
   * File a signature request over a payload's digest with a request key.
   * `created` is `false` for an idempotent hit on a pending request. Honours
   * `Retry-After` once on `signing_rate_limited`.
   */
  async fileSignatureRequest(params: FileSignatureRequestParams): Promise<FiledSignatureRequest> {
    const res = await this.signingSend("POST", "/api/v1/signing/requests", fileBody(params), true);
    return { request: res.body as SignatureRequest, created: res.status === 201 };
  }

  async getSignatureRequest(id: string): Promise<SignatureRequest> {
    return (await this.signingSend("GET", requestPath(id))).body as SignatureRequest;
  }

  /** Requests oldest `requested_at` first; pass `next` back as `after`. */
  async listSignatureRequests(params: ListSignatureRequestsParams = {}): Promise<SignatureRequestPage> {
    const path = withQuery("/api/v1/signing/requests", params);
    const body = (await this.signingSend("GET", path)).body as Partial<SignatureRequestPage>;
    return { requests: body.requests ?? [], next: body.next ?? null };
  }

  /**
   * Approve with an approve key, from a human session only: resends the exact
   * payload and returns the issued request with its signature. Never retried.
   */
  async approveSignatureRequest(id: string, params: ApproveSignatureRequestParams): Promise<SignatureRequest> {
    return (await this.signingSend("POST", requestPath(id, "approve"), approveBody(params))).body as SignatureRequest;
  }

  /** Reject with an approve key. Never retried. */
  async rejectSignatureRequest(id: string, params: RejectSignatureRequestParams): Promise<SignatureRequest> {
    return (await this.signingSend("POST", requestPath(id, "reject"), rejectBody(params))).body as SignatureRequest;
  }

  /** Cancel a pending request filed by this client. Never retried. */
  async cancelSignatureRequest(id: string): Promise<SignatureRequest> {
    return (await this.signingSend("POST", requestPath(id, "cancel"))).body as SignatureRequest;
  }

  async getSigningKey(alias: string): Promise<SigningKey> {
    return (await this.signingSend("GET", `/api/v1/signing/keys/${encodeURIComponent(alias)}`)).body as SigningKey;
  }

  async listSigningKeys(): Promise<SigningKey[]> {
    const body = (await this.signingSend("GET", "/api/v1/signing/keys")).body as { keys?: SigningKey[] };
    return body.keys ?? [];
  }

  /**
   * `send` for signing: no retries and no circuit breaker. Only filing
   * (`retryRateLimitOnce`) resends once after `Retry-After` on
   * `signing_rate_limited`; approve, reject and cancel must never repeat.
   * Every write carries a fresh assertion: Core spends one per signing write
   * and refuses a reused `jti` with `assertion_replayed`.
   */
  private async signingSend(
    method: string,
    path: string,
    body?: unknown,
    retryRateLimitOnce = false
  ): Promise<RawResponse> {
    let retried = false;
    for (;;) {
      try {
        const auth = await this.authHeaders(method !== "GET");
        return await this.attempt(method, path, { body }, auth, undefined);
      } catch (error) {
        if (!(error instanceof AllSourceError)) throw error;
        const typed = signingError(error);
        if (retryRateLimitOnce && !retried && typed.status === 429 && typed.code === "signing_rate_limited") {
          retried = true;
          await sleep(typed.retryAfterMs ?? 1_000);
          continue;
        }
        throw typed;
      }
    }
  }

  /**
   * `send` for search: `index_building` is resent after `Retry-After` until
   * `searchIndexWait` is spent, `search_capacity`/`search_unavailable` raise
   * at once, and nothing reaches the circuit breaker, so a building index
   * never blocks the same client's ingest.
   */
  private async searchSend(method: string, path: string, body?: unknown): Promise<RawResponse> {
    const started = Date.now();
    let attempt = 0;
    for (;;) {
      try {
        return await this.attempt(method, path, { body }, await this.authHeaders(), undefined);
      } catch (error) {
        const typed = error instanceof AllSourceError ? searchError(error) : undefined;
        if (typed instanceof SearchIndexBuildingError) {
          const delay = typed.retryAfterMs ?? DEFAULT_INDEX_BUILDING_RETRY_MS;
          if (Date.now() - started + delay > this.searchIndexWait) throw typed;
          await sleep(delay);
          continue;
        }
        if (typed) throw typed;
        const retryable =
          !(error instanceof AllSourceError) ||
          error.status === 0 ||
          RETRYABLE_STATUS_CODES.has(error.status);
        if (retryable && attempt < this.retryConfig.maxRetries) {
          attempt++;
          const retryAfter = error instanceof AllSourceError ? error.retryAfterMs : undefined;
          await sleep(retryAfter ?? this.computeDelay(attempt));
          continue;
        }
        throw error;
      }
    }
  }

  private async data<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await this.send(method, path, { body });
    return (res.body as { data: T }).data;
  }

  /**
   * Current state of one entity, without its history unless `history: true`.
   *
   * With `ifNoneMatch` set to an earlier result's `etag`, an unchanged state
   * comes back as `NotModified`.
   */
  entityState(
    entityId: string,
    options?: Omit<EntityStateOptions, "ifNoneMatch"> & { ifNoneMatch?: undefined }
  ): Promise<EntityState>;
  entityState(entityId: string, options: EntityStateOptions): Promise<EntityState | NotModified>;
  async entityState(
    entityId: string,
    options: EntityStateOptions = {}
  ): Promise<EntityState | NotModified> {
    const path = withQuery(`/api/v1/entities/${segment(entityId)}/state`, {
      as_of: options.asOf,
      as_of_valid: options.asOfValid,
      history: options.history === true ? "true" : undefined,
    });
    const res = await this.send("GET", path, {
      headers: conditionalHeaders(options.ifNoneMatch),
    });
    if (res.status === 304) return new NotModified(res.etag ?? options.ifNoneMatch ?? null);
    return { ...(res.body as Omit<EntityState, "etag">), etag: res.etag };
  }

  /**
   * One page of the tenant's event feed. Resume from `page.next`.
   *
   * Throws `EpochChangedError` when the feed generation changed since
   * `cursor` was taken; rebuild from position 0 of `currentEpoch`.
   */
  async feed(options: FeedOptions = {}): Promise<FeedPage> {
    const path = withQuery("/api/v1/event-feed", {
      epoch: options.cursor?.epoch,
      position: options.cursor?.position,
      limit: options.limit,
      prefixes: options.prefixes?.length ? options.prefixes.join(",") : undefined,
      entity_id: options.entityId,
    });
    let res: RawResponse;
    try {
      res = await this.send("GET", path);
    } catch (error) {
      if (error instanceof VersionConflictError) throw new EpochChangedError(error);
      throw error;
    }
    const body = res.body as Omit<FeedPage, "next">;
    const last = body.positions[body.positions.length - 1];
    return { ...body, next: { epoch: body.cursor.epoch, position: last ?? body.cursor.position } };
  }

  /**
   * Page through or commit to one read model.
   *
   * `commit` throws `VersionConflictError` on a stale `expectedRevision` and
   * is never retried.
   */
  readModel<S = unknown>(name: string): ReadModelHandle<S> {
    const path = `/api/v1/read-models/${segment(name)}`;
    return {
      page: async (options: ReadModelPageOptions = {}): Promise<ReadModelPage<S>> => {
        const res = await this.send(
          "GET",
          withQuery(path, {
            prefix: options.prefix,
            after: options.after,
            limit: options.limit,
            revision: options.revision,
          })
        );
        return res.body as ReadModelPage<S>;
      },
      commit: async (commit: ReadModelCommit<S>): Promise<ReadModelCommitResult> => {
        const res = await this.send("PUT", path, {
          body: {
            expected_revision: commit.expectedRevision,
            checkpoint: commit.checkpoint,
            ready: commit.ready,
            reset: commit.reset ?? false,
            changes: commit.changes,
          },
        });
        return res.body as ReadModelCommitResult;
      },
    };
  }

  /** Create or replace a view. Throws `InvalidViewError` when Core rejects the definition. */
  async defineView(name: string, definition: ViewDefinition): Promise<ViewInfo> {
    const res = await this.send("PUT", `/api/v1/views/${segment(name)}`, { body: definition });
    return res.body as ViewInfo;
  }

  /** A view's definition and fold progress. */
  async getView(name: string): Promise<ViewInfo> {
    const res = await this.send("GET", `/api/v1/views/${segment(name)}`);
    return res.body as ViewInfo;
  }

  /** Remove a view's definition and rows. */
  async deleteView(name: string): Promise<void> {
    await this.send("DELETE", `/api/v1/views/${segment(name)}`);
  }

  /** The tenant's views. */
  async listViews(): Promise<ViewSummary[]> {
    const res = await this.send("GET", "/api/v1/views");
    return (res.body as { views: ViewSummary[] }).views;
  }

  /**
   * Latest state of one view row. Returns `ViewRowNotFound` when the row does
   * not exist, and `NotModified` when `ifNoneMatch` still matches.
   */
  async latest<S = Record<string, unknown>>(
    view: string,
    key: string,
    options: ConditionalReadOptions = {}
  ): Promise<ViewRow<S> | NotModified | ViewRowNotFound> {
    const res = await this.send("GET", `/api/v1/views/${segment(view)}/entities/${segment(key)}`, {
      headers: conditionalHeaders(options.ifNoneMatch),
      accept: [404],
    });
    if (res.status === 304) return new NotModified(res.etag ?? options.ifNoneMatch ?? null);
    if (res.status === 404) {
      if (!isRecord(res.body) || res.body.error !== "not_found") {
        throw new AllSourceError("AllSource API error: 404 Not Found", 404, res.body);
      }
      return new ViewRowNotFound(view, key, res.body.ready === true);
    }
    return { ...(res.body as Omit<ViewRow<S>, "etag">), etag: res.etag };
  }

  /** One page of a view's rows, ordered by key. */
  async viewEntities<S = Record<string, unknown>>(
    view: string,
    options: ViewEntitiesOptions = {}
  ): Promise<ViewEntitiesPage<S>> {
    const path = withQuery(`/api/v1/views/${segment(view)}/entities`, {
      prefix: options.prefix,
      after: options.after,
      limit: options.limit,
    });
    const res = await this.send("GET", path);
    return res.body as ViewEntitiesPage<S>;
  }

  /** Every row of a view (optionally under `prefix`), reading page after page. */
  async *latestMany<S = Record<string, unknown>>(
    view: string,
    options: LatestManyOptions = {}
  ): AsyncGenerator<ViewEntity<S>, void, undefined> {
    let after: string | undefined;
    for (;;) {
      const page = await this.viewEntities<S>(view, {
        prefix: options.prefix,
        after,
        limit: options.limit,
      });
      yield* page.rows;
      if (page.next === null || page.next === after) return;
      after = page.next;
    }
  }

  /**
   * Rows changed after a revision. Throws `ViewResetError` when `after`
   * predates the view's last reset.
   */
  async viewChanges<S = Record<string, unknown>>(
    view: string,
    options: ViewChangesOptions
  ): Promise<ViewChangesPage<S>> {
    const path = withQuery(`/api/v1/views/${segment(view)}/changes`, {
      after: options.after,
      limit: options.limit,
      wait: options.wait,
    });
    const timeoutMs = options.wait
      ? Math.max(this.timeout, options.wait * 1000 + LONG_POLL_GRACE_MS)
      : undefined;
    const res = await this.send("GET", path, { timeoutMs });
    return res.body as ViewChangesPage<S>;
  }

  /**
   * Keep a local copy of a view current: every row of the snapshot, then each
   * change after it, then a checkpoint to store. Pass the stored checkpoint
   * back to resume without a snapshot. On a view reset it yields `reset` and
   * re-reads the snapshot. A `429`/`503` with `Retry-After` is waited out and
   * the same request repeated.
   */
  async *sync<S = Record<string, unknown>>(
    view: string,
    options: ViewSyncOptions = {}
  ): AsyncGenerator<ViewSyncItem<S>, void, undefined> {
    const { signal } = options;
    let checkpoint = options.checkpoint;
    let caughtUp = false;
    while (!signal?.aborted) {
      if (!checkpoint) {
        checkpoint = yield* this.snapshot<S>(view, options.limit, signal);
        if (!checkpoint) return;
        yield { type: "checkpoint", checkpoint };
        caughtUp = false;
        continue;
      }
      const current = checkpoint;
      const after = current.revision;
      const wait = caughtUp ? options.wait : undefined;
      const started = Date.now();
      let page: ViewChangesPage<S>;
      try {
        page = await this.honouringRetryAfter(
          () => this.viewChanges<S>(view, { after, wait }),
          signal
        );
      } catch (error) {
        if (error instanceof ViewResetError) {
          yield { type: "reset", generation: error.generation };
          checkpoint = undefined;
          continue;
        }
        throw error;
      }
      for (const change of page.changes) {
        if (change.state === null) {
          yield { type: "delete", key: change.key, version: change.version };
        } else {
          yield { type: "upsert", key: change.key, state: change.state, version: change.version };
        }
      }
      caughtUp = page.caught_up;
      if (page.revision !== current.revision || page.generation !== current.generation) {
        checkpoint = { revision: page.revision, generation: page.generation };
        yield { type: "checkpoint", checkpoint };
      }
      if (signal?.aborted) return;
      const held = Date.now() - started;
      if (caughtUp && page.changes.length === 0 && held < IDLE_POLL_MS) {
        await sleep(IDLE_POLL_MS - held, signal);
      }
    }
  }

  private async *snapshot<S>(
    view: string,
    limit: number | undefined,
    signal: AbortSignal | undefined
  ): AsyncGenerator<ViewSyncItem<S>, ViewSyncCheckpoint | undefined, undefined> {
    let after: string | undefined;
    let watermark: ViewSyncCheckpoint | undefined;
    for (;;) {
      if (signal?.aborted) return undefined;
      const page = await this.honouringRetryAfter(
        () => this.viewEntities<S>(view, { after, limit }),
        signal
      );
      if (watermark && page.generation !== watermark.generation) {
        yield { type: "reset", generation: page.generation };
        after = undefined;
        watermark = undefined;
        continue;
      }
      // The first page's revision is the watermark: a row on an earlier page
      // that changed while later pages were read is re-sent by `changes`.
      watermark ??= { revision: page.revision, generation: page.generation };
      for (const row of page.rows) {
        yield { type: "upsert", key: row.key, state: row.state, version: row.version };
      }
      if (page.next === null || page.next === after) return watermark;
      after = page.next;
    }
  }

  private async honouringRetryAfter<T>(call: () => Promise<T>, signal?: AbortSignal): Promise<T> {
    for (;;) {
      try {
        return await call();
      } catch (error) {
        if (!(error instanceof AllSourceError) || signal?.aborted) throw error;
        const delay = error.status === 429 || error.status === 503 ? error.retryAfterMs : undefined;
        if (delay === undefined) throw error;
        await sleep(delay, signal);
      }
    }
  }
  /** List all Prime projection definitions from the gateway. */
  async listPrimeProjections(): Promise<PrimeProjection[]> {
    const res = await this.request<{ data: PrimeProjection[]; count: number }>(
      "GET",
      "/api/v1/prime/projections"
    );
    return res.data;
  }

  /** Define (or update) a Prime projection with per-field merge policies. */
  async definePrimeProjection(
    entityType: string,
    fieldPolicies: Record<string, string>
  ): Promise<PrimeProjectionAck> {
    const res = await this.request<{ data: PrimeProjectionAck }>(
      "POST",
      "/api/v1/prime/projections",
      { entity_type: entityType, field_policies: fieldPolicies }
    );
    return res.data;
  }

  /** Project a Prime node into a materialized snapshot. */
  async projectNode(nodeId: string): Promise<PrimeSnapshot> {
    const res = await this.request<{ data: PrimeSnapshot }>(
      "POST",
      `/api/v1/prime/nodes/${nodeId}/project`
    );
    return res.data;
  }

  /** Fetch provenance for a single field on a Prime node. Throws AllSourceError (404) when none. */
  async nodeFieldProvenance(nodeId: string, field: string): Promise<PrimeProvenance> {
    const res = await this.request<{ data: PrimeProvenance }>(
      "GET",
      `/api/v1/prime/nodes/${nodeId}/fields/${field}/provenance`
    );
    return res.data;
  }

  /** Query events and fold them into a state using the provided folder. */
  async queryAndFold<S>(params: QueryEventsParams, folder: EventFolder<S>): Promise<S | undefined> {
    const result = await this.queryEvents(params);
    return foldEvents(folder, result.events);
  }

  /**
   * Register `successor` as a new client key of `parent`'s tenant,
   * authenticated by `parent` alone: `POST /api/v1/tenants/{tenant}/client-keys`
   * with `parent`'s assertion as the bearer and a proof signed by each key. The
   * successor inherits the parent's `client_id` and gets `scopes`, a non-empty
   * subset of the parent's. With `revokeSelf` the parent is revoked in the same
   * write; use it for a key you believe leaked. Every attempt mints new proofs.
   */
  async rotateClientKey(
    parent: Es256AssertionProvider,
    successor: SuccessorKey,
    scopes: readonly string[],
    revokeSelf = false
  ): Promise<RotatedClientKey> {
    if (scopes.length === 0) throw new CredentialError("a successor needs at least one scope");
    const res = await this.send("POST", `/api/v1/tenants/${segment(parent.tenant)}/client-keys`, {
      mint: async () => ({
        bearer: await parent.bearer(),
        body: await parent.rotationBody(successor, scopes, revokeSelf),
      }),
    });
    return res.body as RotatedClientKey;
  }

  /**
   * Revoke `key` with its own credential: `DELETE
   * /api/v1/tenants/{tenant}/client-keys/{kid}` with `key`'s assertion and an
   * `AllSource-Key-Proof` header. A self-revocation never revokes successors.
   */
  async revokeOwnClientKey(key: Es256AssertionProvider): Promise<RevokedClientKey> {
    const res = await this.send(
      "DELETE",
      `/api/v1/tenants/${segment(key.tenant)}/client-keys/${segment(key.kid)}`,
      {
        mint: async () => ({
          bearer: await key.bearer(),
          headers: { [KEY_PROOF_HEADER]: await key.revokeProof() },
        }),
      }
    );
    return res.body as RevokedClientKey;
  }

  /** Check the health of the AllSource service. */
  async getHealth(): Promise<HealthResponse> {
    return this.request<HealthResponse>("GET", "/health");
  }

  private async request<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await this.send(method, path, { body });
    return res.body as T;
  }

  /**
   * One call with retries. A Core restart (`isCoreRestarting`, or for a GET an
   * unreachable egress ledger) is resent for up to `unavailableWindow` without
   * spending `maxRetries` or counting towards the breaker; other transient
   * failures get `maxRetries` backed-off resends, honouring `Retry-After`.
   */
  private async send(
    method: string,
    path: string,
    options: SendOptions = {}
  ): Promise<RawResponse> {
    this.circuitBreaker.check();

    const idempotent = method === "GET" || method === "HEAD";
    const started = Date.now();
    let restartDelay = RESTART_FIRST_DELAY_MS;
    let attempt = 0;
    for (;;) {
      // Resolved per attempt so a short-lived assertion is fresh after a backoff
      // wait. A CredentialError escapes the retry loop and the circuit breaker.
      const minted = options.mint ? await options.mint() : undefined;
      const auth = minted ? { Authorization: `Bearer ${minted.bearer}` } : await this.authHeaders();
      try {
        const res = await this.attempt(method, path, options, auth, minted);
        this.circuitBreaker.recordSuccess();
        return res;
      } catch (error) {
        const ridesThrough =
          isCoreRestarting(error) ||
          (idempotent && error instanceof AllSourceError && error.isEgressLedgerUnavailable());
        if (ridesThrough && Date.now() - started + restartDelay <= this.retryConfig.unavailableWindow) {
          await sleep(restartDelay);
          restartDelay = Math.min(restartDelay * 2, RESTART_MAX_DELAY_MS);
          continue;
        }
        const retryable =
          !(error instanceof AllSourceError) ||
          error.status === 0 ||
          RETRYABLE_STATUS_CODES.has(error.status);
        if (retryable && attempt < this.retryConfig.maxRetries) {
          attempt++;
          const retryAfter = error instanceof AllSourceError ? error.retryAfterMs : undefined;
          await sleep(retryAfter ?? this.computeDelay(attempt));
          continue;
        }
        this.circuitBreaker.recordFailure();
        throw error;
      }
    }
  }

  private async attempt(
    method: string,
    path: string,
    options: SendOptions,
    auth: Record<string, string>,
    minted: MintedAttempt | undefined
  ): Promise<RawResponse> {
    const accept = options.accept ?? [];
    const timeout = options.timeoutMs ?? this.timeout;
    const body = minted ? minted.body : options.body;
    const headers: Record<string, string> = {
      ...auth,
      Accept: "application/json",
      ...this.encodingHeader,
      ...options.headers,
      ...minted?.headers,
    };
    if (body !== undefined) {
      headers["Content-Type"] = "application/json";
    }

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeout);
    try {
      const response = await this.fetch(`${this.baseUrl}${path}`, {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal: controller.signal,
      });
      const etag = response.headers.get("ETag");
      if (response.status === 304) {
        return { status: 304, etag, headers: response.headers, body: null, bodyBytes: 0 };
      }
      const text = await response.text();
      if (!response.ok && !accept.includes(response.status)) {
        throw apiError(
          response.status,
          response.statusText,
          parseBody(text),
          parseRetryAfter(response.headers.get("Retry-After"))
        );
      }
      return {
        status: response.status,
        etag,
        headers: response.headers,
        body: text ? JSON.parse(text) : null,
        bodyBytes: utf8Length(text),
      };
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        throw new AllSourceError(`Request timeout after ${timeout}ms`, 0);
      }
      throw error;
    } finally {
      clearTimeout(timer);
    }
  }

  /** One attempt, any status returned; `maxRetries` and the circuit breaker are not involved. */
  private async sendDirect(request: DirectRequest): Promise<DirectAnswer> {
    const headers: Record<string, string> = {
      ...(await this.authHeaders()),
      Accept: "application/json",
      ...this.encodingHeader,
      ...request.headers,
    };
    if (request.body !== undefined) headers["Content-Type"] = "application/json";
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), request.timeoutMs ?? this.timeout);
    try {
      const response = await this.fetch(`${this.baseUrl}${request.path}`, {
        method: request.method,
        headers,
        body: request.body,
        signal: controller.signal,
      });
      const text = response.status === 304 ? "" : await response.text();
      return { status: response.status, headers: response.headers, body: parseBody(text) };
    } catch (error) {
      throw new NoAnswer(error);
    } finally {
      clearTimeout(timer);
    }
  }

  private async authHeaders(singleUse = false): Promise<Record<string, string>> {
    if (this.credential.kind === "static") {
      const { key } = this.credential;
      // The gateway reads only Authorization; the Query Service reads X-API-Key first.
      return { Authorization: `Bearer ${key}`, "X-API-Key": key };
    }
    return { Authorization: `Bearer ${await resolveBearer(this.credential.provider, singleUse)}` };
  }

  private computeDelay(attempt: number): number {
    const { baseDelay, backoffFactor, maxDelay } = this.retryConfig;
    const exponentialDelay = baseDelay * backoffFactor ** (attempt - 1);
    const capped = Math.min(exponentialDelay, maxDelay);
    // Add jitter: random value between 0 and capped delay
    const jitter = Math.random() * capped;
    return Math.floor(jitter);
  }
}

/**
 * `AllSourceClient` pointed at Core (`:3900`): one hop, no rate-limit or quota
 * layer. Use it for co-located writers, consumers, the event stream and
 * `ProjectionWorker`. Same methods as `AllSourceClient`.
 */
export class CoreClient extends AllSourceClient {}

/**
 * `AllSourceClient` pointed at the Query Service (`:3902`) or the hosted
 * gateway, which own authentication caching, rate limits and quotas. Use it
 * for multi-tenant and external traffic. Same methods as `AllSourceClient`.
 */
export class QueryClient extends AllSourceClient {}
