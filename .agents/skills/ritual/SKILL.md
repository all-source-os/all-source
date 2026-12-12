---
name: ritual
description: "The one flow from an idea to a shipped change: Think, Spec, Plan, Build, Review, Ship, Reflect, with a file handed between each step and a Chronis epic as the flow's anchor. Use for any planned work: designing a feature, writing a spec or PRD, cutting beads, working the ready beads, reviewing, shipping, or a retro. Triggers on: plan this feature, brainstorm, spec out, write a design, create a prd, create beads, convert prd to beads, work the beads, what step is this in, ship it, reflect, retro."
---

# ritual

One flow for planned work. A flow is one Chronis epic; every step hands the next one a file,
and the epic's description names each file. `cos`
([chief-of-staff](https://github.com/decebal/chief-of-staff-v3), optional) reads every flow on
the machine and shows which step it is in (`cos flows`); every step also works without it.

This skill routes. It names the step, loads that step's reference, and stops at each gate.

**Requires** Chronis (`cn`, `cargo install chronis`), `ritual-feedback` ([Feedback](#feedback))
and this skill's approval check, `ritual-check` (`cargo install --locked --path scripts` from
this skill's directory).
**Uses** allstack's run-free tools when installed ([allstack](#allstack-tools-no-run)) and the
`$forge-prove-it` skill in Review. **Optional:** `cos`, graphify, codex-guard;
[ritual-full](../ritual-full/SKILL.md)'s preflight requires graphify, codex-guard and allstack,
and reports `cos` as a soft row. EGM is off in both unless the user asks for it
([Opt-in: EGM](#opt-in-egm)). Check the tools with `ritual-feedback preflight` (exit 1 when `cn`
is missing; spawning checks cached in `~/.ritual/preflight.json`, `--recheck` to redo them,
`--stale <tool>` after a tool fails in use). Its soft `forge-prove-it` row reads
`~/.claude/skills/`; on Codex look under `~/.agents/skills/` or `.agents/skills/` instead.
Install and a worked example:
[ritual, zero to hero](https://github.com/decebal/decebal-claude-skills/blob/main/docs/ritual-zero-to-hero.md).
Codex does not expand `@` imports, so every reference below is a plain path to read.

## Find the step

Run `cos flows --json` when `cos` is installed: each flow carries its repo, epic and inferred
step. Without `cos`, read the epic: `cn show <epic> --toon` and
`cn list --parent <epic> --depth all --toon`.

| Step | Reference | You are here when |
|---|---|---|
| Think | [think.md](references/think.md) | there is an idea and no brief, or no epic yet |
| Spec | [spec.md](references/spec.md) | a brief exists and the epic is not approved |
| Plan | [plan.md](references/plan.md), [beads.md](references/beads.md) | the epic is approved and has no beads |
| Build | [build.md](references/build.md) | beads are open or in progress |
| Review | [review.md](references/review.md) | every bead is done and no clean review is newer than the last change |
| Ship | [ship.md](references/ship.md) | the newest review is clean |
| Reflect | [reflect.md](references/reflect.md) | the PR merged (`ritual-shipped:`) and no report is named |

`drift` means the design changed after approval: go back to Spec for a new review and approval.

A bug fix with a clear reproduction skips Think and Spec: investigate with
`$systematic-debugging`, then Build. A one-line or mechanical change needs no flow at all.

Report the step in one line before acting: `ritual: <repo> <epic> is at <step> because <fact>`.

## What the steps hand over

| Step | Writes | Names it on the epic as |
|---|---|---|
| Think | `docs/plans/YYYY-MM-DD-<slug>-brief.md` | `ritual-brief: <path>` |
| Spec | the flow's branch; `…-design.md` and two `…-design-review-*.md` committed on it | `ritual-branch: <branch>`, `ritual-design: <path>`, then `ritual-approved: …` (appended with `cn`, on the user's decision) |
| Plan | `…-plan.md` (PRD, gates, testing trophy) on the branch; beads under the epic | `ritual-plan: <path>` |
| Build | commits on the branch | the beads, closed with a reason |
| Review | `…-code-review.md` with the repo's prove-it verdict, or a review on the PR; a forged `prove-it` skill when the repo had none | `ritual-review: <path or PR> clean` or `… findings` |
| Ship | the PR and its evidence (`$pr-proof`, `allstack check` receipts) | `ritual-pr: <url>`, then after the merge `ritual-shipped: <commit>` |
| Reflect | `docs/reports/YYYY-MM-DD-<slug>.md` | `ritual-report: <path>` |

Name a file with `cn task edit <epic> --append-description "ritual-<key>: <value>" --toon`; the
newest line of each key wins. An epic with no `ritual-` line is a legacy flow from before the
ritual, and `cos flows` reads its step from its beads alone. Every new file under `docs/` gets a
line in the repo's docs index in the same commit.

## The gates

- **Spec → Plan:** `ritual-check check <epic>` exits 0: the epic is approved in Chronis and the
  design on the flow's branch is unchanged since its `ritual-approved:` digest. `ritual-check` is
  this skill's Rust binary under `scripts/` ([spec.md](references/spec.md#approve));
  `cos ritual check` is an optional equivalent. Never cut beads for an unapproved design. The
  approval is the user's decision: append the `ritual-approved:` line and run `cn approve <epic>`
  only when the user explicitly tells you to approve in this conversation, quote that
  instruction in your report, and never approve on your own initiative.
- **Build → Review:** every bead done, and the repo's tests ran. A compile, a lint or a
  `--no-run` build is not a test run. Each gate runs as an `allstack check` receipt, or under
  `timeout -k 15 300` without allstack.
- **Review → Ship:** prove-it runs on every Review: a reviewer with fresh context ran the repo's
  prove-it (forged first if missing) on the PR range and returned clean, newer than the last change.
- **Ship:** one PR, one commit, the test plan ticked, `codex-guard pr-guard` satisfied.

A human approves the design; nothing else in the flow waits on a person. Manual and external
actions never become beads ([actionability.md](references/actionability.md)).

## Feedback

Every run records what happened, so this skill improves from evidence rather than memory.
`ritual-feedback` appends events to an embedded AllSource store at `~/.ritual/feedback`
(`$RITUAL_FEEDBACK_DIR` overrides), shared with Claude Code runs on the same machine. Install:
`cargo install --locked --git https://github.com/decebal/decebal-claude-skills ritual-feedback`.

Record one event at each of these moments with `--agent codex`, and `--skill ritual-full` when
that skill runs the flow.

| When | `--kind` |
|---|---|
| a step hands over its file | `step_done` |
| a gate refuses: `ritual-check check`, a test run, a review with findings | `gate_failed` |
| work is redone because a step's output was wrong | `rework` |
| the user corrects you | `correction` |
| Reflect finds the code and the design apart | `drift` |
| this skill's text was unclear, missing or wrong | `friction` |
| a rule here prevented a mistake | `praise` |

```bash
ritual-feedback record --agent codex --epic <id> --step build --kind correction \
  --note "<what happened, in one sentence>" \
  --reference references/build.md --must "<what the skill should have said>"
```

When an event shows the skill text should change, add `--reference` (a file in this skill, such
as `references/build.md`; with `--skill ritual-full` it is `SKILL.md`, its only file) and
`--must` or `--must-not`: the phrase that file must, or must no longer, contain once fixed. Those
events are the cases a weekly autoresearch loop scores candidate edits against
([ritual feedback](https://github.com/decebal/decebal-claude-skills/blob/main/docs/ritual-feedback.md)).
The loop edits the Claude skills; kept changes are ported here by hand. Under this skill a
missing binary never blocks a step: say so in the step report and install it. `ritual-full`'s
preflight requires it.

## allstack: tools, no run

[allstack](https://github.com/all-source-os/allstack) supplies receipts and recall. The ritual
uses only these subcommands, starts no allstack run, and never runs `allstack init` on a repo:

| Step | Command | Gives |
|---|---|---|
| Preflight | `allstack doctor` | readiness JSON; `executables_ready: true` is required, `setup_ready` is reported only |
| Think | `allstack recall "<topic>"`; `allstack catalog` | prior decisions and reviews, source-linked; the repo's workflows (delivery or bugfix) when it has `workflows/catalog.toml` |
| Build, Review, Ship | `allstack check --expect-exit <n> --seconds <2..270> -- <absolute path to the tool> <args>` | a receipt under `.allstack/checks/`: executable digest, checkout, stdout and stderr digests |
| Build, after a crash | `allstack checkpoint`, `recover`, `resume`, each `--epoch <n> <run>` | only for work already under an allstack run; without one, recovery is the branch and the beads |
| Ship | `allstack evidence <run>` | that run's gate receipts, same condition |
| Reflect | `allstack remember --kind review\|decision\|qa --source <file> --summary "<one line>"` | a Prime node bound to the file's digest; separate from `ritual-feedback` |

- `check` refuses until `.allstack/` is git-ignored. Append `.allstack/` to `info/exclude` under
  `git rev-parse --git-common-dir`; never edit the repo's `.gitignore` for it.
- `check` caps `--seconds` at 270, inside the 5-minute rule. A gate that needs more is split,
  never raised. Cite each receipt's directory as the command's evidence.
- `recall` on a repo with no Prime store returns nothing: say "no store", not "no history".
- Without allstack, run the same commands bare under `timeout -k 15 300` and say so in the report.

## Opt-in: EGM

The Elephant-Goldfish Model (`egm@egm`) is off by default, and you run it yourself when the user
asks for EGM; never hand the user a command. It needs `codex plugin add egm@egm`: install it
yourself when it is missing (it loads in the next session; until then run the native default and
say so). Read the plugin's `docs/codex.md`, then the step's `skills/egm-<step>/SKILL.md` under
`~/.codex/plugins/cache/egm/egm/<version>/`, and follow it. Spawn each Goldfish with
`spawn_agent` and `fork_context: false` (or `fork_turns: "none"`), passing absolute paths to its
persona under the plugin's `agents/`; never review in your own context. At an EGM checkpoint
question, follow ritual-full's Decisions section when it runs the flow, else ask in conversation.

| Step | Native default | EGM skill | Trigger |
|---|---|---|---|
| Think | brief in conversation ([think.md](references/think.md)) | `egm-brainstorm` | user asks for EGM |
| Spec | native draft; two fresh-context reviewers ([spec.md](references/spec.md)) | `egm-draft`, `egm-review`, `egm-resolve` | user asks for EGM |
| Reflect | drift compared by hand ([reflect.md](references/reflect.md)) | `egm-drift-report` | user asks for EGM |

Move `concepts_brief.md` and `design_draft.md` to the dated paths above and index them.

## Graphs

The work is a graph and should be planned as one: beads with `blocked_by` edges, the ready set
on top. Read [graph.md](references/graph.md) before cutting beads, and use the repo's
`graphify-out/` graph for context in Think and Spec when it exists.

## Repository notes

Repositories differ in version pins, ticket keys, release paths and CI-only steps. Keep those
facts per organisation in `references/<org>.md`, shaped as [repo-notes.md](references/repo-notes.md)
describes, and read it before Build or Ship. The repo's own `AGENTS.md` wins over it.

## Where a flow lives

- **The epic lives in the main checkout.** Chronis data is untracked, so every linked worktree has
  its own empty store that dies with it. Before `cn task create`, confirm
  `git rev-parse --git-common-dir` and `git rev-parse --git-dir` print the same directory; if not,
  run it from the main checkout. A repo without `.chronis/` runs `cn init` first.
- **The files live on the flow's branch,** cut at the start of Spec in its own worktree. The
  design, its reviews and the plan are committed there and merge with the feature's PR. The
  approval gate reads the design from that branch while it exists, taking the newer of the local
  branch and `origin/<branch>`.
- `ritual-check` finds the epic's store from a worktree too: `--repo` defaults to the main
  checkout.

## cos roles

`cos` can hire `ritual-shaper` (Think and Spec drafts) and `ritual-goldfish` (Spec review), then
`builder`, `reviewer`, `release-clerk` and `docs-keeper` for Build, Review, Ship and Reflect. Hire
with `--repo <the flow's worktree>` so the hire's worktree is cut at the flow branch, design
committed. A hired role drafts files but cannot write the repo's task store, so cutting beads
stays interactive. It is a separate process, so a hired Goldfish never sees the author's
conversation.

Ported from [decebal-claude-skills](https://github.com/decebal/decebal-claude-skills/tree/main/skills/ritual);
the steps, files and gates are the same there.
