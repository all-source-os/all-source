# allsource-embed

Private embedding service for Core's hosted event search
([ADR-023](../../docs/adr/023-hosted-event-search.md) §1). It runs Hugging Face
[text-embeddings-inference](https://github.com/huggingface/text-embeddings-inference)
(TEI) with `sentence-transformers/all-MiniLM-L6-v2`, the 384-dimension model the
self-hosted path embeds with, and answers OpenAI-compatible `POST /v1/embeddings`.

There is no source here: the app is the upstream image plus `fly.toml`.

| What | Pin |
|---|---|
| Image (Fly, linux/amd64) | `ghcr.io/huggingface/text-embeddings-inference:cpu-1.10.1@sha256:65757d88b73e0a897d63716e4069116e90789b3dd7524dab420133f175e3718f` (amd64 manifest `sha256:dea45f2894045c6679a26d2327944311ca89bc06e6f4eecfd160937ce63e1896`) |
| Image (local, linux/arm64) | `ghcr.io/huggingface/text-embeddings-inference:cpu-arm64-1.10.1@sha256:87deff984691099dd5339bfb9dea0da0cd70536915fd4b7369cc6fdf01163f81` |
| Model revision | `1110a243fdf4706b3f48f1d95db1a4f5529b4d41` (huggingface.co, `main` on 2026-12-15) |
| VM | `shared-cpu-2x`, 2048 MB, region `iad` |
| Volume | `embed_data`, 1 GB, at `/data` (model cache) |

TEI publishes no multi-arch CPU tag: `cpu-1.10.1` carries only linux/amd64 and
`cpu-arm64-1.10.1` only linux/arm64. Both are the same release.

Changing the model revision changes every vector. Core must re-index enrolled
tenants after such a change; do not bump it on its own.

## Contract

Request, at most 32 inputs (TEI's `max_client_batch_size`; 33 answers `422`):

```json
{"model": "sentence-transformers/all-MiniLM-L6-v2", "input": ["text", "..."]}
```

Response, one entry per input in input order:

```json
{"object": "list", "model": "...", "usage": {...},
 "data": [{"object": "embedding", "embedding": [384 floats], "index": 0}]}
```

Inputs past 256 tokens are truncated (`--auto-truncate`), not refused.

## Deploy

The owner approves the first deploy. From the repo root:

```bash
fly apps create allsource-embed --org allsource
fly volumes create embed_data --app allsource-embed --region iad --size 1 --yes
fly deploy --config apps/embed/fly.toml --no-public-ips
```

First boot downloads the model (87 MB) to the volume; the health check grace is
60 s.

## Verify

1. No public address. This prints no rows:

   ```bash
   fly ips list -a allsource-embed
   ```

2. Core reaches it over the private network and gets 384 values:

   ```bash
   fly ssh console -a allsource-core -C \
     "curl -s -H 'Content-Type: application/json' \
      -d '{\"model\":\"m\",\"input\":[\"probe\"]}' \
      http://allsource-embed.internal:8080/v1/embeddings" \
     | jq '.data[0].embedding | length'
   ```

   Expected output: `384`.

3. The machine is healthy: `fly status -a allsource-embed` shows the
   `health` check passing.

## Rollback

`fly apps destroy allsource-embed` removes the app and its volume. Until Core
sets `ALLSOURCE_EMBED_ENDPOINT` to this app, nothing depends on it.

## Throughput spike

Run on 2026-12-15 with the arm64 image above, locally in Docker, model at the
pinned revision.

```bash
docker run -d --name tei -p 18080:8080 -v "$PWD/tei-data:/data" \
  ghcr.io/huggingface/text-embeddings-inference:cpu-arm64-1.10.1@sha256:87deff984691099dd5339bfb9dea0da0cd70536915fd4b7369cc6fdf01163f81 \
  --model-id sentence-transformers/all-MiniLM-L6-v2 \
  --revision 1110a243fdf4706b3f48f1d95db1a4f5529b4d41 \
  --hostname :: --port 8080 --auto-truncate
```

| Check | Result |
|---|---|
| Batch of 32 | 32 entries, every embedding length 384, all finite, `index` 0..31 in order |
| 1,000 inputs, 32 per request, sequential | 23.8 s and 42.3 s (two runs) |
| 1,000 inputs, 4 requests in flight | 30.8 s |
| 33 inputs | `422 {"message":"batch size 33 > maximum allowed batch size 32","code":422,"type":"Validation"}` |
| One 2,000-word input | 200, one 384-length embedding |
| Router RSS after the runs | 271 MiB |

Limits of these numbers: the host was an Apple M2 Max (12 cores, Docker 8 GB)
running at load average 54 to 61 from other builds, so the times are a loose
upper bound and not a forecast for Fly. Inputs were ~20-token sentences. The
Fly `shared-cpu-2x` amd64 throughput is not measured here; time 1,000 embeds
from a Core machine after the first deploy before sizing the backfill.
