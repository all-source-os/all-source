import { afterEach, describe, expect, test } from "bun:test";
import { CoreClient, EventStreamClient, eventStreamUrl, parseStreamFrame, WebSocketError } from "../src";
import { MockCore } from "./mock-core";

const sampleEvent = {
  id: "evt-1",
  event_type: "asset.registered",
  entity_id: "BTC",
  payload: { symbol: "BTC" },
  metadata: {},
  timestamp: "2026-04-17T00:00:00Z",
  version: 1,
};

let core: MockCore | undefined;
afterEach(() => core?.stop());

describe("parseStreamFrame", () => {
  test("replay frame", () => {
    const item = parseStreamFrame(JSON.stringify({ type: "replay", position: 42, event: sampleEvent }), "replay");
    expect(item).toEqual({ type: "event", position: 42, event: sampleEvent, mode: "replay" });
  });

  test("replay_complete and lagged", () => {
    expect(parseStreamFrame('{"type":"replay_complete","replayed":17}', "replay")).toEqual({
      type: "replay_complete",
      replayed: 17,
    });
    expect(parseStreamFrame('{"type":"lagged","missed":99}', "live")).toEqual({ type: "lagged", missed: 99 });
  });

  test("a bare event is live", () => {
    expect(parseStreamFrame(JSON.stringify(sampleEvent), "live")).toEqual({
      type: "event",
      position: null,
      event: sampleEvent,
      mode: "live",
    });
  });

  test("unknown types and the subscribe echo are skipped", () => {
    expect(parseStreamFrame('{"type":"heartbeat"}', "live")).toBeNull();
    expect(parseStreamFrame('{"type":"subscribe","filters":[]}', "live")).toBeNull();
  });

  test("bad frames are errors", () => {
    expect(() => parseStreamFrame("not json", "live")).toThrow(WebSocketError);
    expect(() => parseStreamFrame('{"type":"replay","event":{}}', "replay")).toThrow("missing position");
  });
});

describe("eventStreamUrl", () => {
  test.each([
    ["http://localhost:3900", "my-worker", "ws://localhost:3900/api/v1/events/stream?consumer_id=my-worker"],
    ["https://core.example.com/", "w1", "wss://core.example.com/api/v1/events/stream?consumer_id=w1"],
    ["ws://localhost:3900", "w", "ws://localhost:3900/api/v1/events/stream?consumer_id=w"],
    [
      "http://localhost:3900",
      "worker with spaces",
      "ws://localhost:3900/api/v1/events/stream?consumer_id=worker%20with%20spaces",
    ],
  ])("%s %s", (base, id, url) => {
    expect(eventStreamUrl(base, id)).toBe(url);
  });

  test("a missing or unsupported scheme is refused", () => {
    expect(() => eventStreamUrl("localhost:3900", "w")).toThrow(WebSocketError);
    expect(() => eventStreamUrl("ftp://x", "w")).toThrow(WebSocketError);
  });
});

describe("EventStreamClient", () => {
  test("streams replay, replay_complete, then live, over a real socket", async () => {
    const subscribes: unknown[] = [];
    core = new MockCore().onSocket({
      message: (ws, text) => {
        subscribes.push(JSON.parse(text));
        ws.send(JSON.stringify({ type: "replay", position: 1, event: sampleEvent }));
        ws.send(JSON.stringify({ type: "replay", position: 2, event: sampleEvent }));
        ws.send('{"type":"replay_complete","replayed":2}');
        ws.send(JSON.stringify(sampleEvent));
        ws.close();
      },
    });
    const stream = await new CoreClient({ baseUrl: core.uri, apiKey: "test-key" })
      .eventStream()
      .connect("test-worker", ["asset.*"]);
    expect(stream.mode).toBe("replay");
    const items = [];
    for await (const item of stream) items.push(item);

    expect(items.map((i) => (i.type === "event" ? `${i.mode}:${i.position}` : i.type))).toEqual([
      "replay:1",
      "replay:2",
      "replay_complete",
      "live:null",
    ]);
    expect(stream.mode).toBe("live");
    expect(subscribes).toEqual([{ type: "subscribe", filters: ["asset.*"] }]);
    expect(core.upgrades[0]?.authorization).toBe("Bearer test-key");
    expect(core.upgrades[0]?.url).toContain("consumer_id=test-worker");
  });

  test("a credential provider is asked for the bearer on connect", async () => {
    core = new MockCore().onSocket({ message: (ws) => ws.close() });
    const stream = await new EventStreamClient(core.uri, () => "minted").connect("w");
    for await (const _ of stream) {
      // drain until the server closes
    }
    expect(core.upgrades[0]?.authorization).toBe("Bearer minted");
  });

  test("a refused connection rejects connect", async () => {
    const reserved = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response() });
    const port = reserved.port;
    reserved.stop(true);
    const error = await new EventStreamClient(`http://127.0.0.1:${port}`, "k").connect("w").catch((e) => e);
    expect(error).toBeInstanceOf(WebSocketError);
  });
});
