import type { AllSourceClient } from "./client";
import type { Event, FeedCursor } from "./types";
import { VersionConflictError } from "./types";
import type { EventStream, StreamedEvent, StreamItem } from "./ws";

/**
 * Applies one event to the state, in WAL order. Mutate `state` and return
 * nothing, or return the next state. A throw stops the worker.
 */
export type Reducer<S> = (state: S, event: Event) => S | undefined | Promise<S | undefined>;

/**
 * `[entityId, state]` entries to upsert into the read model named after the
 * worker. Called between events; keep it cheap.
 */
export type StateFlusher<S> = (state: S) => Array<[string, unknown]>;

/** Where a worker failure happened, for `onError`. */
export type WorkerErrorPhase = "connect" | "stream" | "flush" | "reducer";

/** A read-model commit holds at most this many rows and bytes. */
const COMMIT_MAX_CHANGES = 500;
const COMMIT_MAX_BYTES = 192 * 1024;

const BACKOFF_BASE_MS = 100;
const BACKOFF_MAX_MS = 30_000;

/** Reconnect delay before attempt `attempt` (1-based): 100 ms doubling to 30 s. */
export function reconnectDelay(attempt: number): number {
  return Math.min(BACKOFF_BASE_MS * 2 ** Math.max(0, attempt - 1), BACKOFF_MAX_MS);
}

interface WorkerConfig<S> {
  name: string;
  eventTypes: string[];
  reducer: Reducer<S>;
  initialState: () => S;
  checkpointInterval: number;
  flusher: StateFlusher<S> | undefined;
  flushEvery: number | undefined;
  flushIntervalMs: number;
  onError: (error: unknown, phase: WorkerErrorPhase) => void;
}

function warn(error: unknown, phase: WorkerErrorPhase): void {
  console.warn(`[allsource] projection worker ${phase} error`, error);
}

/** Configures a `ProjectionWorker`; `name` and `reducer` are required. */
export class ProjectionWorkerBuilder<S> {
  private config: Partial<WorkerConfig<S>> = {
    eventTypes: [],
    checkpointInterval: 100,
    flushIntervalMs: 5_000,
    onError: warn,
  };

  constructor(private readonly client: AllSourceClient) {}

  /** Durable consumer id in Core, and the read model's name when flushing. */
  name(name: string): this {
    this.config.name = name;
    return this;
  }

  /** Event-type prefix filters (e.g. `["asset.", "trade."]`), applied by Core. */
  eventTypes(types: readonly string[]): this {
    this.config.eventTypes = [...types];
    return this;
  }

  reducer(reducer: Reducer<S>): this {
    this.config.reducer = reducer;
    return this;
  }

  /** Fresh state for a new worker. Defaults to `{}`. */
  initialState(make: () => S): this {
    this.config.initialState = make;
    return this;
  }

  /** Save a checkpoint every `n` replayed events (at least 1). Defaults to 100. */
  checkpointInterval(n: number): this {
    this.config.checkpointInterval = Math.max(1, Math.floor(n));
    return this;
  }

  /**
   * Upsert the flusher's entries into the read model named after the worker
   * (1..64 of `[A-Za-z0-9_-]`, not starting with `view_`), so other processes
   * read projected state with `client.readModel(name)`. Off by default. Each
   * flush costs one feed read, one model read and one commit per 500 rows;
   * entries the flusher stops returning are not deleted.
   */
  stateFlushEntities(flusher: StateFlusher<S>): this {
    this.config.flusher = flusher;
    return this;
  }

  /** Also flush every `n` replayed events. */
  stateFlushEvery(n: number): this {
    this.config.flushEvery = Math.max(1, Math.floor(n));
    return this;
  }

  /** Flush at most every `ms` milliseconds. Defaults to 5000. */
  stateFlushInterval(ms: number): this {
    this.config.flushIntervalMs = ms;
    return this;
  }

  /** Where connect, stream, flush and reducer errors go. Defaults to `console.warn`. */
  onError(handler: (error: unknown, phase: WorkerErrorPhase) => void): this {
    this.config.onError = handler;
    return this;
  }

  build(): ProjectionWorker<S> {
    const { name, reducer } = this.config;
    if (!name) throw new Error("ProjectionWorker requires a name");
    if (!reducer) throw new Error("ProjectionWorker requires a reducer");
    return new ProjectionWorker(this.client, {
      ...(this.config as WorkerConfig<S>),
      name,
      reducer,
      initialState: this.config.initialState ?? (() => ({}) as S),
    });
  }
}

type LoopOutcome = "shutdown" | "eof" | { stream: unknown } | { reducer: unknown };

/**
 * Keeps a read model current from Core's event stream: registers a durable
 * consumer, runs the reducer on each event with per-entity version dedup,
 * checkpoints during replay so a restart replays only what came after, and
 * reconnects with backoff. Point the client at Core.
 */
