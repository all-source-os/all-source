# SDK work queues: what shipped

Date: 2026-12-06. Epic: t-e467b6. PR: https://github.com/all-source-os/all-source/pull/456 (draft, stacked on #455).

## Shipped

A client of any of the four SDKs can run a work queue on Core: `enqueue`, `list`, `work` (claim, extend, progress, complete, fail, release), `sweep` and `dismiss`. Items are event-sourced entities folded by the Query Service into one declarative view per queue; a claim is an append with `expected_version`.

Evidence, observed on commit `39f9b3f3`:

- End to end, TypeScript worker against a local Core built from that commit and the Query Service: 10 pass, 0 fail, 146 `expect()` calls, 129 s. 50 items over 4 workers each completed once (72 claim `409`s, fold lag 264 ms, drained in 752 ms); an idle worker made 3 requests in a 60 s window; 4 loops held at most one `changes` request.
- TypeScript 194 pass; Python 346 passed; Go `go test -race` ok and `go vet` clean; Rust SDK passes with and without `queue`, clippy `--features queue -D warnings` clean; Query Service views 59 tests, 0 failures.
- Core on #455's head `a5fd5aa6`: every Core and `allsource-inspect` test target compiles; read-model and trim lib tests (14, 16, 33), `read_model_trim` (25) and six read-model and view integration targets pass.

## Graph

- Planned: 9 stories (US-001 to US-009). All done.
- Added during Review: 5 fix beads, one per SDK plus one for the Query Service, Core and CI, from code review r1 (4 blocking, 9 should, 12 nit).
- Missed edges in Plan:
  - US-009 depended on how Core scopes tenants on routes that skip authentication. The data-plane routes take `tenant_id` from the gateway, so the first end-to-end run had events in `default` and views in `dev-tenant`, and 6 of 10 cases failed. The plan had no story for the gateway's part.
  - The flow was stacked on #455, which gained 10 commits during the flow. The restack found 7 `ModelCommit` literals in #455's new trim tests without the `prune` field, 2 of them in `allsource-inspect`, which no gate in the plan compiled.

## Gates

| Gate | Caught |
|---|---|
| Fresh-context code review r1 | 4 blocking defects no test covered: Python and Rust auto-extend resent every tick after a quota or unknown answer; Go treated `429 quota_exceeded` as skippable on claim and sweep; Go wrapped a quota answer on the ambiguous read as `OutcomeUnknown` |
| Code review r2 | The Python caller check added in this flow still used a `$`-anchored `re.match` |
| Design reviews r4, r5 | Five sentences still said "per process" after the per-client amendment |
| `clippy --features queue` | 17 lints in the queue code; CI had never linted the feature |
| `cargo test --tests --no-run` on the restacked head | 7 literals in the parent PR's tests missing `prune` |
| Plan's own Core gate lines | `--lib store_view` and `--lib store_read_model` matched 0 tests, a gate that could not fail; corrected in the plan |
| End-to-end test | The tenant-scoping gap above |

Each review-r1 fix was checked by running its new test against the code before the fix: 23 Python, 3 TypeScript, 3 Rust and all Go cases failed there. One Rust test (`a_view_not_found_on_changes_ends_work`) passed before the fix; its sibling `an_invalid_view_on_changes_ends_work` carries the proof.

The end-to-end gate runs by hand: no CI job starts Core and the Query Service.

## Drift

The approved design (sha256 `5c10e320`) was amended where the code was right and the text was not, then re-reviewed (r4, r5) and re-approved by the owner (sha256 `50013cf6`):

- `APPEND(progress)` binds one entity per queue, `queue:<name>:progress`, with `item` in the payload.
- A schema refusal is `422 schema_violation`, not `400`.
- One held `changes` request per client per queue, not per process.
- A read-model page carries `keys` and `row_count`; `rows` is already its row map.
- `job.data()` caches one successful read; a failed read is re-issued.

Left open: three wording nits from r5 (t-d30c8f), kept out so the approved text stayed as reviewed.

## Follow-ups landed on the same PR

- Through the gateway (t-5ee546): the ten cases pass through the control-plane gateway with a real client key, against Core built with `--features enterprise`, auth on and a shared JWT secret: 10 pass, 0 fail; 50 items drained in 2.3 s with 146 claim `409`s (direct to Core: 0.75 s, 72). Two conditions found by running it: without `enterprise` Core has no egress ledger route and every read answers `503 egress_budget_unavailable`; the tenant must exist with `subscription.status` `trialing` or `active` for the ledger to fund it. Rust Quality Gates now ends with these steps in CI. Limit: that job runs only when Rust paths or workflows change, and CI runs only on PRs into `main`/`develop`, so the steps have not yet run in CI.
- Rust (t-fbd9fd): every loop sharing a failed `changes` poll gets the same error variant; both new unit tests failed on the previous code.
- Design wording (t-d30c8f): the three r5 nits fixed, review r6 clean, re-approved by the owner (sha256 `5accac7b`).

## Next

- Merge order: #455 first, then restack #456 onto `main`, gate it and mark it ready. The first CI run of the queue steps happens then.
- Out of scope and recorded as dependencies at the start: read-model commit retention (t-fc6d4d), Parquet ZSTD (t-37f407), push through the gateway.
