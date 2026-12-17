---
title: "Agentic roadmaps on Chronis: what exists, what the field does, and what is missing"
status: CURRENT
last_updated: 2026-12-17
---

# Agentic roadmaps on Chronis: what exists, what the field does, and what is missing

**Question.** Can Chronis be the base for one central roadmap system that AI
agents and people both work from, from goals down to the task an agent claims?
What already exists in our own tooling, what do the leading community tools do,
and what would Chronis need?

**Answer.** Chronis has the right foundations: an immutable event stream per
task, a ready/claim/done loop, approvals, cascade, TOON output, and a remote
mode that points every repository at one shared Core. It stops at the epic.
Goals, bets and confidence live outside it today, in `cos` state files and
markdown, and nothing links a task to the goal it serves. The community has not
solved that layer either. Open-source trackers stop at epics; only Paperclip
(goal ancestry) and the SaaS tools (Linear, Plane initiatives) model anything
above. A goal → bet → epic → task hierarchy on Chronis events, with
rock/sand/water confidence, evidence-gated done and reports generated from the
stream, would be ahead of every tool surveyed here.

**Status.** Research only. No design is approved and no Chronis tasks were cut.
Open decisions are listed at the end.

Labels used below: **observed** (read this session, source named),
**third-party** (secondary article only), **not verified**.

## 1. Chronis as it stands

Read from this repository on 2026-12-17 unless noted.

- **Model** (`apps/chronis/src/domain/task.rs`): `id`, `title`, `priority`
  (p0–p3), `status` (open / in-progress / done), `task_type` (task / epic /
  bug / feature), `parent`, `claimed_by`, `blocked_by`, `created_at`,
  `done_reason`, `done_at`, `awaiting_approval`, `approved`, `approved_at`,
  `description`, `archived`. There is no label, goal, bet, confidence, owner,
  repository or link-to-document field.
- **Events** (`apps/chronis/README.md`): `task.created`, `task.updated`,
  `task.dependency.added|removed`, `workflow.claimed`, `workflow.released`,
  `workflow.step.completed`, `workflow.approval.granted`, `task.archived`,
  `task.unarchived`.
- **Agent surface**: `cn ready → claim → done` with `CN_AGENT_ID`, `--cascade`
  over epics, TOON on every command, `cn tui` and `cn serve` (kanban, tree,
  graph views over HTMX), `cn prime setup` for AllSource Prime memory over MCP.
- **Centralization already exists in the storage model.** Remote mode
  (`mode = "remote"` in `.chronis/config.toml`) sends every write to one Core
  and replays its events into a local projection. Embedded mode can `cn sync`
  with a remote Core. Authentication is either an API key or a registered P-256
  client key signing short-lived ES256 assertions. The hosted path, with tenants,
  per-user keys and agent registration, is written up in
  `docs/launch/CHRONIS_CLOUD_LAUNCH_PLAN.md`, which lists two open gaps:
  unified OAuth-to-Core-key auth, and plan-quota enforcement.
- **Release** (crates.io API, observed 2026-12-16): latest `0.9.3`, published
  2026-11-06; 415 downloads in total.

## 2. How Chronis is used in practice

