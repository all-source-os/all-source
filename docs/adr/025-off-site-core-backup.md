# ADR-025: Off-Site Storage Backups of Hosted Core

**Status:** Accepted; built, and off in hosted production (`ALLSOURCE_BACKUP_URL` unset) by owner decision 2026-12-18
**Date:** 2026-12-16
**Builds on:** [ADR-002](002-crash-safe-compaction.md) (crash-safe compaction) · [System checkpoints](../runbooks/SYSTEM_CHECKPOINTS.md) · [Scoped erasure report](../reports/2026-11-13-scoped-erasure.md)

## Decision

Hosted Core copies its data directory to an S3-compatible bucket outside Fly, and a new
`allsource-restore` binary rebuilds a data directory from one of those copies. The copy is
taken at the storage level, not through the event API. Core holds a short freeze in which no
writer can create, rename, delete or append under the data directory, flushes both WALs, and
in that freeze hard-links every file into a staging directory, except the one file Core
rewrites in place, which it copies. It then releases the freeze, uploads the staged bytes, and last puts
a manifest of every file's length and SHA-256, authenticated with an HMAC key. A backup exists
only once a manifest that verifies under that key exists.

Core checks the bucket every 15 minutes and starts a backup when the newest verified backup is
more than 20 hours old, so the newest complete copy is normally under 24 hours old; an alert
fires when it is not. Restoring a backup reproduces every tenant as of the freeze, including
the system store (users, tenants, API keys, billing metadata) and original event ids,
timestamps and versions, because Core boots on the restored files through its normal recovery
path.

## Context

Production Core (`allsource-core`) is one Fly machine with one 10 GB volume
(`vol_vgnkg7x8dqgol214`, [OFFLINE_ERASURE](../runbooks/OFFLINE_ERASURE.md)) mounted at
`/app/data`. The only copies of that volume are Fly's daily snapshots, kept 5 days
([CORE_DEPLOY](../runbooks/CORE_DEPLOY.md) step 6), and Fly deletes them with the app. On
2026-12-12 a `fly apps destroy` on a self-hosted Core (Ready Play) lost every account that
way. The same command on `allsource-core` loses every hosted tenant.

In production `ALLSOURCE_DATA_DIR=/app/data` and the three stores sit under it:

| Path | Contents | Writers |
|---|---|---|
| `wal/wal-<seq>.log` | data WAL, JSONL, one CRC per entry | appended through a `BufWriter` (`wal.rs`, `write_entry`); `EventStore::checkpoint` seals the active segment under `durability_gate` write, flushes Parquet, then deletes sealed segments outside the gate |
| `wal/feed-log/` | durable tenant feed logs | only when `ALLSOURCE_FEED_DURABLE_LOG` is set (not in `fly.toml`); renamed on create, truncated with `set_len` on a failed write (`feed_log.rs`) |
| `storage/<tenant>/*.parquet` | events and compaction snapshots | `.tmp`, fsync, rename (`storage.rs`, `write_atomic_parquet`); compaction writes a snapshot then deletes raw files under the archive mutation lock (`archive_repack.rs`, `MUTATION_LOCK`) |
| `storage/<tenant>/_version_manifest.json` | per-entity version high-water marks, a derived cache naming the files it was folded from | tmp and rename from the OCC path, before `durability_gate` is taken (`storage.rs` `resolve_entity_version`, `store.rs` append) |
| `storage/_compaction_state.json` | compaction sweep bookkeeping | `fs::write` in place after the per-tenant guard is released (`compaction.rs`, `record_sweep`) |
| `__system/` | system WAL; `checkpoint/checkpoint-<seq>.json` | system WAL appended under `SystemMetadataStore::append_lock` and never pruned; checkpoints written, renamed and retired under `SystemCheckpointer::write_lock` (`system_checkpointer.rs`, `system_checkpoint.rs` `retire_old`) |

Boot recovery skips a WAL entry whose CRC fails, so a WAL cut mid-entry recovers every whole
entry before the cut (`wal.rs`, `read_segment`). Offline erasure (`allsource-erase`) rewrites
files in place with Core stopped and refuses to run while any external copy is declared
(`erasure_maintenance.rs`, "external copies remain").

