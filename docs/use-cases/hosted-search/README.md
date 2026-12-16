# Hosted event search: a notes app on one API key

A notes app writes each note as one `note.added` event and searches the notes by
meaning through `@allsourcedev/client` 0.32.0 against `api.all-source.xyz`. It
runs no vector database and no embedding model, and it never sends a tenant id.

Write-up: [Hosted event search](https://www.all-source.xyz/blog/hosted-event-search-case-study).
Design: [ADR-023](../../adr/023-hosted-event-search.md). Operations:
[HOSTED_SEARCH runbook](../../runbooks/HOSTED_SEARCH.md). App:
[notes-mvp-allsource](../../articles/examples/notes-mvp-allsource/).

## The request path

![The app calls the gateway, which sets the tenant from the key; Core appends to the log and indexes enrolled tenants through allsource-embed](diagrams/overview.svg)

## The first search

![The first search answers 503 index_building while Core backfills; the SDK retry gets hits 5 s later; new notes are searchable in 0.4-0.5 s](diagrams/first-search.svg)

## The indexer's rule

A tenant turns ready only after every event handed to the indexer for it is
indexed, counted as skipped, or will be paged again (`EventSearch::repage`).

![Every event is indexed, skipped after three refusals, or dropped and repaged](diagrams/invariant.svg)

## Production results, 2026-12-16

| Check | Result |
|---|---|
| Fresh tenant, first search | `503 index_building`, results 5 s later |
| Write to searchable, enrolled tenant | 0.4 s and 0.5 s |
| Cross-tenant search, including a spoofed `tenant_id` | 0 hits |
| Core restart | enrollment kept |
| `allsource-embed` stopped 56 s during writes | 0 events lost |
| Notes app smoke test, `@allsourcedev/client` 0.32.0 | passed |

## Diagrams

Each `.svg` is the static render of the `.markdy` file beside it in
[diagrams/](diagrams/), drawn with [Markdy](https://markdy.com). The blog post
embeds the same scripts animated (`apps/web/src/lib/rehype-markdy.ts`). To
re-render after an edit:

```bash
npx -y @markdy/cli@1.6.3 lint diagrams/<name>.markdy --strict
npx -y @markdy/cli@1.6.3 render diagrams/<name>.markdy --out diagrams/<name>.svg
```

`hero.markdy` is the post's card: render it at 630 px high and centre it on a
1200x630 canvas of its own background colour, saved as
`apps/web/public/assets/blog/hosted-event-search-case-study-dark.webp`.

For the other diagrams, copy the SVG to `apps/web/public/assets/blog/hosted-search-<name>.svg` and
paste the script into the matching fence in
`apps/web/content/hosted-event-search-case-study.mdx`.
