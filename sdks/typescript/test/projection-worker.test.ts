import { afterEach, describe, expect, test } from "bun:test";
import {
  CoreClient,
  commitChunks,
  type Event,
  ProjectionWorker,
  reconnectDelay,
  type StreamItem,
} from "../src";
import { json, MockCore, type Received } from "./mock-core";

type Counts = Record<string, number>;

function event(entity: string, version: number, eventType = "asset.registered"): Event {
  return {
    id: `evt-${entity}-${version}`,
    event_type: eventType,
    entity_id: entity,
    payload: {},
    metadata: {},
    timestamp: "2026-04-17T00:00:00Z",
    version,
  };
}

const replay = (position: number, e: Event): StreamItem => ({ type: "event", position, event: e, mode: "replay" });
const live = (e: Event): StreamItem => ({ type: "event", position: null, event: e, mode: "live" });

async function* items(list: StreamItem[]): AsyncGenerator<StreamItem> {
  yield* list;
}

let core: MockCore | undefined;
afterEach(() => core?.stop());

function acks(): Received[] {
  return core?.received.filter((r) => r.url.pathname.endsWith("/ack")) ?? [];
}

function counting(builder = ProjectionWorker.builder<Counts>(new CoreClient({ baseUrl: core?.uri ?? "http://x", apiKey: "test" }))) {
  return builder
    .name("test-worker")
    .initialState(() => ({}))
    .reducer((state, e) => {
      state[e.entity_id] = (state[e.entity_id] ?? 0) + 1;
    });
}

function mockAcks() {
  core = new MockCore().on("POST", "/api/v1/consumers/test-worker/ack", json({ status: "ok" }));
  return core;
}

describe("ProjectionWorker builder", () => {
  test("requires a name and a reducer", () => {
    const client = new CoreClient({ baseUrl: "http://x", apiKey: "k" });
    expect(() => ProjectionWorker.builder(client).reducer(() => undefined).build()).toThrow("requires a name");
    expect(() => ProjectionWorker.builder(client).name("w").build()).toThrow("requires a reducer");
  });

  test("checkpoint interval defaults to 100 and is clamped above zero", () => {
    expect(counting().build().checkpointInterval).toBe(100);
    expect(counting().checkpointInterval(0).build().checkpointInterval).toBe(1);
  });
});

describe("ProjectionWorker event loop", () => {
  test("runs the reducer once per event", async () => {
    mockAcks();
    const worker = counting().build();
    await worker.runWithStream(items([replay(1, event("a", 1)), replay(2, event("b", 1)), live(event("a", 2))]));
    expect(worker.state).toEqual({ a: 2, b: 1 });
  });

  test("a returned state replaces the old one", async () => {
    const worker = ProjectionWorker.builder<number>(new CoreClient({ baseUrl: "http://x", apiKey: "k" }))
      .name("sum")
      .initialState(() => 0)
      .reducer((total) => total + 1)
      .build();
    await worker.runWithStream(items([live(event("a", 1)), live(event("b", 1))]));
    expect(worker.state).toBe(2);
  });

  test("checkpoints at the interval boundary", async () => {
    mockAcks();
    const worker = counting().checkpointInterval(2).build();
    await worker.runWithStream(
      items([1, 2, 3, 4, 5].map((n) => replay(n, event(`e${n}`, 1))))
    );
    expect(acks().map((r) => r.body)).toEqual([{ position: 2 }, { position: 4 }]);
  });

  test("replay_complete saves a final checkpoint", async () => {
    mockAcks();
    const worker = counting().build();
    await worker.runWithStream(
      items([replay(7, event("a", 1)), replay(9, event("b", 1)), { type: "replay_complete", replayed: 2 }])
    );
    expect(acks().map((r) => r.body)).toEqual([{ position: 9 }]);
  });

  test("live events do not checkpoint", async () => {
    mockAcks();
    const worker = counting().checkpointInterval(1).build();
    await worker.runWithStream(items([live(event("a", 1)), live(event("b", 1)), live(event("c", 1))]));
    expect(acks()).toHaveLength(0);
  });

  test("deduplicates by version, per entity", async () => {
    mockAcks();
    const worker = counting().build();
    await worker.runWithStream(
      items([
        replay(1, event("a", 1)),
        replay(2, event("a", 2)),
        replay(3, event("a", 2)),
        replay(4, event("a", 1)),
        replay(5, event("b", 1)),
        replay(6, event("a", 3)),
      ])
    );
    expect(worker.state).toEqual({ a: 3, b: 1 });
  });

  test("a reducer error stops the loop", async () => {
    const worker = counting()
      .reducer(() => {
        throw new Error("boom");
      })
      .build();
    expect(await worker.runWithStream(items([live(event("a", 1))])).catch((e) => e.message)).toBe("boom");
  });
});

describe("reconnect backoff", () => {
  test("grows exponentially from 100 ms and clamps at 30 s", () => {
    expect([1, 2, 3, 4].map(reconnectDelay)).toEqual([100, 200, 400, 800]);
    expect(reconnectDelay(20)).toBe(30_000);
  });
});

