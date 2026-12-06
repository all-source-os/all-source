/**
 * Runners for the `queue_*` contract fixtures: exchanges served in order, the
 * five queue seams set from the fixture, the call cancelled after the last
 * exchange, and any request past it failing the test.
 */

import { expect } from "bun:test";
import {
  AllSourceClient,
  InvalidQueueInput,
  type Job,
  LeaseLost,
  NotModified,
  PayloadTooLarge,
  type Queue,
  QueueDefinitionMismatch,
  type QueueOptions,
  type QueuePage,
  QuotaExceeded,
  ViewNotDefined,
  ViewsDisabled,
} from "../src";

export interface FixtureRequest {
  method: string;
  path: string;
  query: Record<string, string>;
  headers: Record<string, string>;
  body: unknown;
  body_bytes?: string;
}

export interface FixtureResponse {
  status: number;
  headers: Record<string, string>;
  body: unknown;
}

export interface Exchange {
  now?: string;
  request: FixtureRequest | null;
  response: FixtureResponse | null;
}

export interface QueueFixture {
  name: string;
  description: string;
  now?: string;
  ids?: string[];
  request?: FixtureRequest | null;
  response?: FixtureResponse | null;
  exchanges?: Exchange[];
}

interface Call {
  url: string;
  init: RequestInit;
}

const BASE_URL = "https://api.example.com";
export const LANES = ["urgent", "default"];

function decodePath(path: string): string {
  return path.split("/").map(decodeURIComponent).join("/");
}

function exchangesOf(fx: QueueFixture): Exchange[] {
  if (fx.exchanges) {
    expect(fx.request).toBeUndefined();
    return fx.exchanges;
  }
  if (fx.request === null) return [];
  return [{ request: fx.request ?? null, response: fx.response ?? null }];
}

/** Checks one sent request against a fixture request with the contract's five rules. */
export function expectSent(call: Call | undefined, want: FixtureRequest, label: string): void {
  expect(call, `${label}: request was not sent`).toBeDefined();
  if (!call) return;
  const url = new URL(call.url);
  expect(call.init.method, label).toBe(want.method);
  expect(decodePath(url.pathname), label).toBe(decodePath(want.path));
  const sent: Record<string, string> = {};
  for (const [key, value] of url.searchParams) sent[key] = value;
  expect(sent, label).toEqual(want.query);
  const headers = Object.fromEntries(
    Object.entries((call.init.headers ?? {}) as Record<string, string>).map(([k, v]) => [
      k.toLowerCase(),
      v,
    ])
  );
  for (const [name, value] of Object.entries(want.headers)) {
    expect(headers[name.toLowerCase()], `${label}: header ${name}`).toBe(value);
  }
  if (want.body === null) {
    expect(call.init.body, label).toBeUndefined();
    return;
  }
  expect(typeof call.init.body, label).toBe("string");
  expect(JSON.parse(call.init.body as string), label).toEqual(want.body);
  if (want.body_bytes !== undefined) {
    const sentBytes = new TextEncoder().encode(call.init.body as string);
    const wantBytes = new TextEncoder().encode(want.body_bytes);
    expect(Buffer.from(sentBytes).equals(Buffer.from(wantBytes)), `${label}: body_bytes`).toBe(
      true
    );
  }
}

