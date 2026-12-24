# Architecture Decision Records

This directory contains Architecture Decision Records (ADRs) documenting significant technical decisions in the AllSource Chronos project.

## Index

| ADR | Title | Status | Date | Release |
|-----|-------|--------|------|---------|
| [001](001-embedded-core-library.md) | Embedded Core Library API | Accepted | 2026-02-28 | unreleased |
| [002](002-crash-safe-compaction.md) | Crash-Safe Token Compaction | Accepted | 2026-03-01 | unreleased |
| [003](003-batch-ingestion-single-lock.md) | Batch Ingestion with Single Lock | Accepted | 2026-03-01 | unreleased |
| [004](004-projection-backfill.md) | Projection Backfill on Registration | Accepted | 2026-03-01 | unreleased |
| [005](005-postgresql-removal-event-sourced-metadata.md) | PostgreSQL Removal, Event-Sourced Metadata | Accepted | 2026-02-14 | v0.10.0 |
| [006](006-server-side-projections-fold-on-read.md) | Server-Side Projections (Fold-on-Read) | Accepted; partly superseded by 021 | 2026-02-17 | v0.10.5 |
| [007](007-domain-value-objects.md) | Domain Value Objects for Type Safety | Accepted | 2026-02-02 | v0.9.1 |
| [008](008-vector-search-fastembed.md) | Vector Search with fastembed | Accepted | 2026-02-03 | v0.10.0 |
| [009](009-simd-json-zero-copy-deserialization.md) | simd-json Zero-Copy Deserialization | Accepted | 2026-02-03 | v0.10.0 |
| [010](010-native-arm64-ci.md) | Native ARM64 CI Runners | Accepted | 2026-02-03 | v0.10.0 |
| [011](011-prime-entity-id-enum.md) | Typed EntityId Enum for Prime | Accepted | 2026-03-20 | unreleased |
| [012](012-prime-directed-adjacency.md) | Unified DirectedAdjacencyProjection | Accepted | 2026-03-20 | unreleased |
| [013](013-prime-atomic-deletion.md) | Atomic Node Deletion via Batch Ingestion | Accepted | 2026-03-20 | unreleased |
| [014](014-prime-facade-decomposition.md) | Facade Decomposition into Sub-API Modules | Accepted, not implemented | 2026-03-20 | unreleased |
| [015](015-prime-vector-index-generation.md) | Generation Counter for VectorIndexProjection | Accepted | 2026-03-20 | unreleased |
| [016](016-prime-eventual-consistency.md) | Eventual Consistency Model for Prime | Accepted | 2026-03-20 | unreleased |
| [017](017-chronis-prime-integration.md) | Chronis Prime Integration | Accepted | 2026-03-26 | unreleased |
| [018](018-embedded-eager-parquet-hydration.md) | Eager Parquet Hydration on Embedded Boot | Accepted | 2026-05-30 | chronis v0.7.2 |
| [019](019-compile-time-edition-gating.md) | Edition Gating is Compile-Time | Accepted | 2026-06-01 | — |
| [020](020-prime-stateless-over-core.md) | Prime as a Stateless Engine over Core | Accepted, implemented and deployed | 2026-06-09 | — |
| [021](021-views-folded-by-query-service.md) | Views Folded by the Query Service, Stored in Core | Accepted | 2026-10-27 | unreleased |
| [022](022-tenant-self-serve-client-keys.md) | Tenant Self-Serve for Registered Client Keys | Proposed | 2026-12-11 | unreleased |
| [023](023-hosted-event-search.md) | Hosted Event Search Through the Gateway and the SDKs | Accepted | 2026-12-15 | 2026-12-16 (Core, control plane v153, allsource-embed; TS SDK 0.32.0) |
| [024](024-chronis-roadmap-goals-bets-leases.md) | Chronis Roadmap: Goals, Bets, Confidence, Links and Leased Claims | Proposed | 2026-12-17 | unreleased |
| [025](025-off-site-core-backup.md) | Off-Site Storage Backups of Hosted Core | Accepted; off in hosted production | 2026-12-16 | unreleased |
| [026](026-approval-gated-signing.md) | Approval-Gated Signing in Core's KMS | Proposed | 2026-12-16 | unreleased |
| [027](027-posthog-growth-engine.md) | PostHog as the Growth Instrument, Fed by a Core Outbox | Accepted, implemented and deployed | 2026-12-18 | 2026-12-19 (control plane v157+, allsource-web v53) |
| [028](028-prime-supersedes-edges.md) | Prime Recall Honours Explicit `supersedes` Edges | Accepted, implemented | 2026-12-24 | unreleased |

## Format

Each ADR follows the structure:
- **Context**: What problem are we solving?
- **Decision**: What did we decide and why?
- **Consequences**: What are the trade-offs?

ADRs are immutable once accepted. If a decision is reversed, a new ADR supersedes the old one (with a `Superseded by` link).
