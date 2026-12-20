# Second run video: narration and shot list

The film is [four-ai-vendors-one-memory.mp4](../videos/four-ai-vendors-one-memory.mp4): 1:03,
1280x720, dark theme, H.264 with faststart. Shots marked **AI** are generated with Veo 3.1 Fast
and carry an "Illustrative scenes" caption; they show no vendor logos, product screens or real
people. Shots marked **Card** are built from the run's own records
([RESULTS-2026-12-19.md](../RESULTS-2026-12-19.md), the use-case README and the blog post).
Narration is burned in as captions.

| # | Shot | Starts | Narration |
|---|---|---:|---|
| 1 | **AI** Four points of light orbit one glowing graph of nodes | 0:00 | Four AI apps: Claude, ChatGPT, Gemini and Grok. One memory, owned by the CTO, not by any vendor. |
| 2 | **Card** 19 Dec 2026, second run: fresh store, new connectors, same four prompts | 0:10 | On December 19 we ran the demo again. A fresh, empty store. New connectors. The same four prompts. |
| 3 | **AI** Beams of light pass between four orbs and land on a central graph, one after another | 0:18 | Seven records landed in order, between 16:08 and 16:25 UTC. |
| 4 | **Card** Seven records, 16:08 to 16:25 UTC, writer by writer | 0:20 | (narration of shot 3 continues) |
| 5 | **Card** Gemini's `derived_from`: `node:insight:acaede8c…`, `node:decision:8978beac…` | 0:25 | Gemini's decision lists what it was derived from: ChatGPT's risk and Claude's Frankfurt decision, by node ID. |
| 6 | **Card** Verify: 12/12 checks pass | 0:33 | The verifier passed twelve of twelve. |
| 7 | **AI** A glowing folder travels from one laptop to another | 0:37 | Last, the folder. Thirty-two kilobytes. We copied it and opened the copy with a new Prime. |
| 8 | **Card** Folder test: 3 of 3 decisions; recall 0.73, 0.65, 0.60; `actor: security-lead`, `model: gemini` | 0:44 | Search found all three decisions. Recall returned the same order and scores. Every fact still knew who wrote it. |
| 9 | **AI** Silhouettes in a dim boardroom face a screen showing an abstract graph | 0:51 | Authorship lives in the events, not in a vendor's chat history. |
| 10 | **Card** Run it yourself: tooling/portable-memory-demo | 0:57 | Run it yourself, from tooling slash portable memory demo. |

The poster, [four-ai-vendors-one-memory-poster.webp](../../../../apps/web/public/assets/blog/four-ai-vendors-one-memory-poster.webp),
is the 12/12 card at 0:36.

## Narration text

Four AI apps: Claude, ChatGPT, Gemini and Grok. One memory, owned by the CTO, not by any vendor.
On December 19 we ran the demo again. A fresh, empty store. New connectors. The same four
prompts. Seven records landed in order, between 16:08 and 16:25 UTC. Gemini's decision lists
what it was derived from: ChatGPT's risk and Claude's Frankfurt decision, by node ID. The
verifier passed twelve of twelve. Last, the folder. Thirty-two kilobytes. We copied it and
opened the copy with a new Prime. Search found all three decisions. Recall returned the same
order and scores. Every fact still knew who wrote it. Authorship lives in the events, not in a
vendor's chat history. Run it yourself, from tooling slash portable memory demo.

## Generation

- Scenes: Veo 3.1 Fast through treg (`replicate.video-gen.veo-3.1-fast`), 8 s, 720p, 16:9,
  `generate_audio: false`, $0.80 per scene.
- Voice: Gemini 3.8 Flash TTS through treg (`google-ai.voice-gen.gemini-3-8-flash-tts`), one call.