Observed on one machine (decebal's laptop) on 2026-12-16. This is one user's
setup, not a survey of users.

- **44 checkouts** under `~/Projects` carry a `.chronis/config.toml`, and none
  sets `remote_url` or `mode = "remote"` (grep, 2026-12-17), so each store is a
  silo. Most are worktrees of a handful of repositories. In one repo, `cn sync` failed with
  `sync requires [sync] remote_url in config.toml`. The installed CLI is
  `0.8.0`, behind `0.9.3`.
- **`cos`** (iProov's `grimoire/apps/cos`) is the de facto central layer. It
  shells `cn ready --toon` in every repository that has a `.chronis/`
  (`gather.rs:320-321`), computes KPIs from
  `cn list --parent … --depth all --format json` (`kpi.rs`), scans flows, and
  renders a status report. Its only Chronis write is `cn approve`
  (`ritual.rs:266-269`).
- **The roadmap lives outside Chronis.** Goals and bets with rock / sand / water
  confidence sit in `cos` `goals.md` and `state.json`; a `tactician` agent reads
  them for a daily brief. Project roadmaps are markdown status tables that are
  updated by hand. A Chronis task points at its roadmap item through free text
  in the title only.
- **Planning front ends overlap.** `ritual` and `ritual-full` anchor a whole flow
  on one Chronis epic. `create-plans` writes markdown roadmaps but defers to
  Chronis when `.chronis/` exists. `claude-beads` turns a PRD into an epic. Jira
  sits beside them through a ticketing skill. These skills are copied into at
  least eight repositories, and the copies have not been diffed.
- **Documentation disagrees on durability.** The `ritual` skill says Chronis
  data is untracked and a worktree's store "dies with it"; at least one consuming
  repository's `CLAUDE.md` says `.chronis/` is tracked in git. With remote mode
  the question goes away.

Three failures observed in one working session (fortimus, 2026-12-04 to 12-10)
show what the missing pieces cost:

1. **A claim collision went unnoticed.** One agent ran `cn claim` on a task
   another session already held. The command printed nothing; both agents fixed
   the same bug in separate pull requests, and one fix was pulled from its PR.
2. **Roadmap status was reconciled by hand.** Marking roadmap items done meant
   editing markdown tables to match closed tasks, with nothing checking that
   they agreed.
3. **The status report was written from scratch.** A "what shipped, where we
   stand" report was assembled from the pull-request list and documents. None
   of it was generated from task events, although every fact in it had a
   Chronis or Git event behind it.

## 3. The community, December 2026

Stars and release dates read through the GitHub API on 2026-12-16; claims
checked against each project's README unless marked.

| Tool | Stars | Store | Agent interface | Above-epic layer | Claim | Notable |
|---|---|---|---|---|---|---|
| [spec-kit](https://github.com/github/spec-kit) | 155.8k | markdown specs | skills/commands | constitution | none | `converge` loop: implement until the spec reports converged |
| [Paperclip](https://github.com/paperclipai/paperclip) | 122.3k | Postgres | API, MCP gateway, heartbeats | **goal ancestry on every task** | atomic checkout + lock | per-agent budgets with auto-pause, approvals |
| [OpenSpec](https://github.com/Fission-AI/OpenSpec) | 77.2k | markdown specs + change folders | skills | none | none | change → archive merges spec deltas; cross-repo "Stores" (beta) |
| [Plane](https://github.com/makeplane/plane) | 64.3k | Postgres | MCP + query language (third-party) | initiatives, milestones (third-party) | none | open-source Linear alternative, AGPL |
| [beads](https://github.com/gastownhall/beads) | 29.7k | Dolt | `bd` CLI, `bd prime` | none | atomic `--claim` | six dependency types, memory compaction of closed work |
| [Taskmaster](https://github.com/eyaltoledano/claude-task-master) | 28.6k | files (not verified) | MCP (7–36 tools) | tags as workstreams | not verified | PRD parsing, complexity scoring |
| [Gas Town](https://github.com/gastownhall/gastown) | 19.1k | beads | `gt` CLI | convoys | sling / hook | stuck-agent witness, bisecting merge queue |
| [CCPM](https://github.com/automazeio/ccpm) | 8.5k | `.claude/` files + GitHub issues | Agent Skill | PRD | GitHub assignee | `depends_on` / `conflicts_with`, worktree per epic |
| [Backlog.md](https://github.com/MrLesk/Backlog.md) | 7.7k | markdown + YAML | CLI `--json`; MCP removed in 1.x | milestones | assignee + takeover | "waiting for you" inbox for agent questions; decisions |
| [beads_viewer](https://github.com/Dicklesworthstone/beads_viewer) | 1.8k | reads beads | `--robot-*` flags | none | none (by rule) | critical path, PageRank, drift, `--as-of` |
| Chronis | 4 (repo) | event WAL + Parquet | CLI, TOON | none | `CN_AGENT_ID` | full event stream, approval, cascade, remote Core |

Also seen: Linear (agents as delegates, MCP), GitHub Projects (agent session
status on issues since 2026-03-26), Kiro specs (dependency waves), two small
Shape Up plugins that run a human-owned betting table, and
[Vibe Kanban](https://github.com/BloopAI/vibe-kanban), whose README now opens
with "Vibe Kanban is sunsetting."

**What the leaders share.** A ready → claim → done loop. One owner at a time
(atomic claim, checkout, delegate). Specs or PRDs upstream of tasks. An output
contract for agents separate from the human view (TOON, `--robot`, `--json`). A
context primer injected at session start (`bd prime`, agent-instructions
blocks). Human gates at approval points. A worktree per unit of work.

**What churns.** Vibe Kanban is shutting down, Backlog.md removed its MCP
server, CCPM rewrote itself as a skill, OpenSpec renamed its commands. Data
models outlive interfaces, which favours an event store over a UI-first product.

## 4. What nobody has solved

Inferred from the table above.

- **The layer above the epic.** Among repository-local, open-source tools, none
  links goal → bet → epic → task with rollups. Paperclip's goal ancestry is the
  closest, on a hosted Postgres stack.
- **Done that proves something.** Trackers record that a task was closed, not
  what demonstrated it. spec-kit's converge loop and Kiro's per-task
  "requirements satisfied" lines are partial answers.
- **Traceability over time.** No tool joins a requirement, the task that
  delivered it and the commit, and keeps that join queryable after the work
  closes.
- **Agents that die holding work.** Only beads_rust (stale-claim diagnostics)
  and Gas Town (a witness process) look for them.
- **Estimation without time.** Taskmaster scores complexity, CCPM records
  effort, and both are durations in disguise. The two Shape Up plugins are the
  only non-time framing seen.
- **Cross-repo state without a server people have to run.** beads needs a Dolt
  server for many writers; Claude Code's task list is one machine; OpenSpec's
  cross-repo store is beta.

Chronis already answers the last point with remote mode, and its event stream
is the natural base for the first three.

## 5. What a Chronis roadmap system would add

Each item names where the idea comes from and how well it is understood, on
the rock / sand / water scale (confidence, not size).

| # | Addition | Source of the idea | Confidence |
|---|---|---|---|
| 1 | **One stream for all repositories**: remote mode as the default for teams, `0.9.x` everywhere, repository as an event attribute | Chronis remote mode | rock |
| 2 | **Goal and bet above the epic**: `goal` and `bet` task types, `cn show` and `cn ready` emit each task's ancestor chain so an agent sees why it is doing the work; rollups computed by folding | Paperclip goal ancestry | sand |
| 3 | **Confidence as data**: rock / sand / water on bets, plus "what moves it up a tier"; a human-only `cn bet` event; unbet work does not queue | Shape Up plugins; `cos` goals today | sand |
| 4 | **Loud, leased claims**: a second `cn claim` on a held task fails with the holder named; a claim lease plus heartbeat; `cn ready` re-offers expired claims | beads `--claim`, Gas Town witness, the fortimus collision | rock |
| 5 | **Evidence-gated done**: `cn done --evidence <sha|pr|cmd>`; `cn approve` stays the human gate | spec-kit converge, Kiro | sand |
| 6 | **Links to documents**: a task or bet references its RFC, design or roadmap item by path, so markdown roadmaps can be checked against events | fortimus hand reconciliation | rock |
| 7 | **Graph triage for agents**: critical path, unblock counts, stale and cyclic work, with `--as-of <timestamp>` (native to an event store) | beads_viewer | sand |
| 8 | **Reports from the stream**: the "what shipped / where we stand" report, Slack post and Notion page generated from events instead of written by hand; `cos` becomes a reader, not the store of record | `cos` report, the fortimus status report | sand |
| 9 | **Agent questions as events**: `cn ask` / `cn decide` so an agent parks on a human decision without ending its session | Backlog.md inbox and decisions | water |
| 10 | **One front end per job**: `ritual` for a flow, a betting command for bets, `create-plans` retired or rebuilt over the same store | local inventory | sand |

## 6. Decisions needed before a design

- **Where the central Core runs.** The hosted gateway (`api.all-source.xyz`) or
  a self-hosted Core per organisation. For a company using Chronis for internal
  work, where its task data lives is the user's call, not a default.
- **What moves into Chronis and what stays in `cos`.** Goals and bets as Chronis
  types, or `cos` keeps them and links by ID.
- **How far to extend the model.** New task types and a link field are additive
  events; per-tenant custom fields are a larger contract.
- **Which front ends survive.** `ritual` is the documented planning flow here;
  whether `create-plans` and the PRD-to-epic skill stay is open.

## 7. What was not checked

- Linear initiatives, Plane initiatives and Taskmaster's storage format were
  read from third-party pages or not at all.
- No beads fork beyond beads_rust, beads_viewer and Gas Town was examined.
- Chronis use was observed on one machine. The 44 local stores were counted and
  their configs grepped, not read; skill copies across repositories were not
  diffed.
- No hosted-Core configuration was tested.
- Star counts are a popularity signal, not evidence of fitness.