Two backup paths already exist and are not this one. `BackupManager` (`backup.rs`) writes
event-level gzip JSON for the embedded library and `allsource-admin backup-*`; it is
event-level, re-ingests on restore and is not wired in production. The cold-tier archive
(`cold_tier_s3.rs`, feature `cold-tier-s3`) moves expired events to S3 and is off in
production. Neither copies the system store, and neither is in the production build
(`apps/core/Dockerfile` builds `enterprise,analytics,search-remote-embed`).

## Design

### Feature and modules

A new cargo feature, `offsite-backup = ["dep:object_store", "object_store/aws",
"object_store/fs", "tokio/rt-multi-thread"]`, gates all of it. New code lives in
`infrastructure/persistence/offsite_backup/` (target, freeze, stage, upload, manifest,
restore), named apart from `backup.rs`. The production Dockerfile adds the feature to the
`cargo chef cook` lines and the enterprise builder line, builds `allsource-restore` in the
same builder stage, and copies it into `runtime-alpine` beside `allsource-erase`.
`[[bin]] allsource-restore` declares `required-features = ["offsite-backup"]`, and the CI
test job adds the feature so the new tests run.

### Target

`ALLSOURCE_BACKUP_URL` names the target: `s3://bucket/prefix` or `r2://bucket/prefix`
(parsed by the existing `parse_cold_storage_url`) or `file:///abs/path` (object_store's local
store, for tests and rehearsals). Any other scheme is a startup error. S3 credentials come
from `ALLSOURCE_BACKUP_S3_ENDPOINT`, `ALLSOURCE_BACKUP_S3_ACCESS_KEY_ID`,
`ALLSOURCE_BACKUP_S3_SECRET_ACCESS_KEY` and optional `ALLSOURCE_BACKUP_S3_REGION` (default
`auto`), never the `AWS_*` variables the cold tier reads. The endpoint must be `https://`,
except `http://` to a loopback host (`127.0.0.1`, `::1`, `localhost`) for local MinIO.
`ALLSOURCE_BACKUP_SIGNING_KEY` (at least 32 bytes, hex) is required whenever the URL is set.
A partial configuration is a startup error naming the first missing variable. Backups are
also refused at startup unless the storage, WAL and system directories all resolve under
`ALLSOURCE_DATA_DIR`, and when replication is configured (leader or follower): the WAL
shipper flushes storage and `ingest_replicated` appends outside the freeze's guards, and
production runs one machine without replication. No variable's value is ever logged.

### The freeze

`offsite_backup::freeze` runs on its own blocking task, never on the checkpoint loop, and
takes these in order:

1. `EventStore::checkpoint_lock`, a new mutex that `EventStore::checkpoint` holds for its
   whole body, so a freeze never overlaps a seal, flush and segment retirement. Wait at most
   30 s.
2. The archive mutation guard, `try_lock_until` 5 s. Busy (compaction or repack running)
   skips this attempt; the next tick retries.
3. `EventStore::durability_gate` write side: no data WAL append, seal or Parquet flush.
4. `SystemMetadataStore::append_lock`: no system WAL append.
5. `SystemCheckpointer::write_lock`: no system checkpoint write or retirement.

Each is taken through a new `pub(crate)` method that returns its guard; the stage function
takes all five guards as arguments, so it cannot be called without them. The checkpoint loop
never takes the archive guard, so it waits only on a freeze, never on compaction. Holding
them, the freeze flushes and fsyncs the data and system WAL writers, then walks the data
directory and classifies each regular file by how its writer changes it:

| Class | Files | Staged as |
|---|---|---|
| append-only | `wal/wal-*.log`, system WAL segments | hard link; inode, length at the freeze and mtime recorded |
| rewritten in place | `storage/_compaction_state.json` (`fs::write`), the only in-place writer under the data directory while Core runs | byte copy into staging, refused above 16 MiB |
| excluded | `backup-staging/`, `lost+found`, `*.tmp`, `*.lock`, `wal/feed-log/` | not staged |
| everything else | Parquet files, retained archive originals (`*.original.<id>`, `*.rolled-back`, `*.corrupt-<ts>`), checkpoints, receipts, `_version_manifest.json`, trim records, the erasure sequence floor, markers, any file not named above | hard link; inode, size and mtime recorded |

