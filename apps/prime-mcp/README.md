# allsource-prime

Unified agent memory engine — vectors + graph + events in one binary.

MCP server (stdio) and HTTP REST API for AI agents that need persistent, cross-domain memory with temporal reasoning.

- MCP Registry: `mcp-name: io.github.all-source-os/allsource-prime`

## Install

```bash
cargo install allsource-prime
```

## Quick Start — Claude Code (project-scoped)

From the project directory you want Prime available in:

```bash
cn prime setup
```

That writes a `.mcp.json` at the project root pointing at your installed
`allsource-prime` and a per-project data dir (`<project>/.chronis/prime/`).
The next `claude` session in that directory surfaces the
`mcp__prime__*` tools automatically — no JSON hand-editing, no bearer
tokens. Re-running is idempotent and preserves any other MCP entries
already configured for the project.

`cn` ships with chronis (`cargo install chronis`). If you don't use
chronis, the same `.mcp.json` shape works — see the Claude Desktop
example below for the equivalent JSON.

## Quick Start — MCP (Claude Desktop)

Add to `~/.claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "prime": {
      "command": "allsource-prime",
      "args": ["--data-dir", "~/.prime/memory"]
    }
  }
}
```

Use cases built on this (agent memory across sessions, a skill hub, a planning
flow on chronis) and their downloadable skills:
[`docs/use-cases/agent-skills`](../../docs/use-cases/agent-skills/README.md).

Restart Claude Desktop. You now have 23 `prime_*` tools, including:

| Tool | Description |
|------|-------------|
| `prime_add_node` | Create a node (person, concept, project...); `supersedes` retires older nodes, and the result lists `similar` existing nodes |
| `prime_add_edge` | Create a relationship between nodes; relation `supersedes` makes recall return the source instead of the target ([ADR-028](../../docs/adr/028-prime-supersedes-edges.md)) |
| `prime_neighbors` | Find connected nodes (1-hop or multi-hop BFS) |
| `prime_search` | Find nodes by type |
| `prime_shortest_path` | Find shortest path between two nodes, with each hop's relation and direction (`direction`: `both` by default, `outgoing`, `incoming`) |
| `prime_forget` | Soft-delete a node (preserved in history) |
| `prime_history` | Full audit trail for any entity |
| `prime_stats` | Graph statistics, and whether this server can write (`writable`, `writer_pid`) |
| `prime_embed` | Store a vector embedding |
| `prime_similar` | Find similar embeddings |
| `prime_recall` | Hybrid recall: vectors + graph + temporal |
| `prime_index` | Compressed knowledge index (for system prompt injection) |
| `prime_context` | Combined retrieval: index + vectors + graph |

## Quick Start — HTTP

```bash
allsource-prime --mode http --port 3905 --data-dir ~/.prime/memory
```

The server listens on `127.0.0.1` unless `--host` (or `PRIME_HOST`) says
otherwise; the Docker image sets `PRIME_HOST=::`. Set `PRIME_API_KEY` before
binding anything other than loopback.

```bash
# Create a node
curl -X POST http://localhost:3905/api/v1/prime/nodes \
  -H 'Content-Type: application/json' \
  -d '{"type": "person", "properties": {"name": "Alice", "role": "engineer"}}'

# Get stats
curl http://localhost:3905/api/v1/prime/stats
```

In HTTP mode the binary also serves a self-contained, offline graph viewer at
`http://localhost:3905/api/v1/prime/graph.html` (logged on startup) — open it
in a browser to see your local memory as a bubble graph + detail list, no
account or network required.

## Several sessions on one memory

A stdio client such as Claude Code starts its own `allsource-prime` per
session. Only one process can own a `--data-dir`: the first holds
`prime.lock`, and every other one opens the same memory as a **read-only
replica** that serves reads and fails every write. A replica says so before
the first write: `initialize` carries an `instructions` notice, `tools/list`
marks each tool that writes the local store as unavailable, and `prime_stats`
reports `"writable": false` with the owner's `writer_pid`. Every tool also
carries the standard MCP `readOnlyHint` annotation.

To let every session write to one shared memory, run a single writer in HTTP
mode and point the clients at its MCP endpoint instead of starting a stdio
server each:

