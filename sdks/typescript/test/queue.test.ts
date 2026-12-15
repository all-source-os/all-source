/**
 * Queue behaviour the contract fixtures cannot reach: retry and breaker
 * bypass, the UTF-8 cut, coalescing and auto-extend over a scripted clock,
 * sweep and dismiss recovery limits, and the Semantic ISA matrix's SDK rows.
 */

import { describe, expect, test } from "bun:test";
import {
  AllSourceClient,
  AllSourceError,
  InvalidQueueInput,
  ItemNotOpen,
  Job,
  LeaseLost,
  Queue,
  QueueDefinitionMismatch,
  type QueueOptions,
  type QueuePage,
  QuotaExceeded,
  queueViewDefinition,
} from "../src";
import { monotonicUlid, queueRetryAfter, truncateUtf8 } from "../src/queue-wire";

const T0 = Date.parse("2026-12-05T10:00:00.000Z");
const ID = (n: number) => `01M92T7720BGX9W5YKA4FDP${String(n).padStart(3, "0")}`;

interface Sent {
  method: string;
  url: URL;
  body: Record<string, unknown> | undefined;
  rawBody: string | undefined;
  headers: Record<string, string>;
}

type Reply = Response | Promise<Response> | "drop";
type Handler = (req: Sent, index: number) => Reply;

function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(body === null ? null : JSON.stringify(body), { status, headers });
}

const VIEW_OK = () =>
  json(200, {
    view: "queue_triage",
    definition: queueViewDefinition("triage"),
    generation: 1,
    revision: 6,
    checkpoint: null,
    ready: true,
  });

function page(rows: unknown[], revision = 6, next: string | null = null): Response {
  return json(200, {
    view: "queue_triage",
    rows,
    next,
    revision,
    content_revision: revision,
    generation: 1,
    ready: true,
  });
}

function row(id: string, state: Record<string, unknown>, lane = "urgent") {
  return {
    key: `${lane}:500000000:queue:triage:item:${id}`,
    state: {
      attempts: 0,
      enqueued_at: "2026-12-05T09:58:00.000Z",
      expires_at: "2026-12-19T09:58:00.000Z",
      lane,
      rank: "500000000",
      seq: 1,
      status: "enqueued",
      ...state,
    },
    version: 5,
  };
}

function ack(version: number): Response {
  return json(200, { event_id: "e", timestamp: "2026-12-05T10:00:00.012Z", version });
}

const CONFLICT = () => json(409, { error: "version_conflict", expected_version: 1, current_version: 2 });
const IDLE_CHANGES = () =>
  json(200, { view: "queue_triage", changes: [], revision: 6, caught_up: true, generation: 1 });

function events(list: Array<Record<string, unknown>>): Response {
  return json(200, { events: list, count: list.length, entity_version: 99 });
}

function harness(handler: Handler, options: QueueOptions = {}) {
  const sent: Sent[] = [];
  const sleeps: number[] = [];
  let clock = T0;
  const fetch = ((input: string | URL | Request, init: RequestInit = {}) => {
    const rawBody = typeof init.body === "string" ? init.body : undefined;
    const req: Sent = {
      method: init.method ?? "GET",
      url: new URL(String(input)),
      body: rawBody ? JSON.parse(rawBody) : undefined,
      rawBody,
      headers: Object.fromEntries(
        Object.entries((init.headers ?? {}) as Record<string, string>).map(([k, v]) => [
          k.toLowerCase(),
          v,
        ])
      ),
    };
    sent.push(req);
    const reply = handler(req, sent.length - 1);
    if (reply === "drop") return Promise.reject(new TypeError("connection refused"));
    return Promise.resolve(reply);
  }) as typeof globalThis.fetch;
  const client = new AllSourceClient({
    baseUrl: "https://api.example.com",
    apiKey: "k",
    fetch,
    circuitBreaker: { threshold: 2 },
  });
  const queue = (extra: QueueOptions = {}) =>
    client.queue("triage", {
      lanes: ["urgent", "default"],
      clock: () => new Date(clock),
      sleep: async (ms) => {
        sleeps.push(ms);
        clock += ms;
      },
      startOffset: () => 0,
      random: () => 0,
      ...options,
      ...extra,
    });
  return {
    client,
    sent,
    sleeps,
    queue,
    advance(ms: number) {
      clock += ms;
    },
    now: () => clock,
    posts: () => sent.filter((r) => r.method === "POST"),
    of: (pathEnd: string) => sent.filter((r) => r.url.pathname.endsWith(pathEnd)),
  };
}

