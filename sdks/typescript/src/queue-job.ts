import type { QueueCore, QueueEvent } from "./queue-core";
import { InvalidQueueInput, LeaseLost, QuotaExceeded } from "./queue-errors";
import { isPlainObject, iso, REASON_LIMIT, truncateUtf8 } from "./queue-wire";

const PROGRESS_WINDOW_MS = 60_000;
const AUTO_EXTEND_RETRY_MS = 1_000;

const extendFailures = new WeakMap<Job, QuotaExceeded>();

/** The `QuotaExceeded` an auto-extend of `job` met, which ends `work()`. */
export function extendFailure(job: Job): QuotaExceeded | undefined {
  return extendFailures.get(job);
}

export interface CompleteOptions {
  ref?: string;
  data?: Record<string, unknown>;
}

export interface FailOptions {
  reason: string;
  /** `false` dead-letters the item now instead of scheduling a retry. */
  retry?: boolean;
}

export interface ExtendOptions {
  /** Lease for this extend in milliseconds. Defaults to the queue's `lease`. */
  lease?: number;
}

export interface JobInit {
  id: string;
  entityId: string;
  lane: string;
  rank: number;
  worker: string;
  attempt: number;
  version: number;
  leaseUntil: string;
  claimedAt: number;
}

/**
 * A claimed item. Its version comes only from this process's own successful
 * appends; every write is conditional on it.
 */
export class Job {
  readonly id: string;
  readonly entityId: string;
  readonly lane: string;
  readonly rank: number;
  readonly worker: string;
  readonly attempt: number;
  private currentVersion: number;
  private currentLeaseUntil: string;
  private lastWriteAt: number;
  private state: "held" | "settled" | "lost" = "held";
  private chain: Promise<unknown> = Promise.resolve();
  private dataRead: Promise<Record<string, unknown> | undefined> | undefined;
  private lastProgressAt: number | undefined;
  private pending: Record<string, unknown> | undefined;
  private flushing = false;
  private flushTimer: ReturnType<typeof setTimeout> | undefined;
  private wakeFlush: (() => void) | undefined;

  constructor(
    private readonly core: QueueCore,
    init: JobInit
  ) {
    this.id = init.id;
    this.entityId = init.entityId;
    this.lane = init.lane;
    this.rank = init.rank;
    this.worker = init.worker;
    this.attempt = init.attempt;
    this.currentVersion = init.version;
    this.currentLeaseUntil = init.leaseUntil;
    this.lastWriteAt = init.claimedAt;
  }

  /** The item entity's version after this job's last write. */
  get version(): number {
    return this.currentVersion;
  }

  get leaseUntil(): string {
    return this.currentLeaseUntil;
  }

  /** `true` until the job completes, fails, releases or loses its lease. */
  get held(): boolean {
    return this.state === "held";
  }

  /** The item's `data` from its `enqueued` event: one read, then cached. */
  data(): Promise<Record<string, unknown> | undefined> {
    this.dataRead ??= this.readData().catch((error) => {
      this.dataRead = undefined;
      throw error;
    });
    return this.dataRead;
  }

  async complete(options: CompleteOptions = {}): Promise<void> {
    const ref = this.core.checkRef(options.ref);
    const data = this.core.checkData(options.data);
    const extra: Record<string, unknown> = {};
    if (ref !== undefined) extra.ref = ref;
    if (data !== undefined) extra.data = data;
    return this.settle("completed", extra);
  }

  async fail(options: FailOptions): Promise<void> {
    if (!isPlainObject(options) || typeof options.reason !== "string") {
      throw new InvalidQueueInput("reason");
    }
    const reason = truncateUtf8(options.reason, REASON_LIMIT);
    const { s } = this.core;
    if (this.attempt < s.maxAttempts && options.retry !== false) {
      const delay = Math.min(s.retryBackoff * 2 ** (this.attempt - 1), s.lease);
      return this.settle("retry_scheduled", () => ({
        not_before: iso(this.core.now() + delay),
        reason,
      }));
    }
    return this.settle("dead_lettered", { reason });
  }

  async release(): Promise<void> {
    return this.settle("released", {});
  }

  /** Extends the lease; a call within `lease / 2` of the last claim or extend is a no-op. */
  async extend(options: ExtendOptions = {}): Promise<void> {
    const { lease } = options;
    if (lease !== undefined && (!Number.isFinite(lease) || lease <= 0)) {
      throw new InvalidQueueInput("lease");
    }
    return this.exclusive(() => this.extendNow(lease));
  }

  /**
   * Reports progress on the queue's progress entity, at most once a minute:
   * later calls inside the window replace the pending value, which is sent when
   * the window ends if the job is still held. Never raises on a failed send.
   */
  async progress(data: Record<string, unknown>): Promise<void> {
    if (!isPlainObject(data)) throw new InvalidQueueInput("data");
    this.progressBody(data);
    if (!this.held) return;
    const now = this.core.now();
    if (this.lastProgressAt === undefined || now - this.lastProgressAt >= PROGRESS_WINDOW_MS) {
      this.pending = undefined;
      await this.sendProgress(data, now);
      return;
    }
    this.pending = data;
    if (!this.flushing) {
      this.flushing = true;
      void this.flushLater();
    }
  }

