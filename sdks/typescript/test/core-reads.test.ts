import { afterEach, describe, expect, test } from "bun:test";
import { gzipSync } from "node:zlib";
import {
  AllSourceClient,
  CoreClient,
  normalizeEventType,
  ProtocolError,
  QueryClient,
  ReadId,
} from "../src";
import { eventJson, json, MockCore } from "./mock-core";

const QUERY = "/api/v1/events/query";
let core: MockCore;

afterEach(() => core?.stop());

function client(retry: Record<string, number> = {}) {
  return new QueryClient({ baseUrl: core.uri, apiKey: "test-key", retry: { baseDelay: 1, ...retry } });
}

describe("normalizeEventType", () => {
  test.each([
    ["VerificationCreated", "verification.created"],
    ["UserCreated", "user.created"],
    ["TwoFactorCreated", "two.factor.created"],
    ["ApiKeyDeleted", "api.key.deleted"],
    ["userCreated", "user.created"],
    ["user_created", "user.created"],
    ["USER_CREATED", "user.created"],
    ["user-created", "user.created"],
    ["auth.user.created", "auth.user.created"],
    ["Auth.User.Created", "auth.user.created"],
    ["APIKeyCreated", "api.key.created"],
    ["HTTPRequestSent", "http.request.sent"],
    ["Created", "created"],
    ["created", "created"],
  ])("%s -> %s", (input, expected) => {
    expect(normalizeEventType(input)).toBe(expected);
  });

  test("ingestEvent and ingestBatch send normalized types without touching the input", async () => {
    core = new MockCore()
      .on("POST", "/api/v1/events", json({ event_id: "e-1", timestamp: "t" }))
      .on("POST", "/api/v1/events/batch", json({ data: [], count: 0 }));
    const input = { event_type: "OrderPlaced", entity_id: "o-1", payload: {} };
    await client().ingestEvent(input);
    await client().ingestBatch([input, { ...input, event_type: "order_shipped" }]);
    expect(input.event_type).toBe("OrderPlaced");
    expect((core.received[0]?.body as { event_type: string }).event_type).toBe("order.placed");
    const batch = core.received[1]?.body as { events: Array<{ event_type: string }> };
    expect(batch.events.map((e) => e.event_type)).toEqual(["order.placed", "order.shipped"]);
  });
});

describe("paginators", () => {
  test("event paginator walks every page with one read id", async () => {
    core = new MockCore()
      .on("GET", QUERY, (r) =>
        r.url.searchParams.get("offset") === "0" && r.url.searchParams.get("limit") === "2"
          ? json({ events: [eventJson("e1"), eventJson("e2")], count: 2, has_more: true })
          : undefined
      )
      .on("GET", QUERY, (r) =>
        r.url.searchParams.get("offset") === "2"
          ? json({ events: [eventJson("e3")], count: 1, has_more: false })
          : undefined
      );
    const all = await client().queryEventsPaged({ limit: 2 }).collectAll();
    expect(all.map((e) => e.id)).toEqual(["e1", "e2", "e3"]);
    const ids = core.received.map((r) => r.headers.get("x-allsource-read-id"));
    expect(ids).toHaveLength(2);
    expect(ids[0]).toMatch(/^[0-9a-f]{16}$/);
    expect(ids[1]).toBe(ids[0] as string);
  });

  test("two walks get two read ids", async () => {
    core = new MockCore().on("GET", QUERY, json({ events: [], count: 0 }));
    await client().queryEventsPaged().collectAll();
    await client().queryEventsPaged().collectAll();
    const [a, b] = core.received.map((r) => r.headers.get("x-allsource-read-id"));
    expect(a).not.toBe(b as string);
  });

  test("a short page ends the walk when has_more is absent", async () => {
    core = new MockCore().on("GET", QUERY, json({ events: [eventJson("e1")], count: 1 }));
    const pages = client().queryEventsPaged({ limit: 10 });
    expect((await pages.nextPage())?.length).toBe(1);
    expect(await pages.nextPage()).toBeNull();
    expect(pages.isExhausted).toBe(true);
    expect(core.hits()).toBe(1);
  });

  test("a server that ignores offset is refused instead of looped", async () => {
    core = new MockCore().on(
      "GET",
      QUERY,
      json({ events: [eventJson("e1"), eventJson("e2")], count: 2, has_more: true })
    );
    const pages = client().queryEventsPaged({ limit: 2 });
    await pages.nextPage();
    const error = await pages.nextPage().catch((e) => e);
    expect(error).toBeInstanceOf(ProtocolError);
    expect(String(error.message)).toContain("offset=2");
    expect(await pages.nextPage()).toBeNull();
  });

  test("entity paginator walks every page and honours a starting offset", async () => {
    const entity = (id: string) => ({
      entity_id: id,
      event_count: 1,
      last_event_type: "auth.org.created",
      last_event_at: "2026-01-01T00:00:00Z",
    });
    core = new MockCore()
      .on("GET", "/api/v1/entities", (r) =>
        r.url.searchParams.get("offset") === "5"
          ? json({ entities: [entity("org-f"), entity("org-g")], total: 9, has_more: true })
          : undefined
      )
      .on("GET", "/api/v1/entities", (r) =>
        r.url.searchParams.get("offset") === "7"
          ? json({ entities: [entity("org-h")], total: 9, has_more: false })
          : undefined
      );
    const pages = client().listEntitiesPaged({ limit: 2, offset: 5, event_type_prefix: "auth.org." });
    expect(pages.offset).toBe(5);
    const all = await pages.collectAll();
    expect(all.map((e) => e.entity_id)).toEqual(["org-f", "org-g", "org-h"]);
    expect(core.received[0]?.url.searchParams.get("event_type_prefix")).toBe("auth.org.");
  });
});

