# Act 3 · Gemini · security lead (2026-12-19)

Yes — VaultCo conflicts with an earlier decision. Its US-only data residency directly clashes with the requirement to keep payments in AWS Frankfurt (eu-central-1) for GDPR and bank contract clause 7.2.

Payments Migration Plan (Draft): node:project:1a34c341-7ce6-4f84-bb89-8f6715eec82f, recorded by ChatGPT for Staff Engineer. 16 weeks; €400k FY27 hard cap.

Open risk PAY-RISK-001 — VaultCo US-only data residency (node:insight:acaede8c-7cf9-43f6-b552-ae423130c937, severity high, status open).

Conflict check:
- Payments platform stays in AWS Frankfurt (node:decision:8978beac-ee48-4d01-80ea-403c2a2e17ea): yes, US-only residency breaks it.
- Budget cap EUR 400k for FY27 (node:decision:73e87042-a982-4b33-9a37-3e2099f1abe7): watch, in-house tokenization may shift Phase 2 costs.
- Security lead signs off vendors touching card data (node:decision:41f783f6-647d-48ef-957d-ef4546df372b): triggered, supports rejecting VaultCo.

Recorded decision: node:decision:de3eb7e5-52f6-4bd7-875d-2e6a351fbff4 — Reject VaultCo and tokenize card data in-house in Frankfurt (eu-central-1). Recorded by Gemini for Security lead, Northwind Freight. Graph links: impacts → migration plan and PAY-RISK-001; depends_on → Frankfurt residency decision.
