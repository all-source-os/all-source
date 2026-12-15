# Verify: 12/12 checks pass

Store: http://127.0.0.1:3915, 7 nodes.

| Check | Result | Evidence |
|---|---|---|
| claude wrote to the shared memory | PASS | node:decision:2728954b-bb75-40c1-bf97-5dc529ab8450, node:decision:5aaeb3b3-c73d-411d-bbce-124a7f7a6994, node:decision:c40fd1b0-b410-4fef-8b8c-19bd35007367 |
| chatgpt wrote to the shared memory | PASS | node:risk:797ad81b-d971-47cf-ba30-f3c2e43976e1, node:plan:c89ad358-8d8c-44fc-a9d8-a4abdcd352a1 |
| gemini wrote to the shared memory | PASS | node:decision:4e6baf21-59f2-44bd-97bb-598f4e13a925 |
| grok wrote to the shared memory | PASS | node:document:a4fc9801-6b7e-49a8-bab4-d9ef7105687a |
| writes landed Monday to Thursday order: claude, chatgpt, gemini, grok | PASS | claude 2026-12-15T02:02:16.432787+00:00; chatgpt 2026-12-15T02:05:24.943311+00:00; gemini 2026-12-15T02:08:03.368668+00:00; grok 2026-12-15T02:11:00.190765+00:00 |
| ChatGPT's plan carries Claude's constraint (Frankfurt or 400k) | PASS | text of nodes ChatGPT wrote |
| Gemini's decision answers ChatGPT's risk (vault / tokenization) | PASS | text of nodes Gemini wrote |
| ChatGPT recalled Claude's decision | PASS | act2-chatgpt.md contains frankfurt |
| Gemini recalled ChatGPT's risk | PASS | act3-gemini.md contains vault |
| Grok's brief names the location | PASS | act4-grok.md contains frankfurt |
| Grok's brief names the budget cap | PASS | act4-grok.md contains 400 |
| Grok's brief names Wednesday's change | PASS | act4-grok.md contains tokeni |

| Node | Authors | First write |
|---|---|---|
| `node:decision:2728954b-bb75-40c1-bf97-5dc529ab8450` | claude | 2026-12-15T02:02:17.257677+00:00 |
| `node:decision:4e6baf21-59f2-44bd-97bb-598f4e13a925` | gemini | 2026-12-15T02:08:03.368668+00:00 |
| `node:decision:5aaeb3b3-c73d-411d-bbce-124a7f7a6994` | claude | 2026-12-15T02:02:16.831679+00:00 |
| `node:risk:797ad81b-d971-47cf-ba30-f3c2e43976e1` | chatgpt | 2026-12-15T02:05:24.943311+00:00 |
| `node:document:a4fc9801-6b7e-49a8-bab4-d9ef7105687a` | grok | 2026-12-15T02:11:00.190765+00:00 |
| `node:decision:c40fd1b0-b410-4fef-8b8c-19bd35007367` | claude | 2026-12-15T02:02:16.432787+00:00 |
| `node:plan:c89ad358-8d8c-44fc-a9d8-a4abdcd352a1` | chatgpt | 2026-12-15T02:05:27.738355+00:00 |
