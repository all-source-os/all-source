# ADR-028: Prime Recall Honours Explicit `supersedes` Edges

**Status:** Accepted, implemented (unreleased)
**Date:** 2026-12-24
**Code:** `apps/core/src/prime/supersede.rs`, `Prime::recall` step 3, `apps/prime-mcp/src/tools.rs` (`prime_add_node`, `prime_add_edge`, `prime_recall`)

## Context

An external reviewer stored twenty notes saying "we use mysql" and one newer
note saying "from 2027 we're on postgres", then asked "which mysql do we
use". Recall returned only mysql notes.

Nothing in recall knew one note replaced the others:

- Seeds are the top `top_k * 2` vector hits by cosine alone, so twenty
  close paraphrases of the query fill every seed slot.
- Recency enters only the score, decaying from now with a half-life near
  69 hours. Two notes written months ago both score close to 0 recency,
  whichever is newer.
- MMR diversifies by domain and type, not by replacement.
- The contradiction projection covers exclusive edge relations, not the
  text of notes.

Tuning weights cannot fix this: twenty agreeing notes outvote one correction
under any weighting that still ranks relevance. Prime has no LLM in Core and
cannot tell on its own whether two notes conflict.

## Decision

Replacement is stated explicitly, by the writer, as a graph edge.

1. **`supersedes` edge, new → old.** `prime_add_node` takes an optional
   `supersedes: [entity_id]`; each becomes a `supersedes` edge from the new
   node. `prime_add_edge` with relation `supersedes` records the same thing
   after the fact. Every target is checked before anything is written: it
   must be live and carry the same `properties.tenant_id` as the source (on
   the hosted backend, live in the caller's tenant bundle). A refused target
   refuses the whole write; nothing is skipped silently. A node cannot
   supersede itself.
2. **Write-time hint.** The local `prime_add_node` embeds the new node's
   text and returns `similar`: up to 5 live nodes of the same type and
   tenant at cosine ≥ 0.5, each with entity id, short text and similarity,
   plus a hint telling the agent to add `supersedes` edges for any it
   replaces. Core only measures nearness; the calling agent judges conflict.
   When the embedder is unavailable the result carries
   `similar_unavailable` with the reason instead.
3. **Recall resolves supersession** after seeding and graph expansion,
   before sorting and MMR:
   - A candidate with an incoming `supersedes` edge from a visible node is
     dropped and replaced by the end of its chain (A ← B ← C resolves to C).
     Visible means live (or existing at `at`), in the query's tenant and of
     the query's type.
   - The replacement is pulled in even when it was not a candidate, and
     scores at least as high as the best node it replaced, inheriting that
     node's components and depth.
   - A chain that loops with no exit replaces nothing; a loop with an exit
     resolves to the exit.
   - A replacement the query's tenant or type filter excludes cannot stand
     in, so the old node is kept rather than leaving a gap.
   - `ScoredNode.supersedes` lists the replaced candidates;
     `ScoredNode.superseded_by` names the replacements.
   - `include_superseded: true` keeps the replaced nodes, each naming its
     replacement in `superseded_by`.
   - `recall_at(at)` reads `supersedes` edges as they stood at `at`, so a
     recall before the edge was written returns the old fact.
4. The same rule applies to hosted recall (`HostedPrime::recall_scored`) and
   to `prime_context` L1 (recent nodes), which drops superseded nodes live and
   at `at`. L2 goes through `Prime::recall`.

The embedder, the MMR pass and the score weights are unchanged.

## Consequences

- Correctness depends on the writer marking replacement. An agent that
  ignores the `similar` hint still gets the old behaviour; the hint makes
  the omission visible at the moment it can be fixed.
- A supersession is an ordinary edge: it is in the event log, visible to
  `prime_history` and `prime_neighbors`, time-travels with `as_of`, and is
  undone by deleting the edge.
- The live recall walks incoming edges from the candidates only. The
  time-travelled recall and L1 scan every live edge, as they already did for
  graph expansion.
- The hosted backend has no in-process embedder on this path, so hosted
  `prime_add_node` accepts `supersedes` but returns no `similar` hint.
- Supersession is whole-node. A note that is partly stale has to be split or
  rewritten; there is no per-property replacement.
