# Skill and text storage in Core

Status: proposal, 2026-12-05; measured the same day. Evidence: [infra costs status 2026-12-04](../reports/2026-12-04-infra-costs-status.md),
[Core heap attribution](../reports/2026-11-13-core-heap-attribution.md),
[text storage measurements](../reports/2026-12-05-text-storage-measurements.md).

## Outcome of the measurements

The measurements reorder the proposal below.

| Step | Measured effect on Longhand's tenant | Decision |
|---|---|---|
| Parquet ZSTD instead of Snappy, all tenants | Payloads 3.1× smaller on disk; skill payloads 4.5× | **Do first.** One codec setting; no RAM change |
| Retention of read-model commits | `allsource.read_model.committed` is 39% of resident payload memory (1.30 GB, floor) for derived, rebuildable rows | **Shape next:** [read-model commit retention](READ_MODEL_COMMIT_RETENTION.md). Biggest single RAM item |
| Payloads as bytes, parsed lazily | Resident payloads 3.35 GB → 1.15 GB; 12.6 µs parse per event | **Spike.** Only fits if reads copy bytes and parsing is confined to filters and projections |
| Skill blob store (step 1) | At most 96 MB of RAM (2.9%); blobs compress worse than Parquet ZSTD (11.3 vs 6.5 MB) | **Not bet.** Cost does not justify it |
| Skill catalog as a manifest with `ETag`/304 (step 2) | 587 MB/day → ≤ 159 MB/day, likely under 5 MB/day; ≈ $0.35/month | Longhand's call; worth it for latency more than cost |

`team_queue.*` (44% of resident payload memory) is the other large item; its breakdown by event type is the
next measurement.

## Problem, measured

Longhand stores Claude skills (SKILL.md plus reference files) as event payloads, and reads them back
whole on every catalog call.

| Measure (7 days to 2026-12-04) | Value |
|---|---|
| Skill bytes through the gateway (`lh.skill_catalog` 4.11 GB, `skill` entity reads 1.30 GB, `lh.skill` 0.16 GB) | ≈ 5.6 GB, about 30% of Longhand's 18.5 GB |
| Catalog read size | ≈ 312 KB per call (`skill.*` prefix replay, `until=now`) |
| Skill entity read size | ≈ 384 KB per call |
| Egress dollars for all of it | ≈ $0.50/month |
| Core RAM | $96 of the $126.18/month Fly bill |
| Share of Core heap that is resident events | 91.85% (11-13 profile), 5,065 B/event |
| Event structures resident vs stored | 4.87 GB resident vs 378 MB stored on disk |

Skills are a large share of bytes but a small share of dollars. The dollars sit in Core's RAM, and Core's
RAM is mostly payloads held as parsed `serde_json::Value` trees (`apps/core/src/domain/entities/event.rs:35`)
for every event of every hydrated tenant. On disk the same payload is a JSON string in a Snappy Parquet
column (`apps/core/src/infrastructure/persistence/storage.rs:2095`, `:131`), roughly 13× smaller.

So there are two problems, and they need different fixes:

1. **Text is stored and shipped as whole copies.** Every skill version is a full copy in an event, and
   every catalog read re-sends every copy. A storage-format problem.
2. **Every payload is resident as a parsed tree.** An in-memory representation problem, for all
   tenants, not only skills.

Not measured yet: how much of Core's 4.87 GB of resident events are skill events. That number decides how
much RAM fix 1 alone returns.

## Research

Gemini and Perplexity were each given the same brief (2026-12-05) and reached the same design. Their
figures are model output with citations, not measurements on our data; every ratio below is to be
confirmed by the measurements at the end.

| Option | Fit for skills | Notes |
|---|---|---|
| Content-addressed blobs, BLAKE3 key, zstd body | **primary store** | One immutable object per file; exact-file dedup across versions; O(1) fetch; ideal HTTP caching. `blake3` (CC0/Apache-2.0) is mature. iroh-blobs adds verified range streaming but is heavier than needed. |
| zstd trained dictionaries (RFC 8878) | for small files | Helps files under ~16–32 KB; little gain above ~64 KB, where the file's own window dominates. Every reader needs the dictionary id. |
| zstd `--patch-from` / VCDIFF / git deltas | defer | Large wins on long edit chains, but a read must rebuild the base first, and a delta is not a self-contained HTTP resource. Rust VCDIFF crates are thin; `gix-pack` is mature. |
| Parquet with ZSTD instead of Snappy | **yes, engine-wide** | Better ratio on text; no cross-file dedup; poor point reads of one large cell. Cheap change in `storage.rs`. |
| Lance / Vortex | not for this | Good random access, but still store a full copy per version. Vortex figures are vendor-reported. Reconsider only for scans over millions of documents. |
| Arrow IPC | metadata only | Buffer-level zstd forces decompressing a whole batch to read one row. |
| Payload as bytes, parsed lazily (`bytes::Bytes`, `simd-json` borrowed, typed `#[serde(borrow)]`) | **yes, engine-wide** | Both sources put resident cost near the compressed or raw size instead of ~5 KB/event. `rkyv` is Rust-only, so not an open format. |
| HTTP: hash URLs, `ETag` = hash, `Cache-Control: immutable`, `Content-Encoding: zstd`; catalog as a manifest with `ETag`/304 | **yes** | Clients fetch only hashes they lack. IANA registers `zstd` and dictionary-compressed `dcz` content codings. |

