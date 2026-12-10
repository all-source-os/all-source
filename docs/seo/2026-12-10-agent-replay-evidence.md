# Event replay checklist link: 10 December 2026

Status: draft for review. Product source change adds a contextual link from the event-sourcing-for-AI-agents page to the existing replay validation checklist. The [HTML preview](2026-12-10-agent-replay-preview.html) is a reconstructed excerpt, not a production render.

## Evidence

- The 10 December portfolio PostHog review recorded 40 reported visitors to `/event-sourcing-for-ai-agents` over the preceding 30 days. Bot and monitoring traffic were not reliably excluded; this is not proof of buyer intent or indexing.
- Repository source contains the destination route at `apps/web/src/app/(marketing)/event-replay-validation-checklist/page.tsx`. The public source and destination were inaccessible to the web reader during this review. Production behavior remains unverified.
- [Microsoft's event sourcing guidance](https://learn.microsoft.com/en-us/azure/architecture/patterns/event-sourcing) describes rebuilding state from an ordered event stream and the complexity of projections and schema evolution. The link makes no new product-performance or commercial claims.
- Base revision was `556f6950`. Browser rendering, target-route availability on the release candidate, independent review and production publication remain unverified.

## Verification

Run the repository's normal checks against the final PR revision. Open the built page at desktop and mobile widths; follow the checklist link and verify the destination. Record deployment and indexing separately. A link or preview does not establish a purchase or customer outcome.