export class ProjectionWorker<S> {
  private stateValue: S;
  private readonly lastVersion = new Map<string, number>();

  constructor(
    private readonly client: AllSourceClient,
    private readonly config: WorkerConfig<S>
  ) {
    this.stateValue = config.initialState();
  }

  static builder<S = Record<string, unknown>>(client: AllSourceClient): ProjectionWorkerBuilder<S> {
    return new ProjectionWorkerBuilder<S>(client);
  }

  get name(): string {
    return this.config.name;
  }

  get checkpointInterval(): number {
    return this.config.checkpointInterval;
  }

  /** The in-memory reduced state. */
  get state(): S {
    return this.stateValue;
  }

  /**
   * Consume `stream` without reconnecting: the event loop `start` runs,
   * exposed for tests and custom transports. Returns when the stream ends;
   * throws a reducer or checkpoint error.
   */
  async runWithStream(stream: AsyncIterable<StreamItem>): Promise<void> {
    const outcome = await this.loop(stream[Symbol.asyncIterator](), new AbortController().signal);
    if (typeof outcome === "object") throw "stream" in outcome ? outcome.stream : outcome.reducer;
  }

  /** Register the consumer and run on the event stream until `stop()`. */
  async start(): Promise<ProjectionHandle<S>> {
    await this.client.registerConsumer(this.config.name, this.config.eventTypes);
    const control = new AbortController();
    const handle = new ProjectionHandle(this, this.client, control);
    handle.finished = this.runForever(control.signal, handle);
    return handle;
  }

  private async runForever(signal: AbortSignal, handle: ProjectionHandle<S>): Promise<void> {
    let attempt = 0;
    while (!signal.aborted) {
      handle.caughtUp = false;
      let stream: EventStream | undefined;
      try {
        stream = await this.client.eventStream().connect(this.config.name, this.config.eventTypes);
      } catch (error) {
        this.config.onError(error, "connect");
      }
      if (stream) {
        attempt = 0;
        const outcome = await this.loop(stream, signal, handle);
        stream.close();
        if (outcome === "shutdown") return;
        if (typeof outcome === "object" && "reducer" in outcome) {
          this.config.onError(outcome.reducer, "reducer");
          return;
        }
        if (typeof outcome === "object") this.config.onError(outcome.stream, "stream");
      }
      if (signal.aborted) return;
      attempt++;
      await abortableSleep(reconnectDelay(attempt), signal);
    }
  }

  private async loop(
    stream: AsyncIterator<StreamItem>,
    signal: AbortSignal,
    handle?: ProjectionHandle<S>
  ): Promise<LoopOutcome> {
    let sinceCheckpoint = 0;
    let sinceFlush = 0;
    let lastPosition: number | undefined;
    let nextFlushAt = Date.now() + this.config.flushIntervalMs;
    let pending: Promise<IteratorResult<StreamItem>> | undefined;
    const aborted = new Promise<"abort">((resolve) => {
      if (signal.aborted) resolve("abort");
      signal.addEventListener("abort", () => resolve("abort"), { once: true });
    });

    const checkpoint = async () => {
      if (lastPosition === undefined) return;
      await this.client.saveCheckpoint(this.config.name, lastPosition);
      sinceCheckpoint = 0;
    };

    for (;;) {
      if (signal.aborted) {
        await this.flush();
        await checkpoint().catch(() => undefined);
        return "shutdown";
      }
      pending ??= stream.next();
      let timer: ReturnType<typeof setTimeout> | undefined;
      const tick = this.config.flusher
        ? new Promise<"tick">((r) => {
            timer = setTimeout(() => r("tick"), Math.max(0, nextFlushAt - Date.now()));
          })
        : undefined;
      let next: IteratorResult<StreamItem> | "abort" | "tick";
      try {
        next = await Promise.race([pending, aborted, ...(tick ? [tick] : [])]);
      } catch (error) {
        return { stream: error };
      } finally {
        clearTimeout(timer);
      }
      if (next === "abort") continue;
      if (next === "tick") {
        await this.flush();
        sinceFlush = 0;
        nextFlushAt = Date.now() + this.config.flushIntervalMs;
        continue;
      }
      pending = undefined;
      if (next.done) {
        await this.flush();
        return "eof";
      }
      const item = next.value;
      try {
        if (item.type === "event") {
          let applied: boolean;
          try {
            applied = await this.apply(item);
          } catch (error) {
            return { reducer: error };
          }
          if (!applied || item.mode !== "replay") continue;
          if (item.position !== null) {
            lastPosition = item.position;
            if (handle) handle.position = item.position;
          }
          sinceCheckpoint++;
          sinceFlush++;
          if (this.config.flushEvery !== undefined && sinceFlush >= this.config.flushEvery) {
            await this.flush();
            sinceFlush = 0;
          }
          if (sinceCheckpoint >= this.config.checkpointInterval) await checkpoint();
        } else if (item.type === "replay_complete") {
          await this.flush();
          sinceFlush = 0;
          await checkpoint();
          if (handle) handle.caughtUp = true;
        } else {
          this.config.onError(new Error(`server broadcast lagged, ${item.missed} events missed`), "stream");
        }
      } catch (error) {
        return { stream: error };
      }
    }
  }