  /** Extends every `lease / 2` while the handler runs; the returned function stops it. */
  autoExtend(): () => void {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = (minDelay: number) => {
      if (stopped || !this.held) return;
      const due = this.lastWriteAt + this.core.s.lease / 2 - this.core.now();
      timer = setTimeout(tick, Math.max(due, minDelay));
      (timer as { unref?: () => void }).unref?.();
    };
    const tick = () => {
      this.exclusive(() => this.extendNow(undefined)).then(
        () => schedule(0),
        (error) => {
          if (error instanceof QuotaExceeded) extendFailures.set(this, error);
          if (error instanceof LeaseLost || error instanceof QuotaExceeded) return;
          schedule(AUTO_EXTEND_RETRY_MS);
        }
      );
    };
    schedule(0);
    return () => {
      stopped = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }

  private async readData(): Promise<Record<string, unknown> | undefined> {
    const events = await this.core.events(
      {
        entity_id: this.entityId,
        event_type: this.core.eventType("enqueued"),
        limit: 1,
      },
      false
    );
    const data = events[0]?.payload.data;
    return isPlainObject(data) ? data : undefined;
  }

  private settle(
    state: string,
    extra: Record<string, unknown> | (() => Record<string, unknown>)
  ): Promise<void> {
    this.pending = undefined;
    this.stopFlush();
    return this.exclusive(async () => {
      this.requireHeld();
      const write = this.core.itemWrite(
        state,
        this,
        this.currentVersion,
        typeof extra === "function" ? extra() : extra
      );
      const result = await this.core.append(write);
      if (!result.ok) {
        this.state = "lost";
        throw new LeaseLost(this.id);
      }
      this.currentVersion = result.version;
      this.state = "settled";
    });
  }

  private async extendNow(lease: number | undefined): Promise<void> {
    this.requireHeld();
    const now = this.core.now();
    if (now - this.lastWriteAt < this.core.s.lease / 2) return;
    const leaseUntil = iso(now + (lease ?? this.core.s.lease));
    const write = this.core.itemWrite(
      "claimed",
      this,
      this.currentVersion,
      { worker: this.worker, lease_until: leaseUntil, attempt: this.attempt },
      (event: QueueEvent) =>
        event.payload.worker === this.worker && event.payload.lease_until === leaseUntil
    );
    const result = await this.core.append(write);
    if (!result.ok) {
      this.state = "lost";
      this.stopFlush();
      throw new LeaseLost(this.id);
    }
    this.currentVersion = result.version;
    this.currentLeaseUntil = leaseUntil;
    this.lastWriteAt = now;
  }

  private requireHeld(): void {
    if (!this.held) throw new LeaseLost(this.id);
  }

  private exclusive<T>(fn: () => Promise<T>): Promise<T> {
    const run = this.chain.then(fn, fn);
    this.chain = run.catch(() => undefined);
    return run;
  }

  private progressBody(data: Record<string, unknown>): string {
    const { name } = this.core.s;
    return this.core.envelope(`queue.${name}.progress.reported`, `queue:${name}:progress`, undefined, {
      item: this.id,
      seq_at_report: this.currentVersion,
      data,
    });
  }

  private async sendProgress(data: Record<string, unknown>, now: number): Promise<void> {
    this.lastProgressAt = now;
    try {
      await this.core.request({
        method: "POST",
        path: "/api/v1/events",
        body: this.progressBody(data),
      });
    } catch {
      // Progress is unconditional and carries no seq, so a lost send is dropped, never resent.
    }
  }

  private async flushLater(): Promise<void> {
    try {
      while (this.pending !== undefined && this.held && this.lastProgressAt !== undefined) {
        const remaining = this.lastProgressAt + PROGRESS_WINDOW_MS - this.core.now();
        if (remaining > 0) {
          await this.waitWindow(remaining);
          continue;
        }
        const data = this.pending;
        this.pending = undefined;
        await this.sendProgress(data, this.core.now());
      }
    } finally {
      this.flushing = false;
    }
  }

  private waitWindow(ms: number): Promise<void> {
    if (!this.core.s.realTimers) return this.core.s.sleep(ms);
    return new Promise((resolve) => {
      this.wakeFlush = resolve;
      this.flushTimer = setTimeout(resolve, ms);
      (this.flushTimer as { unref?: () => void }).unref?.();
    });
  }

  private stopFlush(): void {
    if (this.flushTimer !== undefined) clearTimeout(this.flushTimer);
    this.flushTimer = undefined;
    this.wakeFlush?.();
    this.wakeFlush = undefined;
  }
}
