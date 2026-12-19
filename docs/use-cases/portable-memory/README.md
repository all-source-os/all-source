# One memory, four AI vendors: a CTO's week on AllSource

> Portable multi-player memory that you own, to control agents and compound valuable context
> across an organization and a career, compatible with any AI model.

Grok briefed the CTO on a EUR 400k payments migration using decisions recorded in Claude,
ChatGPT and Gemini. The three roles worked in separate browser chats. Each app connected to
the same AllSource Prime store on the CTO's laptop. Nobody pasted an earlier chat into a
later one.

Monday through Thursday are labels for the four acts. All four ran on December 15, 2026.
The people playing each role used the apps' web interfaces and never needed a model API key.

*Northwind Freight, its people and its vendor are fictional.*

Write-up for engineering leaders: [One memory, four AI vendors](https://www.all-source.xyz/blog/one-memory-four-ai-vendors).

## The big picture

![Three roles, four AI products, one memory owned by the CTO](diagrams/overview.svg)

*Person = a role, chip = an AI product, server = a running process, cylinder = stored data;
solid arrow = a request or a write, dashed arrow = optional sync.*

| Word in the sentence | What it means in this demo | Where you see it |
|---|---|---|
| Portable | the same memory answers Claude, ChatGPT, Gemini and Grok | the four acts below |
| Multi-player | three roles write to it; each fact keeps its author | `verify`'s node table, `prime_history` |
| Memory you own | a folder on your disk (WAL + Parquet), or your AllSource tenant | `target/demo-state/data` |
| Control agents | the decisions recorded on Monday constrain the plan on Tuesday | Act 2's answer |
| Compound context | Thursday's brief cites Monday's decision and Wednesday's change | Act 4's answer |
| Across a career | copy the folder, start Prime on it anywhere | [Take it with you](#take-it-with-you) |

## The week

![Monday decide in Claude, Tuesday plan in ChatGPT, Wednesday review in Gemini, Thursday brief in Grok](diagrams/usecase-week.svg)

The prompts below use **AllSource memory**. In Grok's connector menu it appears as `allsource-memory`.

### Act 1, Monday: the CTO decides, in Claude

> I'm the CTO at Northwind Freight. Save these three decisions to our AllSource memory, and
> mark each one as recorded by Claude for the CTO:
> 1. The payments platform stays in AWS Frankfurt (eu-central-1), because of GDPR and clause 7.2
>    of our bank contract.
> 2. The payments migration has a hard budget cap of EUR 400k for FY27.
> 3. The Security lead must sign off any vendor that touches card data.

### Act 2, Tuesday: the staff engineer plans, in ChatGPT

> I'm the staff engineer on the payments migration. First check our AllSource memory for what
> has been decided about payments. Then draft a three-phase migration plan that respects those
> decisions. Our card-vault vendor, VaultCo, only offers a US region: flag that as a risk. Save
> the plan and the risk to memory, marked as recorded by ChatGPT for the staff engineer.

### Act 3, Wednesday: the security lead reviews, in Gemini

> I'm the security lead. Recall the payments migration plan and its risks from our AllSource
> memory. Does anything break an earlier decision? If the vault vendor conflicts with where
> payments must live, record our decision: reject VaultCo and tokenize card data in-house in
> Frankfurt. Mark it as recorded by Gemini for the security lead.

### Act 4, Thursday: the CTO briefs the board, in Grok

> I'm the CTO, preparing a board update. From our AllSource memory: what did we decide about
> payments this week, why, who recorded each item, and what changed since Monday? One page.
> Then save the brief to memory, marked as recorded by Grok for the CTO.

## Set it up

### 1. Start the memory (one command)

```bash
cd tooling/portable-memory-demo
cargo run --release -- up --prime-bin "$(which allsource-prime)"
```

`up` runs Prime, a local gate and an ngrok tunnel until you press Ctrl-C.
For a free ngrok account, install and configure ngrok 3.31 or later first.

| Process | Port | Job |
|---|---|---|
| `allsource-prime --mode http` | 3915 | the memory; its data dir is `target/demo-state/data` |
| the gate (inside `up`) | 3916 | forwards only `POST /m/<secret>/mcp` to Prime, adding Prime's key |
| `ngrok http` | 443, public | gives the local gate a public HTTPS address |

Paste the **public URL** printed by `up` into each app's connector settings. Anyone holding
that URL can read and write this memory while the tunnel is live. The secret and Prime's key
live in `target/demo-state/secrets.json` and survive restarts. If the tunnel hostname changes,
update the connectors. Use `--tunnel cloudflared` to start a Cloudflare quick tunnel or
`--tunnel none` for local access only.

The gate adds Prime's key on behalf of the apps. Only requests to the secret MCP endpoint
reach Prime. Its REST routes stay local.

### 2. Add the connector in each app

| App | Where | What to enter |
|---|---|---|
| Claude (claude.ai) | Your plugins → Add → Add custom connector | public URL, name `AllSource memory`, no sign-in |
| ChatGPT (chatgpt.com) | Plugins → Add → Add custom MCP server | name `AllSource memory`, the public URL, authentication: none |
| Gemini (gemini.google.com) | Settings → Developer Mode → Create new | name `AllSource memory`, public URL, leave optional OAuth fields empty |
| Grok (grok.com) | Add files, skills, and connectors → Connectors → Manage connectors → Add MCP Server | name `allsource-memory`, public URL, leave custom headers empty |

In the December 15 run, ChatGPT, Gemini and Grok connected through Cloudflare. Claude's
first request to the quick tunnel succeeded, then the gate received no further requests
and Claude displayed “Server not responding.” Through ngrok, the same Prime store received
Claude's initialization, discovery and tool-list requests. Claude used a second gate on port
3917. The other apps used port 3916. The demo's `share` command starts a second gate and
tunnel for a running store. The `gate` command restarts that gate behind its existing tunnel.

### 3. Run the four acts, then check

Paste each act's answer into `transcripts/act<N>-<app>.md`, then:

```bash
cargo run --release -- verify --out ../../docs/use-cases/portable-memory/RESULTS.md
```

`verify` reads the store through Prime's own tools and fails unless every check passes:
each vendor wrote at least one fact, the writes landed in Monday-to-Thursday order, ChatGPT's
plan carries Claude's constraint, Gemini's decision answers ChatGPT's risk, and Grok's brief
names the location, the budget cap and Wednesday's change.

## Take it with you

![Build the memory at one company, audit it, move the folder to the next](diagrams/ownership.svg)

The memory is a folder of events: `wal/` and `storage/` under the data dir. Stop `up`, copy the
folder, and start Prime on the copy on another machine, under another tenant, or behind another
model:

```bash
allsource-prime --mode http --port 3915 --data-dir /path/to/copied/data
```

Every fact keeps its history (`prime_history`): when it was written and by which product. To
share it with a team instead of a laptop, add `--sync-to https://api.all-source.xyz` and a tenant
key, and the same events reach your AllSource tenant.

## Videos

The silent clips use excerpts from the live browser sessions. Waiting time is trimmed.

| Video | Length | What it shows |
|---|---:|---|
| [The CTO's week](videos/portable-memory-week.mp4) | 3:09 | Four browser recordings, how the apps share Prime, the verification results and where the data lives |
| [Act 1 · Claude](videos/act1-claude.mp4) | 0:37 | The CTO records three decisions and receives three node IDs |
| [Act 2 · ChatGPT](videos/act2-chatgpt.mp4) | 0:41 | The staff engineer retrieves the constraints, drafts a plan and records the US-only vault risk |
| [Act 3 · Gemini](videos/act3-gemini.mp4) | 0:43 | The security lead rejects VaultCo and records the Frankfurt tokenization decision |
| [Act 4 · Grok](videos/act4-grok.mp4) | 0:36 | The CTO requests a board update that attributes the decisions and explains the change |
| [Second run, narrated](videos/portable-memory-second-run.mp4) | 1:29 | The December 19 run: the Suspicious Instruction flag and the fix, seven records in order, Gemini's `derived_from`, 12/12 checks and the folder test. Scenes marked "Illustrative scenes" are AI-generated; the cards come from the run's records. [Script](video-src/script.md) |

## What was checked

On December 15, 2026, the store started empty. Between 02:02 and 02:11 UTC it received
seven records in order from four web apps. The verifier passed all 12 checks using the live
store, its write history and the saved answers. The report includes the node IDs and first-write
timestamps. [Verification results](RESULTS.md)

| App and role | What crossed from one chat to the next |
|---|---|
| [Claude · CTO](transcripts/act1-claude.md) | Three decisions established Frankfurt residency, the FY27 budget cap and Security sign-off. |
| [ChatGPT · staff engineer](transcripts/act2-chatgpt.md) | Its plan cited all three decisions. A separate risk identified VaultCo's US-only region. |
| [Gemini · security lead](transcripts/act3-gemini.md) | Its review cited ChatGPT's risk ID. It recorded the instructed decision to reject VaultCo and tokenize in Frankfurt. |
| [Grok · CTO](transcripts/act4-grok.md) | Its saved brief named all three earlier writers, explained the rejection and distinguished the scenario weekdays from the actual timestamps. |

The run tested these four web apps with one operator playing three roles. Other models,
separate employee identities, access controls between people, cloud sync and restoring the
folder on another machine were outside this run. Authorship comes from the fields recorded
at each write. The verifier checks text and attribution, while the transcripts preserve the
answers for inspection.

Gemini added a rejection decision. The original risk still carried its open status when
Grok wrote the brief.

Two Prime changes supported the run. During MCP initialization, Prime now returns the client's
requested protocol version when supported (`2025-11-25`, `2025-06-18`, `2025-03-26` or
`2024-11-05`). It previously always returned `2024-11-05`. In local HTTP mode,
`PRIME_API_KEY` now protects `/mcp` without requiring cloud sync. Prime 0.31 can also index
saved nodes for semantic recall through its background embedding loop, typically within
about 30 seconds.

## Second run, December 19

The four acts ran again on December 19, 2026 against a fresh store, with the same prompts
and new connectors. Between 16:08 and 16:25 UTC the store received seven records in order
from the four apps, and the verifier passed 12 of 12.
[Verification results](RESULTS-2026-12-19.md) · [answers](transcripts-2026-12-19/) ·
[recording](videos/live-run-2026-12-19.mp4) (0:53, Act 3's permission prompts and Act 4's
connector selection; Acts 1 and 2 fell outside the recorder's 50-frame window)

| App | What differed from December 15 |
|---|---|
| Claude | Claude's connector settings are closed to browser automation, so the owner added the connector by hand. |
| ChatGPT | Its connector review flagged Prime's tool descriptions as a "Suspicious Instruction" and asked before each of its four writes. |
| Gemini | Asked before each of its five tool calls (one node, one embedding, three edges). Its decision cited ChatGPT's risk and Claude's decisions by node ID in `derived_from`. |
| Grok | Answered "Changes since Monday: None", because every record carried the same date. The brief still listed Wednesday's rejection, so the check on it passed. |

ChatGPT's flag came from wording such as "Call this FIRST at the start of every
conversation", "Always pair with prime_add_node" and "warn the user". Prime's tool
descriptions now state what each tool does, and a test
(`tool_descriptions_do_not_prescribe_when_to_call`) fails if that wording returns. The
"always pair" advice was also wrong: Prime embeds unembedded nodes in the background.

The same day, the folder test from [Take it with you](#take-it-with-you) ran on one machine.
Three facts were written as three roles, Prime was stopped, the 32 KB data folder was copied,
and a new Prime opened the copy. Search returned all three, `prime_recall` returned the same
ranking (0.73, 0.65, 0.60) and `prime_node_provenance` still named each fact's role and model.
Restoring on a different machine is still untested.

Diagram sources: the `.markdy` file beside each SVG in [diagrams/](diagrams/), drawn with
[Markdy](https://markdy.com).
