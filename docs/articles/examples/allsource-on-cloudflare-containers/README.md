# AllSource Core on Cloudflare Containers

Runs the unchanged AllSource Core community image in a
[Cloudflare Container](https://developers.cloudflare.com/containers/), one
container per tenant behind a Durable Object. A Worker in front checks the API
key and sets `tenant_id` on every request, the job the hosted gateway does at
`api.all-source.xyz`, so the
[notes MVP](../notes-mvp-allsource/) runs against it without code changes.
Core embeds event text through Workers AI, so semantic search works and no
payload text leaves Cloudflare.

```
notes app ──HTTP──▶ Worker (key check, tenant_id) ──▶ Durable Object ──▶ Core container :3900
                                                                              │
                         Workers AI (bge-small-en-v1.5) ◀── EmbedProxy ◀── http://embed.internal
```

Core's remote embedder (`ALLSOURCE_EMBED_ENDPOINT`) speaks the OpenAI
embeddings API. The Durable Object intercepts the container's outbound HTTP to
`embed.internal` and hands it to `EmbedProxy`, which answers from the Workers
AI binding. `@cf/baai/bge-small-en-v1.5` returns 384 dimensions, the size Core
indexes. The container itself has no internet access.

Written for the comparison
[AllSource vs. Cloudflare Vectorize + Durable Objects](../../cloudflare-vectorize-durable-objects-comparison.md#allsource-on-cloudflare).

## Run it locally

Needs Docker (the image is linux/amd64; on Apple Silicon it runs emulated),
Bun, and `wrangler login`: the AI binding calls Workers AI in your account even
under `wrangler dev`.

```bash
cp .dev.vars.example .dev.vars        # ALLSOURCE_KEY: "ask_" + a long random string
bun install
bun run dev                           # Worker on http://localhost:8797

# second terminal: the notes MVP, pointed at the Worker
cd ../notes-mvp-allsource
ALLSOURCE_URL=http://localhost:8797 ALLSOURCE_API_KEY=<same key> bun run start

# third terminal
cd ../notes-mvp-allsource && bun run smoke
```

`POST /__stop` with the same bearer key destroys the container, which is how
the restart check below was run. The Worker logs one `[embed]` line per
embedding batch.

## What was measured

Local runs with `wrangler dev` 4.175.0, OrbStack and the image pinned in
`Dockerfile` (Core 0.31.2), on 2026-12-16 and 2026-12-17. Not deployed to
Cloudflare: Containers need the Workers Paid plan.

| Check | Result |
|---|---|
| First request to a healthy Core | 9–12 s from a cold image (amd64 emulated); 1–3 s on later cold starts |
| Request without the key | 401 from the Worker |
| Smoke: write 3 notes, list, stats, `as_of` | pass |
| Smoke: semantic ranking and cross-user isolation | pass, 4 of 4 runs; notes searchable 2.2–2.5 s after the first search |
| Without the embedder (first version of this example) | search fell back to keywords and ranked the wrong note first |
| Restart: 3 events, `/__stop`, read again | **data gone**: 0 events |

## Gaps before this is production

- **Container disk is ephemeral.** Cloudflare documents that "All disk is
  ephemeral by default". Core's WAL and Parquet files live on that disk, so a
  stopped container loses every event. A durable setup needs the WAL off the
  container and replayed on start. Core already ships its WAL to followers over
  TCP (`ALLSOURCE_REPLICATION_ENABLED`, port 3910;
  [design](../../../proposals/archived/CORE_REPLICATION_DESIGN.md)), but a
  follower in another ephemeral container has the same problem, so the follower
  must run on persistent storage outside Cloudflare. Core has no code that
  writes the WAL to object storage: its only `object_store` user is the cold
  tier (`cold-tier-s3`), which archives events past their retention TTL. Neither
  route was tried here.
- **Single instance per tenant.** A Durable Object gives one container per
  name; there is no replica to fail over to.
- **Workers AI is billed per use.** Each embedded event and each search query
  is a Workers AI call. Past 10,000 free neurons a day, bge-small-en-v1.5 costs
  $0.020 per million input tokens
  ([pricing](https://developers.cloudflare.com/workers-ai/platform/pricing/)).
- **Containers bill while they run.** Billing is per 10 ms of running time:
  memory and disk by the provisioned size, CPU by actual use. Workers Paid
  includes 25 GiB-hours of memory, 375 vCPU-minutes and 200 GB-hours of disk a
  month; each container also runs behind its own Durable Object
  ([pricing](https://developers.cloudflare.com/containers/pricing/)). None of
  this was measured here.

## Embedding Core in a Worker instead

The other route compiles Core's embedded build (`--no-default-features`) to
WebAssembly and runs it inside a Durable Object. It does not compile. Checked
with each blocker gated off in a scratch copy to find the next:

```bash
cargo check -p allsource-core --lib --no-default-features --target wasm32-unknown-unknown
```

1. `mimalloc` (a non-optional dependency) fails in the `libmimalloc-sys`
   build script.
2. `fs4`, which Core uses for file locks and free-space checks, pulls in
   `rustix` → `errno`: "The target OS is "unknown" or "none", so it's
   unsupported by the errno crate."
3. `tokio` with the `full` feature pulls in `mio`: "This wasm target is
   unsupported by mio."

The compiler had not reached Core's own source at that point. Past these,
the event store writes its WAL and Parquet files with `std::fs`, which on
`wasm32-unknown-unknown` compiles but fails at runtime. That route is a port,
not a configuration change.
