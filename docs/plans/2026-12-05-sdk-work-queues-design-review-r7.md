---
design: docs/plans/2026-12-05-sdk-work-queues-design.md
design-sha256: ccae69b16f50e32a0cd68d616d2c62f59634ac20d28b923e035ab4ce8d87d606
verdict: clean
---

Hash confirmed: `shasum -a 256` matches. Diff baseline: r6-approved blob `9bde93ff`. Word-level and raw line diff against the working file show exactly two hunks: lines 832-833 and 922-923. Read only; no build, no test.

Delta (r6 to working):
- 832-833: "(exactly one `200`, one `409`)" becomes "(exactly one `200`, every other claim a `409`, at least one; a stale row can earn the loser more than one)".
- 921-922 (now 922-923): "exactly one successful claim and one `409`" becomes "exactly one successful claim, and every other claim answers `409`".

Consistency, claim procedure: :400-403 ("409 version_conflict ... Move to the next claimable row") permits repeated 409s from a stale row. :807 ("twenty consecutive claim `409`s leave the next request sent") and :425 already assume repeated claim 409s. The sweep "no third request after a second 409" (:809, :1191) is sweep-only and unaffected.

Consistency, ISA: `APPEND(claimed)` (:1009, :1127) and the claim 409 fallback "skip, never retry with `current_version`" (:1127, :1200, output_schema skip `version_conflict` at :1053) are per-claim and count-agnostic. Consistent with multiple 409s.

Consistency, budget and confidence: :859 and :833-834 record "409 count" as a measured value, no fixed count. The per-tenant long-poll budget row (:856) is unaffected.

Grep, old race wording: `one \`409\`` / `one 409` / `exactly one` in the design: only :832 and :922, both updated. Remaining "exactly one claim" wording at plan.md:217 and brief.md:29 means one successful claim and is consistent with the new text; untouched by this delta.

Test, `sdks/typescript/test/queue-e2e.test.ts:321-360`:
- :350 `claims.filter(200)` length 1: matches "exactly one 200".
- :352 `>= 1` 409: matches "at least one".
- :353 every claim 200 or 409: matches.
- :354 `jobs` length 1 and :355 `errors` empty: match "one job, no errors".
- Matches the 832 wording. Not weaker.

Can `>= 1` 409 be false in a correct run: no. The handler (:333-340) waits for `>= 2` answered claim appends before `complete()`. A loser that never appends a claim makes that wait time out after 30 s, so the job never completes and the test fails at :345. A loser claim from a stale row (expected_version 1 after the winner wrote version 2) cannot be 200, so it is a 409.

Nit, not a finding: 922-923 says "every other claim answers `409`" with no lower bound, while 832-833 adds "at least one". Test enforces the stronger form. Parity optional.

Findings: none.

Limits:
- Test not run. Read only.
- `Wire.appends` (queue-e2e.test.ts:115-121) counts only answered requests (`status !== undefined`). A claim that fails at transport is excluded from the 200/409 counts. Such a failure would surface only through `errors` (:355) or the 30 s wait.
- Line 832 "every other claim a `409`, at least one" is grammatically compressed; read as a list, it is clear.
