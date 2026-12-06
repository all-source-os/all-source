/**
 * End-to-end work queue tests against a local Core and Query Service.
 *
 * Skipped unless ALLSOURCE_E2E_URL is set. How to start both services, and
 * which process folds the views: scripts/queue-e2e-services.md.
 *
 * Run:
 *   ALLSOURCE_E2E_URL=http://127.0.0.1:3900 \
 *     bun test test/queue-e2e.test.ts --timeout 300000
 *
 * Waits are generous on purpose. The Query Service discovers a new view on its
 * catalog poll (every 30 s) and then folds on an idle poll (5 s) or a Core
 * WebSocket event, so a row can take tens of seconds to appear in `list()`.
 * beforeAll defines every test's view at once to pay the discovery wait once.
 */

import { beforeAll, describe, expect, test } from "bun:test";
import {
  AllSourceClient,
  type Job,
  NotModified,
  type Queue,
  type QueueOptions,
  type QueueRow,
  queueViewDefinition,
} from "../src";

const BASE_URL = process.env.ALLSOURCE_E2E_URL;
const API_KEY = process.env.ALLSOURCE_E2E_API_KEY ?? "e2e-dev";
/**
 * Core's data-plane routes (/api/v1/events*) skip authentication: the gateway
 * authenticates the caller and injects its tenant_id (ingest body, query
 * parameter) before forwarding. With no gateway in front of the local Core,
 * Wire.fetch does that injection for this tenant, which must be the tenant of
 * ALLSOURCE_E2E_API_KEY so the views (authenticated routes) see the same events.
 */
const TENANT_ID = process.env.ALLSOURCE_E2E_TENANT_ID ?? "default";
/** Must match the Query Service's ALLSOURCE_VIEW_PRUNE_TOMBSTONES. */
const PRUNE_TOMBSTONES = Number(process.env.ALLSOURCE_VIEW_PRUNE_TOMBSTONES ?? 50);

/** Catalog poll (30 s) + fold pass + slack. */
const FOLD_TIMEOUT_MS = 120_000;
const POLL_MS = 250;
const TEST_TIMEOUT_MS = 240_000;
const IDLE_WINDOW_MS = 60_000;

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

