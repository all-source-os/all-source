---
name: ritual
description: "The one flow from an idea to a shipped change: Think, Spec, Plan, Build, Review, Ship, Reflect, with a file handed between each step and a Chronis epic as the flow's anchor. Use for any planned work: designing a feature, writing a spec or PRD, cutting beads, working the ready beads, reviewing, shipping, or a retro. Triggers on: plan this feature, brainstorm, spec out, write a design, create a prd, create beads, convert prd to beads, work the beads, what step is this in, ship it, reflect, retro."
---

# ritual

One flow for planned work. A flow is one Chronis epic; every step hands the next one its output,
and the epic's description holds or names each one. `cos`
([chief-of-staff](https://github.com/decebal/chief-of-staff-v3), optional) reads every flow on
the machine and shows which step it is in (`cos flows`); every step also works without it.

This skill routes. It names the step, loads that step's reference, and stops at each gate.

For page-by-page interface refinement, use `ui-refinement` alongside this router when installed. It contributes page decisions, captures and checks to the same flow; this skill retains stage and approval gates.

**Requires** Chronis (`cn`, `cargo install chronis`) and `ritual-feedback` ([Feedback](#feedback)).
**Uses** allstack's run-free tools when installed ([allstack](#allstack-tools-no-run)) and the
`forge-prove-it` skill in Review. **Optional:** `cos`, graphify, claude-guard;
[ritual-full](../ritual-full/SKILL.md) installs and checks them in its
[preflight](../ritual-full/SKILL.md#preflight-tier-full-before-think). EGM is off in both unless
the user asks for it ([Opt-in: EGM](#opt-in-egm)). Check the tools with
`ritual-feedback preflight` (exit 1 when `cn` is missing; spawning checks cached in
`~/.ritual/preflight.json`, `--recheck` to redo them, `--stale <tool>` after a tool fails in use).
Install and a worked example:
[docs/ritual-zero-to-hero.md](../../docs/ritual-zero-to-hero.md).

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
`systematic-debugging`, then Build. A one-line or mechanical change needs no flow at all.

Report the step in one line before acting: `ritual: <repo> <epic> is at <step> because <fact>`.

## What the repo keeps

The process is recorded in Chronis; the repo keeps only what a reader of the product needs after
the merge. A flow commits exactly two kinds of document:

- **One ADR**, `docs/adr/NNNN-<slug>.md` in the repo's ADR format: the approved design. It is the
  file Spec reviews and approves and the file the drift check digests. One per flow; a decision
  that needs a second ADR is a second flow. The one exception is an ADR that supersedes it to fix
  drift found in Reflect ([reflect.md](references/reflect.md#drift-check)).
- **The product docs the feature changes**: the existing page a user or operator reads for that
  area (`docs/product/`, `docs/reference/`, a guide, the README), edited to say what the feature
  does for them and where it sits in the product. A new page only when no page covers the area.

Never commit a brief, a design review, a plan, a code review, a reflect report, a `Status:` line
on a flow doc, or any `docs/plans/` / `docs/proposals/` / `docs/reports/` file for a flow. Those
are the flow's history, and they live in Chronis on the flow record, where they stay readable and
leave nothing in `docs/` to go stale. `pr-proof` evidence follows its own rule (the PR, or the
repo's evidence folder), never a flow doc.

## The flow record

The history goes on a **flow record**: one Chronis task beside the epic, created in Think and
closed at once. It has no parent, so it is never a bead and never in `cn ready`, and a closed task
still takes appends. The epic keeps its goal and its `ritual-` lines, so the `cn show <epic>`
every step runs stays short.

```bash
cn task create "<Name>: flow record" --toon --description "Flow record of <epic>."   # → <record>
cn done <record> --toon --reason "Flow record of <epic>; appended to until Reflect"
cn task edit <epic> --append-description "ritual-record: <record>" --toon
```

Append each step's output as one section headed `## <Step>: <what>`:

```bash
cn task edit <record> --toon --append-description "$(cat <<'EOF'
## Spec: design review a, round 1
…
EOF
)"
```

`cn show <record> --toon` then reads as the flow from brief to report.

## What the steps hand over

| Step | Writes | Names it on the epic as |
|---|---|---|
| Think | the epic; the brief on the flow record | `ritual-record: <record>`, `ritual-brief: record` |
| Spec | the flow's branch; the ADR committed on it; testing, confidence, acceptance and two design reviews on the record | `ritual-branch: <branch>`, `ritual-design: docs/adr/NNNN-<slug>.md`, then `ritual-approved: …` (appended in the Approve step, on the user's decision) |
| Plan | the plan (gates, testing trophy) on the record; beads under the epic | `ritual-plan: record` |
| Build | commits on the branch, the product-doc edit among them | the beads, closed with a reason |
| Review | the prove-it verdict as a review on the PR, or on the record; a forged `prove-it` skill when the repo had none | `ritual-review: <PR URL or record> clean` or `… findings` |
| Ship | the PR and its evidence (`pr-proof`, `allstack check` receipts) | `ritual-pr: <url>`, then after the merge `ritual-shipped: <commit>` |
| Reflect | the report on the record; a drift fix to the ADR or product doc, if any | `ritual-report: record` |

Name an output with `cn task edit <epic> --append-description "ritual-<key>: <value>" --toon`;
the newest line of each key wins. `cos flows` reads most keys for presence only, so `record` is a
valid value; it parses the last word of `ritual-review:` (`clean` or `findings`) and the path and
digest of `ritual-approved:`. An epic with
no `ritual-` line is a legacy flow from before the ritual, and `cos flows` reads its step from its
beads alone. The ADR gets its line in the ADR index in the same commit.

## The gates

- **Spec → Plan:** `ritual-feedback check <epic>` exits 0: the epic is approved in Chronis and
  the design is unchanged since its `ritual-approved:` digest. Never cut beads for an unapproved
  design. The approval is the user's decision: append the `ritual-approved:` line and run
  `cn approve` ([spec.md](references/spec.md#approve)) only when the user explicitly tells you to
  approve in this conversation, quote that instruction in your report, and never approve on your
  own initiative.
- **Build → Review:** every bead done, and the repo's tests ran. A compile, a lint or a
  `--no-run` build is not a test run. Each gate runs as an `allstack check` receipt, or under
  `timeout -k 15 300` without allstack.
- **Review → Ship:** prove-it runs on every Review: a reviewer with fresh context ran the repo's
  prove-it (forged first if missing) on the PR range and returned clean, newer than the last change.
  🟢 is clean, 🔴 is findings, 🟡 is findings until each hand-check is answered in the PR body
  ([review.md](references/review.md) step 5).
- **Ship:** one PR, one commit, the test plan ticked, pr-guard satisfied.

A human approves the design; nothing else in the flow waits on a person. Manual and external
actions never become beads ([actionability.md](references/actionability.md)).

## Feedback

Every run records what happened, so this skill improves from evidence rather than memory.
`ritual-feedback` appends events to an embedded AllSource store at `~/.ritual/feedback`
(`$RITUAL_FEEDBACK_DIR` overrides). Install:
`cargo install --locked --git https://github.com/decebal/decebal-claude-skills ritual-feedback`.

Record one event at each of these moments, with `--skill ritual-full` when that skill runs the flow:

| When | `--kind` |
|---|---|
| a step hands over its file | `step_done` |
| a gate refuses: `ritual-feedback check`, a test run, a review with findings | `gate_failed` |
| work is redone because a step's output was wrong | `rework` |
| the user corrects you | `correction` |
| Reflect finds the code and the design apart | `drift` |
| this skill's text was unclear, missing or wrong | `friction` |
| a rule here prevented a mistake | `praise` |

```bash
ritual-feedback record --epic <id> --step build --kind correction \
  --note "<what happened, in one sentence>" \
  --reference references/build.md --must "<what the skill should have said>"
```

When an event shows the skill text should change, add `--reference` (a file in this skill, such
as `references/build.md`; with `--skill ritual-full` it is `SKILL.md`, its only file) and
`--must` or `--must-not`: the phrase that file must, or must no longer, contain once fixed. Those
events are the cases a weekly autoresearch loop scores candidate edits against
([ritual-feedback.md](../../docs/ritual-feedback.md)). Under this skill a missing binary never
blocks a step: say so in the step report and install it. `ritual-full`'s preflight requires it.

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

The Elephant-Goldfish Model plugin (`egm@egm`) is off by default. Use it only when the user asks
for EGM, and only after `claude plugin list` shows `egm@egm` enabled and
`~/.claude/plugins/cache/egm/egm/<version>/skills/egm-<step>/SKILL.md` exists; otherwise say it is
missing and run the native default. Its skills set `disable-model-invocation: true`: read the
skill file and follow it, spawn its reviewers in fresh contexts (never review in your own), and
write each report from their output yourself.

| Step | Native default | EGM command | Trigger |
|---|---|---|---|
| Think | brief in conversation ([think.md](references/think.md)) | `egm-brainstorm` | user asks for EGM |
| Spec | native draft; two fresh-context reviewers ([spec.md](references/spec.md)) | `egm-draft`, `egm-review`, `egm-resolve` or `egm-review-loop` | user asks for EGM |
| Reflect | drift compared by hand ([reflect.md](references/reflect.md)) | `egm-drift-report` | user asks for EGM |

EGM writes both in its working directory. Append `concepts_brief.md` to the flow record as the
brief, turn `design_draft.md` into the flow's ADR on the branch, then delete both files there.

## Graphs

The work is a graph and should be planned as one: beads with `blocked_by` edges, the ready set
on top. Read [graph.md](references/graph.md) before cutting beads, and use the repo's
`graphify-out/` graph for context in Think and Spec when it exists.

## Repository notes

Repositories differ in version pins, ticket keys, release paths and CI-only steps. Keep those
facts per organisation in `references/<org>.md`, shaped as [repo-notes.md](references/repo-notes.md)
describes, and read it before Build or Ship.

## Where a flow lives

- **The epic lives in the main checkout.** Chronis data is untracked, so every linked worktree has
  its own empty store that dies with it. Before `cn task create`, confirm
  `git rev-parse --git-common-dir` and `git rev-parse --git-dir` print the same directory; if not,
  run it from the main checkout. A repo without `.chronis/` runs `cn init` first.
- **The ADR lives on the flow's branch,** cut at the start of Spec in its own worktree. It is
  committed there and merges with the feature's PR, with the code and the product-doc edit. `cos`
  reads it from that branch while it exists. Everything else the flow writes lives on the epic
  and its flow record.
- **Chronis is local unless synced.** The flow record is the only copy of the flow's history; run
  `cn sync` where the repo has a remote Core, and never delete `.chronis/` to tidy a checkout.
- `ritual-feedback check` and `ritual-feedback digest` find the epic's store from a worktree
  too: `--repo` defaults to the main checkout.

## cos roles

`cos` can hire `ritual-shaper` (Think and Spec drafts) and `ritual-goldfish` (Spec review), then
`builder`, `reviewer`, `release-clerk` and `docs-keeper` for Build, Review, Ship and Reflect. Hire
with `--repo <the flow's worktree>` so the hire's worktree is cut at the flow branch, design
committed. A hired role drafts files but cannot write the repo's task store, so cutting beads
stays interactive. It is a separate process, so a hired Goldfish never sees the author's
conversation.
