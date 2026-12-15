# LinkedIn company post: engineering harness repositioning

Status: published 2026-12-15 on the AllSource company page (`146657792`):
https://www.linkedin.com/feed/update/urn:li:activity:7538569663065026560/
Framework: PAS (problem, agitation, solution), the conversion post in the
4-3-2-1 mix. The CTA points at a real asset: the runnable checkout example on
https://www.all-source.xyz/#build-your-first-harness.

Facts come from `apps/web/src/components/sections/hero.tsx` and
`harness-home.tsx` as of `6fb3e28b`. Published with the homepage link card.

AllSource is what a team builds its harness with, not the harness itself. Copy
that says "AllSource is a harness" misstates the product.

## Post

A release stalls in production. Staging passed. The engineer who ran it has gone home, and the agent that helped has lost its context.

The next person has to work out which check failed, which build it was, and what finally shipped. Usually that answer is spread across CI logs, a chat thread and someone's terminal history.

AllSource gives your team the parts to build its own release harness around that handoff:

- Release rules and the checkout skill live in Git
- Every release attempt, with its skill version and check results, goes into Prime, an event-sourced memory store
- A fresh Claude Code or Codex session connects over MCP and answers from that evidence, citing the commits

The runnable example needs Git, Node 22+ and Rust. It creates a disposable repo and runs two candidate releases: staging passes, production holds, a fix ships. Then you ask a new agent: "Why did staging pass and production hold? Which fix shipped?"

Limits: both environments are simulated and it runs on one machine. Postgres can store the same records. What you get here is the release history, agent queries over it, and Wolf Pack, a skill hub that turns review decisions into installable plugins.

Try it: https://www.all-source.xyz/#build-your-first-harness

What does your team have to reconstruct after every stalled release?

## Pre-publish checks

- Paragraph spacing and hyphen bullets survived in the composer preview.
- No emoji, British spelling, no invented personal experience.
