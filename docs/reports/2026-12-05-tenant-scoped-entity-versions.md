# Tenant-scoped entity versions (2026-12-05)

Core kept one optimistic-concurrency counter per entity id, shared by every
tenant. Two tenants writing the same entity id moved each other's version: one
tenant's writes turned another's `expected_version` writes into 409s, and the
409 body's `current_version` exposed the other tenant's write count for that id.

## Every site that keyed versions without the tenant

| Site | What it did | Change |
|---|---|---|
| `EventStore::entity_versions` (`apps/core/src/store.rs`) | `DashMap<String, u64>` keyed by entity id | key `(tenant, entity)` |
| `ingest_with_expected_version_cancellable` (`store.rs`) | check and bump under `entry(entity_id)` | tenant-scoped entry |
| `ingest`, `ingest_batch` (`store.rs`) | unconditional bump under `entry(entity_id)` | tenant-scoped entry |
| `charge_entity_version` (`store.rs`) | memory-ledger charge per entity key | charges the tenant-scoped key |
| `observe_entity_version` (`store.rs`) | raise mark to `event.version`; used by follower replication, hydration (`append_loaded_event`), complete tenant load and entity-scoped archive reads | uses `event.tenant_id` |
| `ensure_version_for_entity` (`store.rs`) | folds the archived version into `entity_versions` | tenant-scoped fold |
| `version_index_entities` (`store.rs`) | "entity already resolved from the archive" set, keyed by entity id | key `(tenant, entity)` |
| `conditional_append_reads_archive` (`store.rs`) | reads `version_index_entities` | tenant-scoped lookup |
| Boot WAL recovery (`EventStore::with_config`, `store.rs`) | `entry(entity_id) += 1` per recovered event | tenant-scoped entry; mark is `max(count + 1, event.version)` |
| Strict entity read (`store_strict_read.rs`) | folds version and marks entity resolved | both tenant-scoped |
| `get_entity_version` (`store.rs`) | public reader by entity id | takes `tenant_id` |
| `query_events` (`infrastructure/web/api.rs`) | returns `entity_version` for an entity filter | reads the caller's enforced tenant |
| 409 body (`error.rs`) | `{"expected_version", "current_version"}` | shape unchanged; value now tenant-scoped |
| Version manifest (`infrastructure/persistence/version_manifest.rs`) | `entities: entity -> version` | none: already one file per tenant directory |
| `resolve_entity_version`, `record_flushed_versions` (`storage.rs`) | read and write the tenant directory's manifest | none |
| `refresh_from_disk` (follower) | does not touch `entity_versions` | none |

`version_index_entities` was a second path to the same defect: once tenant A's
conditional write resolved entity X from A's archive, tenant B's conditional
write to X skipped B's archive and could reissue a version B already had on
disk.

`apps/core/src/infrastructure/web/conditional.rs` already derives ETags from the
body because of this defect; its module comment is updated.

## Migration

The manifest needs no key migration: `_version_manifest.json` already lives in
`<storage>/<tenant>/`, so its entity map is per tenant on disk. Only the
in-memory maps were shared.

Existing archives keep the numbers the shared counter gave them. A tenant's
counter starts from the highest version in its own archive, WAL or manifest, so
no version is lowered or reissued. A tenant whose history was interleaved with
another's keeps those gaps; its next version follows its own highest one.

Boot WAL recovery used to count recovered events. A WAL tail written after a
checkpoint starts above the checkpointed versions, and a tail written by the
shared counter can carry versions above the tenant's own count, so counting
alone left the mark below versions on disk. Recovery now takes the larger of
the count and the event's stamped version; events written before versions were
stamped carry 1, so the count still covers them.

## Not changed

- Stored history is not renumbered. Gaps already written into a tenant's
  versions still reveal how many writes another tenant made to that id before
  this fix. Removing them means rewriting archived events.
- An unconditional write does not read the archive before taking a version,
  by design (gh#321). After a restart, the first plain write to an entity that
  is only in Parquet takes version 1 even when the archive already holds it.
  This is independent of tenant scoping and is tracked separately.