```bash
allsource-prime --mode http --port 3905 --data-dir ~/.prime/memory
```

```json
{
  "mcpServers": {
    "prime": { "type": "http", "url": "http://localhost:3905/mcp" }
  }
}
```

A per-project data dir (what `cn prime setup` writes) avoids the contention
too, at the cost of one memory per project.

## Sync configuration

Set `--sync-to` and a credential together to sync local events to AllSource Core,
or use `PRIME_SYNC_TO` and the matching environment variables. Omit both to run
locally without sync. The credential is one of:

- **A registered client key (preferred).** An AllSource operator registers the
  public half of a P-256 key on your tenant
  ([`docs/runbooks/CLIENT_KEY_ROTATION.md`](../../docs/runbooks/CLIENT_KEY_ROTATION.md))
  and gives you the client id and kid. Pass `--client-signing-key` (a PKCS#8 PEM,
  or a path to one), `--client-id`, `--client-tenant-id` and `--client-kid`, or set
  `ALLSOURCE_CLIENT_SIGNING_KEY`, `ALLSOURCE_CLIENT_ID`, `ALLSOURCE_TENANT_ID` and
  `ALLSOURCE_CLIENT_KID`. `--assertion-audience` / `ALLSOURCE_ASSERTION_AUDIENCE`
  defaults to `https://api.all-source.xyz`. Every push and every `email.*` pull
  then carries a fresh 60-second ES256 assertion from the `allsource` SDK's
  `Es256AssertionProvider`, sent as `Authorization: Bearer` only, and
  `--api-key` is ignored. Prime refuses to start if the key is unreadable or one
  of the three ids is missing. The `ALLSOURCE_CLIENT_*` variables are the ones
  `allsource-mcp` reads; Prime reads them only when `--sync-to` is set.
- **A tenant API key**: `--api-key` or `PRIME_API_KEY`, from
  https://www.all-source.xyz/connect. When an MCP client starts Prime, put the
  key in the server's `env` as `PRIME_API_KEY`, never in `args`: arguments are
  visible to every user in the process list (`ps`).

```json
{
  "mcpServers": {
    "prime": {
      "command": "allsource-prime",
      "args": ["--data-dir", "~/.prime/memory", "--sync-to", "https://api.all-source.xyz"],
      "env": { "PRIME_API_KEY": "<tenant key>" }
    }
  }
}
```

API keys minted by the old onboarding flow (HS256 keys with no registration
record) stop working once the gateway's `ALLSOURCE_LEGACY_KEY_SUNSET` passes:
sync then fails with `401` and reason `legacy_key_sunset`. Dashboard-created keys
and registered client keys keep working.

The Claude Desktop extension (`.dxt`) exposes the client key as optional
settings next to the API key.

`--sync-interval-ms` sets the flush interval in milliseconds. It defaults to
`1000` and must be at least `1`. `PRIME_SYNC_INTERVAL_MS` supplies the same
setting; an explicit CLI value takes precedence over the environment.

Zero, negative, malformed, and overflowing interval values produce a CLI parse
error (exit code `2`) before Prime opens its data store, in every mode. Zero
does not disable sync. `--help` and `--version` exit without opening a store,
including when `PRIME_SYNC_INTERVAL_MS` is invalid.

## Auto-Inject (zer0dex-style)

Pre-inject a compressed knowledge index into every agent conversation:

```bash
allsource-prime --data-dir ~/.prime/memory --auto-inject --auto-inject-max-tokens 1000
```

Exposes `prime://auto-context` as an MCP resource — the agent's system prompt automatically includes a token-efficient summary of everything it knows, organized by domain with cross-references.

## What Makes This Different

| Feature | zer0dex | Mem0 | Letta | **AllSource Prime** |
|---------|---------|------|-------|---------------------|
| Compressed index | Manual markdown | No | No | **Auto-generated** |
| Temporal queries | No | No | No | **Full time-travel** |
| Provenance | No | No | Partial | **Immutable event audit** |
| Cross-domain recall | 80% | ~50% | ~37% | **80%+** |
| Offline/embedded | Yes | No | No | **Yes + sync** |
| Latency | 70ms | Variable | Variable | **12μs** |

