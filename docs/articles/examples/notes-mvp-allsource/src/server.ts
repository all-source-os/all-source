// Notes-with-memory MVP on AllSource Core.
//
// One user = one entity (`user:<id>`). Every note is an immutable `note.added`
// event. Core keeps the log durable (WAL + Parquet), folds the entity state,
// and embeds each payload's `text` field for search, so this server holds no
// state and calls no embedding model of its own.

import { AllSourceClient, type Event } from "@allsourcedev/client";

const CORE_URL = process.env.ALLSOURCE_URL ?? "http://localhost:3900";
const API_KEY = process.env.ALLSOURCE_API_KEY ?? "dev";
const PORT = Number(process.env.PORT ?? 8787);
// The tenant of API_KEY. With ALLSOURCE_AUTH_DISABLED=1 Core treats every
// caller as `dev-tenant`.
const TENANT = process.env.ALLSOURCE_TENANT ?? "dev-tenant";

// Core's data-plane routes take the tenant from `tenant_id` (query string or
// ingest body), which the hosted gateway injects after authenticating. Talking
// to a self-hosted Core directly, this wrapper does the gateway's job.
const withTenant: typeof fetch = Object.assign(
  (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(input instanceof Request ? input.url : String(input));
    if (init?.method === "POST" && url.pathname === "/api/v1/events" && typeof init.body === "string") {
      init = { ...init, body: JSON.stringify({ ...JSON.parse(init.body), tenant_id: TENANT }) };
    } else {
      url.searchParams.set("tenant_id", TENANT);
    }
    return fetch(url, init);
  },
  { preconnect: fetch.preconnect },
);

const core = new AllSourceClient({ baseUrl: CORE_URL, apiKey: API_KEY, fetch: withTenant });

const NOTE_ADDED = "note.added";
const entityOf = (user: string) => `user:${user}`;

interface Note {
  id: string;
  text: string;
  tags: string[];
  created_at: string;
}

function toNote(e: Event): Note {
  return {
    id: e.id,
    text: String(e.payload.text ?? ""),
    tags: Array.isArray(e.payload.tags) ? (e.payload.tags as string[]) : [],
    created_at: e.timestamp,
  };
}

async function addNote(user: string, text: string, tags: string[]) {
  const created = await core.ingestEvent({
    event_type: NOTE_ADDED,
    entity_id: entityOf(user),
    payload: { text, tags },
  });
  return { id: created.id, created_at: created.timestamp, version: created.version };
}

async function listNotes(user: string, asOf?: string): Promise<Note[]> {
  const res = await core.queryEvents({
    entity_id: entityOf(user),
    event_type: NOTE_ADDED,
    as_of: asOf,
    limit: 1000,
  });
  return res.events.map(toNote);
}

// The TypeScript SDK has no search method yet, so this calls Core's hybrid
// search route directly. The tenant comes from the key, never the body.
async function searchNotes(user: string, query: string, limit = 5) {
  const res = await fetch(`${CORE_URL}/api/v1/search/hybrid`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${API_KEY}`,
    },
    body: JSON.stringify({
      query,
      limit,
      event_type: NOTE_ADDED,
      entity_id: entityOf(user),
      // Hybrid fuses the two rankings by rank. At equal weights a note that
      // shares only a stopword with the query can tie with the semantic match.
      semantic_weight: 0.7,
      keyword_weight: 0.3,
    }),
  });
  if (!res.ok) {
    throw new Error(`search failed: ${res.status} ${await res.text()}`);
  }
  const body = (await res.json()) as {
    results: { event_id: string; score: number; semantic_score?: number }[];
  };
  const byId = new Map((await listNotes(user)).map((n) => [n.id, n]));
  return body.results.flatMap((hit) => {
    const note = byId.get(hit.event_id);
    return note ? [{ ...note, score: hit.score, semantic_score: hit.semantic_score }] : [];
  });
}

async function userStats(user: string, asOf?: string) {
  const state = await core.entityState(entityOf(user), { asOf });
  return {
    user,
    notes: state.event_count,
    version: state.version,
    last_updated: state.last_updated,
    as_of: state.as_of,
  };
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body, null, 2), {
    status,
    headers: { "content-type": "application/json" },
  });

async function route(req: Request): Promise<Response> {
  const url = new URL(req.url);
  const [, users, user, sub] = url.pathname.split("/");
  if (users !== "users" || !user) return json({ error: "not found" }, 404);
  const asOf = url.searchParams.get("as_of") ?? undefined;

  if (sub === "notes" && req.method === "POST") {
    const { text, tags = [] } = (await req.json()) as { text?: string; tags?: string[] };
    if (!text) return json({ error: "text is required" }, 400);
    return json(await addNote(user, text, tags), 201);
  }
  if (sub === "notes" && req.method === "GET") return json(await listNotes(user, asOf));
  if (sub === "search" && req.method === "GET") {
    const q = url.searchParams.get("q");
    if (!q) return json({ error: "q is required" }, 400);
    return json(await searchNotes(user, q, Number(url.searchParams.get("k") ?? 5)));
  }
  if (sub === undefined && req.method === "GET") return json(await userStats(user, asOf));
  return json({ error: "not found" }, 404);
}

Bun.serve({
  port: PORT,
  async fetch(req) {
    try {
      return await route(req);
    } catch (e) {
      return json({ error: (e as Error).message }, 502);
    }
  },
});

console.log(`notes MVP on AllSource listening on http://localhost:${PORT} (Core: ${CORE_URL})`);
