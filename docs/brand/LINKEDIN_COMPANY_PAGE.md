# AllSource LinkedIn company page

Published on 2026-09-30. Company ID: `146657792`. Repositioned on 2026-12-15
to match the engineering-harness homepage (`apps/web/src/app/page.tsx`).
AllSource is what teams build a harness with, never the harness itself. Each
field below was read back from the admin edit page after saving.

## Page details

| Field | Value |
| --- | --- |
| Name | AllSource |
| Public URL | https://www.linkedin.com/company/allsource-event-store/ |
| Website | https://www.all-source.xyz |
| Industry | Software Development |
| Organization size | 2–10 employees; confirmed by owner on 2026-09-30 |
| Organization type | Privately held |
| Logo | Existing `apps/web/public/logo.png` |
| Custom button | Learn more → https://www.all-source.xyz/#build-your-first-harness (not shown in the member-view header without Premium) |
| Cover | `linkedin-banner.png` (2256×382, rendered from `linkedin-banner.html`) |

The public URL slug still says `event-store`. Changing it breaks existing links.

## Tagline

Event store and agent memory for building your own engineering harness. From terminal to work delivered.

## Overview

AllSource is the event store and agent memory teams use to build their own
engineering harness, from terminal to work delivered.

Your team keeps release rules in Git and shares approved skills across its
coding agents. AllSource keeps the release evidence. When a release stalls, the
next engineer or a fresh agent can see which check failed and what finally
shipped.

• AllSource Core: a Rust event store that records changes as immutable events, with replay and point-in-time queries
• AllSource Prime: graph, vector and temporal memory for AI agents over MCP. Hand a release to a new Claude Code or Codex session with the evidence attached
• Share approved skills with Wolf Pack

Start with the runnable checkout example: build a release harness on your
laptop, trace a change from a Git commit through staging and production, then hand the evidence to a fresh agent.
Public source, documentation and runnable benchmarks explain the capabilities
and their limits.

Created by Decebal Dobrica and published by Wolven Tech.
Explore the product at https://www.all-source.xyz and source at https://github.com/all-source-os/all-source.

## Specialties

Event sourcing; event stores; Rust; CQRS; event replay; temporal queries;
data provenance; AI-agent memory; knowledge graphs; vector search;
Model Context Protocol; developer infrastructure; engineering harness;
release engineering; coding agents; agent skills.

## Cover image

Render the banner from its source after editing it:

```bash
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless=new \
  --hide-scrollbars --force-device-scale-factor=2 --window-size=1128,191 \
  --screenshot="$PWD/docs/brand/linkedin-banner.png" \
  "file://$PWD/docs/brand/linkedin-banner.html"
```

Content starts at x=300 because the page logo covers the lower-left corner on
desktop.

## Publication checks

- The public page resolves to AllSource under `allsource-event-store`.
- Product descriptions come from `apps/web/src/components/sections/hero.tsx`,
  `harness-home.tsx` and `docs/brand/BRAND_GUIDE.md`.
- The page represents the AllSource product business published by Wolven Tech;
  it does not claim a separate legal incorporation.
- The website footer and Organization `sameAs` use the company URL.
- Deployment target: Fly application `allsource-web`.
