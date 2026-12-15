**Board Update: Payments Decisions (as of 15 Dec 2026)**

All items below were recorded on 15 December 2026 (Tuesday). No payments decisions existed in memory prior to today. Nothing changed from Monday (14 Dec) because these nodes were created this morning; histories show only creation events.

### Key Decisions
1. **Payments platform stays in AWS Frankfurt (eu-central-1).**  
   - Why: GDPR and clause 7.2 of the bank contract.  
   - Decided by: CTO, Northwind Freight  
   - Recorded by: Claude, for the CTO

2. **Payments migration has a hard budget cap of EUR 400k for FY27.**  
   - Decided by: CTO, Northwind Freight  
   - Recorded by: Claude, for the CTO

3. **The Security lead must sign off any vendor that touches card data.**  
   - Decided by: CTO, Northwind Freight  
   - Recorded by: Claude, for the CTO

4. **Reject VaultCo and tokenize card data in-house in Frankfurt (eu-central-1).**  
   - Why: VaultCo is reportedly US-only, conflicting with the Frankfurt residency decision (GDPR / bank clause 7.2). In-house tokenization keeps data in-region and avoids an unapproved external vendor.  
   - Decided by: Security lead, Northwind Freight  
   - Recorded by: Gemini for the security lead  
   - Status: approved

### Related Context (also recorded 15 Dec)
- Open high-severity risk: VaultCo US-only card vault — data residency and vendor approval risk. Recorded by ChatGPT, for the staff engineer. Owner: Staff Engineer, Payments Migration.  
- Draft three-phase payments migration plan (Discover/Design → Build/Pilot → Cutover) that respects the EUR 400k cap, Frankfurt placement, and mandatory Security sign-off. VaultCo not approved for production while US-only status unresolved. Recorded by ChatGPT, for the staff engineer.

**Note:** Memory sync is currently local-only. These writes will not appear on the AllSource dashboard until prime is relaunched with `--sync-to` and `--api-key`.

---

Brief saved to AllSource memory as a document node (`node:document:a4fc9801-6b7e-49a8-bab4-d9ef7105687a`), recorded by Grok for the CTO, and embedded for recall.