## Architecture

```
┌─────────────────────────────────────────────┐
│              AllSource Prime                 │
│                                              │
│  Graph    Vectors    Temporal    Compressed   │
│  Nodes    HNSW       History    Index        │
│  Edges    Embed      Time-travel Cross-refs  │
│           Similar    Diff                    │
│                                              │
│  ┌──────────────────────────────────────┐   │
│  │         AllSource Core Engine         │   │
│  │  WAL + Parquet + DashMap + HLC + CRDT │   │
│  │  469K events/sec │ 12μs queries       │   │
│  └──────────────────────────────────────┘   │
└─────────────────────────────────────────────┘
```

## How it stores and embeds

**Storage.** Prime is an AllSource event store, not a separate database. Every
mutation — node, edge, vector, schema, soft-delete — appends an immutable event
to the WAL and is replayed by projections that hold the queryable state:

| Event                  | Emitted by                                | Indexed by                                                        |
|------------------------|-------------------------------------------|-------------------------------------------------------------------|
| `prime.node.created`   | `prime_add_node`                          | `NodeState`, `NodeTypeIndex`, `DomainIndex`                       |
| `prime.node.updated`   | `prime.update_node`                        | `NodeState`                                                       |
| `prime.node.deleted`   | `prime_forget`                            | `NodeState` (soft-delete)                                         |
| `prime.edge.created`   | `prime_add_edge`                          | `AdjacencyList`, `ReverseIndex`, `CrossDomain`, `GraphStats`      |
| `prime.edge.deleted`   | cascade from `prime_forget`                | `AdjacencyList`, `ReverseIndex`                                   |
| `prime.vector.stored`  | `prime_embed`                             | `VectorIndex` (HNSW via `instant-distance`)                       |
| `prime.vector.deleted` | `prime.delete_vector`                      | `VectorIndex`                                                     |

Durability comes from AllSource Core: WAL with CRC32 checksums and configurable
fsync, periodic Snappy-compressed Parquet snapshots, and projection checkpoints.
Use `prime_history` on any entity to see the full audit trail; use the time-
travel projections (`get_node_as_of`) for point-in-time reads.

