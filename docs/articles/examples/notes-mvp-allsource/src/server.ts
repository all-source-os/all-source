// Notes-with-memory MVP on AllSource.
//
// One user = one entity (`user:<id>`). Every note is an immutable `note.added`
// event. AllSource keeps the log durable (WAL + Parquet), folds the entity
// state, and embeds each payload's `text` field for search, so this server
// holds no state and calls no embedding model of its own.

import { AllSourceClient, type Event } from "@allsourcedev/client";

// The hosted gateway authenticates the key and scopes every call to its tenant.
const BASE_URL = process.env.ALLSOURCE_URL ?? "https://api.all-source.xyz";
const API_KEY = process.env.ALLSOURCE_API_KEY;
if (!API_KEY) throw new Error("set ALLSOURCE_API_KEY to an AllSource API key");
const PORT = Number(process.env.PORT ?? 8787);

const core = new AllSourceClient({ baseUrl: BASE_URL, apiKey: API_KEY });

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

// The first search enrolls the tenant and its notes are indexed in the
// background; the SDK waits out `index_building` for up to 30 s.
async function searchNotes(user: string, query: string, limit = 5) {
  const { hits } = await core.searchHybrid({
    query,
    limit,
    eventType: NOTE_ADDED,
    entityId: entityOf(user),
    // Hybrid fuses the two rankings by rank. At equal weights a note that
    // shares only a stopword with the query can tie with the semantic match.
    semanticWeight: 0.7,
    keywordWeight: 0.3,
  });
  return hits.map((hit) => {
    const payload = hit.payload as { text?: unknown; tags?: unknown };
    return {
      id: hit.event_id,
      text: String(payload.text ?? ""),
      tags: Array.isArray(payload.tags) ? (payload.tags as string[]) : [],
      created_at: hit.timestamp,
      score: hit.score,
      semantic_score: hit.semantic_score,
    };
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

console.log(`notes MVP on AllSource listening on http://localhost:${PORT} (AllSource: ${BASE_URL})`);
