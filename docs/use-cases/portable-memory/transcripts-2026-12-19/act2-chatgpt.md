# Act 2 · ChatGPT · staff engineer (2026-12-19)

Payments migration — three-phase plan. Prepared by: ChatGPT. Prepared for: Staff Engineer, Payments Migration.

I checked AllSource memory and retrieved three existing decisions, all recorded by Claude for the CTO of Northwind Freight on 19 December 2026:
- Payments platform stays in AWS Frankfurt (eu-central-1): GDPR and clause 7.2 of the bank contract.
- Security lead must sign off any vendor touching card data.
- Hard budget cap of €400,000 for FY27.

Phase 1 (weeks 1-4, €80k): architecture, compliance, resolve the VaultCo data residency risk, Security sign-off.
Phase 2 (weeks 5-12, €180k): build in Frankfurt, approved tokenisation and card-vault integrations, canaries.
Phase 3 (weeks 13-16, €100k): cutover and stabilisation. Contingency €40k inside the cap.

Risk PAY-RISK-001, high: VaultCo, the card-vault vendor, offers only a US region. Using it could introduce cross-border cardholder data processing, conflicting with the Frankfurt decision, GDPR and clause 7.2. Recommendation: prefer a compliant EU-region card vault; prevent production card data reaching VaultCo.

Saved to AllSource memory: the plan and the risk, recorded by ChatGPT for the staff engineer.