const isView = (r: Sent) => r.method === "GET" && r.url.pathname === "/api/v1/views/queue_triage";
const isPage = (r: Sent, lane: string) =>
  r.url.pathname.endsWith("/entities") && r.url.searchParams.get("prefix") === `${lane}:`;
const isChanges = (r: Sent) => r.url.pathname.endsWith("/changes");
const isQuery = (r: Sent) => r.url.pathname === "/api/v1/events/query";

async function caught(promise: Promise<unknown>): Promise<unknown> {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  throw new Error("expected the call to reject");
}

/** Runs `work()` until `stop` aborts it; returns every job yielded. */
async function drain(q: Queue, controller: AbortController): Promise<Job[]> {
  const jobs: Job[] = [];
  for await (const job of q.work({ worker: "worker-1", signal: controller.signal })) {
    jobs.push(job);
    controller.abort();
  }
  return jobs;
}

/** One claimed job from a single enqueued urgent row; `after` answers every later request. */
async function claimedJob(after: Handler, options: QueueOptions = {}) {
  let claimDone = false;
  const h = harness((req, i) => {
    if (!claimDone) {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent")) return page([row(ID(1), {})]);
      if (req.method === "POST") {
        claimDone = true;
        return ack(2);
      }
    }
    return after(req, i);
  }, options);
  const q = h.queue();
  let job: Job | undefined;
  for await (const yielded of q.work({ worker: "worker-1" })) {
    job = yielded;
    break;
  }
  if (!job) throw new Error("no job");
  return { h, q, job };
}

describe("queue requests bypass client retry and the circuit breaker", () => {
  test("an append answered 400 is sent once, with maxRetries at its default", async () => {
    const h = harness((req) => (isView(req) ? VIEW_OK() : json(400, { error: "bad_request" })));
    const error = await caught(h.queue().enqueue({ lane: "urgent" }));
    expect(error).toBeInstanceOf(AllSourceError);
    expect((error as AllSourceError).status).toBe(400);
    expect(h.posts()).toHaveLength(1);
  });

  test("twenty consecutive claim 409s leave the next request sent", async () => {
    const rows = Array.from({ length: 20 }, (_, i) => row(ID(i), {}));
    const controller = new AbortController();
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent")) return page(rows);
      if (isPage(req, "default")) return page([]);
      if (req.method === "POST") return CONFLICT();
      if (isChanges(req)) {
        controller.abort();
        return IDLE_CHANGES();
      }
      return json(200, { status: "ok" });
    });
    expect(await drain(h.queue(), controller)).toHaveLength(0);
    expect(h.posts()).toHaveLength(20);
    expect(h.sent.filter((r) => isPage(r, "default"))).toHaveLength(1);
    expect(h.sent.filter(isChanges)).toHaveLength(1);
    expect(await h.client.getHealth()).toEqual({ status: "ok" });
  });

  test("ten consecutive 503s leave the next request sent", async () => {
    const controller = new AbortController();
    let changes = 0;
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent") || isPage(req, "default")) return page([]);
      if (isChanges(req)) {
        changes += 1;
        if (changes <= 10) return json(503, { error: "core_unavailable" });
        controller.abort();
        return IDLE_CHANGES();
      }
      return json(200, { status: "ok" });
    });
    await drain(h.queue(), controller);
    expect(changes).toBe(11);
    expect(h.sleeps).toHaveLength(10);
    expect(await h.client.getHealth()).toEqual({ status: "ok" });
  });

  test("a named 503 refusal is sent at most three times, then raised", async () => {
    const h = harness((req) =>
      isView(req)
        ? VIEW_OK()
        : json(503, { error: "archive_index_incomplete" }, { "Retry-After": "1" })
    );
    const error = await caught(h.queue().enqueue({ lane: "urgent" }));
    expect((error as AllSourceError).status).toBe(503);
    expect(h.posts()).toHaveLength(3);
    expect(h.sleeps).toEqual([1000, 1000]);
  });

  test("an ambiguous enqueue resend that is ambiguous again raises OutcomeUnknown", async () => {
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isQuery(req)) return events([]);
      return json(502, null);
    });
    const error = await caught(h.queue().enqueue({ lane: "urgent" }));
    expect((error as Error).name).toBe("OutcomeUnknown");
    expect(h.posts()).toHaveLength(2);
    expect(h.sent.filter(isQuery)).toHaveLength(1);
  });

  test("an ambiguous enqueue resend answered 409 raises OutcomeUnknown, never AlreadyEnqueued", async () => {
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isQuery(req)) return events([]);
      return h.posts().length === 1 ? json(502, null) : CONFLICT();
    });
    const error = await caught(h.queue().enqueue({ lane: "urgent" }));
    expect((error as Error).name).toBe("OutcomeUnknown");
    expect(h.posts()).toHaveLength(2);
    expect(h.sent.filter(isQuery)).toHaveLength(1);
  });
});