/** A client whose fetch serves `fx`'s exchanges in order, and a queue with the fixture seams. */
export function queueHarness(fx: QueueFixture, options: QueueOptions = {}) {
  const exchanges = exchangesOf(fx);
  const calls: Call[] = [];
  const controller = new AbortController();
  const sleeps: number[] = [];
  const ids = [...(fx.ids ?? [])];
  let clock = Date.parse(fx.now ?? "2026-12-05T10:00:00.000Z");

  const fetch = ((input: string | URL | Request, init?: RequestInit) => {
    const index = calls.length;
    calls.push({ url: String(input), init: init ?? {} });
    const exchange = exchanges[index];
    if (!exchange || controller.signal.aborted) {
      return Promise.reject(new Error(`unexpected request ${index}: ${String(input)}`));
    }
    if (exchange.now) clock = Date.parse(exchange.now);
    if (index === exchanges.length - 1) controller.abort();
    const { response } = exchange;
    if (response === null) return Promise.reject(new TypeError("connection refused"));
    return Promise.resolve(
      new Response(response.body === null ? null : JSON.stringify(response.body), {
        status: response.status,
        headers: response.headers,
      })
    );
  }) as typeof globalThis.fetch;

  const client = new AllSourceClient({ baseUrl: BASE_URL, apiKey: "test-key", fetch });
  const seams: QueueOptions = {
    lanes: LANES,
    clock: () => new Date(clock),
    sleep: async (ms) => {
      sleeps.push(ms);
      clock += ms;
    },
    newId: () => {
      const id = ids.shift();
      if (!id) throw new Error(`${fx.name}: ids exhausted`);
      return id;
    },
    startOffset: () => 0,
    random: () => 0,
  };
  const queue = (name = "triage", extra: QueueOptions = {}) =>
    client.queue(name, { ...seams, ...options, ...extra });

  return {
    client,
    calls,
    sleeps,
    signal: controller.signal,
    exchanges,
    queue,
    /** Moves the clock to exchange `i`'s `now`, for a request the driver's next call sends. */
    clockTo(i: number) {
      const at = exchanges[i]?.now;
      if (!at) throw new Error(`${fx.name}: exchange ${i} has no now`);
      clock = Date.parse(at);
    },
    setClock(iso: string) {
      clock = Date.parse(iso);
    },
    now: () => new Date(clock).toISOString(),
    /** Every exchange was requested, in order, and nothing more. */
    verify() {
      exchanges.forEach((exchange, i) => {
        if (exchange.request) expectSent(calls[i], exchange.request, `${fx.name}[${i}]`);
      });
      expect(calls.length, `${fx.name}: requests sent`).toBe(exchanges.length);
    },
    async waitForCalls(n: number) {
      for (let i = 0; i < 200 && calls.length < n; i++) {
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
    },
  };
}

async function caught(promise: Promise<unknown>): Promise<unknown> {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  throw new Error("expected the call to reject");
}

/** The first job `work()` yields, or `undefined` when the loop ends without one. */
async function firstJob(q: Queue, signal: AbortSignal): Promise<Job | undefined> {
  for await (const job of q.work({ worker: "worker-1", signal })) return job;
  return undefined;
}

async function noJob(q: Queue, signal: AbortSignal): Promise<void> {
  const job = await firstJob(q, signal);
  expect(job).toBeUndefined();
}

const ENQUEUE = {
  lane: "urgent",
  rank: 42,
  ref: "doc:4711",
  data: { subject: "Refund request" },
};

type QueueRunner = (fx: QueueFixture) => Promise<void>;

async function enqueueReturns(fx: QueueFixture) {
  const h = queueHarness(fx);
  const result = await h.queue().enqueue(ENQUEUE);
  h.verify();
  expect(result).toEqual({ id: "01M92TAW80BGX9W5YJTGRPB3J3", version: 1 });
  return h;
}

async function enqueueRaises(fx: QueueFixture, options: QueueOptions = {}) {
  const h = queueHarness(fx, options);
  const error = await caught(h.queue().enqueue(ENQUEUE));
  h.verify();
  return error;
}

async function claimed(fx: QueueFixture) {
  const h = queueHarness(fx);
  const job = await firstJob(h.queue(), h.signal);
  expect(job).toBeDefined();
  return { h, job: job as Job };
}

async function waits(fx: QueueFixture) {
  const h = queueHarness(fx);
  await noJob(h.queue(), h.signal);
  h.verify();
  return h;
}

export const queueRunners: Record<string, QueueRunner> = {
  async queue_view_define(fx) {
    await enqueueReturns(fx);
  },

  async queue_views_disabled(fx) {
    expect(await enqueueRaises(fx)).toBeInstanceOf(ViewsDisabled);
  },

  async queue_view_get_existing(fx) {
    await enqueueReturns(fx);
  },

  async queue_view_mismatch(fx) {
    const error = await enqueueRaises(fx);
    expect(error).toBeInstanceOf(QueueDefinitionMismatch);
    expect((error as QueueDefinitionMismatch).storedGeneration).toBe(2);
  },

  async queue_view_missing_no_define(fx) {
    expect(await enqueueRaises(fx, { defineView: false })).toBeInstanceOf(ViewNotDefined);
  },

  async queue_view_migrate(fx) {
    const h = queueHarness(fx);
    const info = await h.queue().migrateView({ expectedGeneration: 3 });
    h.verify();
    expect(info.generation).toBe(4);
  },

  async queue_view_migrate_moved(fx) {
    const h = queueHarness(fx);
    const error = await caught(h.queue().migrateView({ expectedGeneration: 3 }));
    h.verify();
    expect(error).toBeInstanceOf(QueueDefinitionMismatch);
    expect((error as QueueDefinitionMismatch).storedGeneration).toBe(4);
  },

  async queue_name_invalid(fx) {
    const h = queueHarness(fx);
    let error: unknown;
    try {
      h.queue("Triage-1");
    } catch (thrown) {
      error = thrown;
    }
    expect(error).toBeInstanceOf(InvalidQueueInput);
    expect((error as InvalidQueueInput).field).toBe("name");
    expect(h.calls).toHaveLength(0);
  },

  async queue_enqueue(fx) {
    await enqueueReturns(fx);
  },

  async queue_enqueue_too_large(fx) {
    const h = queueHarness(fx);
    const error = await caught(
      h.queue().enqueue({ lane: "urgent", data: { blob: "x".repeat(3994) } })
    );
    expect(h.calls).toHaveLength(0);
    expect(error).toBeInstanceOf(PayloadTooLarge);
    expect((error as PayloadTooLarge).bytes).toBe(4097);
    expect((error as PayloadTooLarge).limit).toBe(4096);
    expect((error as Error).message).toContain("ref");
  },

  async queue_payload_boundary(fx) {
    const h = queueHarness(fx);
    const note = `<b>R&D</b> café ünïcødé 🚀 ${"x".repeat(3959)}`;
    const result = await h.queue().enqueue({ lane: "urgent", data: { note } });
    h.verify();
    expect(result).toEqual({ id: "01M92TAW80BGX9W5YJYDPC626Z", version: 1 });
  },

  async queue_enqueue_archive_503(fx) {
    const h = await enqueueReturns(fx);
    expect(h.sleeps).toEqual([1000]);
  },

  async queue_enqueue_quota_exceeded(fx) {
    const error = await enqueueRaises(fx);
    expect(error).toBeInstanceOf(QuotaExceeded);
    expect((error as QuotaExceeded).status).toBe(429);
  },

  async queue_enqueue_payment_required(fx) {
    const error = await enqueueRaises(fx);
    expect(error).toBeInstanceOf(QuotaExceeded);
    expect((error as QuotaExceeded).status).toBe(402);
  },

  async queue_enqueue_ambiguous_absent(fx) {
    await enqueueReturns(fx);
  },

  async queue_enqueue_ambiguous_claimed(fx) {
    await enqueueReturns(fx);
  },

  async queue_list_lane(fx) {
    const h = queueHarness(fx);
    const page = (await h.queue().list({ lane: "urgent" })) as QueuePage;
    h.verify();
    expect(page).not.toBeInstanceOf(NotModified);
    expect(page.next).toBeNull();
    expect(page.revision).toBe(6);
    expect(page.etag).toBe('"sha256:5d1f3a7c9e2b4d6f8a0c1e3b5d7f9a2c"');
    expect(page.rows.map((r) => [r.id, r.lane, r.rank, r.status, r.seq, r.attempts])).toEqual([
      ["01M92T1Q90BGX9W5YK2AM210VV", "urgent", 500000000, "enqueued", 1, 0],
      ["01M92T4RY0BGX9W5YK67HQVZGQ", "urgent", 500000000, "claimed", 2, 1],
    ]);
    expect(page.rows[0]?.ref).toBe("doc:4711");
    expect(page.rows[0]?.expires_at).toBe("2026-12-19T09:55:00.000Z");
    expect(page.rows[0]?.worker).toBeUndefined();
    expect(page.rows[1]?.worker).toBe("worker-0");
    expect(page.rows[1]?.lease_until).toBe("2026-12-05T10:04:00.000Z");
    for (const row of page.rows) expect("data" in row).toBe(false);
  },

  async queue_list_not_modified(fx) {
    const h = queueHarness(fx);
    const tag = fx.request?.headers["If-None-Match"];
    const page = await h.queue().list({ lane: "urgent", ifNoneMatch: tag });
    h.verify();
    expect(page).toBeInstanceOf(NotModified);
  },

  async queue_job_data(fx) {
    const { h, job } = await claimed(fx);
    expect(await job.data()).toEqual({ subject: "Refund request" });
    expect(await job.data()).toEqual({ subject: "Refund request" });
    h.verify();
  },

  async queue_claim(fx) {
    const { h, job } = await claimed(fx);
    h.verify();
    expect(job.id).toBe("01M92T7720BGX9W5YKA4FDPY5K");
    expect(job.version).toBe(2);
    expect(job.attempt).toBe(1);
    expect(job.leaseUntil).toBe("2026-12-05T10:05:00.000Z");
  },

  async queue_claim_conflict(fx) {
    const { h, job } = await claimed(fx);
    h.verify();
    expect(job.id).toBe("01M92T7720BGX9W5YKHYASCVFB");
    expect(job.version).toBe(2);
  },

  async queue_claim_ambiguous(fx) {
    const { h, job } = await claimed(fx);
    h.verify();
    expect(job.version).toBe(2);
  },

  async queue_claim_expired_lease(fx) {
    const { h, job } = await claimed(fx);
    h.verify();
    expect(job.attempt).toBe(2);
    expect(job.version).toBe(3);
  },

  async queue_claim_exhausted(fx) {
    await waits(fx);
  },

  async queue_work_page_2(fx) {
    const { h, job } = await claimed(fx);
    h.verify();
    expect(job.id).toBe("01M92T84BGBGX9W5YKXN3TXQDZ");
  },

  async queue_complete(fx) {
    const { h, job } = await claimed(fx);
    await job.complete({ ref: "reply:9f2c" });
    h.verify();
    expect(job.held).toBe(false);
    expect(job.version).toBe(3);
  },

  async queue_complete_lease_lost(fx) {
    const { h, job } = await claimed(fx);
    const error = await caught(job.complete({ ref: "reply:9f2c" }));
    h.verify();
    expect(error).toBeInstanceOf(LeaseLost);
    expect((error as LeaseLost).id).toBe("01M92T7720BGX9W5YKA4FDPY5K");
  },

  async queue_complete_500(fx) {
    const { h, job } = await claimed(fx);
    await job.complete({ ref: "reply:9f2c" });
    h.verify();
    expect(job.version).toBe(3);
  },

  async queue_complete_archive_503(fx) {
    const { h, job } = await claimed(fx);
    await job.complete({ ref: "reply:9f2c" });
    h.verify();
    expect(h.sleeps).toEqual([30_000]);
  },

  async queue_fail_retry(fx) {
    const { h, job } = await claimed(fx);
    await job.fail({ reason: "upstream timeout" });
    h.verify();
  },

  async queue_fail_dead_letter(fx) {
    const { h, job } = await claimed(fx);
    expect(job.attempt).toBe(5);
    await job.fail({ reason: "upstream timeout" });
    h.verify();
  },

  async queue_release(fx) {
    const { h, job } = await claimed(fx);
    await job.release();
    h.verify();
  },

  async queue_extend(fx) {
    const { h, job } = await claimed(fx);
    h.clockTo(3);
    await job.extend();
    h.verify();
    expect(job.version).toBe(3);
    expect(job.leaseUntil).toBe("2026-12-05T10:07:31.000Z");
  },

  async queue_dismiss(fx) {
    const h = queueHarness(fx);
    const q = h.queue();
    const page = (await q.list({ lane: "urgent" })) as QueuePage;
    const row = page.rows[0];
    expect(row).toBeDefined();
    if (row) await q.dismiss(row, { reason: "duplicate" });
    h.verify();
  },

  async queue_sweep_expire(fx) {
    const h = queueHarness(fx);
    expect(await h.queue().sweep()).toEqual({ expired: 1 });
    h.verify();
  },

  async queue_sweep_recover(fx) {
    const h = queueHarness(fx);
    expect(await h.queue().sweep()).toEqual({ expired: 1 });
    h.verify();
  },

  async queue_sweep_live_claim(fx) {
    const h = queueHarness(fx);
    expect(await h.queue().sweep()).toEqual({ expired: 0 });
    h.verify();
  },

  async queue_wait_idle(fx) {
    await waits(fx);
  },

  async queue_wait_changed(fx) {
    await waits(fx);
  },

  async queue_wait_unavailable(fx) {
    const h = await waits(fx);
    expect(h.sleeps).toEqual([2000]);
  },

  async queue_wait_due(fx) {
    await waits(fx);
  },

  async queue_wait_due_past(fx) {
    await waits(fx);
  },

  async queue_wait_payment_required(fx) {
    const h = queueHarness(fx);
    const error = await caught(noJob(h.queue(), h.signal));
    h.verify();
    expect(error).toBeInstanceOf(QuotaExceeded);
    expect((error as QuotaExceeded).status).toBe(402);
  },

  async queue_wait_reset(fx) {
    await waits(fx);
  },

  async queue_progress(fx) {
    const { h, job } = await claimed(fx);
    await job.progress({ pct: 40 });
    h.verify();
  },

  async queue_progress_coalesced(fx) {
    const { h, job } = await claimed(fx);
    await job.progress({ pct: 40 });
    h.setClock("2026-12-05T10:00:30.000Z");
    await job.progress({ pct: 70 });
    expect(h.calls).toHaveLength(4);
    await h.waitForCalls(5);
    h.verify();
    expect(h.sleeps).toEqual([30_000]);
  },
};
