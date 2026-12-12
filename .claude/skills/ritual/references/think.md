# Think

Turn an idea into a brief worth designing. Output: a Chronis epic and its flow record, the brief
on the record. No file: the brief is process, and it lives in Chronis.

Think runs here, in conversation. EGM's `egm-brainstorm` replaces the process below only when the
user asks for EGM ([Opt-in: EGM](../SKILL.md#opt-in-egm)).

## Process

1. Read the project first: its docs index, recent commits, the code the idea touches. If the repo
   has `graphify-out/`, query the graph for the modules involved (see `graph.md`). Run
   `allstack recall "<topic>"` for earlier decisions and reviews, and cite any hit in the brief.
   `allstack catalog` names the repo's workflows when it has `workflows/catalog.toml`: a bug with a
   clear reproduction is the bugfix path (skip to Build).
2. Ask one question per message, multiple choice where possible. Cover purpose, constraints, and
   what "done" means for a user.
3. Propose two or three approaches with their trade-offs. Lead with the one you recommend and say
   why.
4. Remove anything the goal does not need.

## The brief

```markdown
## Think: brief

Date: YYYY-MM-DD.

## Problem
Who has it, what it costs them now.

## Goal
What changes for a user when this ships. One paragraph.

## Approaches
The two or three considered, the one chosen, and why the others lost.

## Constraints
What must stay true: performance, security, compatibility, the stack.

## Unknowns
Each with its confidence tier (rock, sand, water) and what would move it up.
```

## The epic and its record

Create both when the brief is agreed, so the flow is visible from the start. Create them in the
repo's main checkout: if `git rev-parse --git-common-dir` and `git rev-parse --git-dir` differ,
you are in a linked worktree whose store dies with it. A repo without `.chronis/` runs `cn init`
first.

```bash
cn task create "<Name>" --type epic --toon \
  --description "<one-paragraph goal from the brief>"                          # → <epic>
cn task create "<Name>: flow record" --toon --description "$(cat <<'EOF'
Flow record of <epic>.

## Think: brief
<the brief above>
EOF
)"                                                                             # → <record>
cn done <record> --toon --reason "Flow record of <epic>; appended to until Reflect"
cn task edit <epic> --toon --append-description "$(printf 'ritual-record: %s\nritual-brief: record' <record>)"
```

The record is closed at birth so it never shows in `cn ready`; it still takes appends
([The flow record](../SKILL.md#the-flow-record)). Never write the brief to `docs/`.

Then the next step is Spec ([spec.md](spec.md)).
