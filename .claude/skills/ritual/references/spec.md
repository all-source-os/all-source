# Spec

Write the design as the flow's ADR, have it reviewed by someone who did not write it, and get a
human to approve it. Output: `docs/adr/NNNN-<slug>.md` committed on the flow's branch, its two
reviews on the flow record, and an approved epic. The ADR is the only document Spec commits.

## The branch

Cut the flow's branch now, in its own worktree, and name it on the epic. The ADR, the code and the
product-doc edit all land on it and merge as one PR:

```bash
git fetch origin <trunk>
git worktree add -b <type>/<slug> ../<repo>-<slug> origin/<trunk>
cn task edit <epic> --append-description "ritual-branch: <type>/<slug>" --toon   # from the main checkout
```

Use the repo's branch rule (a ticket key, see the org's notes in `repo-notes.md`). Commit the ADR
there as you draft it: a hired reviewer's worktree is cut from the branch, so it reads the
committed copy. Approval digests the same committed copy; see [Approve](#approve).

## Draft (the Elephant)

The author has the full context and drafts here. EGM's `egm-draft` (writes `design_draft.md`,
turned into the ADR) runs only when the user asks for EGM ([Opt-in: EGM](../SKILL.md#opt-in-egm)).

The design is split by who reads it after the merge.

**The ADR**, `docs/adr/NNNN-<slug>.md`, the next number free on `origin/<trunk>`, in the repo's
ADR template (its `0000-template.md` or the shape of the newest ADR), indexed in the ADR README in
the same commit. Ship re-checks the number ([ship.md](ship.md)).
It is written for an engineer reading the product a year from now, and covers:

- **Decision** first, in one paragraph.
- **Context:** the system as it is, with file paths.
- **Design:** components, data flow, interfaces and their shapes, error handling.
- **Alternatives** rejected and why.
- **Security and privacy:** what is read, what is stored, what leaves the machine.
- **Consequences:** what this makes easy, what it makes hard, what it rules out.

**The flow record** gets the rest, appended as `## Spec: testing, confidence, acceptance`:

- **Testing:** which layers prove it (see the testing trophy in `plan.md`).
- **Confidence:** each piece as rock, sand or water, and what moves it up. Never a duration.
- **Acceptance:** observable checks a reviewer can run.
- **Product docs:** the page a user or operator reads for this area, and what it must say once
  this ships. Plan turns it into a story.
- **ISA test matrix**, under `ritual-full` only: per sink, tainted input refused and
  VERIFY-cleared input admitted. The rest of the Semantic ISA section is in the ADR.

The ADR states the decision as it will stand, not the flow that reached it: no review rounds, no
"discovered during", no history. Write requirements as what must be true, not as an
implementation. Name terms once and use them consistently. Mark every assumption.

Name the ADR on the epic:
`cn task edit <epic> --append-description "ritual-design: docs/adr/NNNN-<slug>.md" --toon`.

## Review (the Goldfish)

A reviewer reads only the draft and the live code, never the author's conversation. A reviewer
that read the chat inherits its blind spots.

Spawn two reviewer agents, each in a fresh context, each given only the ADR path, the text of the
record's `## Spec: testing, confidence, acceptance` section pasted into its prompt, the repo root
and its own output path, and told to check every claim against the code. Never hand a reviewer
the record id: the record holds the other reviewer's output. They never see each other's output,
and each writes its own review with a verdict line. A `cos`-hired `ritual-goldfish` may be one of the
two. EGM's `egm-review` stands in only when the user asks for EGM. `allstack spec review` is the
future replacement for the two agents; the ritual does not use it yet.

If no fresh context can start, stop: do not review in the author's context.

Each review is written to the flow's scratch directory, `<git common dir>/ritual/<epic>/`, which
git never tracks, then appended to the flow record. The scratch file is what the Approve step
reads the review's front matter from. Shell state does not carry between commands, so every
snippet here sets `R` itself:

```bash
R="$(git rev-parse --path-format=absolute --git-common-dir)/ritual/<epic>"
mkdir -p "$R"
echo "$R"    # give each reviewer the absolute path "$R/design-review-<a|b>.md"
```

```markdown
---
design: docs/adr/NNNN-<slug>.md
design-sha256: <sha256 of the ADR the reviewer read>
verdict: clean | findings
---

1. <blocking | should | nit> <section>: <problem>. Evidence: <file:line or command>. Fix: <fix>.
```

```bash
R="$(git rev-parse --path-format=absolute --git-common-dir)/ritual/<epic>"
cn task edit <record> --toon --append-description "$(printf '## Spec: design review <a|b>, round <n>\n\n'; cat "$R/design-review-<a|b>.md")"
```

A review with no `verdict:` line is not a review: send it back. On the EGM path, its
`goldfish_review_report.md` has none, so record its outcome in the review, `clean` only when it
raised nothing blocking or should-fix. Never commit a review, and never write one under `docs/`.

A hired `ritual-goldfish` works from a worktree cut at a commit, so commit the ADR on the flow's
branch before hiring it; its review stays in the agent's output, and you write it to `$R`.

Approval needs both reviews `clean` against the same digest. Resolve findings in the ADR, then
run both again; each later round overwrites its scratch file and appends a new section to the
record, so the record keeps every round. Each review records the digest it read; an edit after a
clean review needs new reviews.

## Approve

The approval is the user's decision; recording it is your job. An approval is made in Chronis:
a `ritual-approved:` line on the epic plus `cn approve`. Run every command from the main checkout
(`<main-checkout>`, the one holding `.chronis/`); the design stays on the flow's branch and is
never copied out.

1. **Digest the design** as the check will read it, from the newer of the local branch and
   `origin/<branch>` (the working tree only when neither exists):

   ```bash
   cd <main-checkout>
   ritual-feedback digest <epic>          # prints: docs/adr/NNNN-<slug>.md sha256:<hex>
   ```

   `diverged` means the local branch and `origin/<branch>` each hold commits the other lacks:
   reconcile them, then digest again. `missing design` means the ADR is not committed on the
   branch the epic names.
2. **Check the reviews.** Each scratch review's front matter names this design, its
   `design-sha256` equals the digest and its `verdict` is `clean`:

   ```bash
   R="$(git rev-parse --path-format=absolute --git-common-dir)/ritual/<epic>"
   head -5 "$R/design-review-a.md" "$R/design-review-b.md"
   ```

3. **Ask.** Name the ADR, its digest and both clean reviews, and ask whether to approve. Never
   hand the user the commands. Never approve on your own initiative, never infer approval from
   silence or from a clean review, and never approve to unblock yourself.
4. **Record it**, only when the user tells you to approve, quoting their instruction in your
   report. `<name>` is the approver's name and is never empty:

   ```bash
   cn task edit <epic> --append-description "ritual-approved: docs/adr/NNNN-<slug>.md sha256:<hex> by <name>" --toon
   cn approve <epic> --toon
   ```

   If a review is missing, names another digest or is not clean, record nothing unless the user
   then tells you to approve without a clean review; only then end the line with
   ` without review`. If `cn approve` fails after the line was appended, run it again without
   appending a second line.
5. **Verify:** `ritual-feedback check <epic>` exits 0 and prints `approved`. Then
   `rm -r "$R"`; the record holds both reviews.

The name is typed, not a verified identity: anyone with shell access can write the line and run
`cn approve`, and `check` verifies the design's digest, not who approved it. `cos ritual check
<epic>` is an optional equivalent; it reads only the local branch, so a stale local branch reports
`changed since approval` where `ritual-feedback check` reads the newer origin tip.

Then the next step is Plan ([plan.md](plan.md)).
