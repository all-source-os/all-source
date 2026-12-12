# Spec

Write the design, have it reviewed by someone who did not write it, and get a human to approve
it. Output: `docs/plans/YYYY-MM-DD-<slug>-design.md`, its two reviews beside it, committed on the
flow's branch, and an approved epic.

## The branch

Cut the flow's branch now, in its own worktree, and name it on the epic. The design, its reviews,
the plan and the code all land on it and merge as one PR:

```bash
git fetch origin <trunk>
git worktree add -b <type>/<slug> ../<repo>-<slug> origin/<trunk>
cn task edit <epic> --append-description "ritual-branch: <type>/<slug>" --toon   # from the main checkout
```

Use the repo's branch rule (a ticket key, see the org's notes in `repo-notes.md`). Move the Think brief from the main
checkout onto the branch, and commit the design there as you draft it: the approval gate reads
the committed copy while the branch exists, and a hired reviewer's worktree is cut from it.

## Draft (the Elephant)

The author has the full context and drafts here. EGM's `/egm:egm-draft` (writes
`design_draft.md`, moved to the dated path) runs only when the user asks for EGM
([Opt-in: EGM](../SKILL.md#opt-in-egm)).

A design covers:

- **Decision** first, in one paragraph.
- **Context:** the system as it is, with file paths.
- **Design:** components, data flow, interfaces and their shapes, error handling.
- **Alternatives** rejected and why.
- **Security and privacy:** what is read, what is stored, what leaves the machine.
- **Testing:** which layers prove it (see the testing trophy in `plan.md`).
- **Confidence:** each piece as rock, sand or water, and what moves it up. Never a duration.
- **Acceptance:** observable checks a reviewer can run.

Write requirements as what must be true, not as an implementation. Name terms once and use them
consistently. Mark every assumption.

Name the design on the epic:
`cn task edit <epic> --append-description "ritual-design: <path>" --toon`.

## Review (the Goldfish)

A reviewer reads only the draft and the live code, never the author's conversation. A reviewer
that read the chat inherits its blind spots.

Start two reviewer agents with `spawn_agent`, each in a fresh context (or a fresh `codex exec`
session), each given only the design path and the repo root and told to check every claim against
the code. They never see each other's output, and each writes its own review file with a verdict
line. A `cos`-hired `ritual-goldfish` may be one of the two. EGM's `egm-review`, which you run
([Opt-in: EGM](../SKILL.md#opt-in-egm)), stands in only when the user asks for EGM. `allstack spec review` replaces the two agents once it is merged
in allstack source and the binary is rebuilt.

If no fresh context can start, stop: do not review in the author's context.

Each review is `docs/plans/YYYY-MM-DD-<slug>-design-review-<a|b>.md`:

```markdown
---
design: docs/plans/YYYY-MM-DD-<slug>-design.md
design-sha256: <sha256 of the design file the reviewer read>
verdict: clean | findings
---

1. <blocking | should | nit> <section>: <problem>. Evidence: <file:line or command>. Fix: <fix>.
```

A review with no `verdict:` line is not a review: send it back. On the EGM path, its
`goldfish_review_report.md` has none, so record its outcome in this file, `clean` only when it
raised nothing blocking or should-fix.

A hired `ritual-goldfish` works from a worktree cut at a commit, so commit the design on the flow's
branch before hiring it; its review stays in the agent's output; save it as its review file before approval.

Approval needs both reviews `clean` against the same digest. Resolve findings in the design, then
run both again. Each review records the digest it read; an edit after a clean review needs new
reviews. Keep earlier reviews as history and mark their `design-sha256: superseded`.

## Approve

The approval is the user's decision, made in Chronis; running the commands is your job. Ask in
conversation: name the design, its digest and both clean reviews, and ask whether to approve.
Never hand the user the commands. When they tell you to approve, run them yourself and quote
their instruction in your report. Never approve on your own initiative, never infer approval from
silence or from a clean review, and never approve to unblock yourself.

1. Digest the design as the gate will read it, from the flow's branch:

   ```bash
   ritual-check digest <epic>          # prints <design> sha256:<hex>
   ```

   The digest must equal both reviews' `design-sha256`, and both verdicts must be `clean`. If
   not, stop: the design changed after its reviews, so review it again.
2. Record the approval, then approve the epic, from the main checkout:

   ```bash
   cn task edit <epic> --append-description "ritual-approved: <design> sha256:<hex> by <name>" --toon
   cn approve <epic> --toon
   ```

   For a design too small to review, the user must say so, and the line ends
   `by <name> without review`. `<name>` is the name the user gives, not a verified identity.
3. Confirm: `ritual-check check <epic>` exits 0 and prints `approved`.

`ritual-check` is this skill's Rust binary (`scripts/`). Install it once with
`cargo install --locked --path <this skill>/scripts`, or run it in place with
`cargo run --quiet --locked --manifest-path <this skill>/scripts/Cargo.toml -- <args>`.
`cos ritual check <epic>` gives the same verdicts where `cos` is installed.

Then the next step is Plan ([plan.md](plan.md)).
