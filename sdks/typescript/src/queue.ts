import {
  type DirectAnswer,
  errorCode,
  NoAnswer,
  QueueCore,
  type QueueEvent,
  type QueueOptions,
  type QueuePage,
  type QueueRow,
  type QueueTransport,
  settings,
  withQuery,
} from "./queue-core";
import {
  AlreadyEnqueued,
  InvalidQueueInput,
  ItemNotOpen,
  OutcomeUnknown,
  QueueDefinitionMismatch,
  QueueError,
  QuotaExceeded,
  ViewNotDefined,
  ViewsDisabled,
} from "./queue-errors";
import { extendFailure, Job } from "./queue-job";
import {
  backoffMs,
  DEFAULT_RANK,
  formatRank,
  isPlainObject,
  iso,
  LANE,
  queueViewDefinition,
  RANK_MAX,
  REASON_LIMIT,
  serialize,
  structurallyEqual,
  truncateUtf8,
  ULID,
  WORKER,
} from "./queue-wire";
import { AllSourceError, NotModified, type ViewInfo } from "./types";

export interface EnqueueInput {
  /** One of the queue's `lanes`. Defaults to the first. */
  lane?: string;
  /** `0..=999_999_999`, lower served first. Defaults to `500_000_000`. */
  rank?: number;
  /** At most 256 bytes; opaque to the SDK. */
  ref?: string;
  data?: Record<string, unknown>;
}

export interface EnqueueResult {
  /** The item's 26-character ULID (not the entity id). */
  id: string;
  version: number;
}

export interface WorkOptions {
  worker: string;
  /** Ends the loop after the request in flight. A yielded job stays claimed. */
  signal?: AbortSignal;
}

export interface ListOptions {
  lane: string;
  after?: string;
  /** `1..=500`, default 50. */
  limit?: number;
  ifNoneMatch?: string;
}

export interface SweepOptions {
  now?: Date;
}

export interface SweepResult {
  expired: number;
}

export interface DismissOptions {
  reason?: string;
}

export interface MigrateViewOptions {
  expectedGeneration: number;
}

const LONG_POLL_GRACE_MS = 10_000;
const MAX_WAIT_SECONDS = 20;
const SWEEP_PAGE_LIMIT = 500;
const LIST_LIMIT = 50;

const ABORTED = Symbol("aborted");

function guard(signal: AbortSignal | undefined): void {
  if (signal?.aborted) throw ABORTED;
}

/** Raised out of `work()` rather than waited out by its backoff. */
function isFatal(error: unknown): boolean {
  if (error === ABORTED) return true;
  if (error instanceof QueueError) return true;
  if (error instanceof AllSourceError) {
    return error.status >= 400 && error.status < 500 && error.status !== 429;
  }
  return !(error instanceof NoAnswer);
}

interface Scan {
  job?: Job;
  revision: number;
  due?: number;
}

/**
 * A work queue on Core's routes only: items are entities written by
 * conditional appends, and the open set is the view `queue_<name>`.
 * Delivery is at least once.
 */
export class Queue {
  readonly name: string;
  readonly view: string;
  private readonly core: QueueCore;

  constructor(name: string, options: QueueOptions, transport: QueueTransport) {
    const s = settings(name, options);
    this.name = s.name;
    this.view = s.view;
    this.core = new QueueCore(s, transport);
  }

  /** Rows dropped because they failed the row binding. */
  get droppedRows(): number {
    return this.core.droppedRows;
  }