describe("conditional append and caller on the client", () => {
  test("ingestEvent sends expected_version and a per-request caller", async () => {
    const h = harness(() => ack(4));
    const created = await h.client.ingestEvent(
      { event_type: "a.b", entity_id: "x", payload: {}, expected_version: 3 },
      { caller: "jobs.sync" }
    );
    expect(h.sent[0]?.body?.expected_version).toBe(3);
    expect(h.sent[0]?.headers["x-allsource-caller"]).toBe("jobs.sync");
    expect(created.version).toBe(4);
  });
});

describe("reason is cut at a UTF-8 boundary", () => {
  test("two-, three- and four-byte characters", () => {
    expect(new TextEncoder().encode(truncateUtf8("é".repeat(600), 1024)).length).toBe(1024);
    expect(truncateUtf8("€".repeat(400), 1024)).toBe("€".repeat(341));
    expect(truncateUtf8("🚀".repeat(300), 1024)).toBe("🚀".repeat(256));
    expect(truncateUtf8(`a${"🚀".repeat(300)}`, 1024)).toBe(`a${"🚀".repeat(255)}`);
    expect(truncateUtf8("short", 1024)).toBe("short");
  });

  test("fail() sends the cut reason", async () => {
    const { h, job } = await claimedJob(() => ack(3));
    await job.fail({ reason: `x${"€".repeat(400)}` });
    const reason = h.posts()[1]?.body?.payload as Record<string, unknown>;
    expect(reason.reason).toBe(`x${"€".repeat(341)}`);
    expect(new TextEncoder().encode(String(reason.reason)).length).toBe(1024);
  });
});

