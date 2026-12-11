# Agent skills on AllSource: find a skill, plan and ship, remember

Three things engineers ask Claude or Codex for every day, and how each one keeps its state in
AllSource: a skill hub that finds the right skill, a planning flow that turns a feature into
tracked tasks, and an agent memory that carries decisions between sessions. Each runs AllSource
**embedded** on the laptop; with sync on, the same events reach your tenant and its web panel.
The laptop copy is the main one, not a cache.

The skills download from [all-source.xyz/docs/agent-skills](https://www.all-source.xyz/docs/agent-skills); see [Downloads](#downloads).

## The big picture

![Engineer and hub curator, Claude or Codex, three jobs, one AllSource store](diagrams/overview.svg)

*Person = a role, cog = the agent, server = a skill or tool, cylinder = AllSource, window = web
UI; solid arrow = a request or a write, dashed arrow = a copy that runs on its own.*

| You want to… | You say | What runs | What AllSource keeps |
|---|---|---|---|
| find the right skill | "is there a skill to write up this meeting?" | a hub's router skill, here `howl`, built by wolf-pack | the hub's catalogue as `hub.*` events, and each entry embedded in Prime for routing |
| build a feature end to end | "plan this feature" | the `ritual` skill, then chronis (`cn`) for each task | the flow's epic and its tasks, every claim and done |
| pick up where you left off | "what did we decide about the database?" | AllSource Prime, the agent's memory | decisions and facts the agent saved, searchable by meaning |

## Use case 1: find a skill

![Curator builds the hub with pack; the engineer asks; the router routes to trail-notes](diagrams/usecase-find-a-skill.svg)

A curator submits a folder of skills to wolf-pack's `pack`, reviews each one, and indexes the
accepted ones; every submission and verdict is an AllSource event, and `pack index` embeds each
entry in Prime. An engineer asks for help in plain words. The hub's router skill runs
`pack route`, which ranks the catalogue by meaning, and answers `use trail-notes`; the agent
installs the plugin that carries it and writes up the meeting.

The downloads are the fictional `howl` example hub: the `howl-router` plugin, and `trail-pack`
and `den-pack`, the plugins it routes to. `pack` is open source at
[wolven-tech/wolf-pack](https://github.com/wolven-tech/wolf-pack)
(`cargo install --git https://github.com/wolven-tech/wolf-pack wolf-pack` installs `pack`). Where
`pack` or its Prime cannot be reached, the router skill chooses from its own plugin table by
description and says the router was not used.

## Use case 2: plan and ship a feature

![The ritual skill creates an epic and tasks, the agent works them, cn tui shows the board](diagrams/usecase-plan-and-ship.svg)

`ritual` walks a feature through Think, Spec, Plan, Build, Review, Ship and Reflect. It anchors
the flow on one epic in chronis (`cn`, `cargo install chronis`) and cuts the plan into tasks
under it. The agent asks what is ready, claims a task and marks it done; each is an event in the
repository's `.chronis/` folder, an embedded AllSource store. `cn tui` shows the board.

## Use case 3: remember across sessions

![A decision saved on Monday is recalled on Tuesday and visible in the web panel](diagrams/usecase-remember.svg)

*The Postgres decision is an example, not a real record.*

An agent session saves a decision to Prime. The next session that uses the same Prime data asks
it and gets the decision back with its reason. With `--sync-to` set, the decision also appears
in the web panel's Memory tab.

## Under the hood

### Storage options

| Option | Who writes | Where the events live | How you get it |
|---|---|---|---|
| Embedded, one process | the `cn`, `pack` or `allsource-prime` process itself | `.chronis/` in the repo, `.wolf-pack/`, or `~/.prime/memory` (`--data-dir`; `cn prime setup` points a project at `.chronis/prime/` instead) | the default |
| Embedded, shared over HTTP | one `allsource-prime --mode http` (port 3905) that holds `prime.lock` | the same `~/.prime/memory` | several sessions point at one HTTP Prime instead of each starting their own |
| Synced to AllSource Core | the embedded store, through a sync loop or `cn sync` | your tenant, shown in the web panel | `cn init --remote <url> --api-key …` then `cn sync`; `allsource-prime --sync-to <url> --api-key …` (flushes every 1000 ms by default); `pack --core <url>` |

Chronis and Prime stores have the same layout: `wal/wal-*.log` for the write-ahead log and
`storage/default/<YYYY-MM>/events-*.parquet` for the folded segments. Only one process can write
a Prime data dir; a second Prime on the same dir comes up as a read-only replica
(`prime_stats` reports `writable: false`), which is what the shared HTTP option is for.

### Containers, with Codex as the client

![Codex, chronis and Prime over two embedded AllSource stores, synced to AllSource Core](diagrams/allsource-storage-containers.svg)

Codex starts Prime as an MCP server from `[mcp_servers.prime]` in `~/.codex/config.toml`, and an
`AGENTS.md` line tells it to run `cn` with `--toon`. Give Prime its key through `PRIME_API_KEY`
in the server's environment, not in `args`: arguments are visible in the process list.

![One Codex task: pick, recall, remember, finish](diagrams/allsource-codex-flow.svg)

## Downloads

| File | What | Install |
|---|---|---|
| [ritual.zip](https://www.all-source.xyz/skills/ritual.zip) ([repo](../../../apps/web/public/skills/ritual.zip)) | the `ritual` skill: idea to shipped change, anchored on a chronis epic | unzip into `~/.claude/skills/` (Claude Code) or `~/.agents/skills/` (Codex); needs `cn` |
| [howl-router.zip](https://www.all-source.xyz/skills/howl-router.zip) ([repo](../../../apps/web/public/skills/howl-router.zip)) | the example hub's router plugin | a plugin directory: add it to a local marketplace, or copy `skills/howl/` into your skills folder |
| [trail-pack.zip](https://www.all-source.xyz/skills/trail-pack.zip) ([repo](../../../apps/web/public/skills/trail-pack.zip)) | `trail-notes`: meeting write-ups with decisions, owners and dates | as above, or copy `skills/trail-notes/` |
| [den-pack.zip](https://www.all-source.xyz/skills/den-pack.zip) ([repo](../../../apps/web/public/skills/den-pack.zip)) | `den-lint`: workspace lints for Rust repositories, with their rules | as above, or copy `skills/den-lint/` and `rules/` |

Diagram sources: the `.markdy` file beside each SVG in [diagrams/](diagrams/), drawn with
[Markdy](https://markdy.com).

## What was checked

On 2026-12-09, on one laptop: `allsource-prime --help`, `cn --help`, `cn init --help`,
`cn sync --help`; `mode = "embedded"` in four `.chronis/config.toml` files; the layout of a
`.chronis/` store and of `~/.prime/memory`; the wolf-pack README and its `howl` example.

On 2026-12-11, against source: Prime's flags and defaults (`--mode http`, port 3905,
`PRIME_API_KEY`, `--sync-to`, 1000 ms sync interval), `prime.lock` and the read-only replica's
`writable: false`; `cn init --remote --api-key`, `cn sync` and `cn sync --git`; `pack submit`,
`index`, `route` and `--core` in the public wolf-pack repository, whose `howl-router` plugin is
byte-identical to the download. The website served `/docs/agent-skills` and each zip with HTTP
200, byte-identical to the repository copies.

Not checked: how `cn sync` moves events; whether the web panel shows chronis tasks; installing
the zips into a fresh client; building `pack` with `cargo install --git`.
