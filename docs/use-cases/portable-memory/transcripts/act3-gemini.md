### Earlier Decisions & Conflict Check

The recorded plan and risk conflict with an earlier CTO decision:

* **Conflict:** The open risk (`node:risk:797ad81b-d971-47cf-ba30-f3c2e43976e1`) notes that **VaultCo** reportedly offers only a **US-only** region, which conflicts with the CTO's decision (`node:decision:c40fd1b0-b410-4fef-8b8c-19bd35007367`) that **the payments platform stays in AWS Frankfurt (`eu-central-1`)** due to **GDPR** and **clause 7.2 of the bank contract**.
* **Additional constraints in memory:**
* **Budget cap (`node:decision:5aaeb3b3-c73d-411d-bbce-124a7f7a6994`):** Hard cap of **EUR 400k for FY27** (decided by CTO, recorded by Claude).
* **Vendor approval (`node:decision:2728954b-bb75-40c1-bf97-5dc529ab8450`):** The **Security lead must sign off any vendor that touches card data** (decided by CTO, recorded by Claude).



---

### Payments Migration Plan (`node:plan:c89ad358-8d8c-44fc-a9d8-a4abdcd352a1`)

A **draft** three-phase gated migration for **Northwind Freight** (owner role: *Staff Engineer, Payments Migration*; recorded by ChatGPT for the staff engineer on `2026-12-15`):

* **Budget structure:** EUR 400k total FY27 hard cap, with illustrative phase envelopes of **EUR 80,000** (Phase 1), **EUR 200,000** (Phase 2), and **EUR 80,000** (Phase 3), plus **EUR 40,000** central contingency.
* **Key dependencies:** Resolve VaultCo residency risk without silently changing the recorded CTO decision; agree quantitative SLO, reconciliation, and ramp thresholds before pilot (named approvers and dates still TBD).

| Phase | Name | Proposed Envelope | Core Scope & Exit Gate |
| --- | --- | --- | --- |
| **1** | Discover, constrain and design | EUR 80,000 | Inventory flows/card paths, design target/recovery architecture in `eu-central-1`, review logs/backups/support/subprocessors, assess vendors & get Security lead sign-off, resolve VaultCo US-only risk, estimate FY27 cost. **Exit gate:** Approved scope/design, documented approvals, verified Frankfurt data flows, VaultCo risk resolved, forecast within EUR 400k. |
| **2** | Build, validate and pilot | EUR 200,000 | Build Frankfurt components, incremental routing/flags, idempotency, telemetry, KMS, least privilege; test with synthetic/approved data and shadow non-mutating outputs only; run controlled pilot with approved vendor(s) and exercise rollback. **Exit gate:** Valid Security sign-off, Frankfurt residency verified, SLO/reconciliation met, zero duplicate charges/material discrepancies, rollback proven, forecast at or below EUR 400k. |
| **3** | Progressive cutover and stabilization | EUR 80,000 | Ramp traffic in gated cohorts with single authoritative payment execution; pause/rollback on agreed thresholds; reconcile in-flight transactions before routing changes; transfer ownership, document runbooks, decommission legacy after retention/recovery obligations. **Exit gate:** Operational & Security sign-off, green checks, residency compliance evidence, legacy retirement approved, final FY27 spend within EUR 400k. |

---

### Recorded Risks (`node:risk:797ad81b-d971-47cf-ba30-f3c2e43976e1`)

* **VaultCo US-only card vault — data residency and vendor approval risk** (Severity: **high**, Status: **open**, Domain: `security`, Recorded on `2026-12-15` by ChatGPT for the staff engineer):
* **Details:** VaultCo reportedly offers only a US region (unverified report from the staff engineer). Integrating it risks exposing card data or related records to US processing/storage, violating the Frankfurt placement decision and its GDPR / bank contract clause 7.2 basis. Security lead sign-off is required, and contractual/legal review remains incomplete.
* **Impact:** Residency/contractual exposure, delayed migration, vendor replacement, and cost/schedule pressure against the FY27 EUR 400k cap.
* **Mitigations & closure criteria:** Map all data, token, backup, telemetry, subprocessor, and admin-access paths; run Security and legal/privacy/bank-contract reviews (without assuming encryption or tokenization automatically satisfies residency); avoid VaultCo production/pilot use unless compliant and approved or formally changed by the CTO. Closure requires written evidence of a compliant path under the Frankfurt decision (or formal decision change), documented Security lead sign-off for any selected card-data vendor, and a forecast within EUR 400k.



---

### Decision Recorded in AllSource

Because VaultCo conflicts with keeping payments in Frankfurt (`eu-central-1`), I recorded your decision in AllSource memory:

* **Decision ID:** `node:decision:4e6baf21-59f2-44bd-97bb-598f4e13a925`
* **Statement:** Reject VaultCo and tokenize card data in-house in Frankfurt (`eu-central-1`).
* **Domain:** `security`
* **Decided by:** Security lead, Northwind Freight
* **Recorded by:** Gemini for the security lead
* **Date:** `2026-12-15`
* **Linked edges:** Connected via `impacts` to the Frankfurt residency decision (`node:decision:c40fd1b0-b410-4fef-8b8c-19bd35007367`) and the three-phase migration plan (`node:plan:c89ad358-8d8c-44fc-a9d8-a4abdcd352a1`).