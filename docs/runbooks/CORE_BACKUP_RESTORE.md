# Core off-site backup and restore

How hosted Core copies its data directory off Fly, and how an operator brings
every tenant back from that copy when `allsource-core`, its volume and its Fly
snapshots are gone. Design: [ADR-025](../adr/025-off-site-core-backup.md).

Off in hosted production by owner decision 2026-12-18: no bucket is configured
and `ALLSOURCE_BACKUP_URL` is unset, so nothing below runs there until that
changes.

## What is backed up

Everything under `ALLSOURCE_DATA_DIR` (`/app/data` on Fly): the data WAL, every
tenant's Parquet archive, and the system store (`__system`: users, tenants, API
key hashes, billing metadata, checkpoints). Left out: `wal/feed-log/` (a
restored Core starts every tenant on a new feed epoch), `*.tmp`, `*.lock`,
`lost+found` and `backup-staging/`.

Core takes the copy itself. Every 15 minutes it lists the bucket; when the
newest backup whose manifest verifies is more than 20 hours old, it freezes
writers for one directory walk, links or copies every file into
`/app/data/backup-staging/<id>/`, releases, uploads the files as
`<prefix>/<id>/files/<n>`, and publishes `<prefix>/<id>/manifest.json`, signed
with `ALLSOURCE_BACKUP_SIGNING_KEY`. A backup without a manifest that verifies
does not exist for Core or for `allsource-restore`.

A restore reproduces the freeze: original event ids, timestamps and versions,
and the system store as it was. Writes after the freeze are lost.

## Production configuration

| Setting | Value |
|---|---|
| Bucket | one private Cloudflare R2 bucket in an account Fly cannot reach |
| `ALLSOURCE_BACKUP_URL` | `r2://<bucket>/core` (Fly secret or env) |
| `ALLSOURCE_BACKUP_S3_ENDPOINT` | `https://<account>.r2.cloudflarestorage.com` |
| `ALLSOURCE_BACKUP_S3_ACCESS_KEY_ID`, `ALLSOURCE_BACKUP_S3_SECRET_ACCESS_KEY` | an R2 token scoped to that bucket, object read and write (Fly secrets) |
| `ALLSOURCE_BACKUP_SIGNING_KEY` | 32 random bytes, hex (`openssl rand -hex 32`), Fly secret |
| `ALLSOURCE_BACKUP_MAX_AGE_HOURS` | default `20` |
| `ALLSOURCE_BACKUP_TICK_SECONDS` | default `900` |

The bucket needs, before the first backup:

1. A lifecycle rule that deletes objects 8 days after creation, and one that
   aborts incomplete multipart uploads after 1 day. On a versioned bucket, also
   expire noncurrent versions after 8 days.
2. A bucket lock (retention) of 7 days on every object, refusing both overwrite
   and delete. Check it once with Core's token: overwrite
   `<prefix>/<some id>/manifest.json` and delete one object; both must fail. A
   leaked write token could otherwise hide every backup.
3. A second, read-only token for restores.

Core refuses to start when the URL is set and the rest is incomplete, when the
endpoint is plain `http://` to anything but loopback, when the storage, WAL or
system directory is outside `ALLSOURCE_DATA_DIR`, or when replication is on.

### Secrets kept off Fly

`fly apps destroy` deletes the app's secrets with it. The custodian (the owner)
keeps these in a password manager outside Fly, and updates them on every
rotation:

- `ALLSOURCE_JWT_SECRET` and the bootstrap key: without the same JWT secret a
  restored Core rejects every token the control plane and Query Service send.
- The read-only R2 token, the endpoint and the bucket name.
- `ALLSOURCE_BACKUP_SIGNING_KEY`, and the previous key until the last backup
  signed with it has expired (8 days after a rotation).