describe("progress coalescing over a scripted clock", () => {
  test("one send per 60 s; the latest pending value is sent when the window ends", async () => {
    const gates: Array<() => void> = [];
    let clock = T0;
    const options: QueueOptions = {
      clock: () => new Date(clock),
      sleep: (ms) =>
        new Promise<void>((resolve) => {
          gates.push(() => {
            clock += ms;
            resolve();
          });
        }),
    };
    const { h, job } = await claimedJob(() => ack(57), options);
    const progress = () => h.posts().filter((r) => r.body?.entity_id === "queue:triage:progress");

    await job.progress({ n: 1 });
    clock += 10_000;
    await job.progress({ n: 2 });
    clock += 10_000;
    await job.progress({ n: 3 });
    expect(progress()).toHaveLength(1);
    expect(gates).toHaveLength(1);

    gates.shift()?.();
    await Bun.sleep(5);
    expect(progress().map((r) => (r.body?.payload as Record<string, unknown>).data)).toEqual([
      { n: 1 },
      { n: 3 },
    ]);
    expect((progress()[1]?.body?.payload as Record<string, unknown>).seq_at_report).toBe(2);
  });

  test("complete discards a pending value", async () => {
    const gates: Array<() => void> = [];
    let clock = T0;
    const options: QueueOptions = {
      clock: () => new Date(clock),
      sleep: (ms) =>
        new Promise<void>((resolve) => {
          gates.push(() => {
            clock += ms;
            resolve();
          });
        }),
    };
    const { h, job } = await claimedJob(() => ack(3), options);
    await job.progress({ n: 1 });
    clock += 5_000;
    await job.progress({ n: 2 });
    await job.complete();
    gates.shift()?.();
    await Bun.sleep(5);
    const types = h.posts().map((r) => r.body?.event_type);
    expect(types).toEqual([
      "queue.triage.item.claimed",
      "queue.triage.progress.reported",
      "queue.triage.item.completed",
    ]);
  });

  test("the window timer is unref-ed and cleared when the job settles", async () => {
    const { h, job } = await claimedJob(() => ack(3), { sleep: undefined });
    const timer = () => (job as unknown as { flushTimer?: { hasRef(): boolean } }).flushTimer;
    await job.progress({ n: 1 });
    h.advance(10_000);
    await job.progress({ n: 2 });
    expect(timer()?.hasRef()).toBe(false);
    await job.complete();
    expect(timer()).toBeUndefined();
    await Bun.sleep(5);
    expect(h.posts().map((r) => r.body?.event_type)).toEqual([
      "queue.triage.item.claimed",
      "queue.triage.progress.reported",
      "queue.triage.item.completed",
    ]);
  });

  test("a failed progress send is dropped, never raised or resent", async () => {
    const { h, job } = await claimedJob(() => "drop");
    await job.progress({ n: 1 });
    expect(h.posts()).toHaveLength(2);
  });
});

describe("auto-extend over a scripted clock", () => {
  test("extends once per lease / 2 while the handler runs, and stops after it", async () => {
    let clock = T0;
    let version = 2;
    const h = harness(
      (req) => {
        if (isView(req)) return VIEW_OK();
        if (isPage(req, "urgent")) return page([row(ID(1), {})]);
        if (req.method === "POST") return ack(version++);
        return IDLE_CHANGES();
      },
      { lease: 200, clock: () => new Date(clock) }
    );
    const extends_ = () => h.posts().slice(1);
    for await (const job of h.queue().work({ worker: "worker-1" })) {
      await Bun.sleep(150);
      expect(extends_()).toHaveLength(0);
      clock += 100;
      await Bun.sleep(250);
      expect(extends_()).toHaveLength(1);
      const payload = extends_()[0]?.body?.payload as Record<string, unknown>;
      expect(payload.lease_until).toBe(new Date(T0 + 300).toISOString());
      expect(payload.attempt).toBe(1);
      expect(job.version).toBe(3);
      await Bun.sleep(250);
      expect(extends_()).toHaveLength(1);
      break;
    }
    clock += 1_000;
    await Bun.sleep(250);
    expect(extends_()).toHaveLength(1);
  });

  test("a quota answer to an auto-extend is sent once and ends work() after the job", async () => {
    let clock = T0;
    const h = harness(
      (req) => {
        if (isView(req)) return VIEW_OK();
        if (isPage(req, "urgent")) return page([row(ID(1), {})]);
        if (req.method === "POST") {
          return h.posts().length === 1 ? ack(2) : json(429, { error: "quota_exceeded" });
        }
        return IDLE_CHANGES();
      },
      { lease: 200, clock: () => new Date(clock) }
    );
    const jobs: Job[] = [];
    const error = await caught(
      (async () => {
        for await (const job of h.queue().work({ worker: "worker-1" })) {
          jobs.push(job);
          clock += 100;
          await Bun.sleep(250);
          clock += 1_000;
          await Bun.sleep(50);
        }
      })()
    );
    expect(error).toBeInstanceOf(QuotaExceeded);
    expect(jobs).toHaveLength(1);
    expect(h.posts()).toHaveLength(2);
    expect(h.sent.filter((r) => isPage(r, "urgent"))).toHaveLength(1);
  });

  test("an explicit extend inside lease / 2 is a no-op", async () => {
    const { h, job } = await claimedJob(() => ack(3));
    await job.extend();
    expect(h.posts()).toHaveLength(1);
  });
});