describe("read attribution and response meta", () => {
  test("caller and read id travel as headers, never as query parameters", async () => {
    core = new MockCore().on("GET", QUERY, json({ events: [], count: 0 }));
    const readId = ReadId.create();
    await client().queryEvents({
      caller: "svc.walker",
      read_id: readId,
      payload_filter: { status: "open" },
      order: "desc",
      event_type_prefix: "order.",
    });
    const req = core.received[0];
    const params = Object.fromEntries(req?.url.searchParams ?? []);
    expect(params).toEqual({
      payload_filter: '{"status":"open"}',
      order: "desc",
      event_type_prefix: "order.",
    });
    expect(req?.headers.get("x-allsource-caller")).toBe("svc.walker");
    expect(req?.headers.get("x-allsource-read-id")).toBe(readId.toString());
  });

  test("meta carries the rate-limit headers and the body length", async () => {
    const body = JSON.stringify({ events: [eventJson("e1")], count: 1, has_more: false });
    core = new MockCore().on(
      "GET",
      QUERY,
      new Response(body, {
        headers: {
          ETag: 'W/"q-7"',
          RateLimit: '"default";r=99;t=60',
          "RateLimit-Policy": '"default";q=100;w=60',
        },
      })
    );
    const res = await client().queryEvents();
    expect(res.meta).toEqual({
      etag: 'W/"q-7"',
      rateLimit: '"default";r=99;t=60',
      rateLimitPolicy: '"default";q=100;w=60',
      bodyBytes: new TextEncoder().encode(body).length,
    });
  });

  test("read ids are 16 lowercase hex characters", () => {
    const id = ReadId.create().toString();
    expect(id).toMatch(/^[0-9a-f]{16}$/);
    expect(ReadId.create().toString()).not.toBe(id);
    expect(ReadId.parse("0123456789abcdef")?.toString()).toBe("0123456789abcdef");
    expect(ReadId.parse("0123456789ABCDEF")).toBeUndefined();
    expect(ReadId.parse("abc")).toBeUndefined();
  });
});

describe("gzip", () => {
  test("gzip is offered and a compressed answer is decoded", async () => {
    const body = gzipSync(JSON.stringify({ events: [], count: 0, total_count: 42 }));
    core = new MockCore().on(
      "GET",
      QUERY,
      () =>
        new Response(body, {
          headers: { "Content-Encoding": "gzip", "Content-Type": "application/json" },
        })
    );
    const res = await client().queryEvents();
    expect(res.total_count).toBe(42);
    expect(core.received[0]?.headers.get("accept-encoding")).toContain("gzip");
  });

  test("gzip: false leaves Accept-Encoding to the runtime", async () => {
    const seen: Array<Record<string, string>> = [];
    const fetch = (async (_url: string, init: RequestInit) => {
      seen.push(init.headers as Record<string, string>);
      return json({ events: [], count: 0 });
    }) as unknown as typeof globalThis.fetch;
    const on = new AllSourceClient({ baseUrl: "http://x", apiKey: "k", fetch });
    const off = new AllSourceClient({ baseUrl: "http://x", apiKey: "k", fetch, gzip: false });
    await on.queryEvents();
    await off.queryEvents();
    expect(seen[0]?.["Accept-Encoding"]).toBe("gzip");
    expect(seen[1]?.["Accept-Encoding"]).toBeUndefined();
  });
});

