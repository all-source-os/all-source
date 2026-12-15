Loading the AllSource memory tools so I can record these three decisions.

All three decisions are saved to AllSource memory as `decision` nodes, each marked as recorded by Claude for the CTO and indexed for semantic search.

| # | Decision | Node ID |
|---|---|---|
| 1 | Payments platform stays in AWS Frankfurt (eu-central-1), because of GDPR and clause 7.2 of the bank contract | `node:decision:c40fd1b0-b410-4fef-8b8c-19bd35007367` |
| 2 | Payments migration has a hard budget cap of EUR 400k for FY27 | `node:decision:5aaeb3b3-c73d-411d-bbce-124a7f7a6994` |
| 3 | Security lead must sign off any vendor that touches card data | `node:decision:2728954b-bb75-40c1-bf97-5dc529ab8450` |

- **Attribution:** each node has `recorded_by: "Claude, for the CTO"` and `decided_by: "CTO, Northwind Freight"`, with the assertion source set to `agent`. That gives them agent-level priority (100) rather than user-level (1000) if a conflicting fact is ever filed.
- **Dates:** I recorded them as true from today (2026-12-15), since you didn't say when each decision was made.
- **Links:** the memory was empty before this, so the three nodes are not connected to each other or to anything else.