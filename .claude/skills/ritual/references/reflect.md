# Reflect

What the flow cost, what it taught, and whether the ADR and the product docs still match the code.
Output: the report on the flow record, `ritual-report: record` on the epic, then the epic closed.
Reflect writes no file and opens no PR of its own; it touches the repo only to fix drift.

## The report

Appended to the flow record, so `cn show <record>` holds the flow end to end:

```markdown
## Reflect: what shipped

Date: YYYY-MM-DD. PR: <url>. ADR: docs/adr/NNNN-<slug>.md. Product docs: <path>.

### Shipped
What a user can now do, and the evidence.

### Graph
Beads planned, beads added during Build, and the edges that were wrong. A bead added late is a
missed edge in Plan.

### Gates
Which gates caught what. A gate that never failed on this flow is worth a look: can it fail?

### Drift
Where the code departs from the ADR or the product docs, and the fix.

### Feedback
`ritual-feedback list --epic <id>`: the events by kind. Every correction, rework or friction
that points at this skill's text carries a `--reference` and a check; record one now where it
is missing.

### Next
Follow-up work as new epics or beads, never as notes.
```

Report measured facts (commands, counts, the timeline from `cn show <epic> --toon`), never
estimates.

## Drift check

Compare the ADR's interfaces with the code, and the product docs with what a user now gets, by
hand; EGM's `egm-drift-report` does it only when the user asks for EGM
([Opt-in: EGM](../SKILL.md#opt-in-egm)). Once `ritual-shipped:` is on the epic, `cos` reads the
flow as Reflect or Done before it checks the ADR's digest, so a drift fix here does not reopen
Spec; before Ship, an ADR change is drift and goes back to Spec. Fix a wrong ADR by the repo's ADR
rule: where ADRs are immutable, a new ADR that supersedes it; otherwise a correction in place.
Product-doc gaps go in the same drift PR, one PR for all of it, opened after the feature PR
merged. No drift means no PR. Optionally bind the ADR into recall:
`allstack remember --kind decision --source docs/adr/NNNN-<slug>.md --summary "<what shipped>"`.

Never add a `Status:` line, a "shipped" index entry or a report under `docs/`: the closed epic
and its flow record are the history.

## Close

```bash
cn task edit <record> --toon --append-description "$(cat <<'EOF'
## Reflect: what shipped
…
EOF
)"
cn task edit <epic> --append-description "ritual-report: record" --toon
ritual-feedback record --epic <epic> --step reflect --kind step_done --note "Report on <record>"
cn done <epic> --toon --reason "Shipped in <PR>; ADR docs/adr/NNNN-<slug>.md"
```