Every file outside the first three rows is written once and then only renamed over or
deleted, so its linked inode keeps the bytes it had at the freeze. That holds for any file a
future writer adds too, unless the writer rewrites it in place; the upload's inode, size and
mtime check catches exactly that case and aborts, so a missed in-place writer fails the backup
rather than corrupting it. Feed logs are excluded so a restored Core starts every tenant on a
new feed epoch and consumers resync, instead of resuming cursors that point past the restored
head. A file that vanishes between readdir and link aborts the backup with stage `vanished`. Before taking any guard, the freeze checks free
space on the volume and skips when it is below 1 GiB or 15% of the volume. The freeze's
length is exported as `allsource_backup_freeze_seconds`.

### Upload

The upload streams each staged file to `<prefix>/<id>/files/<n>` (`n` is the file's index in
the manifest, so no tenant name appears in a key) as a multipart put, sending exactly the
recorded length and hashing it as it reads. object_store's multipart API takes no put mode,
so data objects cannot be put-if-absent; instead, before the first data put Core lists
`<prefix>/<id>/` and aborts unless it is empty, and the id is the freeze time, so no two
backups share a prefix. The manifest and erasure records are single-part puts with
`PutMode::Create` (put if absent). Before and after
reading a linked file it compares inode, size (at least the recorded length) and, outside the
append-only class, mtime with the values recorded in the freeze; any difference aborts. Every 64 MiB it rechecks free space and aborts below
512 MiB, because staged links keep deleted files allocated. The whole upload has a 3-hour
deadline. On any abort it calls `abort` on the open multipart upload, deletes the staging
directory, and writes no manifest. After every file is up, it puts `<prefix>/<id>/manifest.json`
and deletes the staging directory. At boot Core deletes any leftover `backup-staging/`.

### Manifest

The backup id is the freeze time in UTC, `YYYYMMDDTHHMMSSZ`.

```json
{
  "format": 1,
  "backup_id": "20261217T030000Z",
  "core_version": "0.x.y",
  "freeze_ms": 38,
  "files": [
    { "n": 0, "path": "storage/acme/events-....parquet", "len": 1048576, "sha256": "…" }
  ],
  "total_bytes": 6123456789,
  "hmac_sha256": "…"
}
```

`hmac_sha256` is HMAC-SHA256 under the signing key over the manifest's canonical JSON with that
field removed. A manifest that fails the HMAC, whose `backup_id` differs from its key's id, or
whose id is later than now plus 5 minutes is not a backup: the due check, the gauge, `list`
and `restore` all ignore it, and Core counts it in
`allsource_backup_rejected_manifests_total`.

### Scheduling and signals

When `ALLSOURCE_BACKUP_URL` is set, a task ticks every 15 minutes
(`ALLSOURCE_BACKUP_TICK_SECONDS`, for tests). It lists `<prefix>/` with a delimiter, sorts the
ids, and reads manifests newest first until one verifies. It starts a backup when none
verifies or the newest is older than `ALLSOURCE_BACKUP_MAX_AGE_HOURS` (default 20). At most
one backup runs at a time. `allsource_backup_last_success_timestamp_seconds` is set from the
newest verified manifest. With a 15-minute tick, 20 hours plus a 3-hour upload deadline, the
newest complete copy stays under 24 hours unless backups fail; an alert on the gauge's age
over 24 hours (or the gauge absent) is the production signal.
`allsource_backup_failures_total{stage}` counts `space`, `freeze`, `vanished`, `changed`,
`upload`, `manifest` and `list` failures. Logs name the stage, the backup id and the file index, never a path, tenant
name or credential.

### Restore

