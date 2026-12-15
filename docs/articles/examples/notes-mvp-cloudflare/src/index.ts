// Notes-with-memory MVP on Cloudflare: Workers + Durable Objects + Vectorize
// + Workers AI.
//
// One user = one Durable Object holding the notes in its SQLite database.
// Vectorize holds the embeddings, one namespace per user. Workers AI computes
// the embeddings (bge-base-en-v1.5, 768 dims, so the index must be 768/cosine).
//
// Same HTTP API as the AllSource version, so docs/articles/examples/smoke.ts
// checks both.

import { DurableObject } from "cloudflare:workers";

export interface Env {
  USER_NOTES: DurableObjectNamespace<UserNotes>;
  VECTORS: Vectorize;
  AI: Ai;
}

const EMBEDDING_MODEL = "@cf/baai/bge-base-en-v1.5";

interface Note {
  id: string;
  text: string;
  tags: string[];
  created_at: string;
}

interface NoteRow extends Record<string, SqlStorageValue> {
  id: string;
  text: string;
  tags: string;
  created_at: string;
}

const toNote = (r: NoteRow): Note => ({
  id: r.id,
  text: r.text,
  tags: JSON.parse(r.tags),
  created_at: r.created_at,
});

async function embed(env: Env, texts: string[]): Promise<number[][]> {
  const out = (await env.AI.run(EMBEDDING_MODEL, { text: texts })) as { data: number[][] };
  return out.data;
}

export class UserNotes extends DurableObject<Env> {
  private sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS notes (
        id TEXT PRIMARY KEY,
        text TEXT NOT NULL,
        tags TEXT NOT NULL,
        created_at TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS notes_created_at ON notes (created_at);
    `);
  }

  // The row and the vector live in two stores with no shared transaction.
  // Embed first so a model failure writes nothing; if the Vectorize upsert
  // fails after the insert, the note is listed but not searchable until the
  // caller retries (upsert is idempotent on id).
  async addNote(user: string, text: string, tags: string[]) {
    const id = crypto.randomUUID();
    const created_at = new Date().toISOString();
    const [values] = await embed(this.env, [text]);
    this.sql.exec(
      "INSERT INTO notes (id, text, tags, created_at) VALUES (?, ?, ?, ?)",
      id,
      text,
      JSON.stringify(tags),
      created_at,
    );
    const mutation = await this.env.VECTORS.upsert([
      { id, values, namespace: user, metadata: { created_at } },
    ]);
    return { id, created_at, mutation };
  }

  listNotes(asOf?: string): Note[] {
    const rows = asOf
      ? this.sql.exec<NoteRow>(
          "SELECT * FROM notes WHERE created_at <= ? ORDER BY created_at",
          asOf,
        )
      : this.sql.exec<NoteRow>("SELECT * FROM notes ORDER BY created_at");
    return rows.toArray().map(toNote);
  }

  getNotes(ids: string[]): Note[] {
    if (ids.length === 0) return [];
    const marks = ids.map(() => "?").join(",");
    return this.sql
      .exec<NoteRow>(`SELECT * FROM notes WHERE id IN (${marks})`, ...ids)
      .toArray()
      .map(toNote);
  }

  stats(asOf?: string) {
    const row = this.sql
      .exec<{ n: number; last: string | null }>(
        "SELECT COUNT(*) AS n, MAX(created_at) AS last FROM notes WHERE created_at <= ?",
        asOf ?? "9999-12-31T23:59:59Z",
      )
      .one();
    return { notes: row.n, last_updated: row.last, as_of: asOf ?? null };
  }
}

async function searchNotes(env: Env, user: string, query: string, topK: number) {
  const [vector] = await embed(env, [query]);
  const result = await env.VECTORS.query(vector, { topK, namespace: user });
  const stub = env.USER_NOTES.getByName(user);
  const byId = new Map((await stub.getNotes(result.matches.map((m) => m.id))).map((n) => [n.id, n]));
  return result.matches.flatMap((m) => {
    const note = byId.get(m.id);
    return note ? [{ ...note, score: m.score }] : [];
  });
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body, null, 2), {
    status,
    headers: { "content-type": "application/json" },
  });

export default {
  async fetch(req, env): Promise<Response> {
    const url = new URL(req.url);
    const [, users, user, sub] = url.pathname.split("/");
    if (users !== "users" || !user) return json({ error: "not found" }, 404);
    const asOf = url.searchParams.get("as_of") ?? undefined;
    const stub = env.USER_NOTES.getByName(user);

    try {
      if (sub === "notes" && req.method === "POST") {
        const { text, tags = [] } = (await req.json()) as { text?: string; tags?: string[] };
        if (!text) return json({ error: "text is required" }, 400);
        return json(await stub.addNote(user, text, tags), 201);
      }
      if (sub === "notes" && req.method === "GET") return json(await stub.listNotes(asOf));
      if (sub === "search" && req.method === "GET") {
        const q = url.searchParams.get("q");
        if (!q) return json({ error: "q is required" }, 400);
        const k = Math.min(Number(url.searchParams.get("k") ?? 5), 100);
        return json(await searchNotes(env, user, q, k));
      }
      if (sub === undefined && req.method === "GET") {
        return json({ user, ...(await stub.stats(asOf)) });
      }
      return json({ error: "not found" }, 404);
    } catch (e) {
      return json({ error: (e as Error).message }, 502);
    }
  },
} satisfies ExportedHandler<Env>;
