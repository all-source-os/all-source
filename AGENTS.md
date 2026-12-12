# Agent Instructions

Chronis (`cn`, source in `apps/chronis/`) is the task tracker. Tasks live in `.chronis/` and are tracked in git.

```bash
cn ready                                          # open + unblocked
cn show <id>                                      # details, children, timeline
cn claim <id>                                     # claim (reads CN_AGENT_ID)
cn done <id> --reason="..."                       # complete
cn task create "Title" [--parent=<id>] [-p p0..p3] [--type=task|epic|bug|feature]
cn dep add <task-id> <blocker-id>                 # add a blocker
cn approve <id>
cn sync --git                                     # add, commit and push .chronis/
```

Claim a task before starting it, so concurrent sessions don't take the same one.

## Planning

Planned work runs as one `ritual-full` flow: Think, Spec, Plan, Build, Review, Ship, Reflect. It runs on a Chronis epic whose `ritual-*` lines name each step's file. Flow: `.claude/skills/ritual-full/SKILL.md`. Guide: https://github.com/decebal/decebal-claude-skills/blob/main/docs/ritual-zero-to-hero.md.

- Ship follows the Git Workflow in `CLAUDE.md`. It opens a PR only when the user asked for one; otherwise it commits and pushes to `main`.
- Design approval is the user's decision. Approve only after the user tells you to approve in the conversation, and quote that instruction in your report. Never approve on your own initiative.
- Approve in Chronis only: digest the design with `ritual-feedback digest <epic>` (Codex: `ritual-check digest <epic>`; or `shasum -a 256 <design>` on the flow's branch), then run `cn task edit <epic> --append-description "ritual-approved: <design> sha256:<digest> by <name>" --toon` and `cn approve <epic> --toon`. Add ` without review` to the line only when the user told you to approve without a clean review. Verify with `ritual-feedback check <epic>` (Codex: `ritual-check check <epic>`), which exits 0 and prints `approved`.
- A bug with a clear reproduction skips Think and Spec and goes through `systematic-debugging`.
- `.claude/skills/ritual*` and `semantic-isa` are vendored. Do not edit them here; change them upstream in decebal/decebal-claude-skills.

## Finishing a session

Work is done when it is pushed to `origin/main`: committed work that stays local is stranded, and nobody else sees it. Push it yourself rather than telling the user it is ready to push. Release tags are the exception; they need a yes first (see `.claude/skills/chronos-release/SKILL.md`).

The repo commits straight to `main` (see Git Workflow in `CLAUDE.md`). Before committing, check `git branch --show-current` prints `main`: HEAD has been seen flipping between tool calls. Done looks like:

- quality gates for the code you changed have passed;
- finished tasks are closed with `cn done` and `.chronis/` is synced;
- `git status` shows a clean tree, up to date with `origin/main`;
- the hand-off says what changed and what is still open.

Never force-push `main`; if history needs rewriting, stop and ask.