  async enqueue(input: EnqueueInput = {}): Promise<EnqueueResult> {
    const { core } = this;
    const { s } = core;
    if (!isPlainObject(input)) throw new InvalidQueueInput("item");
    const lane = this.checkLane(input.lane ?? s.lanes[0]);
    const rank = input.rank ?? DEFAULT_RANK;
    if (typeof rank !== "number" || !Number.isInteger(rank) || rank < 0 || rank > RANK_MAX) {
      throw new InvalidQueueInput("rank");
    }
    const ref = core.checkRef(input.ref);
    const data = core.checkData(input.data);
    const id = s.newId();
    if (typeof id !== "string" || !ULID.test(id)) throw new InvalidQueueInput("id");
    const entityId = core.entityId(id);
    const payload: Record<string, unknown> = {
      lane,
      rank: formatRank(rank),
      seq: 1,
      expires_at: iso(core.now() + s.maxAge),
    };
    if (ref !== undefined) payload.ref = ref;
    if (data !== undefined) payload.data = data;
    const eventType = core.eventType("enqueued");
    const body = core.envelope(eventType, entityId, 0, payload);

    await this.ensureView();
    const result = await core.append({
      id,
      entityId,
      eventType,
      seq: 1,
      body,
      matches: () => true,
      enqueue: true,
    });
    if (!result.ok) throw new AlreadyEnqueued(id);
    return { id, version: result.version };
  }

  /** One page of a lane's open items, with `NotModified` when `ifNoneMatch` still matches. */
  async list(options: ListOptions): Promise<QueuePage | NotModified> {
    if (!isPlainObject(options)) throw new InvalidQueueInput("lane");
    const lane = this.checkLane(options.lane);
    const limit = options.limit ?? LIST_LIMIT;
    if (!Number.isInteger(limit) || limit < 1 || limit > 500) throw new InvalidQueueInput("limit");
    const page = await this.core.page(lane, options.after, limit, options.ifNoneMatch);
    if (page === "not_modified") return new NotModified(options.ifNoneMatch ?? null);
    return page;
  }

  /**
   * Claims items lane by lane and yields each as a `Job`; waits on the view's
   * `changes` long-poll when nothing is claimable. Never redefines the view.
   */
  async *work(options: WorkOptions): AsyncGenerator<Job, void, undefined> {
    if (!isPlainObject(options) || typeof options.worker !== "string" || !WORKER.test(options.worker)) {
      throw new InvalidQueueInput("worker");
    }
    const { worker, signal } = options;
    const timers = { lastSweep: this.core.now() };
    let failures = 0;
    try {
      guard(signal);
      await this.ensureView();
      for (;;) {
        let scan: Scan;
        try {
          scan = await this.scan(worker, signal);
          failures = 0;
        } catch (error) {
          if (isFatal(error)) throw error;
          await this.backoff(error, failures++);
          continue;
        }
        if (scan.job) {
          const stop = scan.job.autoExtend();
          try {
            yield scan.job;
          } finally {
            stop();
          }
          const quota = extendFailure(scan.job);
          if (quota) throw quota;
          continue;
        }
        try {
          await this.waitForChange(scan, timers, signal);
        } catch (error) {
          if (isFatal(error)) throw error;
          await this.backoff(error, failures++);
        }
      }
    } catch (error) {
      if (error === ABORTED) return;
      throw error;
    }
  }

  /** Expires every unheld row past `expires_at`; returns how many it expired. */
  async sweep(options: SweepOptions = {}): Promise<SweepResult> {
    const now = options.now?.getTime() ?? this.core.now();
    if (Number.isNaN(now)) throw new InvalidQueueInput("now");
    let expired = 0;
    for (const lane of this.core.s.lanes) {
      let after: string | undefined;
      for (;;) {
        const page = await this.core.page(lane, after, SWEEP_PAGE_LIMIT);
        if (page === "not_modified") break;
        for (const row of page.rows) {
          if (Date.parse(row.expires_at) > now || this.leaseLive(row, now)) continue;
          if (await this.expire(row, now)) expired += 1;
        }
        if (page.next === null || page.next === after) break;
        after = page.next;
      }
    }
    return { expired };
  }

