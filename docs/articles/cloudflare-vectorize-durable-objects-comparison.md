# AllSource vs. Cloudflare Vectorize + Durable Objects: One Event Engine or Three Primitives

*December 2026*

---

## Summary

Cloudflare and AllSource both let a small team ship a stateful, searchable
backend without running Postgres plus a separate vector database. They get
there in opposite ways.

- **Cloudflare** hands you primitives and you compose them: a Worker for
  compute, a Durable Object per entity for strongly consistent state in an
  embedded SQLite database, Vectorize for the vector index, and Workers AI for
  the embedding model. Four products, four bindings, one global edge, no
  servers.
- **AllSource** is one engine. Core stores every change as an immutable event
  (WAL + Parquet), folds per-entity state from the log, answers "what was true
  at time T", and embeds event payloads for hybrid semantic and keyword
  search in-process. You run it yourself (the hosted gateway serves events and state, not yet search), and your
  application is a thin stateless layer on top.

To make the comparison concrete, this article builds the same MVP on both: a
per-user notes service with semantic search, per-user stats, and an `as_of`
view of the past. Both versions expose an identical HTTP API, and one smoke
script checks either of them.

| | Cloudflare | AllSource |
|---|---|---|
| Source | [`examples/notes-mvp-cloudflare/`](examples/notes-mvp-cloudflare/) | [`examples/notes-mvp-allsource/`](examples/notes-mvp-allsource/) |
| Application code | 161 lines (`src/index.ts`) + 14 lines `wrangler.jsonc` | 155 lines (`src/server.ts`) |
| Stores you wire together | Durable Object SQLite, Vectorize, Workers AI | Core |
| Embedding model you call | yes (`@cf/baai/bge-base-en-v1.5`) | no, Core embeds `payload.text` |
| End-to-end check | [`examples/smoke.ts`](examples/smoke.ts) | same script |
| Verified here | smoke PASS, 1 run (`wrangler dev`, remote AI + Vectorize) | smoke PASS, 5 of 5 runs, plus a Core restart |

Cloudflare facts below come from Cloudflare's developer docs as read on
2026-12-15 (pages linked inline). AllSource facts come from this repository at
the commit that adds this article.

---

## The MVP

The API both versions implement:

| Route | Does |
|---|---|
| `POST /users/:user/notes` `{text, tags?}` | store a note, make it searchable |
| `GET /users/:user/notes[?as_of=ISO]` | list notes, optionally as they stood at a past instant |
| `GET /users/:user/search?q=…[&k=5]` | semantic search over this user's notes only |
| `GET /users/:user[?as_of=ISO]` | note count and last update |

The smoke test writes three notes, checks the list, the count and the `as_of`
view, polls search until the "deploy freeze" note ranks first for
`when is the code freeze`, and checks that another user's search sees nothing.

---

## Version 1: Cloudflare Workers + Durable Objects + Vectorize

### Shape

```mermaid
flowchart LR
  C[Client] --> W[Worker fetch handler]
  W -- RPC getByName(user) --> DO[(UserNotes Durable Object\nSQLite: notes table)]
  W -- AI.run --> AI[Workers AI\nbge-base-en-v1.5, 768d]
  DO -- AI.run --> AI
  DO -- upsert, namespace=user --> V[(Vectorize index\nnotes-mvp, 768d cosine)]
  W -- query, namespace=user --> V
```

One Durable Object per user owns that user's notes in its SQLite database.
Vectorize holds the embeddings in one namespace per user, so a query can never
match another user's vectors.

### Setup

```bash
cd docs/articles/examples/notes-mvp-cloudflare
bun install                       # or npm install
npx wrangler login
npm run create-index              # wrangler vectorize create notes-mvp --dimensions=768 --metric=cosine
npm run dev                       # wrangler dev; AI and Vectorize run remote (no local simulation)
SMOKE_SEARCH_WAIT_S=270 bun ../smoke.ts http://localhost:8787   # a fresh index needs minutes
npm run deploy
```