describe("entities, projections and replays", () => {
  test("getEntityEvents and getEventsByType filter the query", async () => {
    core = new MockCore().on("GET", QUERY, json({ events: [], count: 0 }));
    await client().getEntityEvents("user-1");
    await client().getEventsByType("user.created");
    expect(core.received[0]?.url.searchParams.get("entity_id")).toBe("user-1");
    expect(core.received[1]?.url.searchParams.get("event_type")).toBe("user.created");
  });

  test("detectDuplicates scopes by prefix and groups by fields", async () => {
    core = new MockCore().on(
      "GET",
      "/api/v1/entities/duplicates",
      json({ duplicates: [{ key: { email: "a@x" }, entity_ids: ["u1", "u2"], count: 2 }], total: 1, has_more: false })
    );
    const res = await client().detectDuplicates("user.", "email", { limit: 10 });
    expect(res.duplicates[0]?.entity_ids).toEqual(["u1", "u2"]);
    expect(Object.fromEntries(core.received[0]?.url.searchParams ?? [])).toEqual({
      event_type_prefix: "user.",
      group_by: "email",
      limit: "10",
    });
  });

  test("listProjections returns Core's list", async () => {
    core = new MockCore().on(
      "GET",
      "/api/v1/projections",
      json({ projections: [{ name: "entity_snapshots", state: {}, kind: "builtin" }], total: 1 })
    );
    const res = await client().listProjections();
    expect(res.total).toBe(1);
    expect(res.projections[0]?.kind).toBe("builtin");
  });

  test("projection replay workflow uses the tenant-scoped routes", async () => {
    const run = {
      replay_id: "replay-1",
      projection_name: "event-count",
      status: "running",
      started_at: "2026-08-14T10:00:00Z",
      updated_at: "2026-08-14T10:00:01Z",
      completed_at: null,
      total_events: 42,
      processed_events: 12,
      failed_events: 0,
      progress_percentage: 28.6,
      events_per_second: 120.0,
      error_message: null,
    };
    core = new MockCore()
      .on("POST", "/api/replay/preview", json({ data: { projection_name: "event-count", total_events: 42, ready_to_replay: true } }))
      .on("POST", "/api/replay", json({ data: run }, 202))
      .on("GET", "/api/replay", json({ data: [run] }))
      .on("GET", "/api/replay/replay-1", json({ data: run }))
      .on("POST", "/api/replay/replay-1/cancel", json({ data: run }));
    const qs = client();
    const analysis = await qs.analyzeProjectionReplay("event-count");
    expect(analysis.total_events).toBe(42);
    expect(analysis.ready_to_replay).toBe(true);
    expect((await qs.startProjectionReplay("event-count")).replay_id).toBe("replay-1");
    expect(await qs.listProjectionReplays()).toHaveLength(1);
    expect((await qs.getProjectionReplay("replay-1")).projection_name).toBe("event-count");
    expect((await qs.cancelProjectionReplay("replay-1")).status).toBe("running");
    expect(core.received[0]?.body).toEqual({ projection_name: "event-count" });
    expect(core.received[1]?.body).toEqual({ projection_name: "event-count" });
  });
});

describe("durable consumers", () => {
  test("poll decodes events flattened next to position", async () => {
    core = new MockCore().on("GET", "/api/v1/consumers/w1/events", (r) =>
      r.url.searchParams.get("limit") === "2"
        ? json({
            events: [{ position: 1, ...eventJson("evt-1", { event_type: "user.created", entity_id: "user-1" }) }],
            count: 1,
          })
        : undefined
    );
    const events = await client().pollConsumerEvents("w1", 2);
    expect(events).toHaveLength(1);
    expect(events[0]?.position).toBe(1);
    expect(events[0]?.event.event_type).toBe("user.created");
    expect(events[0]?.event.entity_id).toBe("user-1");
    expect("position" in (events[0]?.event ?? {})).toBe(false);
  });

  test("poll omits limit when unset", async () => {
    core = new MockCore().on("GET", "/api/v1/consumers/w1/events", json({ events: [], count: 0 }));
    expect(await client().pollConsumerEvents("w1")).toEqual([]);
    expect(core.received[0]?.url.searchParams.has("limit")).toBe(false);
  });

  test("register, ack, save and load a checkpoint", async () => {
    core = new MockCore()
      .on("POST", "/api/v1/consumers", json({ consumer_id: "w1", event_type_filters: ["asset.*"], cursor_position: null }))
      .on("POST", "/api/v1/consumers/w1/ack", json({ status: "ok" }))
      .on("GET", "/api/v1/consumers/w1", json({ consumer_id: "w1", event_type_filters: [], cursor_position: 57 }));
    const qs = client();
    const state = await qs.registerConsumer("w1", ["asset.*"]);
    expect(state.cursor_position).toBeNull();
    await qs.ackConsumer("w1", 42);
    await qs.saveCheckpoint("w1", 100);
    expect(await qs.loadCheckpoint("w1")).toBe(57);
    expect(core.received[0]?.body).toEqual({ consumer_id: "w1", event_type_filters: ["asset.*"] });
    expect(core.received[1]?.body).toEqual({ position: 42 });
    expect(core.received[2]?.body).toEqual({ position: 100 });
  });

  test("consumer ids are percent-encoded as one path segment", async () => {
    core = new MockCore().on("GET", "/api/v1/consumers/skill%3Aa%2Fb%20c", json({ consumer_id: "x", event_type_filters: [], cursor_position: null }));
    expect(await client().loadCheckpoint("skill:a/b c")).toBeNull();
  });
});