  /** Closes an open item a `list()` row names. */
  async dismiss(row: QueueRow, options: DismissOptions = {}): Promise<void> {
    if (
      !isPlainObject(row) ||
      typeof row.id !== "string" ||
      !ULID.test(row.id) ||
      typeof row.lane !== "string" ||
      !LANE.test(row.lane) ||
      !Number.isInteger(row.rank) ||
      row.rank < 0 ||
      row.rank > RANK_MAX ||
      !Number.isInteger(row.seq) ||
      row.seq < 1
    ) {
      throw new InvalidQueueInput("item");
    }
    const { reason } = options;
    if (reason !== undefined && typeof reason !== "string") throw new InvalidQueueInput("reason");
    const extra = reason === undefined ? {} : { reason: truncateUtf8(reason, REASON_LIMIT) };
    const item = { id: row.id, entityId: this.core.entityId(row.id), lane: row.lane, rank: row.rank };
    if ((await this.core.append(this.core.itemWrite("dismissed", item, row.seq, extra))).ok) return;
    const newest = await this.core.newest(item.entityId);
    const state = newest ? this.core.stateOf(newest.event_type) : undefined;
    if (newest?.version === undefined || !this.isOpenState(state)) throw new ItemNotOpen(row.id);
    const retry = this.core.itemWrite("dismissed", item, newest.version, extra);
    if (!(await this.core.append(retry)).ok) throw new ItemNotOpen(row.id);
  }

  /**
   * Replaces the stored view with this SDK's definition, only while its
   * generation is still `expectedGeneration`. Rebuilds every row.
   */
  async migrateView(options: MigrateViewOptions): Promise<ViewInfo> {
    const expected = isPlainObject(options) ? options.expectedGeneration : undefined;
    if (typeof expected !== "number" || !Number.isInteger(expected) || expected < 1) {
      throw new InvalidQueueInput("expectedGeneration");
    }
    const info = await this.viewInfo();
    if (info === null) throw new ViewNotDefined(this.view);
    if (info.generation !== expected) {
      throw new QueueDefinitionMismatch(this.view, info.generation);
    }
    const stored = await this.putDefinition();
    this.core.shared.viewReady = Promise.resolve();
    return stored;
  }

  private checkLane(lane: unknown): string {
    if (typeof lane !== "string" || !this.core.s.lanes.includes(lane)) {
      throw new InvalidQueueInput("lane");
    }
    return lane;
  }

  private isOpenState(state: string | undefined): boolean {
    return (
      state === "enqueued" ||
      state === "claimed" ||
      state === "released" ||
      state === "retry_scheduled"
    );
  }

  private leaseLive(row: QueueRow, now: number): boolean {
    return (
      row.status === "claimed" &&
      Date.parse(row.lease_until ?? "") + this.core.s.clockSkew >= now
    );
  }

  /**
   * Check that the view exists with this SDK's definition, defining it on
   * `404` when `defineView` is on. Never replaces a stored definition: a
   * different one throws `QueueDefinitionMismatch`, a missing one with
   * `defineView` off throws `ViewNotDefined`. The first success is cached per
   * queue name on this client; `enqueue` and `work` also check it.
   */
  ensureView(): Promise<void> {
    const { shared } = this.core;
    shared.viewReady ??= this.checkView().catch((error) => {
      shared.viewReady = undefined;
      throw error;
    });
    return shared.viewReady;
  }

  private async checkView(): Promise<void> {
    const info = await this.viewInfo();
    if (info === null) {
      if (!this.core.s.defineView) throw new ViewNotDefined(this.view);
      await this.putDefinition();
      return;
    }
    if (!structurallyEqual(info.definition, queueViewDefinition(this.name))) {
      throw new QueueDefinitionMismatch(this.view, info.generation);
    }
  }

  /** View info, or `null` for `404 view_not_found`. */
  private async viewInfo(): Promise<ViewInfo | null> {
    const answer = await this.core.read(
      { method: "GET", path: `/api/v1/views/${this.view}` },
      [404]
    );
    if (answer.status === 404) {
      const code = errorCode(answer.body);
      if (code === "views_disabled") throw new ViewsDisabled(this.view);
      if (code === "view_not_found") return null;
      throw this.core.apiError(answer);
    }
    return answer.body as ViewInfo;
  }

