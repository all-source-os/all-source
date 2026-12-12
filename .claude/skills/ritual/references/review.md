# Review

A reviewer who did not build it reads the branch and the ADR, runs the repo's prove-it, and runs
what they can. Output: a review on the PR, or, before the PR exists, the review appended to the
flow record as `## Review: round <n>`; never a file. Named on the epic with its verdict:

```bash
cn task edit <epic> --append-description "ritual-review: <PR URL or record> clean" --toon
cn task edit <epic> --append-description "ritual-review: <PR URL or record> findings" --toon
```

The newest line wins, so a flow with findings stays in Review until a later clean review is named.

## Fresh context, always

The builder's account of the work is testimony. The reviewer starts from the design, the diff and
the repository, not from the build conversation:

- a fresh subagent given only the ADR path, the record id, the branch, the PR range
  (`<merge-base>..HEAD`) and the repo root;
- `cos` hires `reviewer` on the branch;
- a peer.

Never review in the builder's context.

## prove-it, every Review

The repo's own prove-it is the reviewer's verdict; `pr-proof` stays Ship's author evidence. Both
run.

| | Claude Code | Codex |
|---|---|---|
| Detect, repo-local only | `test -f .claude/skills/prove-it/SKILL.md` | `test -f .agents/skills/prove-it/SKILL.md` |
| Census first, writes nothing | `/forge-prove-it --host claude --dry-run` | `$forge-prove-it --host codex --dry-run` |
| Forge | `/forge-prove-it --host claude --no-interview` | `$forge-prove-it --host codex --no-interview` |
| Refresh | `/forge-prove-it --host claude --update` | `$forge-prove-it --host codex --update` |

A user-level copy does not count as the repo having one.

1. **Missing:** run the census, then the forge, in the flow's worktree. Never pass `--deep`.
2. **Open questions:** every `UNVERIFIED:` line the forge printed goes in the PR body under
   "Open questions". Nobody answers them in the flow; they print in every review until settled.
3. **Commit:** a forged prove-it is committed on the feature PR, in the author's one commit (forge
   writes files only; [ship.md](ship.md) collapses it in).
4. **Drift:** when the diff touches enforcement paths (hooks, CI workflows, gate scripts, lint
   or ratchet config, a path in the prove-it's `references/coverage-ledger.md`), run the refresh
   and commit its diff the same way.
5. **Run:** the fresh-context reviewer invokes the repo's prove-it on the PR range and copies its
   verdict and `VERIFY BY HAND` lines into the review. prove-it never posts `APPROVE`.
   Its verdict maps to the epic line: 🟢 `MERGE` is `clean`; 🔴 `DON'T MERGE` is `findings`;
   🟡 `MERGE AFTER CHECK` is `findings` until every numbered hand-check is answered in the PR body
   with its command and result, then `clean`.

## What the reviewer checks

1. **Does it do what the design says?** Run it. A feature is proven by being exercised, not by
   its tests passing.
2. **Do the tests prove it?** Each test can fail; none passes by never running; the trophy
   layers in the record's plan exist. Run each command as
   `allstack check --expect-exit <n> --seconds <2..270> -- <absolute path> <args>` and cite the
   receipt.
3. **Security:** `security-review` on the diff for anything that touches input, auth, secrets,
   crypto or the browser.
4. **Scope:** nothing outside the epic, no dead code, no comment narrating the fix. The diff's
   `docs/` holds only the ADR, its index line, the product docs and `pr-proof` evidence; a flow
   doc is a finding.
5. **Drift:** the ADR still describes what was built, and the product docs say what a user now
   gets. If the ADR is wrong, update it on the branch; the flow then reads `drift` and needs a new
   design review and approval before Ship.
6. **prove-it:** its findings are findings; its hand-checks go in the PR body under "Verify by
   hand".

Each finding: severity, file:line, the problem, the evidence (the command, its output or receipt),
the fix. Findings go back to Build as beads under the epic. Clean means Ship ([ship.md](ship.md)).