## Proposal

### 1. A blob store inside Core

Core stays the database: blobs live in Core, on its volume, under its WAL and durability rules.

- `PUT /api/v1/blobs` stores bytes and returns `blake3:<hex>` plus size. Body stored zstd-compressed.
  Idempotent: the same bytes return the same hash.
- `GET /api/v1/blobs/{hash}` serves the body with `ETag: "<hash>"`,
  `Cache-Control: private, max-age=31536000, immutable`, and `Content-Encoding: zstd` (gzip fallback).
- **Scope blobs by tenant.** A global dedup store lets one tenant probe whether another holds a given
  file. Dedup within a tenant is enough here: the duplication is across versions of the same skill.
- A payload refers to a blob as `{"$blob": "blake3:<hex>", "size": <n>, "media_type": "text/markdown"}`.
- Blob storage: append-only blob segments on the Core volume, indexed by hash. Blobs are not resident in
  the heap; a bounded LRU holds hot ones. An object-store tier (Tigris) can sit behind it later for cold
  blobs, still owned by Core.
- Garbage: a blob is live while any retained event refers to it. Erasure and retention already rewrite
  archives (`docs/runbooks/BOUNDED_ARCHIVE_REPACK.md`, scoped offline erasure); blob sweeping joins that
  path.

### 2. A catalog that sends names and hashes, not text

A read-model, folded in the Query Service per the per-tenant read-model rule in `CLAUDE.md`, holds each
skill's current version: `skill_id`, `version`, `updated_at`, and each file's hash and size. Served with
an `ETag` of the manifest hash, so an unchanged catalog answers 304. Longhand fetches only blobs whose
hash it does not hold, and caches them forever.

### 3. Payloads as bytes in memory, for every tenant

Keep each event's payload as the JSON bytes it arrived as, and parse on demand: payload filters, projections
and `entity_snapshots` parse when they need a field. Switch Parquet compression from Snappy to ZSTD. This is
the change aimed at the $96; it touches every read path that inspects payloads, so it is the riskiest of the
three.

### Migration, transparent to current clients

- **Reads resolve references inline by default.** Existing clients keep receiving the full payload they
  receive today, byte for byte; a client opts into references (`?blobs=ref`) to get the egress win. Old
  Longhand releases keep working unchanged.
- **New writes:** Core extracts string fields above a size threshold from configured event-type prefixes
  (`skill.` first) into blobs at ingest, and stores the reference. Event id, version and timestamps are
  unchanged.
- **Existing events:** an offline repack, on the same machinery as erasure, moves large fields of old
  events into blobs. The resolved payload must equal the original exactly; the repack verifies that per
  event before it swaps a segment.
- **Longhand:** moves the catalog to the manifest and blob fetches. Until it does, the RAM win from step 1
  still applies and the egress win does not.

## Confidence

| Piece | Tier | What would move it up |
|---|---|---|
| Blob store + manifest serving | `sand` | M1 and M2 below. The design is known; the threshold and the share of RAM it frees are not. |
| Inline-resolve migration | `sand` | Agreeing the reference shape and the exact-equality check with Longhand. |
| Payload bytes engine-wide | `water` | M4: a spike on the `heap_replay` fixture from the 11-13 report. Payload filters and projections parse on every read today; their CPU cost after the change is unmapped. Core averaged 1.2% CPU busy over the last 7 days. |
| Deltas, Lance, Vortex | not bet | Only if M2 shows whole-file blobs miss the target. |

## Measurements to run first

1. **M1, skill share of Core RAM.** Resident bytes and event count by event-type prefix for Longhand's
   tenant, from Core's resident ledger or a hydrate-only probe of its archive. Decides whether step 1
   frees gigabytes or megabytes.
2. **M2, corpus.** On a snapshot of Longhand's `skill.*` events: raw bytes; Snappy; zstd 3/9/19; zstd with
   a 64 KiB trained dictionary for files under 32 KB; unique bytes after BLAKE3 dedup; zstd `--patch-from`
   between consecutive versions as a reference point.
3. **M3, egress replay.** Replay a day of `lh.skill_catalog` and `skill` entity reads against a manifest +
   blob prototype: share of 304s, share of hashes already cached by the client, bytes before and after.
4. **M4, heap.** The `heap_replay` fixture with payloads as `Bytes` plus lazy parse against today's `Value`:
   steady live heap, and read latency for payload-filtered queries.

## Sources

- Gemini (Google), 2026-12-05, conversation "Rust Event Store Optimization", and Perplexity, 2026-12-05,
  same brief. Both cite: RFC 8878 (zstd and dictionaries), RFC 9110 (ETag, Content-Encoding), the IANA HTTP
  content-coding registry (`zstd`, `dcz`), the Lance file-format paper and docs, the Vortex project, iroh-blobs
  docs, the git pack-format docs, and the `simd-json` and Arrow docs.
- Not checked: any compression ratio or speed figure from either source; Vortex's vendor benchmarks; crate
  versions they quoted; how Longhand builds its skill payloads (its source was not on this machine).