describe("streams and stats", () => {
  const sized = (extra: Record<string, unknown> = {}) => ({
    stream_id: "a",
    event_count: 1,
    last_event_at: null,
    ...extra,
  });

  test("withBytes sends the flag, sort, limit and offset", async () => {
    core = new MockCore().on(
      "GET",
      "/api/v1/streams",
      json({ streams: [sized({ estimated_bytes: 4096, events_last_7d: 2 })], total: 9, complete: true })
    );
    const res = await new CoreClient({ baseUrl: core.uri, apiKey: "k" }).listStreams({
      withBytes: true,
      sort: "bytes",
      limit: 20,
      offset: 40,
    });
    expect([...(core.received[0]?.url.searchParams ?? [])]).toEqual([
      ["with_bytes", "true"],
      ["sort", "bytes"],
      ["limit", "20"],
      ["offset", "40"],
    ]);
    expect(res).toMatchObject({ total: 9, complete: true, incomplete: null });
    expect(res.streams[0]?.estimated_bytes).toBe(4096);
  });

  test.each([
    ["an interrupted scan", true, { streams: [], total: 0, complete: false }, "scan_interrupted"],
    ["sizes without completeness", true, { streams: [sized()], total: 1 }, "bytes_unavailable"],
    [
      "a stream without bytes",
      true,
      { streams: [sized({ estimated_bytes: 10, events_last_7d: 1 }), sized()], total: 2, complete: true },
      "bytes_unavailable",
    ],
    [
      "a stream without a seven-day count",
      true,
      { streams: [sized({ estimated_bytes: 10 })], total: 1, complete: true },
      "bytes_unavailable",
    ],
    ["Core's reason", false, { streams: [], total: 0, complete: false, reason: "no_tenant" }, "no_tenant"],
    ["a plain listing without completeness", false, { streams: [], total: 0 }, "completeness_unknown"],
    ["a complete plain listing", false, { streams: [], total: 0, complete: true }, null],
  ])("%s", async (_name, withBytes, body, incomplete) => {
    core = new MockCore().on("GET", "/api/v1/streams", json(body));
    const res = await client().listStreams({ withBytes });
    expect(res.incomplete).toBe(incomplete);
    expect(res.complete).toBe(incomplete === null);
  });

  test("tenantStats decodes the census and range", async () => {
    core = new MockCore().on(
      "GET",
      "/api/v1/stats",
      json({
        total_events: 5,
        event_types: { "order.placed": 3, "user.created": 2 },
        oldest_event: "2026-10-01T00:00:00Z",
        newest_event: "2026-11-01T00:00:00Z",
      })
    );
    expect(await client().tenantStats()).toEqual({
      event_types: { "order.placed": 3, "user.created": 2 },
      oldest: "2026-10-01T00:00:00Z",
      newest: "2026-11-01T00:00:00Z",
    });
  });

  test("tenantStats without a census is an error, not an empty census", async () => {
    core = new MockCore().on("GET", "/api/v1/stats", json({ total_events: 5, oldest_event: null }));
    expect(await client().tenantStats().catch((e) => e)).toBeInstanceOf(ProtocolError);
  });
});

describe("client split", () => {
  test("CoreClient and QueryClient are AllSourceClients with a readable breaker", () => {
    const c = new CoreClient({ baseUrl: "http://localhost:3900", apiKey: "k" });
    const q = new QueryClient({ baseUrl: "http://localhost:3902", apiKey: "k" });
    expect(c).toBeInstanceOf(AllSourceClient);
    expect(q).toBeInstanceOf(AllSourceClient);
    expect(c.circuitState()).toBe("closed");
  });
});