  private async putDefinition(): Promise<ViewInfo> {
    const answer = await this.core.read({
      method: "PUT",
      path: `/api/v1/views/${this.view}`,
      body: serialize(queueViewDefinition(this.name)),
    });
    return answer.body as ViewInfo;
  }

  private async backoff(error: unknown, failures: number): Promise<void> {
    const retryAfter = error instanceof AllSourceError ? error.retryAfterMs : undefined;
    await this.core.s.sleep(retryAfter ?? backoffMs(failures, this.core.s.random));
  }

  /** Reads each lane's pages in order and claims the first row it can. */
  private async scan(worker: string, signal: AbortSignal | undefined): Promise<Scan> {
    const { s } = this.core;
    let revision = Number.POSITIVE_INFINITY;
    let due: number | undefined;
    for (const lane of s.lanes) {
      let after: string | undefined;
      for (let read = 1; ; read++) {
        guard(signal);
        const page = await this.core.page(lane, after, s.pageLimit);
        if (page === "not_modified") break;
        revision = Math.min(revision, page.revision);
        const now = this.core.now();
        const claimable = page.rows.filter((row) => this.claimable(row, now));
        for (const row of page.rows) {
          if (claimable.includes(row)) continue;
          const at = this.dueAt(row, now);
          if (at !== undefined && (due === undefined || at < due)) due = at;
        }
        const n = claimable.length;
        const start = n === 0 ? 0 : Math.abs(Math.trunc(s.startOffset(n))) % Math.min(n, 4);
        for (let i = 0; i < n; i++) {
          const row = claimable[(start + i) % n] as QueueRow;
          guard(signal);
          if (row.attempts >= s.maxAttempts) {
            await this.deadLetter(row);
            continue;
          }
          const job = await this.claim(row, worker);
          if (job) return { job, revision, due };
        }
        if (page.next === null || page.next === after || read >= s.maxPagesPerScan) break;
        after = page.next;
      }
    }
    return { revision: Number.isFinite(revision) ? revision : 0, due };
  }

  private claimable(row: QueueRow, now: number): boolean {
    if (Date.parse(row.expires_at) <= now) return false;
    if (row.status === "claimed") {
      return Date.parse(row.lease_until ?? "") + this.core.s.clockSkew < now;
    }
    return row.not_before === undefined || Date.parse(row.not_before) <= now;
  }

  /** The earliest time after `now` at which an unclaimable row may change state. */
  private dueAt(row: QueueRow, now: number): number | undefined {
    const expires = Date.parse(row.expires_at);
    if (expires <= now) return undefined;
    const times = [expires];
    if (row.status === "claimed" && row.lease_until) {
      times.push(Date.parse(row.lease_until) + this.core.s.clockSkew);
    }
    if (row.not_before) times.push(Date.parse(row.not_before));
    const future = times.filter((t) => t > now);
    return future.length ? Math.min(...future) : undefined;
  }

  private async claim(row: QueueRow, worker: string): Promise<Job | undefined> {
    const { core } = this;
    const now = core.now();
    const leaseUntil = iso(now + core.s.lease);
    const attempt = row.attempts + 1;
    const item = { id: row.id, entityId: row.entity_id, lane: row.lane, rank: row.rank };
    const write = core.itemWrite(
      "claimed",
      item,
      row.seq,
      { worker, lease_until: leaseUntil, attempt },
      (event: QueueEvent) =>
        event.payload.worker === worker && event.payload.lease_until === leaseUntil
    );
    let result: Awaited<ReturnType<QueueCore["append"]>>;
    try {
      result = await core.append(write);
    } catch (error) {
      if (error instanceof OutcomeUnknown) return undefined;
      throw error;
    }
    if (!result.ok) return undefined;
    return new Job(core, {
      ...item,
      worker,
      attempt,
      version: result.version,
      leaseUntil,
      claimedAt: now,
    });
  }