describe("view definition sinks", () => {
  test("work() never calls migrateView, even on a mismatched view", async () => {
    let migrated = 0;
    const original = Queue.prototype.migrateView;
    Queue.prototype.migrateView = async function (this: Queue, ...args) {
      migrated += 1;
      return original.apply(this, args);
    };
    try {
      const h = harness(() =>
        json(200, {
          view: "queue_triage",
          definition: { source: { prefixes: ["queue.triage.item."] }, key: "{entity_id}", ops: [] },
          generation: 2,
          revision: 1,
          checkpoint: null,
          ready: true,
        })
      );
      const error = await caught(drain(h.queue(), new AbortController()));
      expect(error).toBeInstanceOf(QueueDefinitionMismatch);
      expect(migrated).toBe(0);
      expect(h.sent.map((r) => r.method)).toEqual(["GET"]);
    } finally {
      Queue.prototype.migrateView = original;
    }
  });

  test("the view check runs once per queue name on a client", async () => {
    let id = 0;
    const h = harness((req) => (isView(req) ? VIEW_OK() : ack(1)), {
      newId: () => ID(id++),
    });
    await h.queue().enqueue({ lane: "urgent" });
    await h.queue().enqueue({ lane: "urgent" });
    expect(h.sent.filter(isView)).toHaveLength(1);
  });
});

describe("sweep and dismiss recovery limits", () => {
  const aged = row(ID(7), { expires_at: "2026-12-05T09:00:00.000Z", seq: 3, status: "released" }, "default");

  function sweepHarness(newest: Array<Record<string, unknown>>, retry: () => Response = ack) {
    let posts = 0;
    return harness((req) => {
      if (isPage(req, "urgent")) return page([]);
      if (isPage(req, "default")) return page([aged]);
      if (isQuery(req)) return events(newest);
      posts += 1;
      return posts === 1 ? CONFLICT() : retry();
    });
  }

  const event = (type: string, version: number, payload: Record<string, unknown> = {}) => ({
    event_type: `queue.triage.item.${type}`,
    entity_id: `queue:triage:item:${ID(7)}`,
    payload: { lane: "default", rank: "500000000", ...payload },
    version,
  });

  test("a terminal newest event gets no retry", async () => {
    const h = sweepHarness([event("completed", 4, { seq: 4 })]);
    expect(await h.queue().sweep()).toEqual({ expired: 0 });
    expect(h.posts()).toHaveLength(1);
  });

  test("a foreign newest event gets no retry", async () => {
    const h = sweepHarness([{ ...event("released", 4), event_type: "other.thing" }]);
    expect(await h.queue().sweep()).toEqual({ expired: 0 });
    expect(h.posts()).toHaveLength(1);
  });

  test("a newest event an SDK wrote (with seq) gets no retry", async () => {
    const h = sweepHarness([event("released", 4, { seq: 4 })]);
    expect(await h.queue().sweep()).toEqual({ expired: 0 });
    expect(h.posts()).toHaveLength(1);
  });

  test("a second 409 makes no third request", async () => {
    const h = sweepHarness([event("released", 4)], CONFLICT);
    expect(await h.queue().sweep()).toEqual({ expired: 0 });
    expect(h.posts()).toHaveLength(2);
    expect(h.sent.filter(isQuery)).toHaveLength(1);
    expect(h.sent.filter(isQuery)[0]?.headers["x-consistency"]).toBe("strong");
    expect(h.posts()[1]?.body?.expected_version).toBe(4);
  });

  test("the newest of three is picked by version, not order", async () => {
    const h = sweepHarness([event("claimed", 3, { seq: 3 }), event("released", 4)]);
    expect(await h.queue().sweep()).toEqual({ expired: 1 });
    expect(h.posts()[1]?.body?.expected_version).toBe(4);
  });

  test("rows not yet aged, or held under a live lease, are not expired", async () => {
    const h = harness((req) => {
      if (isPage(req, "urgent"))
        return page([
          row(ID(1), {}),
          row(ID(2), {
            expires_at: "2026-12-05T09:00:00.000Z",
            status: "claimed",
            worker: "w",
            lease_until: "2026-12-05T10:01:00.000Z",
          }),
        ]);
      return page([]);
    });
    expect(await h.queue().sweep()).toEqual({ expired: 0 });
    expect(h.posts()).toHaveLength(0);
  });

  async function listedRow(h: ReturnType<typeof harness>) {
    const listed = (await h.queue().list({ lane: "urgent" })) as QueuePage;
    const first = listed.rows[0];
    if (!first) throw new Error("no row");
    return first;
  }

  test("dismiss raises ItemNotOpen after a second 409", async () => {
    let posts = 0;
    const h = harness((req) => {
      if (isPage(req, "urgent")) return page([row(ID(1), {})]);
      if (isQuery(req)) return events([event("claimed", 4, { seq: 4 })]);
      posts += 1;
      return CONFLICT();
    });
    const error = await caught(h.queue().dismiss(await listedRow(h)));
    expect(error).toBeInstanceOf(ItemNotOpen);
    expect(posts).toBe(2);
  });

  test("dismiss of a closed item raises ItemNotOpen without a retry", async () => {
    const h = harness((req) => {
      if (isPage(req, "urgent")) return page([row(ID(1), {})]);
      if (isQuery(req)) return events([event("completed", 2, { seq: 2 })]);
      return CONFLICT();
    });
    expect(await caught(h.queue().dismiss(await listedRow(h)))).toBeInstanceOf(ItemNotOpen);
    expect(h.posts()).toHaveLength(1);
  });

  test("dismiss of an id alone is refused before sending", async () => {
    const h = harness(() => ack(1));
    const error = await caught(h.queue().dismiss({ id: ID(1) } as never));
    expect((error as InvalidQueueInput).field).toBe("item");
    expect(h.sent).toHaveLength(0);
  });
});