`allsource-restore`, configured by the same `ALLSOURCE_BACKUP_*` variables (a read-only token
suffices), has four subcommands:

- `list`: verified backups, newest first, with size and file count.
- `verify <id>`: downloads every file, checks length and SHA-256; writes nothing.
- `restore <id> <data dir> [--reapply <erasure manifest>...]`: refuses unless the directory
  is empty apart from `lost+found` and has free space for `total_bytes`. It writes
  `.restore-in-progress`, downloads each file to `<path>.restore-tmp`, checks length and
  SHA-256, renames it into place and fsyncs the directory. Then, for each `--reapply`
  erasure manifest, oldest first, it rebinds the manifest to the restored tree (one copy set:
  `wal_dir` `<data dir>/wal`, `storage_dir` `<data dir>/storage`, `backup_dir` null;
  `external_copies` empty; `offsite_retention` removed), runs preview and then apply with
  that preview's `inventory_sha256` through the `allsource-erase` library, and requires
  `phase: "verified"` and `matches: 0`. It removes the marker last. It refuses a backup older
  than the newest record under `<prefix>/erasures/` unless every newer erasure is passed with
  `--reapply`, and it refuses when any erasure record fails its HMAC, since a record it cannot
  trust may be the one that forbids this restore. Because Core's token can add such a record
  and the retention lock keeps it for 7 days, `--accept-unverified-erasure <key>` names one
  unverifiable record to skip; each must be named individually, and each is printed in the
  restore's output. The runbook allows it only after the operator has checked the key against
  the custodian's off-Fly list of applied erasures.
- `record-erasure <manifest>`: after an erasure apply, uploads the manifest and its apply time
  to `<prefix>/erasures/<time>.json`, HMAC'd like a backup manifest.

The path rule, applied to every manifest entry before any write: relative; no empty, `.` or
`..` component; no backslash or NUL; not ending in `.tmp` or `.restore-tmp`; not under
`backup-staging/` or `wal/feed-log/`; not `.restore-in-progress`; no duplicate path; no path
that is a directory prefix of another. The manifest itself must be under 64 MiB.

### Boot guard

`.restore-in-progress` is refused at the same layer as an unfinished erasure: beside
`erasure_maintenance::require_no_pending` in `EventStore` open, in `SystemMetadataStore` open,
in `docker-entrypoint.sh` before `allsource-migrate-storage` runs, and at the start of
`allsource-erase` and `allsource-repack-archive`.

### Erasure

Off-site backups are retained copies. Bucket lifecycle expires every object after 8 days and a
retention lock keeps each for 7. The erasure manifest gains an optional
`offsite_retention: { "target": "<url>", "retained_until": "<RFC 3339>" }`. `allsource-erase`
keeps refusing any `external_copies` entry, accepts `offsite_retention`, and reports
`offsite_pending_until` beside `phase: "verified"`; the request is complete only after that
date. After apply, the operator runs `allsource-restore record-erasure` with the manifest. The
erasure runbook deletes a leftover `backup-staging/` before preview, since hard-linked sources
make `allsource-erase` refuse.

## Alternatives

- **Event-level export through the query API**, as Ready Play's `rv2-allsource` backup and
  `BackupManager` do. Re-ingest assigns new event ids and record times, and the tenant API does
  not export the system store. It cannot restore the platform.
- **Continuous WAL shipping** from the replication broadcast
  (`infrastructure/replication/wal_shipper.rs`). Recovery point in seconds, but it needs a base
  copy anyway plus a log-replay restore path; the requirement is one day.
- **Stop Core and copy the volume over `fly ssh`** from an external scheduler. Every tenant goes
  dark daily, and the scheduler depends on the Fly tooling the failure removes.
- **Copy files while Core runs, without a freeze.** A checkpoint between listing and copying
  deletes WAL segments whose events reached Parquet files created after the listing; a
  compaction can drop or double a tenant's events.
- **Incremental, content-addressed copies.** Age-based expiry would delete objects newer
  manifests still reference. Revisit when the daily upload approaches its deadline.