  /** Applies one event unless its entity already saw this version; true when applied. */
  private async apply(streamed: StreamedEvent): Promise<boolean> {
    const { entity_id: entityId } = streamed.event;
    const version = streamed.event.version ?? 0;
    const last = this.lastVersion.get(entityId);
    if (last !== undefined && version > 0 && version <= last) return false;
    const next = await this.config.reducer(this.stateValue, streamed.event);
    if (next !== undefined) this.stateValue = next;
    if (version > 0) this.lastVersion.set(entityId, version);
    return true;
  }

  /**
   * Upsert the flusher's entries. A failure is reported and the next flush
   * retries; the checkpoint never runs ahead of state, so nothing is lost.
   */
  private async flush(): Promise<void> {
    const { flusher } = this.config;
    if (!flusher) return;
    const entries = flusher(this.stateValue);
    if (entries.length === 0) return;
    try {
      await upsertReadModelRows(this.client, this.config.name, entries);
    } catch (error) {
      this.config.onError(error, "flush");
    }
  }
}

/** Splits entries into slices that each fit one read-model commit. */
export function commitChunks<T>(entries: Array<[string, T]>): Array<Array<[string, T]>> {
  const chunks: Array<Array<[string, T]>> = [];
  let current: Array<[string, T]> = [];
  let bytes = 0;
  for (const entry of entries) {
    const size = entry[0].length + JSON.stringify(entry[1]).length + 8;
    if (current.length > 0 && (current.length >= COMMIT_MAX_CHANGES || bytes + size > COMMIT_MAX_BYTES)) {
      chunks.push(current);
      current = [];
      bytes = 0;
    }
    current.push(entry);
    bytes += size;
  }
  if (current.length > 0) chunks.push(current);
  return chunks;
}

/**
 * Upsert `entries` into the read model `name`. The checkpoint is the feed head
 * read first; a model last committed in an older feed epoch is reset. A
 * version conflict re-reads the revision and retries that commit once.
 */
async function upsertReadModelRows(
  client: AllSourceClient,
  name: string,
  entries: Array<[string, unknown]>
): Promise<void> {
  const model = client.readModel(name);
  const head: FeedCursor = (await client.feed({ limit: 1 })).head;
  for (const chunk of commitChunks(entries)) {
    for (let retried = false; ; retried = true) {
      const current = await model.page({ limit: 1 });
      try {
        await model.commit({
          expectedRevision: current.revision,
          checkpoint: head,
          ready: true,
          reset: current.checkpoint !== null && current.checkpoint.epoch !== head.epoch,
          changes: Object.fromEntries(chunk),
        });
        break;
      } catch (error) {
        if (!(error instanceof VersionConflictError) || retried) throw error;
      }
    }
  }
}

function abortableSleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const timer = setTimeout(done, ms);
    function done() {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    }
    signal.addEventListener("abort", done, { once: true });
  });
}

/** A running worker: state, progress and shutdown. */
export class ProjectionHandle<S> {
  /** @internal */
  position = 0;
  /** @internal */
  caughtUp = false;
  /** Settles once the worker stopped: on `stop()`, or after a reducer error. */
  finished: Promise<void> = Promise.resolve();

  constructor(
    private readonly worker: ProjectionWorker<S>,
    private readonly client: AllSourceClient,
    private readonly control: AbortController
  ) {}

  /** The in-memory reduced state; no round-trip. */
  get state(): S {
    return this.worker.state;
  }

  /** Last WAL position applied during replay; stays there once live. */
  currentPosition(): number {
    return this.position;
  }

  /** True once Core sent `replay_complete`; false again while reconnecting. */
  isCaughtUp(): boolean {
    return this.caughtUp;
  }

  /**
   * One entity's flushed state from the read model named after the worker,
   * `undefined` until a flush wrote it. Other processes read the same rows
   * with `client.readModel(name)`.
   */
  async getState<T = unknown>(entityId: string): Promise<T | undefined> {
    // The exact key sorts first among the keys it prefixes.
    const page = await this.client.readModel<T>(this.worker.name).page({ prefix: entityId, limit: 1 });
    return Object.prototype.hasOwnProperty.call(page.rows, entityId) ? page.rows[entityId] : undefined;
  }

  /** Stop the worker: final flush and checkpoint, then close the stream. */
  async stop(): Promise<void> {
    this.control.abort();
    await this.finished;
  }
}
