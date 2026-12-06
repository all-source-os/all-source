---
target: feat/sdk-work-queues 0351e67a, changes after code review r3 (949c018c)
verdict: findings
---

Scope: the Rust shared-poll error fix (`sdks/rust/src/queue/work.rs`, `work_tests.rs`), the queue end-to-end steps at the end of Rust Quality Gates (`.github/workflows/ci.yml`), section 5 of `sdks/typescript/scripts/queue-e2e-services.md` and the report update, the `prune: false` restack fixes, and the security of the new CI steps and doc.

Method: one read-only reviewer per area (no builds; the shared build lock was held elsewhere), then three skeptics per finding told to refute it. A finding stands when at least two of three fail to refute it. 19 agents.

## Confirmed

1. should `sdks/typescript/scripts/queue-e2e-services.md` section 5: it starts a second Core on port 3990 with no step stopping section 1's Core, and says the Query Service "gets" the JWT secret with no restart. Core's listener bind is fatal on a busy port (`apps/core/src/main.rs:142`), and the Query Service reads its environment at boot (`config/runtime.exs`). Upheld 3 of 3. Fixed: section 5 now opens by stopping the section 1 and 2 processes and using a fresh data directory, and says to restart the Query Service with the changed environment.

## Refuted (0 of 3 upheld each)

- The 220 s cap on the end-to-end step is below the test's runtime: the fixed waits sum to about 100 s plus up to 30 s for the view catalog; measured runs took 128 to 129 s. Unmeasured in CI.
- The enterprise Core build has no warm phase: earlier steps in the job already compile the dependency graph and the Core lib; the same 285 s single-phase bound is used elsewhere in the job.
- The Query Service dev compile restores only the test build cache: the mismatch is real (no dev `_build` is cached anywhere), but no timeout was measured; the step fails loudly if it ever overruns.
- The doc starts Core with auth off and no dev-only label.

## Clean

- Rust: `duplicate()` matches every `Error` variant under the crate's feature sets; `Error::Http` is classified as a retry before `FailedPoll`; both new tests fail against the previous code.
- Every `ModelCommit` struct literal in the repository sets `prune`.
- CI: no key or secret is printed; the uploaded logs do not carry the bootstrap key, the client key or the JWT secret; actionlint is clean.

Not checked: the new CI steps have not run in CI (CI runs only on PRs into `main` and `develop`).
