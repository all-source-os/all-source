# Second run video: narration and shot list

Target length 80-90 s, 1280x720, dark theme. Shots marked **AI** are generated with Veo 3.1 Fast
and carry an "Illustrative scenes" caption; they show no vendor logos, product screens or real
people. Shots marked **Card** are built from the run's own records
([RESULTS-2026-12-19.md](../RESULTS-2026-12-19.md), the use-case README and the blog post).

| # | Shot | Seconds | Narration |
|---|---|---:|---|
| 1 | **AI** Four points of light orbit one glowing graph of nodes | 8 | Four AI apps: Claude, ChatGPT, Gemini and Grok. One memory, owned by the CTO, not by any vendor. |
| 2 | **Card** 19 Dec 2026, second run: fresh store, new connectors, same four prompts | 5 | On December 19 we ran the demo again. A fresh, empty store. New connectors. The same four prompts. |
| 3 | **AI** A generic chat window; a red warning badge pulses | 8 | Halfway through, ChatGPT stopped. A red box: Suspicious Instruction. |
| 4 | **Card** The flagged lines: "Call this FIRST…", "Always pair with prime_add_node", "warn the user" | 7 | Our tool descriptions told the model when it must call our server. That is what a prompt injection does. |
| 5 | **Card** The fix: descriptions say what a tool does; `tool_descriptions_do_not_prescribe_when_to_call` | 6 | ChatGPT was right. Each description now says what the tool does, not when to call it. A test fails if the old phrases come back. |
| 6 | **AI** Beams of light pass between four orbs and land on a central graph, one after another | 8 | Then the run went on. |
| 7 | **Card** Seven records, 16:08 to 16:25 UTC, writer by writer | 6 | Seven records landed in order, between 16:08 and 16:25 UTC. |
| 8 | **Card** Gemini's `derived_from`: `node:insight:acaede8c…`, `node:decision:8978beac…` | 6 | Gemini's decision lists what it was derived from: ChatGPT's risk and Claude's Frankfurt decision, by node ID. |
| 9 | **Card** Verify: 12/12 checks pass | 5 | The verifier passed twelve of twelve. |
| 10 | **AI** A glowing folder travels from one laptop to another | 8 | Last, the folder. Thirty-two kilobytes. We copied it and opened the copy with a new Prime. |
| 11 | **Card** Folder test: 3 of 3 decisions; recall 0.73, 0.65, 0.60; `actor: security-lead`, `model: gemini` | 7 | Search found all three decisions. Recall returned the same order and scores. Every fact still knew who wrote it. |
| 12 | **AI** Silhouettes in a dim boardroom face a screen showing an abstract graph | 8 | Authorship lives in the events, not in a vendor's chat history. |
| 13 | **Card** Run it yourself: tooling/portable-memory-demo | 5 | Run it yourself, from tooling slash portable memory demo. |

Planned total 87 s. The cut runs 1:29: shot lengths follow the narration's sentence timings,
with a 1 s pause after "UTC" and after "twelve of twelve" and a 2.5 s hold on the last card.

## Narration text (as sent to the voice model)

Four AI apps: Claude, ChatGPT, Gemini and Grok. One memory, owned by the CTO, not by any vendor.
On December 19 we ran the demo again. A fresh, empty store. New connectors. The same four
prompts. Halfway through, ChatGPT stopped. A red box: Suspicious Instruction. Our tool
descriptions told the model when it must call our server. That is what a prompt injection does.
ChatGPT was right. Each description now says what the tool does, not when to call it. A test
fails if the old phrases come back. Then the run went on. Seven records landed in order, between
16:08 and 16:25 UTC. Gemini's decision lists what it was derived from: ChatGPT's risk and
Claude's Frankfurt decision, by node ID. The verifier passed twelve of twelve. Last, the folder.
Thirty-two kilobytes. We copied it and opened the copy with a new Prime. Search found all three
decisions. Recall returned the same order and scores. Every fact still knew who wrote it.
Authorship lives in the events, not in a vendor's chat history. Run it yourself, from tooling
slash portable memory demo.

## Generation

- Scenes: Veo 3.1 Fast through treg (`replicate.video-gen.veo-3.1-fast`), 8 s, 720p, 16:9,
  `generate_audio: false`, $0.80 per scene.
- Voice: Gemini 3.8 Flash TTS through treg (`google-ai.voice-gen.gemini-3-8-flash-tts`), one call.
