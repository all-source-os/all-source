import { afterEach, describe, expect, test } from "bun:test";
import { AllSourceError, CoreClient, isCoreRestarting, QueryClient } from "../src";
import { json, MockCore } from "./mock-core";

const QUERY = "/api/v1/events/query";
const INGEST = "/api/v1/events";
const EMPTY = { events: [], count: 0 };
const ACK = { event_id: "e-1", timestamp: "2026-11-04T00:00:00Z" };
const INPUT = { event_type: "sdk.test.created", entity_id: "entity-1", payload: {} };

let core: MockCore | undefined;
afterEach(() => core?.stop());

function config(uri: string, unavailableWindow: number, maxRetries = 3) {
  return {
    baseUrl: uri,
    apiKey: "test-key",
    retry: { baseDelay: 1, unavailableWindow, maxRetries },
    circuitBreaker: { threshold: 2 },
  };
}

/** A 503 that also sends `Retry-After: 1`, which the ride-through does not wait for. */
const unavailable = (body: unknown) => json(body, 503, { "Retry-After": "1" });

function refuseThenAnswer(method: string, path: string, refusals: number, body: unknown, answer: unknown) {
  return new MockCore().on(method, path, unavailable(body), refusals).on(method, path, json(answer));
}

describe("restart ride-through", () => {
  test("a read waits out Core not_ready more times than maxRetries", async () => {
    core = refuseThenAnswer("GET", QUERY, 5, { error: "not_ready" }, EMPTY);
    const qs = new QueryClient(config(core.uri, 10_000));
    await qs.queryEvents();
    expect(core.hits()).toBe(6);
    expect(qs.circuitState()).toBe("closed");
  }, 10_000);

  test("a write is resent when the gateway says Core is unavailable", async () => {
    core = refuseThenAnswer(
      "POST",
      INGEST,
      4,
      { error: "core_unavailable", message: "The event store is restarting; retry shortly." },
      ACK
    );
    const c = new CoreClient(config(core.uri, 10_000));
    expect((await c.ingestEvent(INPUT)).id).toBe("e-1");
    expect(core.hits()).toBe(5);
    expect(c.circuitState()).toBe("closed");
  });

  test("the Query Service refusal shape is recognised", async () => {
    core = refuseThenAnswer("GET", QUERY, 4, { error: { code: "core_unavailable" } }, EMPTY);
    await new QueryClient(config(core.uri, 10_000)).queryEvents();
    expect(core.hits()).toBe(5);
  });

  test("a read waits out an unreachable egress ledger", async () => {
    core = refuseThenAnswer(
      "GET",
      QUERY,
      4,
      { error: "egress_budget_unavailable", reason: "ledger_unavailable" },
      EMPTY
    );
    await new QueryClient(config(core.uri, 10_000)).queryEvents();
    expect(core.hits()).toBe(5);
  });

  test("a restart longer than the window fails once it is spent", async () => {
    core = new MockCore().on("GET", QUERY, unavailable({ error: "not_ready" }));
    const qs = new QueryClient(config(core.uri, 900, 0));
    const started = Date.now();
    const error = await qs.queryEvents().catch((e) => e);
    const elapsed = Date.now() - started;
    expect(isCoreRestarting(error)).toBe(true);
    expect(elapsed).toBeGreaterThanOrEqual(700);
    expect(elapsed).toBeLessThan(1500);
    expect(qs.circuitState()).toBe("closed");
  });

  test("a zero window keeps the ordinary retries", async () => {
    core = new MockCore().on("GET", QUERY, json({ error: "not_ready" }, 503));
    await new QueryClient(config(core.uri, 0)).queryEvents().catch(() => undefined);
    expect(core.hits()).toBe(4);
  });

  test("a write is not held through an egress ledger outage", async () => {
    core = new MockCore().on(
      "POST",
      INGEST,
      unavailable({ error: "egress_budget_unavailable", reason: "ledger_unavailable" })
    );
    const error = await new CoreClient(config(core.uri, 10_000, 0)).ingestEvent(INPUT).catch((e) => e);
    expect(error).toBeInstanceOf(AllSourceError);
    expect(error.isEgressLedgerUnavailable()).toBe(true);
    expect(core.hits()).toBe(1);
  });

  test("other server errors keep the retry budget", async () => {
    core = new MockCore().on("GET", QUERY, json({ error: "overloaded" }, 503));
    const error = await new QueryClient(config(core.uri, 10_000)).queryEvents().catch((e) => e);
    expect(isCoreRestarting(error)).toBe(false);
    expect(core.hits()).toBe(4);
  });

  test("a refused connection is resent until Core listens", async () => {
    const reserved = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response() });
    const port = reserved.port;
    reserved.stop(true);
    const c = new CoreClient(config(`http://127.0.0.1:${port}`, 10_000));
    const later = setTimeout(() => {
      core = new MockCore(port).on("POST", INGEST, json({ ...ACK, event_id: "e-2" }));
    }, 600);
    const started = Date.now();
    const created = await c.ingestEvent(INPUT);
    clearTimeout(later);
    expect(created.id).toBe("e-2");
    expect(Date.now() - started).toBeGreaterThanOrEqual(500);
    expect(c.circuitState()).toBe("closed");
  });

  test("a bad gateway is not a restart", () => {
    const error = new AllSourceError("bad gateway", 502, { error: "core_unavailable" });
    expect(error.isCoreRestarting()).toBe(false);
    expect(new AllSourceError("x", 503, { error: "not_ready" }).isCoreRestarting()).toBe(true);
  });
});