describe("job.data()", () => {
  test("a second call, concurrent or later, sends nothing", async () => {
    const { h, job } = await claimedJob(() =>
      events([{ ...{ event_type: "queue.triage.item.enqueued", entity_id: "x", version: 1 }, payload: { data: { a: 1 } } }])
    );
    const [first, second] = await Promise.all([job.data(), job.data()]);
    expect(await job.data()).toEqual({ a: 1 });
    expect(first).toEqual({ a: 1 });
    expect(second).toEqual({ a: 1 });
    expect(h.sent.filter(isQuery)).toHaveLength(1);
    expect(h.sent.filter(isQuery)[0]?.headers["x-consistency"]).toBeUndefined();
  });
});

describe("Semantic ISA matrix, SDK sinks", () => {
  test("APPEND(claimed) ambiguous: another worker's claim is a 409, with no second append", async () => {
    const controller = new AbortController();
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent")) return page([row(ID(1), {})]);
      if (isPage(req, "default")) {
        controller.abort();
        return page([]);
      }
      if (isQuery(req)) {
        return events([
          {
            event_type: "queue.triage.item.claimed",
            entity_id: `queue:triage:item:${ID(1)}`,
            payload: { seq: 2, worker: "worker-2", lease_until: "2026-12-05T10:05:00.000Z" },
            version: 2,
          },
        ]);
      }
      return json(504, null);
    });
    expect(await drain(h.queue(), controller)).toHaveLength(0);
    expect(h.posts()).toHaveLength(1);
    expect(h.sent.filter(isQuery)[0]?.headers["x-consistency"]).toBe("strong");
  });

  test("APPEND(dead_lettered) from a row: live lease or attempts below max claims instead", async () => {
    const controller = new AbortController();
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent")) {
        return page([
          row(ID(1), {
            status: "claimed",
            attempts: 5,
            worker: "w",
            lease_until: "2026-12-05T10:03:00.000Z",
          }),
          row(ID(2), {
            status: "claimed",
            attempts: 4,
            seq: 8,
            worker: "w",
            lease_until: "2026-12-05T09:50:00.000Z",
          }),
        ]);
      }
      return ack(9);
    });
    const jobs = await drain(h.queue(), controller);
    expect(jobs.map((j) => [j.id, j.attempt])).toEqual([[ID(2), 5]]);
    expect(h.posts().map((r) => r.body?.event_type)).toEqual(["queue.triage.item.claimed"]);
  });

  test("HOLD(changes_wait): a second work() loop shares the one held request", async () => {
    const controller = new AbortController();
    let release: (() => void) | undefined;
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent") || isPage(req, "default")) return page([]);
      if (isChanges(req)) {
        return new Promise<Response>((resolve) => {
          release = () => {
            controller.abort();
            resolve(IDLE_CHANGES());
          };
        });
      }
      return json(500, null);
    });
    const q1 = h.queue();
    const q2 = h.queue();
    const a = drain(q1, controller);
    const b = drain(q2, controller);
    for (let i = 0; i < 100 && h.sent.filter((r) => isPage(r, "default")).length < 2; i++) {
      await Bun.sleep(2);
    }
    await Bun.sleep(10);
    expect(h.sent.filter(isChanges)).toHaveLength(1);
    expect(h.sent.filter(isView)).toHaveLength(1);
    release?.();
    await Promise.all([a, b]);
    expect(h.sent.filter(isChanges)).toHaveLength(1);
  });

  test("HOLD(changes_wait): quota on a page read ends work()", async () => {
    const h = harness((req) =>
      isView(req) ? VIEW_OK() : json(429, { error: "quota_exceeded" })
    );
    const error = await caught(drain(h.queue(), new AbortController()));
    expect(error).toBeInstanceOf(QuotaExceeded);
    expect(h.sent).toHaveLength(2);
  });

  test("APPEND(enqueued): a lane outside lanes and a bad id send nothing", async () => {
    const h = harness(() => ack(1));
    const lane = await caught(h.queue().enqueue({ lane: "later" }));
    expect((lane as InvalidQueueInput).field).toBe("lane");
    const id = await caught(h.queue({ newId: () => "not-a-ulid" }).enqueue({ lane: "urgent" }));
    expect((id as InvalidQueueInput).field).toBe("id");
    const rank = await caught(h.queue().enqueue({ lane: "urgent", rank: 1_000_000_000 }));
    expect((rank as InvalidQueueInput).field).toBe("rank");
    expect(h.sent).toHaveLength(0);
  });

  test("APPEND(claimed): live lease, future not_before and a row missing seq send nothing", async () => {
    const controller = new AbortController();
    const live = row(ID(1), {
      status: "claimed",
      worker: "w",
      lease_until: "2026-12-05T10:00:03.000Z",
    });
    const backingOff = row(ID(2), {
      status: "retry_scheduled",
      not_before: "2026-12-05T10:00:30.000Z",
    });
    const noSeq = row(ID(3), {});
    delete (noSeq.state as Record<string, unknown>).seq;
    const stringSeq = row(ID(4), { seq: "1" });
    const h = harness((req) => {
      if (isView(req)) return VIEW_OK();
      if (isPage(req, "urgent")) return page([live, backingOff, noSeq, stringSeq], 9);
      if (isPage(req, "default")) return page([], 9);
      controller.abort();
      return IDLE_CHANGES();
    });
    const q = h.queue();
    expect(await drain(q, controller)).toHaveLength(0);
    expect(h.posts()).toHaveLength(0);
    expect(q.droppedRows).toBe(2);
    const changes = h.sent.filter(isChanges)[0];
    expect(changes?.url.searchParams.get("after")).toBe("9");
    expect(changes?.url.searchParams.get("wait")).toBe("8");
  });

  test("APPEND(claimed) extend and APPEND(released): a job not held sends nothing", async () => {
    const { h, job } = await claimedJob(() => CONFLICT());
    expect(await caught(job.release())).toBeInstanceOf(LeaseLost);
    expect(h.posts()).toHaveLength(2);
    h.advance(200_000);
    expect(await caught(job.extend())).toBeInstanceOf(LeaseLost);
    expect(await caught(job.release())).toBeInstanceOf(LeaseLost);
    expect(await caught(job.complete())).toBeInstanceOf(LeaseLost);
    expect(h.posts()).toHaveLength(2);
    expect(job.held).toBe(false);
  });

  test("APPEND(terminal) from a job: payload over 4,096 bytes sends nothing", async () => {
    const { h, job } = await claimedJob(() => ack(3));
    const error = await caught(job.complete({ data: { blob: "x".repeat(5000) } }));
    expect((error as Error).name).toBe("PayloadTooLarge");
    expect(h.posts()).toHaveLength(1);
    expect(job.held).toBe(true);
  });

  test("outside the set: no method appends another event type or deletes the view", () => {
    const own = (proto: object) =>
      Object.getOwnPropertyNames(proto)
        .filter((n) => n !== "constructor")
        .filter((n) => {
          const d = Object.getOwnPropertyDescriptor(proto, n);
          return typeof d?.value === "function";
        })
        .sort();
    expect(own(Queue.prototype).filter((n) => !PRIVATE_QUEUE.has(n))).toEqual([
      "dismiss",
      "enqueue",
      "ensureView",
      "list",
      "migrateView",
      "sweep",
      "work",
    ]);
    expect(own(Job.prototype).filter((n) => !PRIVATE_JOB.has(n))).toEqual([
      "autoExtend",
      "complete",
      "data",
      "extend",
      "fail",
      "progress",
      "release",
    ]);
  });
});