- The list of applied erasures (date and manifest), see [Erasure](#erasure).

## Checking backup age

- Metric `allsource_backup_last_success_timestamp_seconds` on Core's `/metrics`
  (Fly's org Prometheus). Alert when `time() - allsource_backup_last_success_timestamp_seconds > 86400`
  or the series is absent.
- `allsource_backup_failures_total{stage}`: `space`, `freeze`, `vanished`,
  `changed`, `upload`, `manifest`, `list`. A repeating `changed` names a writer
  that rewrites a file in place; it must be added to `IN_PLACE_FILES`.
- `allsource_backup_rejected_manifests_total` above 0 means a manifest in the
  bucket does not verify: someone holding a token wrote it, or the signing key
  changed. Investigate the token.
- `allsource_backup_freeze_seconds`: how long writers waited.
- From any machine with the read-only configuration exported:
  `allsource-restore list`.

## Restore on Fly

Use this when `allsource-core` (app, volume, snapshots) is gone or unusable. It
takes every tenant offline until step 8.

1. Stop the Query Service and control plane writers
   (`fly scale count 0 -a allsource-query`), so nothing writes against a
   half-restored Core.
2. Recreate the app and a volume in the old region, sized for the backup
   (`total_bytes` from `allsource-restore list`, plus room to grow):
   `fly apps create allsource-core --org allsource`, then
   `fly volumes create allsource_data -a allsource-core --region iad --size 10`.
3. Set Core's secrets from custody (`fly secrets set ... -a allsource-core --stage`),
   the backup variables included except `ALLSOURCE_BACKUP_URL`: a Core that
   boots with it on the new, empty volume backs that empty store up. Deploy from
   a checkout of the release tag the chosen manifest's `core_version` names:
   `fly deploy --config apps/core/fly.toml` from the repository root.
4. Boot without Core:
   `fly machine update <machine> -a allsource-core --entrypoint "sleep infinity" --skip-health-checks -y`;
   `fly ssh console -a allsource-core -C "pgrep -x allsource-core"` prints nothing.
5. Empty the volume, which the first boot filled with a new store, and make it
   Core's:
   ```console
   fly ssh console -a allsource-core -C "find /app/data -mindepth 1 -maxdepth 1 ! -name lost+found -exec rm -rf {} +"
   fly ssh console -a allsource-core -C "chown allsource:allsource /app/data"
   fly ssh console -a allsource-core -C "ls -A /app/data"
   ```
   The last command prints only `lost+found`.
6. As Core's user, with the URL on the command line, list the backups, pick the
   newest one taken before the loss, verify it, then restore it:
   ```console
   fly ssh console -a allsource-core -C "su -s /bin/sh allsource -c 'ALLSOURCE_BACKUP_URL=r2://<bucket>/core /app/allsource-restore list'"
   fly ssh console -a allsource-core -C "su -s /bin/sh allsource -c 'ALLSOURCE_BACKUP_URL=r2://<bucket>/core /app/allsource-restore verify <id>'"
   fly ssh console -a allsource-core -C "su -s /bin/sh allsource -c 'ALLSOURCE_BACKUP_URL=r2://<bucket>/core /app/allsource-restore restore <id> /app/data'"
   ```
   If an erasure was recorded after `<id>`, `restore` refuses and names it; pass
   each such erasure manifest with `--reapply <file>` (see [Erasure](#erasure)).
   If it reports an erasure record that does not verify, compare its key with
   the custodian's list, pass `--accept-unverified-erasure <key>`, and pass that
   erasure's manifest from the list with `--reapply`: every `--reapply` file is
   applied. On any refusal `.restore-in-progress` stays: repeat step 5 and
   restore again, or try the next older id.
7. `fly ssh console -a allsource-core -C "find /app/data ! -user 1000 ! -path '/app/data/lost+found*'"`
   prints nothing.
8. Restore the entrypoint: `fly machine update <machine> -a allsource-core --entrypoint "/app/docker-entrypoint.sh" -y`.
   Wait for `/health`, then scale the Query Service back up; its read models
   rebuild from Core. Feed consumers find new feed epochs and resync.
9. Check: a known tenant's event count and newest event through the API, and a
   known API key authenticates.
10. Turn backups back on: `fly secrets set ALLSOURCE_BACKUP_URL=r2://<bucket>/core -a allsource-core`
    restarts Core, and its first tick writes a backup when the newest is older
    than `ALLSOURCE_BACKUP_MAX_AGE_HOURS`.

### Restore off Fly

If Fly itself is unavailable: build the image from the release tag
(`docker build -f apps/core/Dockerfile --target runtime-alpine .` from the
repository root), run it with an empty volume at `/app/data` and the same
secrets, and follow steps 4 to 10 with `docker exec` in place of `fly ssh`.
Clients reach the new host once DNS for `api.all-source.xyz` and the internal
Core URL point at it.

## Erasure

Off-site backups are retained copies under the scoped-erasure rules. An
erasure manifest declares them:

```json
"offsite_retention": { "target": "r2://<bucket>/core", "retained_until": "<apply time + 8 days>" }
```

`allsource-erase apply` then reports `offsite_pending_until`; the request is
complete off-site only after that time. Right after a verified apply, store the
manifest beside the backups and in the custodian's list:

```console
allsource-restore record-erasure /path/to/manifest.json
```

Erasure records hold the tenant id, the erased entity ids and any redaction
payloads, off Fly, for the 8 days of the lifecycle rule.

A restore of a backup older than a recorded erasure refuses unless that
erasure's manifest is passed with `--reapply`; it is then applied to the
restored tree before Core can open it. Before an erasure, delete a leftover
`/app/data/backup-staging/` (a crash mid-upload leaves one): its hard links make
`allsource-erase` refuse.

## Rehearsal

Run against a throwaway Core before relying on this page, and again after any
change to the backup code. The evidence of the last run is below.

### 2026-12-17, local, S3-compatible store

Debug build of `allsource-core` and `allsource-restore` with
`--features enterprise,offsite-backup`. The data directory is on a 2 GiB APFS
volume, so the 15% free-space floor applies as it does on Fly. The target is
moto 5.1.4 (`moto_server`), an S3-compatible server on `127.0.0.1:19000`;
MinIO's image could not be pulled on the rehearsal machine. Secrets were
generated for the run and not printed.

1. Core started with backups off and an admin bootstrap key. It created
   tenants `alpha`, `beta` and `gamma`, one developer API key per tenant, and
   ingested 100, 21 and 80 events over 20, 7 and 40 entities, with several
   versions per entity. Core was then killed with SIGKILL, so the events were
   only in the WAL.
2. The same directory was booted with `ALLSOURCE_BACKUP_URL=s3://<bucket>/core`
   and `ALLSOURCE_BACKUP_TICK_SECONDS=2`. The first tick wrote one backup. Every
   tenant's events (`GET /api/v1/events/query`) and each entity's fold
   (`GET /api/v1/entities/{id}/state`) were saved through the API with that
   tenant's key. Three more `alpha` events were ingested after the backup.
3. Core was stopped and its data directory deleted.
4. `allsource-restore list`, `verify` and `restore` ran into an empty
   directory.
5. A new Core booted on the restored directory with the same secrets and
   backups off. The same reads were made with the same tenant keys.

```text
-- SIGKILL: no shutdown flush, fixture only in the WAL: wal-0000000000000000.log
backup_id="20261217T233347Z" files=11 bytes=33249 freeze_ms=17
-- written after the backup (expected lost on restore):
{"tenant":"alpha","count":103}
{"backups":[{"backup_id":"20261217T233347Z","bytes":33249,"core_version":"0.31.2","files":11}],"rejected_manifests":0}
{"bytes":33249,"files":11,"verified":"20261217T233347Z"}
{"accepted_unverified_erasure_records":[],"bytes":33249,"files":11,"reapplied_erasures":0,"restored":"20261217T233347Z"}
-- restored tree: __system/checkpoint/checkpoint-0000000000000001.json __system/checkpoint/checkpoint-000000000000000b.json
   __system/wal/wal-0000000000000000.log __system/wal/wal-000000000000000b.log
   storage/{alpha,beta,gamma}/_version_manifest.json storage/{alpha,beta,gamma}/2026-12/events-20261217-*.parquet
   wal/wal-0000000000000000.log
alpha: 100 events -> restored 100
beta: 21 events -> restored 21
gamma: 80 events -> restored 80
entity folds at backup: 67, restored: 67
late events restored: 0
RESULT: restored API output identical to output at backup (54000c081a306fdf), ids, record times, versions and folds included
```

The reads are compared byte for byte: event ids, record times, valid times,
versions, payloads and all 67 entity folds. The tenant keys created before the
backup authenticate on the restored Core. The three events written after the
backup are absent, which is the expected loss back to the backup time. Feed
epochs were not compared, since they change on every boot.

Core takes the tenant from the request's `tenant_id`, which the gateway
sets in production. Direct calls must pass it: without it, an ingest
lands in `default` and a query returns nothing.

The Fly-specific steps (fresh volume, `sleep infinity` boot, `su` as uid 1000,
secrets from custody) are rehearsed on a scratch app by the owner before the
first production backup is relied on; record that run here.
