# Text storage measurements (2026-12-05)

The four measurements gating [Skill and text storage in Core](../proposals/SKILL_TEXT_STORAGE.md), run on
Longhand's tenant (`onboard-control-plane-at-technical-leaders-com`).

## Result

- **Skills are 2.9% of the tenant's resident payload memory** (96 MB of 3.35 GB). A skill blob store would
  free at most that, and about $0.35/month of egress.
- **Two event families hold 83%:** `team_queue.*` 1.49 GB (44%) and `allsource.read_model.committed`
  1.30 GB (39%). The second is Core's own read-model machinery: consumer-folded rows committed through
  `PUT /api/v1/read-models/{name}` are kept as ordinary tenant events, and every one stays resident.
  Neither family holds long text; both are structured JSON.
- **Parquet with ZSTD instead of Snappy shrinks the tenant's payloads 3.1× on disk** (180.3 MB → 57.5 MB),
  and skill payloads 4.5× (29.5 MB → 6.5 MB). That beats content-addressed zstd blobs for skills
  (11.3 MB), because Parquet pages compress neighbouring versions together.
- **Keeping payloads as JSON bytes instead of parsed trees cuts resident payload memory 2.9×** (3.35 GB
  → 1.15 GB), or 23.7× if kept zstd-compressed (141 MB). Parsing costs 12.6 µs per event, so this only
  works if most reads return bytes without parsing them.

## Method

- **Data:** the tenant's Parquet archive copied read-only from the Core volume
  (`fly ssh sftp get`, 200,451,722 bytes, 34 files), snapshots up to 2026-12-05 ~11:30Z. The WAL tail
  was not copied. Kept in the session scratchpad, not committed.
- **Reader:** `allsource-inspect text-storage` (this branch), which opens the store through
  `EmbeddedCore` read-only and loads all 245,956 events.
- **Resident bytes:** Core's `json_heap_bytes` plus the root `Value`. It counts string lengths, not
  capacities, so every resident figure is a floor.
- **Raw output:** [data/2026-12-05-text-storage-measurements.json](data/2026-12-05-text-storage-measurements.json).

## M1: what holds resident memory

All 245,956 events: payload trees 3,350,697,313 B, payload JSON 1,152,509,031 B. Core's production gauge
put all tenants' resident event structures at 4.87 GB on 2026-12-04, so this tenant is about 69% of them (two dates, two estimators).

| Namespace | Events | JSON | Tree (floor) | Share of tree |
|---|---:|---:|---:|---:|
| `team_queue` | 39,005 | 474.0 MB | 1,488.5 MB | 44.4% |
| `allsource` (`read_model.committed`) | 28,836 | 440.9 MB | 1,296.0 MB | 38.7% |
| `step_cost` | 1,337 | 30.2 MB | 107.5 MB | 3.2% |
| `skill` | 12,470 | 72.9 MB | 96.0 MB | 2.9% |
| `classification_queue` | 22,103 | 29.6 MB | 95.9 MB | 2.9% |
| `skill_run` | 11,849 | 26.8 MB | 57.9 MB | 1.7% |
| `seat_usage` | 12,991 | 10.8 MB | 45.5 MB | 1.4% |
| `org_domain_allowlist` | 222 | 17.0 MB | 43.1 MB | 1.3% |
| `auth` | 32,790 | 14.6 MB | 35.1 MB | 1.0% |
| all other namespaces | | | 85.2 MB | 2.5% |

Read-model commits average 15.3 KB of JSON and 45 KB of tree each; `team_queue` events 12.2 KB and 38 KB.
`org_domain_allowlist` is 222 events at 194 KB of tree each.

## M2: the skill corpus

12,470 `skill.*` events. String fields of 1 KB or more, by path: `manifest.prompt` 2,577,
`manifest.files[].content` 2,197, `manifest.frontmatter.outputVariants.*.prompt` 682,
`manifest.description` 87, `data_base64` 18.

| Representation | Bytes | vs raw |
|---|---:|---:|
| Text fields, raw (5,561) | 61,608,794 | 1.0× |
| Unique by BLAKE3 (1,595) | 33,370,222 | 1.85× |
| Unique, zstd 3 / 9 / 19 | 11,994,474 / 11,321,176 / 10,977,443 | 5.1× / 5.4× / 5.6× |
| Unique under 32 KB (1,328), zstd 9 | 5,666,685 | |
| Same, zstd 9 with a 64 KiB trained dictionary | 4,245,064 + 65,536 | 25% smaller |
| Version chains, each version zstd 19 | 17,088,976 | |
| Version chains, zstd 19 delta against the previous version | 9,558,401 | 44% smaller |
| Whole skill payloads in Parquet, Snappy | 29,456,951 | |
| Whole skill payloads in Parquet, ZSTD 3 | 6,516,993 | 4.5× smaller than Snappy |

Manifest of the 298 skill entities (each text field's path, BLAKE3 hash and size): 89,643 B.
New unique skill text, 2026-11-23 to 12-05: 2.86 MB zstd 9 over 13 days, 220 KB/day on average, 1.10 MB at
most (12-01).

## M3: catalog egress, modelled

No request log was replayed; this uses the 7-day Prometheus counters from the
[2026-12-04 report](2026-12-04-infra-costs-status.md).

| | Per day |
|---|---:|
| Today: `lh.skill_catalog`, 1,771 calls at ~332 KB | 587 MB |
| Manifest, worst case: every call gets the full 89.6 KB manifest | 159 MB |
| Manifest with `ETag`/304: full manifest only after a change, plus new blobs | ~220 KB per client cache, plus ~200 B per unchanged call |

Saving: about 0.58 GB/day, $0.35/month at $0.02/GB.

## M4: payloads as bytes

| | Bytes | vs tree |
|---|---:|---:|
| Parsed trees (today) | 3,350,697,313 | 1.0× |
| JSON bytes | 1,152,509,031 | 2.9× smaller |
| Per-event zstd 3 | 141,145,401 | 23.7× smaller |

Parsing: 12,559 ns per event, 373 MB/s, one thread on the measuring laptop (Apple Silicon). Core matched
2.12 billion events in 7 days (3,505/s). Parsing every matched event would take about 44 cores, so lazy
parsing only fits if a read that returns events copies their bytes, and parsing is limited to
payload-filtered reads, projections and a cache. The share of matched events under a payload filter is not
measured.

## Not measured

- The WAL tail; events after the last snapshot.
- Other tenants (at most 31% of Core's resident events).
- `team_queue` by event type, at first: measured afterwards in
  [read-model commit retention](../proposals/READ_MODEL_COMMIT_RETENTION.md). It is
  `team_queue.snapshot.chunk`, 99.1% superseded generations.
- Actual allocator bytes: the tree figures are a floor; the 11-13 profile found the estimator 15% low.
- Payload-filter share of Core reads; a real catalog request replay.
- Parse cost on Core's Fly CPU.
