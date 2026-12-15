import { describe, expect, test } from "bun:test";
import {
  AllSourceClient,
  type AllSourceConfigBase,
  SearchError,
  SearchIndexBuildingError,
  SearchUnavailableError,
} from "../src";

interface Answer {
  status: number;
  headers?: Record<string, string>;
  body: unknown;
}

function stub(answers: Answer[], config: Partial<AllSourceConfigBase> = {}) {
  const urls: string[] = [];
  const fetch = ((input: string | URL | Request) => {
    const answer = answers[urls.length];
    urls.push(String(input));
    if (!answer) return Promise.reject(new Error(`unexpected request ${String(input)}`));
    return Promise.resolve(
      new Response(JSON.stringify(answer.body), { status: answer.status, headers: answer.headers })
    );
  }) as typeof globalThis.fetch;
  const client = new AllSourceClient({
    baseUrl: "https://api.example.com",
    apiKey: "test-key",
    fetch,
    circuitBreaker: { threshold: 1 },
    ...config,
  });
  return { client, urls };
}

const building: Answer = {
  status: 503,
  headers: { "Retry-After": "2" },
  body: { error: "index_building", message: "still building" },
};

async function caught(promise: Promise<unknown>): Promise<unknown> {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  throw new Error("expected the call to reject");
}

describe("search", () => {
  test("index_building past searchIndexWait raises SearchIndexBuildingError with Retry-After", async () => {
    const { client, urls } = stub([building], { searchIndexWait: 1_000 });
    const error = await caught(client.searchHybrid({ query: "x" }));
    expect(urls).toHaveLength(1);
    expect(error).toBeInstanceOf(SearchIndexBuildingError);
    expect((error as SearchIndexBuildingError).retryAfterMs).toBe(2_000);
    expect((error as SearchIndexBuildingError).message).toBe("still building");
    expect(client.circuitState()).toBe("closed");
  });

  test("search_unavailable raises at once and leaves the breaker closed", async () => {
    const { client, urls } = stub([
      { status: 503, body: { error: "search_unavailable", message: "no embedder" } },
    ]);
    const error = await caught(client.searchSemantic({ query: "x" }));
    expect(urls).toHaveLength(1);
    expect(error).toBeInstanceOf(SearchUnavailableError);
    expect(client.circuitState()).toBe("closed");
  });

  test("invalid_input is a SearchError carrying its code", async () => {
    const { client } = stub([{ status: 400, body: { error: "invalid_input", message: "empty query" } }]);
    const error = await caught(client.searchHybrid({ query: "" }));
    expect(error).toBeInstanceOf(SearchError);
    expect((error as SearchError).code).toBe("invalid_input");
    expect((error as SearchError).status).toBe(400);
  });

  test("a failed search never opens the breaker for ingest", async () => {
    const { client, urls } = stub(
      [
        building,
        { status: 502, body: { error: "bad_gateway" } },
        { status: 200, body: { event_id: "e1" } },
      ],
      { searchIndexWait: 0, retry: { maxRetries: 0 } }
    );
    await caught(client.searchHybrid({ query: "x" }));
    await caught(client.searchSemantic({ query: "x" }));
    expect(client.circuitState()).toBe("closed");
    await client.ingestEvent({ event_type: "note.created", entity_id: "note:1", payload: {} });
    expect(urls).toHaveLength(3);
  });

  test("semantic omits unset parameters and never sends tenant_id", async () => {
    const { client, urls } = stub([{ status: 200, body: { results: [], count: 0 } }]);
    const result = await client.searchSemantic({ query: "late payment" });
    expect(new URL(urls[0]!).search).toBe("?query=late+payment");
    expect(result).toEqual({ hits: [], partial: false, mode: null });
  });
});