**Embeddings.** Embeddings are computed **in-process** via
[`fastembed`](https://crates.io/crates/fastembed) (pure-Rust ONNX runtime).
Default model is `AllMiniLML6V2` — 384 dims, ~25 MB, auto-downloaded into the
fastembed cache on first call. **No external embedding service is required.**

That means `prime_embed` and `prime_recall` accept either a precomputed
`vector` *or* plain `text`; if you pass `text` alone the server embeds it
in-process before storing or searching. Same for the HTTP endpoints:

```bash
# Store via text only — server embeds
curl -X POST http://localhost:3905/api/v1/prime/vectors \
  -H 'Content-Type: application/json' \
  -d '{"id": "node:concept:abc", "text": "agents need persistent memory"}'

# Search via text only — server embeds the query
curl -X POST http://localhost:3905/api/v1/prime/vectors/search \
  -H 'Content-Type: application/json' \
  -d '{"text": "what do I know about memory?", "top_k": 5}'
```

Pass `vector` instead of (or alongside) `text` if you already have an
embedding from a different model — Prime won't re-embed when `vector` is set.
The first text-embedding call in a process pays the model download; subsequent
calls take ~1–3 ms.

### Offline embeddings (no network on first use)

**A default build already works offline** — `prime-bundled-model` is on by
default, so the weights are baked into the binary and the embedder never touches
the network. That covers `cargo install allsource-prime` and the Claude Desktop
`.dxt`, which ships the model alongside its binaries and points at it with
`PRIME_EMBED_MODEL_DIR`.

A build with `--no-default-features` (which is what the release tarballs are,
to keep them small) downloads the model from HuggingFace **on first use**, so
behind a proxy, on a flight, or in a region where HF is blocked it fails the
*first* `prime_embed`/`prime_recall` with an actionable error. Three ways to
make that build offline too:

1. **Warm the cache ahead of time.** Run once where network is available:

   ```bash
   allsource-prime --data-dir ~/.prime/memory --mode warm
   ```

   This downloads the model, verifies a real embed, and exits 0 (non-zero if the
   model can't load — good as a CI canary on a fresh, cache-less container). After
   this, embeds work offline from the fastembed cache.

2. **Vendor the model and point at it.** Copy the five files from the fastembed
   cache snapshot dir (`model.onnx`, `tokenizer.json`, `config.json`,
   `special_tokens_map.json`, `tokenizer_config.json`) somewhere stable and set:

   ```bash
   export PRIME_EMBED_MODEL_DIR=/path/to/vendored/all-MiniLM-L6-v2
   ```

   Prime loads straight from disk — **zero network access**, ever.

3. **Bring your own vector.** Skip the in-process embedder entirely: compute a
   384-dim `all-MiniLM-L6-v2` embedding yourself and pass `vector` to
   `prime_embed` / `prime_recall`. ~10 lines of `sentence-transformers`:

   ```python
   from sentence_transformers import SentenceTransformer
   m = SentenceTransformer("all-MiniLM-L6-v2")
   vector = m.encode("test facet").tolist()  # 384 floats
   # prime_embed({ "id": "node:insight:…", "vector": vector })
   ```

**Cache & proxy knobs:** `FASTEMBED_CACHE_DIR` overrides the cache location
(default `.fastembed_cache/`). `HF_HOME` and `HF_ENDPOINT` (mirror URL) are
honored by fastembed for the download path. A stale/partial download is fixed by
deleting the cache dir and retrying.

### Bundled model — the default (`prime-bundled-model`)

On by default. The model is baked into the binary, so the embedder works fully
offline at runtime with no warm step, no `PRIME_EMBED_MODEL_DIR`, no first-use
fetch.

```bash
cargo build --release                      # bundled: ~138 MB binary
cargo build --release --no-default-features # unbundled: ~51 MB, fetches on first use
# offline build: vendor the 5 files once and skip the build-time HF download
ALLSOURCE_PRIME_MODELS_SRC=/path/to/vendored cargo build --release
```

The weights (86 MB) are fetched once at **build** time by the
[`allsource-prime-models`](../../crates/allsource-prime-models) crate and
`include_bytes!`'d. Runtime never touches the network for the model.

The released tarballs and the `.dxt` are built `--no-default-features`: baking
86 MB into each of two platform binaries would put the model in the bundle
twice. The `.dxt` ships it once under `server/model/` instead and sets
`PRIME_EMBED_MODEL_DIR` in its manifest, which is embedder precedence step 2 —
so a Desktop install is offline-capable at ~129 MB rather than ~220 MB.

### Remote / pluggable embedder (`prime-remote-embed`)

Route text→vector to an external embeddings endpoint instead of the in-process
model — useful to share one embedder fleet-wide, or to sidestep the HF fetch
entirely by pointing at a local Ollama.

```bash
cargo build --release --features prime-remote-embed
```

| Env | Meaning |
|-----|---------|
| `PRIME_EMBED_ENDPOINT` | Embeddings URL. When set, the remote backend is used. |
| `PRIME_EMBED_PROTOCOL` | `openai` (default) or `ollama`. |
| `PRIME_EMBED_MODEL` | Model name sent in the request (default `all-minilm`). |
| `PRIME_EMBED_API_KEY` | Optional bearer token. |

```bash
# Local Ollama — no HuggingFace, no proxy headaches:
export PRIME_EMBED_ENDPOINT=http://127.0.0.1:11434/api/embeddings
export PRIME_EMBED_PROTOCOL=ollama
export PRIME_EMBED_MODEL=all-minilm

# OpenAI-compatible:
export PRIME_EMBED_ENDPOINT=https://api.openai.com/v1/embeddings
export PRIME_EMBED_API_KEY=sk-…
export PRIME_EMBED_MODEL=text-embedding-3-small
```

The HTTP client honors `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY`.
The endpoint is probed once at startup (fail-fast with an actionable error). Note
that the embedding **dimension must stay consistent for a given `--data-dir`** —
don't switch between a 384-dim model and a 1536-dim one against existing vectors.

## License

Apache-2.0