describe("state flush", () => {
  test("commits every entry to the read model named after the worker", async () => {
    core = new MockCore()
      .on("POST", "/api/v1/consumers/test-worker/ack", json({ status: "ok" }))
      .on("GET", "/api/v1/event-feed", json({
        tenant_id: "t",
        cursor: { epoch: 3, position: 0 },
        head: { epoch: 3, position: 40 },
        events: [],
        positions: [],
        caught_up: true,
      }))
      .on("GET", "/api/v1/read-models/test-worker", json({
        revision: 5,
        content_revision: 5,
        checkpoint: { epoch: 2, position: 9 },
        ready: true,
        unchanged: false,
        rows: {},
        next: null,
      }))
      .on("PUT", "/api/v1/read-models/test-worker", json({ revision: 6 }));
    const worker = counting()
      .stateFlushEntities((state) => Object.entries(state).map(([k, v]) => [k, { count: v }]))
      .build();
    await worker.runWithStream(items([replay(1, event("a", 1)), replay(2, event("b", 1)), { type: "replay_complete", replayed: 2 }]));
    const commits = core.received.filter((r) => r.method === "PUT");
    expect(commits[0]?.body).toEqual({
      expected_revision: 5,
      checkpoint: { epoch: 3, position: 40 },
      ready: true,
      reset: true,
      changes: { a: { count: 1 }, b: { count: 1 } },
    });
  });

  test("commit chunks hold at most 500 rows", () => {
    const entries = Array.from({ length: 1201 }, (_, i): [string, number] => [`k${i}`, i]);
    expect(commitChunks(entries).map((c) => c.length)).toEqual([500, 500, 201]);
  });
});

describe("ProjectionWorker.start", () => {
  test("registers, replays over the socket, catches up and checkpoints on stop", async () => {
    core = new MockCore()
      .on("POST", "/api/v1/consumers", json({ consumer_id: "test-worker", event_type_filters: ["asset."], cursor_position: null }))
      .on("POST", "/api/v1/consumers/test-worker/ack", json({ status: "ok" }))
      .on("GET", "/api/v1/read-models/test-worker", json({
        revision: 1,
        content_revision: 1,
        checkpoint: null,
        ready: true,
        unchanged: false,
        rows: { a: { count: 2 } },
        next: null,
      }))
      .onSocket({
        message: (ws) => {
          ws.send(JSON.stringify({ type: "replay", position: 11, event: event("a", 1) }));
          ws.send(JSON.stringify({ type: "replay", position: 12, event: event("a", 2) }));
          ws.send('{"type":"replay_complete","replayed":2}');
          ws.send(JSON.stringify(event("b", 1)));
        },
      });
    const client = new CoreClient({ baseUrl: core.uri, apiKey: "test-key" });
    const handle = await counting(ProjectionWorker.builder<Counts>(client)).eventTypes(["asset."]).build().start();
    for (let i = 0; i < 100 && !(handle.isCaughtUp() && handle.state.b === 1); i++) {
      await Bun.sleep(10);
    }
    expect(handle.isCaughtUp()).toBe(true);
    expect(handle.currentPosition()).toBe(12);
    expect(handle.state).toEqual({ a: 2, b: 1 });
    expect(await handle.getState("a")).toEqual({ count: 2 });
    expect(await handle.getState("missing")).toBeUndefined();
    await handle.stop();

    expect(core.received[0]?.body).toEqual({ consumer_id: "test-worker", event_type_filters: ["asset."] });
    expect(core.upgrades[0]?.authorization).toBe("Bearer test-key");
    expect(acks().map((r) => r.body)).toEqual([{ position: 12 }, { position: 12 }]);
  });

  test("reconnects after the server closes the stream", async () => {
    let connects = 0;
    core = new MockCore()
      .on("POST", "/api/v1/consumers", json({ consumer_id: "test-worker", event_type_filters: [], cursor_position: null }))
      .on("POST", "/api/v1/consumers/test-worker/ack", json({ status: "ok" }))
      .onSocket({
        message: (ws) => {
          connects++;
          ws.send(JSON.stringify({ type: "replay", position: connects, event: event(`e${connects}`, 1) }));
          if (connects === 1) ws.close();
          else ws.send('{"type":"replay_complete","replayed":1}');
        },
      });
    const errors: string[] = [];
    const handle = await counting(ProjectionWorker.builder<Counts>(new CoreClient({ baseUrl: core.uri, apiKey: "k" })))
      .onError((_e, phase) => errors.push(phase))
      .build()
      .start();
    for (let i = 0; i < 100 && !handle.isCaughtUp(); i++) await Bun.sleep(10);
    await handle.stop();
    expect(connects).toBe(2);
    expect(handle.state).toEqual({ e1: 1, e2: 1 });
    expect(errors).toEqual([]);
  });
});
