# Offline erasure on Fly

How to run `allsource-erase` against production Core's volume. The tool, its manifest and its
guarantees are described in the [scoped erasure report](../reports/2026-11-13-scoped-erasure.md); this
page covers the Fly mechanics. Every tenant is unavailable from step 2 to step 7; run the steps back to
back, since the outage is the time between them.

Production facts (2026-12-09): app `allsource-core`, one machine `85777d6c1d17d8`, volume
`vol_vgnkg7x8dqgol214` (`allsource_data`, 10 GB, daily auto-backup, 5 snapshots retained) mounted at
`/app/data`. Data WAL `/app/data/wal`, archive `/app/data/storage`, system store `/app/data/__system`
(outside erasure scope). No backup directory. The image is `allsource-core-alpine`; the maintenance
boot needs its `sleep`, which the distroless images lack. Read the current values before each run:
`fly machine list -a allsource-core --json`, `fly volumes list -a allsource-core --json`.

## Before the window

1. **Owner go-ahead** for this run and this manifest. A manifest is an exact tenant and exact entity
   ids; nothing else is erased.
2. **The deployed image contains `/app/allsource-erase`**, built from a commit carrying the erasure
   change the run depends on. Check `org.opencontainers.image.revision` on the machine's image. A deploy
   for this follows [CORE_DEPLOY](CORE_DEPLOY.md) with `--config` from a checkout of `origin/main`:
   `fly deploy` applies that file's `[[vm]]` size and `[env]` to the machine.
3. **The manifest is prepared and previewed on an archive copy**: `fly ssh sftp get -R` the tenant's
   `storage/<tenant>` and `wal/`, list the entities with `allsource-inspect events`, then
   `allsource-erase preview` on the copy. The copy must be on APFS or ext4; exFAT adds `._*` files
   that the tool refuses.
4. **Record the before value**: `allsource_resident_structure_bytes{structure="events"}` from the org
   Prometheus.

## The window

1. Snapshot the volume and wait until it lists as created:
   ```console
   fly volumes snapshots create vol_vgnkg7x8dqgol214 -a allsource-core
   fly volumes snapshots list vol_vgnkg7x8dqgol214 -a allsource-core
   ```
2. Boot the machine without Core. The machine keeps its volume; only the entrypoint changes:
   ```console
   fly machine update 85777d6c1d17d8 -a allsource-core --entrypoint "sleep infinity" --skip-health-checks -y
   ```
   `fly ssh console -a allsource-core -C "pgrep -x allsource-core"` must print nothing.
   Delete a leftover off-site backup staging directory, whose hard links make the tool refuse:
   `fly ssh console -a allsource-core -C "rm -rf /app/data/backup-staging"`.
3. Upload the manifest with production paths (`wal_dir` `/app/data/wal`, `storage_dir`
   `/app/data/storage`, `backup_dir` `null`, `external_copies` `[]`) and the off-site backups it
   cannot rewrite, `"offsite_retention": {"target": "<ALLSOURCE_BACKUP_URL>", "retained_until":
   "<now + 8 days, RFC 3339>"}` ([CORE_BACKUP_RESTORE](CORE_BACKUP_RESTORE.md#erasure)):
   ```console
   fly ssh sftp put -a allsource-core manifest.json /app/data/erase-manifest.json
   ```
4. Preview. It changes nothing. Compare `matches` with the count from the archive copy; any refusal or
   a different count stops the run here, and step 7 restores service. `fly ssh` runs as root and Core
   runs as `allsource`, so run the tool as `allsource`; files it rewrites then keep Core's owner.
   ```console
   fly ssh console -a allsource-core -C "su -s /bin/sh allsource -c '/app/allsource-erase preview /app/data/erase-manifest.json'"
   ```
5. Apply with the preview's `inventory_sha256`:
   ```console
   fly ssh console -a allsource-core -C "su -s /bin/sh allsource -c '/app/allsource-erase apply /app/data/erase-manifest.json <inventory_sha256> --writers-stopped'"
   ```
   Require `"phase":"verified"`, `"matches":0` and `"local_copies_verified":true`. On any failure, keep
   Core stopped and rerun preview and apply with the same manifest; never delete
   `.erasure-in-progress.json` to make Core start. The receipt's `offsite_pending_until` is the date
   the request is complete off-site.
6. Record the erasure beside the off-site backups, so a restore of an older backup applies it again,
   and add the date and manifest to the custodian's list:
   ```console
   fly ssh console -a allsource-core -C "su -s /bin/sh allsource -c '/app/allsource-restore record-erasure /app/data/erase-manifest.json'"
   ```
   The record keeps the tenant id and entity ids off Fly until the bucket's lifecycle rule expires it
   (8 days). Then remove the manifest: `fly ssh console -a allsource-core -C "rm /app/data/erase-manifest.json"`.
   `fly ssh console -a allsource-core -C "find /app/data ! -user allsource"` then lists only
   `lost+found`.
7. Restore Core's entrypoint:
   ```console
   fly machine update 85777d6c1d17d8 -a allsource-core --entrypoint /app/docker-entrypoint.sh -y
   ```
   With system checkpoints on, `/health` answered 200 about 2 s after start on 2026-12-09; without a
   checkpoint the boot replays the whole system WAL (4m47s on 2026-11-01).
8. Check `/health` from inside the network and one read on the affected tenant.

## After

- Compare `allsource_resident_structure_bytes{structure="events"}` once the tenant has hydrated.
- The restart changes every tenant's feed epoch, so feed consumers rebuild as after any deploy.
- Record the preview and apply receipts (counts and digests only) in the tracker task.

## Rollback

The snapshot from step 1. Core must run as one machine
([CORE_DEPLOY](CORE_DEPLOY.md)), so stop the current one, clone it onto a volume restored from the
snapshot, and destroy the old machine once the clone is healthy:

```console
fly machine stop 85777d6c1d17d8 -a allsource-core
fly machine clone 85777d6c1d17d8 -a allsource-core --from-snapshot <snapshot-id> --region iad
fly machine destroy 85777d6c1d17d8 -a allsource-core
```

The clone copies the machine's config, so restore the entrypoint (step 7) before cloning. This path is
not exercised.