function uniqueName(prefix: string): string {
  return `${prefix}_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
}

const NAMES = {
  basic: uniqueName("e2e_basic"),
  retry: uniqueName("e2e_retry"),
  sweep: uniqueName("e2e_sweep"),
  race: uniqueName("e2e_race"),
  fifty: uniqueName("e2e_fifty"),
  idle: uniqueName("e2e_idle"),
  shared: uniqueName("e2e_shared"),
  held: uniqueName("e2e_held"),
  crash: uniqueName("e2e_crash"),
  prune: uniqueName("e2e_prune"),
};

interface Sent {
  at: number;
  method: string;
  path: string;
  eventType?: string;
  entityId?: string;
  status?: number;
}

/** A fetch that records every request, and how many `changes` requests are held at once. */
class Wire {
  readonly sent: Sent[] = [];
  maxHeldChanges = 0;
  private heldChanges = 0;

  readonly fetch = (async (input: string | URL | Request, init: RequestInit = {}) => {
    const url = new URL(
      typeof input === "string" ? input : input instanceof URL ? input.href : input.url
    );
    const entry: Sent = {
      at: Date.now(),
      method: init.method ?? "GET",
      path: `${url.pathname}${url.search}`,
    };
    if (entry.method === "POST" && url.pathname === "/api/v1/events" && typeof init.body === "string") {
      const body = JSON.parse(init.body) as { event_type?: string; entity_id?: string };
      entry.eventType = body.event_type;
      entry.entityId = body.entity_id;
      init = { ...init, body: JSON.stringify({ ...body, tenant_id: TENANT_ID }) };
    } else if (url.pathname.startsWith("/api/v1/events")) {
      url.searchParams.set("tenant_id", TENANT_ID);
      input = url;
    }
    this.sent.push(entry);
    const changes = url.pathname.endsWith("/changes");
    if (changes) {
      this.heldChanges += 1;
      this.maxHeldChanges = Math.max(this.maxHeldChanges, this.heldChanges);
    }
    try {
      const response = await globalThis.fetch(input, init);
      entry.status = response.status;
      return response;
    } finally {
      if (changes) this.heldChanges -= 1;
    }
  }) as typeof globalThis.fetch;

  /** Answered appends of `queue.<name>.item.<state>`. */
  appends(state: string, entityId?: string): Sent[] {
    return this.sent.filter(
      (e) =>
        e.status !== undefined &&
        e.eventType?.endsWith(`.item.${state}`) === true &&
        (entityId === undefined || e.entityId === entityId)
    );
  }
}

function makeClient(wire = new Wire()): AllSourceClient {
  return new AllSourceClient({ baseUrl: BASE_URL ?? "", apiKey: API_KEY, fetch: wire.fetch });
}

async function waitFor<T>(
  what: string,
  probe: () => Promise<T | undefined | false>,
  timeoutMs = FOLD_TIMEOUT_MS
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const value = await probe();
    if (value !== undefined && value !== false) return value as T;
    if (Date.now() > deadline) throw new Error(`timed out after ${timeoutMs} ms waiting for ${what}`);
    await sleep(POLL_MS);
  }
}

async function within<T>(what: string, promise: Promise<T>, timeoutMs = FOLD_TIMEOUT_MS): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(
      () => reject(new Error(`timed out after ${timeoutMs} ms waiting for ${what}`)),
      timeoutMs
    );
  });
  try {
    return await Promise.race([promise, timeout]);
  } finally {
    clearTimeout(timer);
  }
}

async function openRows(q: Queue, lane = "default"): Promise<QueueRow[]> {
  const rows: QueueRow[] = [];
  let after: string | undefined;
  for (;;) {
    const page = await q.list({ lane, after, limit: 500 });
    if (page instanceof NotModified) return rows;
    rows.push(...page.rows);
    if (page.next === null || page.next === after) return rows;
    after = page.next;
  }
}

function entityOf(q: Queue, id: string): string {
  return `queue:${q.name}:item:${id}`;
}

/** The item's events, oldest first by version. */
async function itemEvents(client: AllSourceClient, q: Queue, id: string) {
  const { events } = await client.queryEvents({ entity_id: entityOf(q, id), limit: 100 });
  return [...events].sort((a, b) => (a.version ?? 0) - (b.version ?? 0));
}

async function newestState(client: AllSourceClient, q: Queue, id: string) {
  const events = await itemEvents(client, q, id);
  const newest = events[events.length - 1];
  return newest && { state: newest.event_type.split(".").pop(), payload: newest.payload };
}

/** Runs `handle` on every job `work()` yields until `signal` aborts; errors land in `errors`. */
function startWorker(
  q: Queue,
  worker: string,
  signal: AbortSignal,
  handle: (job: Job) => Promise<void>,
  errors: unknown[]
): Promise<void> {
  return (async () => {
    for await (const job of q.work({ worker, signal })) {
      await handle(job);
    }
  })().catch((error) => {
    errors.push(error);
  });
}

async function nextJob(it: AsyncGenerator<Job, void, undefined>, what: string): Promise<Job> {
  const result = await within(what, it.next());
  if (result.done) throw new Error(`work() ended before ${what}`);
  return result.value;
}

/** Content counts of a view's read model: `keys` includes retained deletions. */
async function modelCounts(client: AllSourceClient, q: Queue) {
  const page = (await client.readModel(`view_${q.view}`).page({ limit: 1 })) as {
    keys?: number;
    row_count?: number;
  };
  return { keys: page.keys, rows: page.row_count };
}

describe.skipIf(!BASE_URL)("Queue end to end (local Core + Query Service)", () => {
  beforeAll(async () => {
    const client = makeClient();
    const views = Object.values(NAMES).map((name) => `queue_${name}`);
    for (const [i, name] of Object.values(NAMES).entries()) {
      await client.defineView(views[i] as string, queueViewDefinition(name));
    }
    const started = Date.now();
    try {
      await waitFor("every view folded once", async () => {
        const infos = await Promise.all(views.map((view) => client.getView(view)));
        return infos.every((info) => info.ready) || undefined;
      });
      console.log(`queue e2e: ${views.length} views ready after ${Date.now() - started} ms`);
    } catch (error) {
      console.log(`queue e2e: views not all ready (${String(error)}); each test waits on its own`);
    }
  }, FOLD_TIMEOUT_MS + 30_000);

  test(
    "enqueue, claim, complete",
    async () => {
      const client = makeClient();
      const q = client.queue(NAMES.basic);
      const { id, version } = await q.enqueue({ ref: "r-1", data: { n: 1 } });
      expect(version).toBe(1);
      await waitFor("enqueued row", async () => (await openRows(q)).find((r) => r.id === id));

      const controller = new AbortController();
      const it = q.work({ worker: "w-basic", signal: controller.signal });
      const job = await nextJob(it, "the claim");
      expect(job.id).toBe(id);
      expect(job.attempt).toBe(1);
      expect(await job.data()).toEqual({ n: 1 });
      await job.complete({ ref: "done" });
      expect(job.held).toBe(false);
      await it.return(undefined);

      await waitFor("row gone", async () => !(await openRows(q)).some((r) => r.id === id));
      const states = (await itemEvents(client, q, id)).map((e) => e.event_type.split(".").pop());
      expect(states).toEqual(["enqueued", "claimed", "completed"]);
    },
    TEST_TIMEOUT_MS
  );

  test(
    "fail to retry_scheduled, then to dead_lettered",
    async () => {
      const client = makeClient();
      const q = client.queue(NAMES.retry, { maxAttempts: 2, retryBackoff: 1_000 });
      const { id } = await q.enqueue();
      await waitFor("enqueued row", async () => (await openRows(q)).find((r) => r.id === id));

      const controller = new AbortController();
      const it = q.work({ worker: "w-retry", signal: controller.signal });
      const first = await nextJob(it, "attempt 1");
      expect(first.attempt).toBe(1);
      await first.fail({ reason: "boom" });
      expect((await newestState(client, q, id))?.state).toBe("retry_scheduled");
      const row = await waitFor("retry_scheduled row", async () =>
        (await openRows(q)).find((r) => r.id === id && r.status === "retry_scheduled")
      );
      expect(row.attempts).toBe(1);
      expect(row.last_error).toBe("boom");
      expect(row.not_before).toBeDefined();

      const second = await nextJob(it, "attempt 2 after not_before");
      expect(second.id).toBe(id);
      expect(second.attempt).toBe(2);
      await second.fail({ reason: "boom again" });
      await it.return(undefined);

      const newest = await newestState(client, q, id);
      expect(newest?.state).toBe("dead_lettered");
      expect(newest?.payload.reason).toBe("boom again");
      await waitFor("row gone", async () => !(await openRows(q)).some((r) => r.id === id));
    },
    TEST_TIMEOUT_MS
  );

  test(
    "sweep expires an item past maxAge",
    async () => {
      const client = makeClient();
      const q = client.queue(NAMES.sweep, { maxAge: 3_000 });
      const { id } = await q.enqueue();
      const row = await waitFor("enqueued row", async () =>
        (await openRows(q)).find((r) => r.id === id)
      );
      const wait = Date.parse(row.expires_at) + 100 - Date.now();
      if (wait > 0) await sleep(wait);

      const { expired } = await q.sweep();
      expect(expired).toBe(1);
      await waitFor("row gone", async () => !(await openRows(q)).some((r) => r.id === id));
      const newest = await newestState(client, q, id);
      expect(newest?.state).toBe("expired");
      expect(newest?.payload.reason).toBe("max_age");
    },
    TEST_TIMEOUT_MS
  );

  test(
    "two workers racing for one item: one claim, the rest 409",
    async () => {
      const wire = new Wire();
      const a = makeClient(wire).queue(NAMES.race);
      const b = makeClient(wire).queue(NAMES.race);
      const { id } = await a.enqueue();
      const entity = entityOf(a, id);
      await waitFor("enqueued row", async () => (await openRows(a)).find((r) => r.id === id));

      const errors: unknown[] = [];
      const jobs: Job[] = [];
      const handle = async (job: Job) => {
        jobs.push(job);
        await waitFor(
          "both claims answered",
          async () => wire.appends("claimed", entity).length >= 2 || undefined,
          30_000
        );
        await job.complete();
      };
      const controller = new AbortController();
      startWorker(a, "w-race-a", controller.signal, handle, errors);
      startWorker(b, "w-race-b", controller.signal, handle, errors);

      await waitFor("item completed", async () => wire.appends("completed", entity).length > 0 || undefined);
      await waitFor("row gone", async () => !(await openRows(a)).some((r) => r.id === id));
      controller.abort();

      const claims = wire.appends("claimed", entity);
      expect(claims.filter((e) => e.status === 200)).toHaveLength(1);
      // The loser can claim again from a row the fold has not updated yet; each such claim is a 409.
      expect(claims.filter((e) => e.status === 409).length).toBeGreaterThanOrEqual(1);
      expect(claims.every((e) => e.status === 200 || e.status === 409)).toBe(true);
      expect(jobs).toHaveLength(1);
      expect(errors).toEqual([]);
    },
    TEST_TIMEOUT_MS
  );

  test(
    "50 items and 4 workers complete each item exactly once",
    async () => {
      const wire = new Wire();
      const queues = Array.from({ length: 4 }, () => makeClient(wire).queue(NAMES.fifty));
      const producer = queues[0] as Queue;
      const ids: string[] = [];
      const firstAck = Date.now();
      for (let i = 0; i < 50; i++) ids.push((await producer.enqueue({ data: { i } })).id);
      const lastAck = Date.now();
      await waitFor(
        "50 enqueued rows",
        async () => (await openRows(producer)).length === 50 || undefined
      );
      const foldLag = Date.now() - lastAck;

      const completed = new Map<string, number>();
      const errors: unknown[] = [];
      const controller = new AbortController();
      queues.forEach((q, n) =>
        startWorker(
          q,
          `w-fifty-${n}`,
          controller.signal,
          async (job) => {
            completed.set(job.id, (completed.get(job.id) ?? 0) + 1);
            await job.complete();
          },
          errors
        )
      );
      const started = Date.now();
      await waitFor("50 completions", async () => completed.size === 50 || undefined);
      const drainMs = Date.now() - started;
      await waitFor("queue empty", async () => (await openRows(producer)).length === 0 || undefined);
      controller.abort();

      const conflicts = wire.appends("claimed").filter((e) => e.status === 409).length;
      console.log(
        `queue e2e: 50 items, 4 workers: ${conflicts} claim 409s; fold lag ${foldLag} ms ` +
          `(enqueue of 50 took ${lastAck - firstAck} ms); drained in ${drainMs} ms`
      );

      expect(errors).toEqual([]);
      expect([...completed.keys()].sort()).toEqual([...ids].sort());
      expect([...completed.values()].every((n) => n === 1)).toBe(true);
      const reader = makeClient();
      for (const id of ids) {
        const ok = wire.appends("completed", entityOf(producer, id)).filter((e) => e.status === 200);
        expect(ok).toHaveLength(1);
        const events = await itemEvents(reader, producer, id);
        expect(events.filter((e) => e.event_type.endsWith(".item.completed"))).toHaveLength(1);
      }
    },
    TEST_TIMEOUT_MS
  );

  test(
    "an idle work() makes at most 4 requests in the 60 s after its first changes call",
    async () => {
      const wire = new Wire();
      const client = makeClient(wire);
      const q = client.queue(NAMES.idle);
      await waitFor("view ready", async () => (await client.getView(q.view)).ready || undefined);

      const errors: unknown[] = [];
      const controller = new AbortController();
      startWorker(q, "w-idle", controller.signal, async () => {
        errors.push(new Error("an empty queue yielded a job"));
      }, errors);

      const first = await waitFor(
        "the first changes request",
        async () => wire.sent.find((e) => e.path.includes("/changes")),
        30_000
      );
      const t0 = first.at;
      await sleep(t0 + IDLE_WINDOW_MS + 1_000 - Date.now());
      controller.abort();

      const inWindow = wire.sent.filter((e) => e.at >= t0 && e.at < t0 + IDLE_WINDOW_MS);
      const startup = wire.sent.filter((e) => e.at < t0).length;
      console.log(
        `queue e2e: idle work(): ${startup} startup requests, ${inWindow.length} in the ` +
          `60 s window: ${inWindow.map((e) => `${e.method} ${e.path}`).join(", ")}`
      );
      expect(inWindow.length).toBeLessThanOrEqual(4);
      expect(errors).toEqual([]);
    },
    TEST_TIMEOUT_MS
  );

  test(
    "four work() loops in one process share one held changes request",
    async () => {
      const wire = new Wire();
      const client = makeClient(wire);
      const queues = Array.from({ length: 4 }, () => client.queue(NAMES.shared));
      await waitFor(
        "view ready",
        async () => (await client.getView((queues[0] as Queue).view)).ready || undefined
      );

      const errors: unknown[] = [];
      const controller = new AbortController();
      queues.forEach((q, n) =>
        startWorker(q, `w-shared-${n}`, controller.signal, async () => {
          errors.push(new Error("an empty queue yielded a job"));
        }, errors)
      );
      await sleep(30_000);
      controller.abort();

      const changes = wire.sent.filter((e) => e.path.includes("/changes")).length;
      console.log(
        `queue e2e: 4 loops: ${changes} changes requests, at most ${wire.maxHeldChanges} held at once`
      );
      expect(changes).toBeGreaterThanOrEqual(1);
      expect(wire.maxHeldChanges).toBe(1);
      expect(errors).toEqual([]);
    },
    TEST_TIMEOUT_MS
  );

  test(
    "more than pageLimit held rows ahead of a claimable one: the claimable row is claimed",
    async () => {
      const pageLimit = 5;
      const holder = makeClient().queue(NAMES.held, { pageLimit });
      const heldIds: string[] = [];
      for (let i = 0; i < pageLimit + 1; i++) {
        heldIds.push((await holder.enqueue({ rank: 100 + i })).id);
      }
      await waitFor(
        "held rows",
        async () => (await openRows(holder)).length === heldIds.length || undefined
      );

      const holding = holder.work({ worker: "w-holder", signal: new AbortController().signal });
      const held: Job[] = [];
      for (let i = 0; i < heldIds.length; i++) held.push(await nextJob(holding, `held claim ${i + 1}`));
      await holding.return(undefined);
      expect(held.map((j) => j.id).sort()).toEqual([...heldIds].sort());
      await waitFor("held rows claimed in the view", async () => {
        const rows = await openRows(holder);
        return rows.filter((r) => r.status === "claimed").length === heldIds.length || undefined;
      });

      const { id: target } = await holder.enqueue({ rank: 900_000_000 });
      await waitFor("claimable row", async () => (await openRows(holder)).find((r) => r.id === target));

      const wire = new Wire();
      const worker = makeClient(wire).queue(NAMES.held, { pageLimit });
      const it = worker.work({ worker: "w-behind", signal: new AbortController().signal });
      const job = await nextJob(it, "the claimable row");
      expect(job.id).toBe(target);
      await job.complete();
      await it.return(undefined);

      const pages = wire.sent.filter((e) => e.path.includes(`/views/${worker.view}/entities`));
      expect(pages.length).toBeGreaterThanOrEqual(2);
      expect(wire.appends("claimed").filter((e) => e.status === 409)).toHaveLength(0);
      for (const j of held) await j.release();
    },
    TEST_TIMEOUT_MS
  );

  test(
    "a handler that crashes every time ends dead_lettered with max_attempts",
    async () => {
      const maxAttempts = 3;
      const options: QueueOptions = { maxAttempts, lease: 2_000, clockSkew: 0 };
      const client = makeClient();
      const q = client.queue(NAMES.crash, options);
      const { id } = await q.enqueue();
      await waitFor("enqueued row", async () => (await openRows(q)).find((r) => r.id === id));

      // A crash: the worker takes the job and stops without settling it, so the
      // lease lapses and the next worker claims it again.
      for (let attempt = 1; attempt <= maxAttempts; attempt++) {
        const it = q.work({ worker: `w-crash-${attempt}`, signal: new AbortController().signal });
        const job = await nextJob(it, `claim ${attempt}`);
        expect(job.id).toBe(id);
        expect(job.attempt).toBe(attempt);
        await it.return(undefined);
        const row = await waitFor(`claim ${attempt} folded`, async () =>
          (await openRows(q)).find(
            (r) => r.id === id && r.status === "claimed" && r.attempts === attempt
          )
        );
        const lapse = Date.parse(row.lease_until ?? "") + 100 - Date.now();
        if (lapse > 0) await sleep(lapse);
      }

      const errors: unknown[] = [];
      const controller = new AbortController();
      startWorker(q, "w-crash-final", controller.signal, async () => {
        errors.push(new Error("an item past maxAttempts was yielded"));
      }, errors);
      const newest = await waitFor("dead_lettered", async () => {
        const n = await newestState(client, q, id);
        return n?.state === "dead_lettered" ? n : undefined;
      });
      controller.abort();

      expect(newest.payload.reason).toBe("max_attempts");
      await waitFor("row gone", async () => !(await openRows(q)).some((r) => r.id === id));
      expect(errors).toEqual([]);
    },
    TEST_TIMEOUT_MS
  );

  test(
    "past the prune threshold, list() shows exactly the open items and keys equals rows",
    async () => {
      // Every completion adds one tombstone, so the prune (keys - rows above
      // the threshold) fires exactly once, on the commit of the last one.
      const total = PRUNE_TOMBSTONES + 1;
      const client = makeClient();
      const producer = client.queue(NAMES.prune);
      const completed = new Set<string>();
      const errors: unknown[] = [];
      const controller = new AbortController();
      for (const n of [0, 1]) {
        startWorker(
          makeClient().queue(NAMES.prune),
          `w-prune-${n}`,
          controller.signal,
          async (job) => {
            await job.complete();
            completed.add(job.id);
          },
          errors
        );
      }
      for (let i = 0; i < total; i++) await producer.enqueue({ data: { i } });
      await waitFor(`${total} completions`, async () => completed.size === total || undefined);
      controller.abort();
      await waitFor("queue empty", async () => (await openRows(producer)).length === 0 || undefined);
      const afterPrune = await waitFor("prune applied", async () => {
        const counts = await modelCounts(client, producer);
        return counts.keys === 0 && counts.rows === 0 ? counts : undefined;
      });
      expect(afterPrune).toEqual({ keys: 0, rows: 0 });

      const open: string[] = [];
      for (let i = 0; i < 5; i++) open.push((await producer.enqueue({ data: { open: i } })).id);
      const listed = await waitFor("exactly the open items", async () => {
        const ids = (await openRows(producer)).map((r) => r.id).sort();
        return ids.length === open.length ? ids : undefined;
      });
      expect(listed).toEqual([...open].sort());
      expect(await modelCounts(client, producer)).toEqual({ keys: 5, rows: 5 });
      expect(errors).toEqual([]);
    },
    TEST_TIMEOUT_MS
  );
});