  private async deadLetter(row: QueueRow): Promise<void> {
    const item = { id: row.id, entityId: row.entity_id, lane: row.lane, rank: row.rank };
    try {
      await this.core.append(
        this.core.itemWrite("dead_lettered", item, row.seq, { reason: "max_attempts" })
      );
    } catch (error) {
      if (!(error instanceof OutcomeUnknown)) throw error;
    }
  }

  /** `expired` at the row's `seq`, with at most one recovery retry after a `409`. */
  private async expire(row: QueueRow, now: number): Promise<boolean> {
    const { core } = this;
    const item = { id: row.id, entityId: row.entity_id, lane: row.lane, rank: row.rank };
    const extra = { reason: "max_age" };
    try {
      if ((await core.append(core.itemWrite("expired", item, row.seq, extra))).ok) return true;
      const newest = await core.newest(item.entityId);
      if (newest?.version === undefined || !this.sweepMayRetry(newest, now)) return false;
      return (await core.append(core.itemWrite("expired", item, newest.version, extra))).ok;
    } catch (error) {
      if (error instanceof OutcomeUnknown || !isFatal(error)) return false;
      throw error;
    }
  }

  /** Only a non-terminal queue event no SDK wrote, and not a live claim, is recovered. */
  private sweepMayRetry(event: QueueEvent, now: number): boolean {
    const state = this.core.stateOf(event.event_type);
    if (!this.isOpenState(state)) return false;
    if ("seq" in event.payload) return false;
    if (state === "claimed") {
      const until = event.payload.lease_until;
      const lapsed =
        typeof until !== "string" || Date.parse(until) + this.core.s.clockSkew <= now;
      if (!lapsed) return false;
    }
    return true;
  }

  /** Long-polls `changes` until a rescan is due. */
  private async waitForChange(
    scan: Scan,
    timers: { lastSweep: number },
    signal: AbortSignal | undefined
  ): Promise<void> {
    const { core } = this;
    let revision = scan.revision;
    let failures = 0;
    for (;;) {
      let now = core.now();
      if (now - timers.lastSweep >= core.s.lease) {
        guard(signal);
        await this.sweep();
        timers.lastSweep = now = core.now();
      }
      if (scan.due !== undefined && scan.due <= now) return;
      const wait =
        scan.due === undefined
          ? MAX_WAIT_SECONDS
          : Math.min(MAX_WAIT_SECONDS, Math.max(1, Math.ceil((scan.due - now) / 1000)));
      guard(signal);
      let answer: DirectAnswer;
      try {
        const polled = core.shared.watcher.poll(revision, () =>
          core.request({
            method: "GET",
            path: withQuery(`/api/v1/views/${this.view}/changes`, {
              after: revision,
              wait,
              limit: 100,
            }),
            timeoutMs: wait * 1000 + LONG_POLL_GRACE_MS,
          })
        );
        if (polled === "advanced") return;
        answer = await polled;
      } catch (error) {
        if (!(error instanceof NoAnswer)) throw error;
        await this.backoff(error, failures++);
        continue;
      }
      const { status } = answer;
      const code = errorCode(answer.body);
      if (status === 200) {
        failures = 0;
        const body = isPlainObject(answer.body) ? answer.body : {};
        if (Array.isArray(body.changes) && body.changes.length > 0) return;
        if (typeof body.revision === "number") revision = body.revision;
        continue;
      }
      if (status === 409 && code === "view_reset") return;
      if (status === 402 || (status === 429 && code === "quota_exceeded")) {
        throw new QuotaExceeded(status);
      }
      if (status >= 400 && status < 500 && status !== 429) throw core.apiError(answer);
      await core.s.sleep(core.retryAfter(answer) ?? backoffMs(failures++, core.s.random));
    }
  }
}

export type { QueueOptions, QueuePage, QueueRow };
