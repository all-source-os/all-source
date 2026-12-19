# AllSource vs. Cloudflare Vectorize + Durable Objects: One Event Engine or Three Primitives

*December 2026*

Published as [a blog post](https://www.all-source.xyz/blog/allsource-vs-cloudflare-vectorize-durable-objects)
with animated diagrams; their Markdy sources are in
[diagrams/cloudflare-comparison/](diagrams/cloudflare-comparison/).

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
  search. You call it through the hosted API at `api.all-source.xyz` or run it
  yourself, Cloudflare Containers included
  ([tried below](#allsource-on-cloudflare)), and your application is a thin
  stateless layer on top.

To make the comparison concrete, this article builds the same MVP on both: a
per-user notes service with semantic search, per-user stats, and an `as_of`
view of the past. Both versions expose an identical HTTP API, and one smoke
script checks either of them.

| | Cloudflare | AllSource |
|---|---|---|
| Source | [`examples/notes-mvp-cloudflare/`](examples/notes-mvp-cloudflare/) | [`examples/notes-mvp-allsource/`](examples/notes-mvp-allsource/) |
| Application code | 161 lines (`src/index.ts`) + 14 lines `wrangler.jsonc` | 131 lines (`src/server.ts`) |
| Stores you wire together | Durable Object SQLite, Vectorize, Workers AI | Core |
| Embedding model you call | yes (`@cf/baai/bge-base-en-v1.5`) | no, AllSource embeds `payload.text` |
| End-to-end check | [`examples/smoke.ts`](examples/smoke.ts) | same script |
| Verified here | smoke PASS, 1 run (`wrangler dev`, remote AI + Vectorize) | smoke PASS against `api.all-source.xyz` (2 runs, `@allsourcedev/client` 0.32.0 from npm); 5 of 5 runs and a restart on a self-hosted Core |

Cloudflare facts below come from Cloudflare's developer docs as read on
2026-12-15 and rechecked on 2026-12-19 (pages linked inline). AllSource facts come from this repository at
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
The Durable Object and its SQLite database are simulated locally, but every
Workers AI and Vectorize call from `wrangler dev` runs in your account and
bills at normal usage prices
([local development](https://developers.cloudflare.com/workers/local-development/)).
`wrangler dev --local` turns the remote calls off, and search with them.
Point-in-time restore has no local equivalent.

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
- **Deploy, roll back and test from one CLI.** `wrangler versions upload`
  and `wrangler versions deploy` split traffic between two versions by
  percentage; `wrangler rollback` returns to any of the last 100 versions,
  except across a Durable Object class migration; the Vitest plugin runs tests
  inside the Workers runtime
  ([gradual deployments](https://developers.cloudflare.com/workers/configuration/versions-and-deployments/gradual-deployments/),
  [rollbacks](https://developers.cloudflare.com/workers/configuration/versions-and-deployments/rollbacks/),
  [Vitest](https://developers.cloudflare.com/workers/testing/vitest-integration/)).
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
- **Usage pricing on a $5 base.** Workers Paid has a minimum charge of $5
  per account per month
  ([Workers pricing](https://developers.cloudflare.com/workers/platform/pricing/)).
  Vectorize bills queried and stored vector dimensions: Paid includes 50 M
  queried and 10 M stored dimensions per month, then $0.01 per million queried
  and $0.05 per 100 M stored
  ([pricing](https://developers.cloudflare.com/vectorize/platform/pricing/)).
  That page also lists a Free allowance (30 M queried, 5 M stored), while the
  Workers pricing page says Vectorize is currently Paid-only. Workers AI bills
  in neurons, 10,000 a day free and then $0.011 per 1,000; bge-base-en-v1.5
  comes to $0.067 per million input tokens
  ([pricing](https://developers.cloudflare.com/workers-ai/platform/pricing/)).
  Durable Objects bill requests ($0.15 per million past 1 M), duration
  ($12.50 per million GB-s past 400,000), and SQLite rows and storage
  ([pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/)).

### What you own on Cloudflare

- **Two writes, no transaction across them.** The SQLite row and the vector
  live in different products. If the upsert fails after the insert, the note
  is listed but not searchable until something retries. Cloudflare Workflows
  (Free and Paid plans) can run the insert and the upsert as durable steps
  with automatic retries, which closes that gap at the cost of a fourth
  product ([Workflows](https://developers.cloudflare.com/workflows/)). There is no log to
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

## Version 2: AllSource

### Shape

```mermaid
flowchart LR
  C[Client] --> S[Bun server, stateless]
  S -- "@allsourcedev/client, API key" --> G[api.all-source.xyz gateway]
  G -- "events, state, search" --> Core[(AllSource Core\nWAL + Parquet + in-memory index)]
  Core -. "event and query text, private network" .-> E[allsource-embed\nMiniLM-L6-v2, 384 d]
```

A user is an entity, `user:<id>`. Each note is a `note.added` event. AllSource
keeps the log, folds the entity's state, and indexes `payload.text` for search.
The server holds nothing and calls no model. The gateway authenticates the key
and scopes every call to its tenant, so the client never names a tenant.

### Setup

```bash
# An API key from all-source.xyz, then:
cd docs/articles/examples/notes-mvp-allsource
bun install
ALLSOURCE_API_KEY=ask_... bun run start      # :8787, talks to https://api.all-source.xyz
bun ../smoke.ts http://localhost:8787
```

`ALLSOURCE_URL` points the server at a self-hosted deployment instead; the
gateway (`apps/control-plane`) is what scopes requests to a tenant, so a
self-hosted setup runs it in front of Core as the hosted one does.

### The parts that matter

The client is the SDK and a key:

```ts
const core = new AllSourceClient({ baseUrl: "https://api.all-source.xyz", apiKey: API_KEY });
```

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

Search is one SDK call, scoped to the user's entity. Each hit carries the
event's payload, so the server renders results without a second read:

```ts
const { hits } = await core.searchHybrid({
  query, limit,
  eventType: "note.added",
  entityId: `user:${user}`,
  semanticWeight: 0.7,
  keywordWeight: 0.3,
});
// hits[i].payload.text, hits[i].score, hits[i].semantic_score
```

A tenant's first search enrolls it for indexing. Until its notes are indexed,
search answers `503 index_building` with `Retry-After: 2`, and the SDK waits
that out for up to 30 s. On a fresh tenant here, the first search got the 503
and results arrived 5 s later; once enrolled, new notes were searchable 0.4 s
and 0.5 s after the write.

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
  index is a re-index, not lost data. Killing and restarting a self-hosted Core
  on the same data directory, the smoke user still had 3 notes at version 3,
  and search ranked the right note first about 9 s after the first request,
  model load and re-index included.
- **History by construction.** `as_of` (record time) and `as_of_valid`
  (valid time) work on every query and on `entityState`, for any event ever
  written, with no retention window.
- **Hybrid search without running an embedding service.** Hosted AllSource
  embeds payload text with all-MiniLM-L6-v2 (384 dimensions) on an internal
  service no tenant text leaves; a self-hosted Core embeds in-process via
  `fastembed` or calls any OpenAI-compatible endpoint. Results combine semantic
  and keyword scoring, with `semanticWeight` and `keywordWeight` per query.
  The hosted run scored the deploy-freeze note at 0.523 semantic, the same as
  the self-hosted run.
- **Tenant isolation in the engine.** The gateway sets the tenant from the key,
  overwriting any `tenant_id` a caller sends, and Core re-checks every hit
  against the credential's tenant
  ([ADR-023](../adr/023-hosted-event-search.md)). Against the hosted API, a
  second tenant searching for the first tenant's notes got 0 hits, also when it
  sent the first tenant's id in the body.
- **Portable.** Core's community edition is Apache-2.0 and runs anywhere a
  Linux binary or container runs.

### What you own on AllSource

- **A region, unless you place it yourself.** Hosted AllSource runs in one
  Fly.io region (`iad`). Self-hosted Core runs wherever a Linux container
  runs, Cloudflare Containers included ([below](#allsource-on-cloudflare)),
  and you plan its durability: Core replicates by leader-follower WAL shipping
  ([design](../proposals/archived/CORE_REPLICATION_DESIGN.md)).
- **Search lags writes, too.** A tenant is indexed from its first search, and
  after that new events are indexed as they arrive. The smoke test polls for
  this reason on both platforms. Hosted: 5 s from a fresh tenant's first
  search to results, then 0.4 s and 0.5 s from write to searchable. Self-hosted
  debug build: 2.0 s and 4.1 s.
- **Index memory is capped.** Hosted search indexes at most 256 MiB per tenant
  (about 43,000 events of this size) and 1 GiB in total; a tenant over its cap
  gets partial results, flagged on each response.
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

## AllSource on Cloudflare

The two versions above are not exclusive. Core's community image is a Linux
container, and Cloudflare runs Linux containers. Two routes were tried on
2026-12-16, both locally; neither was deployed to Cloudflare.

**Route A: Core in a Cloudflare Container.** One container per tenant behind
a Durable Object, with a Worker in front that checks the key and sets the
tenant, the gateway's job
([example](examples/allsource-on-cloudflare-containers/)). Under
`wrangler dev`, the unchanged notes MVP passed the write, list, stats and
`as_of` checks. With the image alone, search fell back to keywords and ranked the wrong note
first. With Core's embedder pointed at Workers AI, the full smoke passed:

- **Semantic search.** Core calls an OpenAI-compatible embeddings endpoint.
  The Durable Object intercepts the container's requests to `embed.internal`
  and answers them from the Workers AI binding (`@cf/baai/bge-small-en-v1.5`,
  384 dimensions), so the container needs no internet access and no payload
  text leaves Cloudflare. Ranking and cross-user isolation passed 4 of 4 runs,
  with notes searchable 2.2–2.5 s after the first search.
- **Restart, failed.** Cloudflare documents that "All disk is ephemeral by
  default". After 3 events, destroying the container and reading again
  returned 0 events: the WAL went with the disk. Core replicates its WAL to
  followers over TCP, but it has no code that writes the WAL to object
  storage, so running it here for real needs a follower on persistent storage
  outside Cloudflare, or new code that ships the WAL to R2 and replays it.

First request to a healthy Core took 9–12 s from a cold image (amd64,
emulated); later cold starts took 1–3 s, in line with Cloudflare's documented
1–3 s.

**Route B: Core embedded in a Durable Object as WebAssembly.** Core has an
embedded build (`--no-default-features`) that runs in-process. Compiled for
`wasm32-unknown-unknown`, it hits three dependency blockers before reaching
Core's own code: `mimalloc` fails in its build script, `fs4` (file locks)
pulls in `errno`, which rejects the target, and Tokio's `full` feature pulls in
`mio`, which "is unsupported" on this target. Past those, Core writes its WAL
and Parquet files with `std::fs`, which a Worker does not provide. That is a
port, not a setting.

So today the answer to "can AllSource run on Cloudflare" is: as a container,
yes, with hybrid search through Workers AI, and data that lasts only as long
as the container until the WAL leaves it.

---

## Side by side

| Concern | Cloudflare (DO + Vectorize + Workers AI) | AllSource Core |
|---|---|---|
| Unit of state | one Durable Object per entity, SQLite inside | one entity id, events in a shared log |
| Write | SQL row + vector upsert, two systems | one event append |
| Consistency of state | strong, single-threaded per object | append acknowledged after WAL write |
| Search visibility after write | asynchronous, batched; 167 s on a fresh index here | asynchronous; hosted 5 s for a fresh tenant, then 0.4–0.5 s |
| History | current rows; 30-day whole-object restore | every event, queryable `as_of` forever |
| Rebuild index from source | no source of vectors; re-embed from rows | re-index from the log |
| Embedding | you call a model (any up to 1,536 d) | AllSource embeds with MiniLM 384 d |
| Vector scale | 20 M vectors / index, documented | not benchmarked at that scale |
| Filtering | namespaces + metadata operators | tenant, entity, event type |
| Search modes | vector | hybrid vector + keyword |
| Operations | serverless, global | hosted API in one region, or a container you run, on Cloudflare Containers too (ephemeral disk: WAL must be replicated off it) |
| Lock-in | Cloudflare-only storage and index | Apache-2.0 core, self-hostable, same image on any container host |
| Price model | $5/month Workers Paid base, then per request, GB-s, rows, dimensions, neurons | hosted plan (a search counts as one query), or your infrastructure |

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
on the edge and the record stays in a log you can query and replay. If the
whole stack has to live in one Cloudflare account, Core can run there as a
container with Workers AI embeddings; budget for getting the WAL off the
container, which that run did not have.

---

## Limits of this comparison

- **The Cloudflare example was run end to end once** with `wrangler dev`
  (Wrangler 4.173.1): the Durable Object ran locally, Workers AI and a newly
  created Vectorize index ran remote in a real account. The smoke script
  passed; the index was deleted afterwards. It was not deployed to the edge.
- **The AllSource example was run end to end against `api.all-source.xyz`**
  on 2026-12-16 with `@allsourcedev/client` 0.32.0 from npm and two trial
  tenants: the smoke script passed twice, and the cross-tenant checks above
  passed. Earlier, against a self-hosted debug build with `--features
  prime-full`, it passed 5 of 5 runs and the restart check passed once.
- **AllSource on Cloudflare was run only locally**, on 2026-12-16 and 17, with `wrangler dev`
  4.175.0 and Docker on Apple Silicon (amd64 emulated), Core 0.31.2. It was
  not deployed to Cloudflare, so edge cold starts, container limits under load
  and pricing were not measured. The WebAssembly route was compiled past three
  dependency blockers by gating each off in a scratch copy; the `std::fs`
  blocker is read from the code, not compiled.
- **Indexing-lag numbers are a handful of samples**: one fresh Vectorize
  index, and on AllSource two tenants with ten events each. They show the
  order of magnitude, not a steady-state latency; Cloudflare documents "a few
  seconds" as typical. A tenant with many events takes longer to index on its
  first search.
- **Archived events are not searched.** AllSource indexes the events Core
  holds resident; events moved to the cold archive are not in the index.
- **No request latency or throughput numbers.** Neither MVP was
  load-tested; the table compares documented limits and behaviour.
- **Pricing is Cloudflare's list price on 2026-12-19** and will change. The
  AllSource side has no list price for self-hosting; it is your hosting bill.
