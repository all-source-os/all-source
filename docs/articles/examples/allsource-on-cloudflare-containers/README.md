# AllSource Core on Cloudflare Containers

Runs the unchanged AllSource Core community image in a
[Cloudflare Container](https://developers.cloudflare.com/containers/), one
container per tenant behind a Durable Object. A Worker in front checks the API
key and sets `tenant_id` on every request, the job the hosted gateway does at
`api.all-source.xyz`, so the
[notes MVP](../notes-mvp-allsource/) runs against it without code changes.

```
notes app ──HTTP──▶ Worker (key check, tenant_id) ──▶ Durable Object ──▶ Core container :3900
```

Written for the comparison
[AllSource vs. Cloudflare Vectorize + Durable Objects](../../cloudflare-vectorize-durable-objects-comparison.md#allsource-on-cloudflare).

## Run it locally

Needs Docker (the image is linux/amd64; on Apple Silicon it runs emulated) and Bun.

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
the restart check below was run.

## What was measured

Two runs with `wrangler dev` 4.175.0, OrbStack and the image pinned in
`Dockerfile` (Core 0.31.2): the spike on 2026-12-16, and the code in this
directory on 2026-12-17, with the same results. It was not deployed to
Cloudflare: Containers need the Workers Paid plan.

| Check | Result |
|---|---|
| First request to a healthy Core | 9 s (image boot, amd64 emulated); 1–3 s on later cold starts |
| Smoke: write 3 notes, list, stats, `as_of` | pass: 3 notes, stats 3, `as_of` 1 |
| Smoke: semantic ranking | **fail**: the image has no embedder, search is keyword-only and ranked the invoice note first |
| Restart: 3 notes at version 3, `/__stop`, read again | **data gone**: 404 for the entity, 0 notes |

## Gaps before this is production

- **Container disk is ephemeral.** Cloudflare documents that "All disk is
  ephemeral by default". Core's WAL and Parquet files live on that disk, so a
  stopped container loses every event. A durable setup needs the WAL off the
  container and replayed on start. Core already ships its WAL to followers over
  TCP (`ALLSOURCE_REPLICATION_ENABLED`, port 3910;
  [design](../../../proposals/archived/CORE_REPLICATION_DESIGN.md)), but a
  follower in another ephemeral container has the same problem, so the follower
  must run on persistent storage outside Cloudflare, or the WAL must go to R2.
  The `cold-tier-s3` feature archives compacted events to S3-compatible
  storage such as R2, but it does not cover the WAL tail. Neither was tried
  here.
- **Semantic search needs an embedder.** The community image builds with
  `search-remote-embed`, which calls an OpenAI-compatible endpoint set in
  `ALLSOURCE_EMBED_ENDPOINT`. Pointing it at Workers AI
  (`@cf/baai/bge-small-en-v1.5`, 384 dimensions) or at a second container
  running an embedding server was not made to work in this run.
- **Single instance per tenant.** A Durable Object gives one container per
  name; there is no replica to fail over to.

## Embedding Core in a Worker instead

The other route, compiling Core's embedded build
(`--no-default-features`) to WebAssembly and running it inside a Durable
Object, does not compile today:

```bash
cargo check -p allsource-core --no-default-features --target wasm32-unknown-unknown
# fails in the libmimalloc-sys build script
```

Past the allocator, the embedded build uses `tokio::task::spawn_blocking` and
`std::fs`, neither of which exists in a Worker. That route is a port, not a
configuration change.