const PRIVATE_QUEUE = new Set([
  "checkLane",
  "isOpenState",
  "leaseLive",
  "checkView",
  "viewInfo",
  "putDefinition",
  "backoff",
  "scan",
  "claimable",
  "dueAt",
  "claim",
  "deadLetter",
  "expire",
  "sweepMayRetry",
  "waitForChange",
]);

const PRIVATE_JOB = new Set([
  "readData",
  "settle",
  "extendNow",
  "requireHeld",
  "exclusive",
  "progressBody",
  "sendProgress",
  "flushLater",
  "waitWindow",
  "stopFlush",
]);

describe("ids and Retry-After", () => {
  test("default ids are monotonic ULIDs within one millisecond", () => {
    const next = monotonicUlid(() => new Date(T0));
    const ids = Array.from({ length: 50 }, next);
    expect(ids.every((id) => /^[0-9A-HJKMNP-TV-Z]{26}$/.test(id))).toBe(true);
    expect([...ids].sort()).toEqual(ids);
    expect(new Set(ids).size).toBe(50);
    expect(ids[0]?.slice(0, 10)).toBe(monotonicUlid(() => new Date(T0))().slice(0, 10));
  });

  test("Retry-After: integer seconds or an HTTP date against the clock seam, capped at 60 s", () => {
    expect(queueRetryAfter("2", T0)).toBe(2000);
    expect(queueRetryAfter("600", T0)).toBe(60_000);
    expect(queueRetryAfter("1.5", T0)).toBeUndefined();
    expect(queueRetryAfter(new Date(T0 + 7000).toUTCString(), T0)).toBe(7000);
    expect(queueRetryAfter("soon", T0)).toBeUndefined();
    expect(queueRetryAfter(null, T0)).toBeUndefined();
  });

  test("queue options and names are validated before anything is sent", () => {
    const h = harness(() => ack(1));
    expect(() => h.client.queue("a".repeat(43))).toThrow(InvalidQueueInput);
    expect(() => h.client.queue("ok", { lanes: ["a:b"] })).toThrow(InvalidQueueInput);
    expect(() => h.client.queue("ok", { lease: 0 })).toThrow(InvalidQueueInput);
    expect(h.client.queue("a".repeat(42)).view).toBe(`queue_${"a".repeat(42)}`);
    expect(h.sent).toHaveLength(0);
  });
});