- **Retire all off-site backups before each erasure** instead of a pending period. It keeps
  the erasure tool unchanged but needs a delete-capable admin token, gives up the retention
  lock, and leaves hours with no off-site copy.
- **Client-side encryption.** The key would need custody as durable as the bucket, and a lost
  key loses every backup. The bucket is private and encrypted at rest; the HMAC authenticates
  without hiding.

## Security and privacy

- **What leaves the machine:** every byte of the data directory except feed logs: every
  tenant's events and the system store with users, API key hashes and billing metadata, to one
  private bucket at one provider outside Fly. Object keys carry only backup ids and file
  indexes; tenant names appear only inside the manifest body.
- **Credentials:** Core holds a token scoped to the backup bucket (object read and write) and
  the signing key, both Fly secrets. A leaked write token could delete or overwrite objects
  and so hide every backup from a verifier. The bucket's retention lock must refuse both
  delete and overwrite for 7 days; that is a production requirement, checked when the bucket
  is set up by attempting an overwrite and a delete with Core's token and requiring both to
  fail. Core's own puts are put-if-absent.
- **Erasure records** hold the tenant id, the erased entity ids and any redaction payloads,
  off Fly, for the 8 days of the lifecycle rule; the erasure report's retention statement
  names that. Restore needs a read-only token and the signing key. Core's
  `ALLSOURCE_JWT_SECRET`, bootstrap key, the read-only token and the signing key are kept off
  Fly by a named custodian, because destroying the app destroys its secrets.
- **Tainted input on restore:** manifests, erasure records and objects come from the bucket.
  The HMAC admits only manifests made with the signing key; paths pass the path rule before any
  write; bytes are checked before rename; no Core process or tool opens a directory holding the
  marker.
- **Erasure:** as above. A restore never serves a pre-erasure copy: newer erasures are applied
  offline before the marker is removed.

## Consequences

- Losing the app, volume and snapshots costs at most the writes since the newest complete copy,
  normally under 24 hours.
- Every freeze pauses event appends, system-store writes (API keys, tenants, users, config,
  search enrollment) and the checkpoint loop for one walk, one flush and one link or copy per
  file. `allsource_backup_freeze_seconds` measures it.
- While an upload runs, deleted files stay allocated through their links, and the read-model
  trim skips hard-linked files until staging is gone.
- The production image gains `object_store` and a new binary.
- Backups are full copies: storage and transfer grow with the volume times 8 days.
- A restored Core is the state at freeze time. Writes after it are lost; feed consumers start
  on new epochs; Query Service read models rebuild from Core after a restart.
- Production setup is outside this change: the bucket, lifecycle (expiry and incomplete
  multipart abort), retention lock, tokens, signing key, secret custody, Fly secrets, deploy,
  the age alert, and a restore rehearsal on a scratch Fly app.

## Semantic ISA

### 1. Side-effect inventory

| # | Side effect | Where | Reversible |
|---|---|---|---|
| E1 | Links and copies under `<data dir>/backup-staging/<id>/` | freeze | yes: delete the directory |
| E2 | Event appends, system-store writes, checkpoints, compaction and repack blocked during the freeze | freeze | yes: released at the end |
| E3 | Volume space held by staged links after originals are deleted | upload | yes: freed when staging is deleted |
| E4 | Read-model trim skips hard-linked files | upload | yes: next trim pass |
| E5 | Data object puts and multipart aborts | upload | no: data has left the machine |
| E6 | Manifest put, which publishes the backup | upload | expires by lifecycle only |
| E7 | Staging delete, after upload and at boot | upload, boot | n/a: removes only E1 |
| E8 | Bucket listing and manifest reads, feeding the due decision and the gauge | scheduler | n/a |
| E9 | Log lines and metrics | all | no |
| E10 | Object downloads | `list`, `verify`, `restore` | n/a |
| E11 | File writes, renames and offline erasure into a data directory | `restore` | yes while the directory was empty before |
| E12 | Erasure record put | `record-erasure` | expires by lifecycle only |
| E13 | Refusing to open a store or boot | boot guard | yes: finish or redo the restore |

### 2. Instructions

