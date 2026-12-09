---
design: docs/plans/2026-12-05-parquet-zstd-design.md
design-sha256: fd736be075b796ec6f6ea487fb9145bbc9d7e15783c70d4249daf1db457dee29
revision: r10 (reviewed at commit d5a5b7f2; should-level fixes applied after)
code: main at 8769c699
verdict: clean
---

Two fresh reviews (r10a: the write path; r10b: the reader side and scope), recorded together. Both returned clean: no
blocking finding. Each should-level finding was re-checked against the code by an independent skeptic and holds; each
is resolved in the design text that follows this review.

Verified clean: `ArchiveOutput` halving converges (`archive_output.rs:101-118`); the split callers are
`storage.rs:677, 811, 1819` and `archive_repack.rs:189`, the only non-split caller `storage.rs:710`, and the S3 cold
tier its only production user (`cold_tier_s3.rs:198`); the summed `total_byte_size` is the figure erasure
(`erasure.rs:437-446`) and the trim (`storage_trim.rs:188-195`) read; inspect reaches the constant through public
modules (`persistence/mod.rs`); the trim's index already admits 256 MiB (`archive_budget.rs:73-74`); the listed tests
fail today.

Should, resolved in text:
1. Erasure threading omitted `erasure_inventory.rs:314`; the preview cannot see the output refusal, and the apply loop
   stops at it with earlier files rewritten (`erasure_maintenance.rs:144`, `:223-236`). Item 4 now names both.
2. The S3 object is retained, not deleted; only the local encode is (`cold_tier_s3.rs:208-215`). Context and item 3
   corrected; part-suffixed keys added to Deferred.
3. The untouched-file erasure test passes today and its fixture was unspecified; dropped.
4. The trim fixture's compressibility and sizes were unspecified; stated and asserted.
5. The ignored dhat test asserted nothing; it now asserts `TrimOutcome::Rewritten`, both sizes, and records elapsed
   time against the 240 s pass deadline (`archive_budget.rs:53`).
6. The trim's worst-case transient was unstated: about 768 MiB at 256 MiB against about 384 MiB at 128 MiB
   (`storage_trim.rs:274`, `:314`, `:319-321`). Stated in the ISA.
7. "Repairing it is operator work" named no working path; repack refuses sources at or under 32 MiB
   (`archive_repack.rs:162-165`). Item 6 states the gap and names the follow-up task and its trigger.
8. The inspect tests had no file or function; named, with what each shows today.

Nits taken: the Decision now covers trim-published files; `--check-trim` adopts the gate only; Acceptance 3 covers
every 128 MiB statement in the retention design. Not taken: repack's resume publishes a generation staged by
pre-change code by on-disk size only (pre-existing, and covered by item 6's detection).