The index dimensions must match the model: bge-base-en-v1.5 emits 768
dimensions ([model page](https://developers.cloudflare.com/workers-ai/models/bge-base-en-v1.5/)).
Vectorize has no local simulation, so `wrangler dev` needs `"remote": true` on
the binding and a real index in your account
([client API](https://developers.cloudflare.com/vectorize/reference/client-api/)).

### The parts that matter

`wrangler.jsonc` declares the three bindings and the SQLite-backed class:

```jsonc
{
  "ai": { "binding": "AI", "remote": true },
  "vectorize": [{ "binding": "VECTORS", "index_name": "notes-mvp", "remote": true }],
  "durable_objects": { "bindings": [{ "name": "USER_NOTES", "class_name": "UserNotes" }] },
  "migrations": [{ "tag": "v1", "new_sqlite_classes": ["UserNotes"] }]
}
```

Cloudflare's docs now prefer an `exports` block over `migrations` for new
Workers; the two are mutually exclusive. The example uses `migrations` because
every Wrangler 4 release understands it.

Writing a note is a dual write, and the code has to choose an order:

```ts
async addNote(user: string, text: string, tags: string[]) {
  const id = crypto.randomUUID();
  const created_at = new Date().toISOString();
  const [values] = await embed(this.env, [text]);           // 1. model first: a failure writes nothing
  this.sql.exec(
    "INSERT INTO notes (id, text, tags, created_at) VALUES (?, ?, ?, ?)",
    id, text, JSON.stringify(tags), created_at,              // 2. the row, strongly consistent
  );
  const mutation = await this.env.VECTORS.upsert([           // 3. the vector, asynchronously visible
    { id, values, namespace: user, metadata: { created_at } },
  ]);
  return { id, created_at, mutation };
}
```

Search embeds the query, asks Vectorize for ids, then asks the Durable Object
for the rows:

```ts
const [vector] = await embed(env, [query]);
const result = await env.VECTORS.query(vector, { topK, namespace: user });
const notes = await env.USER_NOTES.getByName(user).getNotes(result.matches.map((m) => m.id));
```

`as_of` is a `WHERE created_at <= ?` on the notes table. That works because
this MVP only appends. The moment notes can be edited or deleted, the table
holds only the latest row and the past is gone, unless you add a history table
and write to it in the same transaction: you start building an event log by
hand.

### What Cloudflare gives you

- **No servers, global placement.** A Durable Object runs near its first
  caller; a Worker runs everywhere.
- **Strong consistency per entity.** Each object is single-threaded with its
  own SQLite database: up to 10 GB per object on Workers Paid (1 GB on Free),
  and point-in-time restore of that database to any moment in the last 30 days
  ([limits](https://developers.cloudflare.com/durable-objects/platform/limits/),
  [SQLite API](https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/)).
- **A large managed vector index.** Up to 20,000,000 vectors and 1,536
  dimensions per index, metadata filtering (`$eq`, `$ne`, `$in`, `$nin`, range
  operators) over up to 10 metadata indexes, and 50,000 namespaces per index on
  Paid ([limits](https://developers.cloudflare.com/vectorize/platform/limits/),
  [filtering](https://developers.cloudflare.com/vectorize/reference/metadata-filtering/)).
- **Usage pricing with a free tier.** Vectorize bills queried and stored
  vector dimensions: Paid includes 50 M queried and 10 M stored dimensions per
  month, then $0.01 per million queried and $0.05 per 100 M stored
  ([pricing](https://developers.cloudflare.com/vectorize/platform/pricing/)).
  Durable Objects bill requests ($0.15 per million past 1 M), duration
  ($12.50 per million GB-s past 400,000), and SQLite rows and storage
  ([pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/)).

### What you own on Cloudflare

- **Two writes, no transaction across them.** The SQLite row and the vector
  live in different products. If the upsert fails after the insert, the note
  is listed but not searchable until something retries. There is no log to
  replay to rebuild the index; the rows are the only record, and they hold
  text, not the vectors.
- **Search lags writes.** "Vectorize inserts are asynchronous… It typically
  takes a few seconds for inserted vectors to be available for querying."
  Mutations are applied in batches of up to 200,000 vectors or 1,000 updates;
  250,000 one-at-a-time inserts "could take at least an hour"
  ([insert best practices](https://developers.cloudflare.com/vectorize/best-practices/insert-vectors/)).
  On a freshly created index, this MVP's three upserts became searchable
  after 167 s. In an earlier run, `wrangler vectorize info` showed the first
  of three vectors processed about 60 s after the upserts and all three
  after about 3.5 minutes.
- **Metadata indexes must exist before the vectors.** Vectors upserted before
  a metadata index was created are not indexed for that property until they
  are upserted again.
- **History is your design problem.** The 30-day point-in-time restore rolls a
  whole object back; it does not answer "what did this note say last
  Tuesday" next to the current state.
- **`topK` caps.** 100 without values or metadata, 50 with
  `returnValues: true` or `returnMetadata: "all"`.
- **One object is one thread.** The soft limit is about 1,000 requests per
  second per object, so a hot entity is a hot spot.
- **The runtime is Cloudflare's.** `workerd` is open source; Vectorize,
  Durable Object storage and Workers AI are not portable to another host.

---

## Version 2: AllSource Core

### Shape

```mermaid
flowchart LR
  C[Client] --> S[Bun server, stateless]
  S -- ingestEvent / queryEvents / entityState --> Core[(AllSource Core\nWAL + Parquet + in-memory index)]
  S -- POST /api/v1/search/hybrid --> Core
  Core -. catch-up loop, 2 s .-> IDX[search index\nMiniLM-L6-v2 384d + keyword]
```

A user is an entity, `user:<id>`. Each note is a `note.added` event. Core keeps
the log, folds the entity's state, and indexes `payload.text` for search. The
server holds nothing and calls no model.

### Setup

```bash
# 1. Core with search built in (see "Limits" for why this is a self-hosted build)
cargo build --release -p allsource-core --features prime-full
ALLSOURCE_AUTH_DISABLED=1 ./target/release/allsource-core      # dev only; listens on :3900

# 2. The MVP, using the in-repo SDK (see "Limits")
(cd sdks/typescript && bun install && bun run build)
cd docs/articles/examples/notes-mvp-allsource
bun install
ALLSOURCE_URL=http://localhost:3900 bun run start              # :8787
bun ../smoke.ts http://localhost:8787
```

With auth on, set `ALLSOURCE_API_KEY` and `ALLSOURCE_TENANT` to the key's
tenant. With `ALLSOURCE_AUTH_DISABLED=1`, Core treats every caller as
`dev-tenant`, which is the example's default.

### The parts that matter

Core sits behind a gateway in the hosted deployment. Its data-plane routes
(`/api/v1/events`, `/api/v1/entities`) take the tenant from a `tenant_id` the
gateway injects after authenticating; the search routes take it from the
credential. Talking to a self-hosted Core directly, the server passes the SDK a
`fetch` that injects the tenant itself:

```ts
const withTenant: typeof fetch = (input, init) => {
  const url = new URL(String(input));
  if (init?.method === "POST" && url.pathname === "/api/v1/events") {
    init = { ...init, body: JSON.stringify({ ...JSON.parse(init.body), tenant_id: TENANT }) };
  } else {
    url.searchParams.set("tenant_id", TENANT);
  }
  return fetch(url, init);
};
const core = new AllSourceClient({ baseUrl: CORE_URL, apiKey: API_KEY, fetch: withTenant });
```

Without it, ingest lands in the `default` tenant and an unscoped query returns
nothing, which looks like data loss and is not.

Writing a note is one append:

```ts
const created = await core.ingestEvent({
  event_type: "note.added",
  entity_id: `user:${user}`,
  payload: { text, tags },
});
```

That event is the only write. The list, the count, the search index and every
past view are derived from it, so there is nothing to keep in step.

Listing and the past are the same query with and without `as_of`:

```ts
const res = await core.queryEvents({
  entity_id: `user:${user}`,
  event_type: "note.added",
  as_of: asOf,            // record-time instant; omit for now
});
```

Stats come from Core's fold of the entity:

```ts
const state = await core.entityState(`user:${user}`, { asOf });
// state.event_count, state.version, state.last_updated
```

Search goes through Core's hybrid route, scoped to the user's entity. The
TypeScript SDK has no search method yet, so the example calls the route with
`fetch`:

```ts
await fetch(`${CORE_URL}/api/v1/search/hybrid`, {
  method: "POST",
  headers: { "content-type": "application/json", authorization: `Bearer ${API_KEY}` },
  body: JSON.stringify({
    query, limit,
    event_type: "note.added",
    entity_id: `user:${user}`,
    semantic_weight: 0.7,
    keyword_weight: 0.3,
  }),
});
```

Hybrid search fuses the semantic and keyword rankings by rank. At the default
equal weights, `when is the code freeze` tied the invoice note (which shares
only "the" with the query, keyword rank 1) with the deploy-freeze note
(semantic score 0.523 against 0.081). Weighting semantic at 0.7 ranks the
right note first; pure vector search has no such knob to get wrong, and no
keyword recall either.

Edits and deletes would be `note.edited` and `note.deleted` events. The past
stays queryable without a second table, because the log is the table.

### What AllSource gives you

- **One write path.** An event is acknowledged once it is in the WAL (CRC32
  per record, fsync every 100 ms by default) and is later flushed to Parquet.
  The search index and the folded state are rebuilt from that log, so a lost
  index is a re-index, not lost data. Killing and restarting Core on the same
  data directory, the smoke user still had 3 notes at version 3, and search
  ranked the right note first about 9 s after the first request, model load
  and re-index included.
- **History by construction.** `as_of` (record time) and `as_of_valid`
  (valid time) work on every query and on `entityState`, for any event ever
  written, with no retention window.
- **Hybrid search without an embedding service.** Core embeds payload text
  in-process with all-MiniLM-L6-v2 (384 dimensions, via `fastembed`) and
  combines it with keyword scoring. `semantic_weight` and `keyword_weight` are
  per-query knobs.
- **Tenant isolation in the engine.** The search routes take the tenant from
  the credential and reject a body `tenant_id` that names another tenant
  (`apps/core/src/infrastructure/web/search_api.rs`).
- **Portable.** Core's community edition is Apache-2.0 and runs anywhere a
  Linux binary or container runs.

### What you own on AllSource

- **A server.** Core is a process with a disk. Self-hosting means you run it
  (the project deploys on Fly.io; Docker images exist for other hosts) and you
  plan replication, which is leader-follower WAL shipping
  ([design](../proposals/CORE_REPLICATION_DESIGN.md)). There is no global edge
  placement.
- **Search lags writes, too.** The index catches up with ingest on a
  two-second loop that starts on the first search request; the first search
  also loads the embedding model. The smoke test polls for this reason on
  both platforms. All three notes were searchable 2.0 s and 4.1 s after the
  writes in two runs.
- **One fixed embedding model by default.** 384-dimension MiniLM is small and
  fast but weaker than larger models on long or domain-specific text. The
  `prime-remote-embed` build feature routes embedding to an OpenAI- or
  Ollama-compatible endpoint instead.
- **Filters are coarse.** Event search filters by `event_type` and
  `entity_id`; there is no metadata filter language like Vectorize's.
- **Unmeasured at Vectorize's scale.** No published AllSource benchmark covers
  tens of millions of embedded events. Treat 20 M-vector workloads as
  untested.

---

## Side by side

| Concern | Cloudflare (DO + Vectorize + Workers AI) | AllSource Core |
|---|---|---|
| Unit of state | one Durable Object per entity, SQLite inside | one entity id, events in a shared log |
| Write | SQL row + vector upsert, two systems | one event append |
| Consistency of state | strong, single-threaded per object | append acknowledged after WAL write |
| Search visibility after write | asynchronous, batched; 167 s on a fresh index here | asynchronous, 2 s catch-up loop; 2.0 s and 4.1 s here |
| History | current rows; 30-day whole-object restore | every event, queryable `as_of` forever |
| Rebuild index from source | no source of vectors; re-embed from rows | re-index from the log |
| Embedding | you call a model (any up to 1,536 d) | in-process MiniLM 384 d, or a remote endpoint |
| Vector scale | 20 M vectors / index, documented | not benchmarked at that scale |
| Filtering | namespaces + metadata operators | tenant, entity, event type |
| Search modes | vector | hybrid vector + keyword |
| Operations | serverless, global | a process you run; hosted gateway without search |
| Lock-in | Cloudflare-only storage and index | Apache-2.0 core, self-hostable |
| Price model | per request, GB-s, rows, dimensions | your infrastructure |

---

## Which to pick

Pick **Cloudflare** when:

- the app is already on Workers and you want zero servers;
- each entity is independent and needs strongly consistent, low-latency state
  near its users (a chat room, a game lobby, a per-user agent session);
- you need a large vector index with metadata filters, a model of your choice,
  or more than a few million vectors;
- current state is all you need, and a 30-day restore covers your recovery
  story.

Pick **AllSource** when:

- you need to answer "what did we know, and when": audit, agent memory that
  explains itself, regulated workflows, debugging an agent's decision;
- you want one write path, so the index, the state and the history can never
  disagree;
- you want hybrid search over your events without running an embedding
  service;
- you need to run it on your own infrastructure or keep the option.

They also compose. A Durable Object can hold a live session while every
decision it makes is appended to AllSource as an event, so the session stays
on the edge and the record stays in a log you can query and replay.

---

## Limits of this comparison

- **The Cloudflare example was run end to end once** with `wrangler dev`
  (Wrangler 4.173.1): the Durable Object ran locally, Workers AI and a newly
  created Vectorize index ran remote in a real account. The smoke script
  passed; the index was deleted afterwards. It was not deployed to the edge.
- **The AllSource example was run end to end** against a local Core built
  with `--features prime-full` (debug build, auth disabled, macOS arm64): the
  smoke script passed 5 of 5 runs, and the restart check above passed once.
- **Indexing-lag numbers are a handful of samples**, one fresh Vectorize
  index and one local Core. They show the order of magnitude on day one, not a
  steady-state latency; Cloudflare documents "a few seconds" as typical.
- **Hosted AllSource does not serve search today.** The production Core image
  is built with `community` or `enterprise` plus `analytics`, without
  `prime-vectors` (`apps/core/Dockerfile`), and the Query Service gateway the
  SDK talks to has no route for `/api/v1/search/*`
  (`apps/query-service/lib/query_service_ex_web/router.ex`). The AllSource
  example therefore targets a self-hosted Core built with
  `--features prime-full`.
- **The npm SDK lags the repo.** `@allsourcedev/client` on npm is 0.23.1; the
  example uses `entityState` and `as_of`, which ship in 0.26.0
  (`sdks/typescript`). The example's `package.json` links the in-repo SDK until
  0.26.0 is published.
- **No request latency or throughput numbers.** Neither MVP was
  load-tested; the table compares documented limits and behaviour.
- **Pricing is Cloudflare's list price on 2026-12-15** and will change. The
  AllSource side has no list price for self-hosting; it is your hosting bill.