| Instruction | Core | Governance | Input schema | Output schema |
|---|---|---|---|---|
| `target_from_env` | configure | scheme allowlist, https except loopback, signing key present, all dirs under data dir | `{url, s3?: {endpoint, key_id, secret, region}, signing_key, dirs}` | `BackupTarget` or error naming a variable |
| `freeze_and_stage` | read | space check; five guards in order; closed class table | `{data_dir, backup_id, guards}` | `Vec<{n, path, class, len, ino, mtime}>` |
| `upload_backup` | write (external) | identity check per file; space floor; deadline; manifest last | `{target, staged}` | `Manifest` |
| `newest_verified` | read | HMAC, id match, not in the future | `{target, now}` | `Option<BackupId>` |
| `restore` | write (local) | empty dir, space, HMAC, path rule, digests, erasure records, marker | `{target, id, data_dir, reapply[]}` | `{files, bytes, reapplied}` |
| `record_erasure` | write (external) | manifest parses as an erasure manifest; HMAC | `{target, manifest, applied_at}` | object key |

### 3. Taint

Sources: environment variables (operator); files under the data directory (Core's own; trusted
for content, not for stability after the freeze); bucket listings, manifests, erasure records
and objects (untrusted: anyone with a token can write them).

Sinks: S1 staging writes (E1), S2 data object puts (E5), S3 manifest put (E6), S4 staging
delete (E7), S5 the due decision and the gauge (E8), S6 logs (E9), S7 restore writes (E11),
S8 erasure record put (E12), S9 store open (E13).

### 4. VERIFY before every sink

| Sink | VERIFY |
|---|---|
| S1 | free space ≥ max(1 GiB, 15%); id matches `^\d{8}T\d{6}Z$`; destination is the source's relative path under `backup-staging/<id>/`; the five guards are held (stage takes them by value); no file vanished; the in-place file ≤ 16 MiB |
| S2 | target built by `target_from_env`; `<prefix>/<id>/` empty before the first put; inode, size ≥ recorded length and (outside append-only) mtime match the freeze before and after the read; free space ≥ 512 MiB; deadline not passed; exactly `len` bytes sent |
| S3 | every file put succeeded; file count and byte total equal the staged list; HMAC computed over the canonical body; put-if-absent |
| S4 | the removed path canonicalizes to `<data dir>/backup-staging` or a child of it |
| S5 | a manifest counts only when its HMAC verifies, its `backup_id` equals its key's id and the id is ≤ now + 5 min |
| S6 | log fields are the stage, backup id, file index and error kind; no path, tenant or variable value |
| S7 | HMAC verifies; `format == 1`; manifest ≤ 64 MiB; directory empty apart from `lost+found`; free space ≥ `total_bytes`; every path passes the path rule; each file's length and SHA-256 match before rename; every erasure record verifies or its key is named in `--accept-unverified-erasure`; no newer erasure record without a matching `--reapply`; each reapplied manifest's rebound roots canonicalize under the restore directory, and its apply uses the inventory digest of a preview over those roots |
| S8 | the file parses as an erasure manifest; HMAC computed; put-if-absent |
| S9 | `.restore-in-progress` absent |

### 5. Violations

| Violation | Evidence | Recovery |
|---|---|---|
| low space, busy archive guard, failed checkpoint lock | `failures_total{stage}` | next tick |
| vanished or changed file, in-place file over 16 MiB | `failures_total{stage="vanished"\|"changed"}`, log with id and file index, no manifest | next tick; a repeated `changed` names an in-place writer to add to the class table |
| upload error, space floor, deadline | `failures_total{stage="upload"}`, multipart aborted, staging deleted | next tick |
| rejected manifest | `rejected_manifests_total` | investigate the token; valid backups are unaffected |
| restore digest, path, HMAC or erasure refusal | non-zero exit naming the file index or record key; marker kept | `verify` another id, empty the directory, restore again; for an unverifiable erasure record, check it against the custodian's list and pass `--accept-unverified-erasure <key>` |
| store open with marker | error naming the marker | finish the restore |
