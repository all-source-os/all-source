# Chronis

**The agent-native task CLI.** Event-sourced, TOON-optimized, built for AI agents and humans alike.

Inspired by [beads_rust](https://github.com/Dicklesworthstone/beads_rust) — the pioneering local-first issue tracker that proved agents can self-manage tasks via CLI. Chronis takes that idea further: every action is an immutable event, state is derived from projections, and output is optimized for LLM token consumption.

Binary: `cn` | Crate: [`chronis`](https://crates.io/crates/chronis) | Storage: `.chronis/` | Powered by [AllSource](https://all-source.xyz)

## Why Chronis?

We built hundreds of tasks with beads_rust — 62+ issues across 280+ agent iterations. It works. But we kept hitting walls:

| Problem with flat task trackers | Chronis solution |
|---|---|
| No event history — "how long was this blocked?" requires grepping git log | **Event sourcing** — every mutation is an immutable event with timestamps |
| Agent output burns tokens — JSON lists, ASCII tables, verbose prose | **TOON output** — `--toon` flag cuts token consumption ~50% on every command |
| No undo — agent closes wrong task, manual re-open is the only fix | **Temporal replay** — reconstruct state at any point from the event stream |
| Cascade operations require scripting — closing an epic means N separate commands | **`--cascade`** — claim or close an epic and all children in one command |
| Completed tasks clutter listings forever | **Archiving** — `cn archive --all-done` hides completed work, `cn unarchive` restores |
| Git sync = `git commit && push`, merge conflicts stall agents | **HTTP sync** with remote Core — no git conflicts, works with dirty worktrees |
| No approval gates or workflow orchestration | **Event-sourced workflows** — claim, complete, approve with first-write-wins semantics |

Credit where it's due: beads_rust by [@Dicklesworthstone](https://github.com/Dicklesworthstone) got the core workflow right — `ready -> claim -> done -> sync`. Chronis preserves that simplicity while adding the observability and durability that production agent systems need.

## Install

```bash
cargo install chronis
```

### With Prime (semantic search + graph relationships)

```bash
cargo install chronis --features prime-full
```

This adds:
- **Task graph stats** — see node/edge counts for your task relationships

The base `cn` stays lightweight (~5MB). `prime-full` adds graph + vector capabilities (~35MB).

See [ADR-017](../../docs/adr/017-chronis-prime-integration.md) for architecture details.

## Quick Start

```bash
cn init                                          # Create .chronis/ workspace
cn task create "Design auth module" -p p0        # Create a task
cn task create "Write tests" --type=bug          # Create a bug
cn list                                          # List all tasks (human-readable)
cn list --toon                                   # List all tasks (agent-optimized)
cn ready --toon                                  # Show unblocked open tasks
cn claim <id> --toon                             # Claim a task
cn done <id> --toon                              # Complete a task
cn archive --all-done                            # Clean up finished work
cn sync                                          # Sync with remote Core
```

To drive a feature from idea to shipped change on one chronis epic, download the
`ritual` skill: [`docs/use-cases/agent-skills`](../../docs/use-cases/agent-skills/README.md).

## TOON: Agent-Native Output

This is chronis's signature feature. Pass `--toon` to **any command** for [TOON (Token-Oriented Object Notation)](https://github.com/toon-format/toon) output — the same format used by AllSource's MCP server. No braces, no quotes, no wasted tokens.

### The problem

Traditional CLI tools output for humans. When an LLM agent runs `cn list`, it gets:

```
╭──────────┬──────┬──────────────────────┬─────┬─────────────┬─────────┬─────────╮
│ ID       │ Type │ Title                │ Pri │ Status      │ Claimed │ Blocked │
├──────────┼──────┼──────────────────────┼─────┼─────────────┼─────────┼─────────┤
│ t-abc1   │ task │ Design auth module   │ p0  │ open        │ -       │ -       │
│ t-abc2   │ bug  │ Fix login redirect   │ p1  │ in-progress │ agent-1 │ -       │
│ t-abc3   │ task │ Write integration... │ p2  │ done        │ agent-2 │ -       │
╰──────────┴──────┴──────────────────────┴─────┴─────────────┴─────────┴─────────╯
```

That's **~180 tokens** of box-drawing characters, padding, and repeated dashes that carry zero information for the model.

### The solution

```bash
cn list --toon
```

```
[id|type|title|pri|status|claimed|blocked_by|parent|archived|stale]
t-abc1|task|Design auth module|p0|open||||false|-
t-abc2|bug|Fix login redirect|p1|in-progress|agent-1|||false|no
t-abc3|task|Write integration tests|p2|done|agent-2|||false|-
```

**~60 tokens.** Same information, ~50% fewer tokens. Every field is positional, pipe-delimited, with a header row. LLMs parse this natively.

### TOON across all commands

| Command | Human output | TOON output |
|---------|-------------|-------------|
| `cn list --toon` | ASCII table | `[header]\nrow\nrow` |
| `cn ready --toon` | ASCII table | `[header]\nrow\nrow` |
| `cn show <id> --toon` | Multi-line prose | `key:value` lines + child/timeline tables |
| `cn claim <id> --toon` | "Claimed task t-abc1 (agent: agent-1)" | `ok:claimed:t-abc1` |
| `cn done <id> --toon` | "Completed task t-abc1" | `ok:done:t-abc1` |
| `cn task create --toon` | "Created task t-abc1: Title" | `created:task:t-abc1:Title` |
| `cn archive --toon` | "Archived task t-abc1" | `ok:archived:t-abc1` |
| `cn renew <id> --toon` | "Renewed task t-abc1; lease expires at …" | `ok:renewed:t-abc1:<expiry, epoch seconds>` |
| `cn claim <id> --steal --toon` | "Stole task t-abc1 from agent-1 …" | `ok:stolen:t-abc1:agent-1` |
| `cn link add/remove --toon` | "Linked task t-abc1 to …" | `ok:linked:t-abc1` / `ok:unlinked:t-abc1` |
| `cn bet place/withdraw --toon` | "Placed bet t-abc1 (by …)" | `ok:bet:t-abc1` / `ok:withdrawn:t-abc1` |
| `cn roadmap --toon` | Indented tree | one table with a `depth` column, then `unanchored:<n>` and its table |

### Escaping

String values in TOON escape `\` as `\\`, `|` as `\|`, line feed as `\n` and
carriage return as `\r`. Every other control character (Unicode `Cc`: C0, DEL
and C1, tab included) becomes `\u{XX}`: lowercase hex, braces, no leading
zeros, so ESC is `\u{1b}` and BEL is `\u{7}`. Because `\` is always escaped,
`\u{` only ever starts this escape. Non-final fields of `ok:`/`created:` lines
also escape `:` as `\:`. Decode escapes once, left to right, and the original
value comes back exactly.

`--format tsv` replaces tab and line feed with a space and writes every other
control character as `\u{XX}`; it does not escape `\`, so it is a display
format, not a reversible one.

### Agent workflow (4 commands, ~20 tokens of overhead)

```bash
export CN_AGENT_ID=agent-1
cn ready --toon              # → [id|type|title|pri|status|...]\nt-abc1|task|...
cn claim t-abc1 --toon       # → ok:claimed:t-abc1
# ... agent does work ...
cn done t-abc1 --toon        # → ok:done:t-abc1
cn list --toon               # → verify state
```

Compare to JSON-based tools where the same loop burns ~200+ tokens on structural overhead alone.

## Commands

### Task Lifecycle

| Command | Alias | Description |
|---------|-------|-------------|
| `cn init` | | Initialize a `.chronis/` workspace in the current directory |
| `cn task create <title>` | | Create a task (see flags below) |
| `cn task edit <id>` | | Edit title, description, priority, type, `--level`, `--confidence`; `--clear-level`, `--clear-confidence`; `--force` records a level-rule break |
| `cn list [--status=open]` | `cn ls` | List tasks, optionally filtered by status, `--level`, `--confidence`; `--stale` keeps only expired leases |
| `cn ready [--stale]` | `cn r` | Show tasks that are open and unblocked; `--stale` appends expired claims |
| `cn show <id>` | `cn s` | Task details, links, lease, children, and event timeline |
| `cn claim <id> [--lease <secs>]` | `cn c` | Claim a task with a lease (uses `CN_AGENT_ID` env var, defaults to "human") |
| `cn claim <id> --steal` | | Take over a claim whose lease has expired |
| `cn renew <id> [--cascade]` | | Renew the lease on a claim you hold |
| `cn task reparent <id> <parent>` | | Move a task under a new parent (`--root` detaches, `--force` clears warnings and level-rule breaks) |
| `cn release <id> [--reason=...]` | | Hand a claimed task back to the pool (status returns to open, claim cleared) |
| `cn release <id> --force --reason=...` | | Release another actor's live leased claim |
| `cn link add <id> <target> [--kind]` | | Link a task to a repo file or an `https` URL |
| `cn link remove <id> <target>` | | Remove a link |
| `cn bet place <id>` | | Place a rock bet; a person at a terminal only |
| `cn bet withdraw <id> --reason=...` | | Withdraw a placed bet; a person at a terminal only |
| `cn roadmap [--goal <id>]` | | Goals, bets, epics and tasks, plus unanchored records (`--format toon\|json\|text`) |
| `cn done <id> [--reason=...]` | `cn d` | Mark a task as done |
| `cn approve <id>` | | Approve a task |
| `cn archive <ids...>` | | Archive tasks (hide from default listings) |
| `cn archive --all-done` | | Archive all completed tasks |
| `cn archive --done-before=30` | | Archive tasks done 30+ days ago |
| `cn unarchive <ids...>` | | Restore archived tasks |

All commands accept `--toon` for agent-optimized output.

### Task Creation Flags

```bash
cn task create "Title" \
  -p p1 \                    # Priority: p0 (critical), p1, p2 (default), p3
  --type=epic \              # Type: task (default; epic with --level), epic, bug, feature
  --parent=<id> \            # Parent task ID (for hierarchy under epics)
  --blocked-by=<id1>,<id2> \ # Tasks that block this one
  --level=bet \              # Roadmap level: goal, bet
  --confidence=sand \        # Confidence: rock, sand, water
  --force \                  # Record despite a level-rule break
  -d "Description text"      # Description
```

### Bulk Actions (Cascade)

Cascade operations apply to a task and all its children — useful for closing out an entire epic:

```bash
cn claim <epic-id> --cascade             # Claim epic + all children
cn done <epic-id> --cascade              # Mark epic + all children as done
cn done <epic-id> --cascade --reason="Sprint complete"
```

Cascade walks the parent-child tree depth-first, processing children before the parent. Tasks already in the target state are skipped.

### Archiving

Archive tasks to declutter your default listings. Archived tasks are hidden from `cn list` and `cn ready` but preserved in the event stream — nothing is deleted.

```bash
cn archive t-abc1 t-abc2                 # Archive specific tasks
cn archive --all-done                    # Archive all completed tasks
cn archive --done-before 30              # Archive tasks done 30+ days ago
cn unarchive t-abc1                      # Restore an archived task

cn list                                  # Excludes archived (default)
cn list --archived                       # Show only archived tasks
cn list --all                            # Show everything including archived
```

### Dependencies

```bash
cn dep add <task-id> <blocker-id>      # Add a blocker
cn dep remove <task-id> <blocker-id>   # Remove a blocker
```

### Sync

Chronis supports two modes of operation, configured in `.chronis/config.toml`:

| Mode | How it works | `cn sync` |
|------|-------------|-----------|
| **Embedded** (default) | Local event store per machine | Exchanges events with a remote Core over HTTP |
| **Remote** | All commands talk directly to a remote Core | No-op (already shared) |

#### Embedded mode with sync

Each machine has its own embedded Core for zero-latency reads. `cn sync` pushes local events to a remote Core and pulls new remote events — no git involved, works with dirty worktrees.

```bash
cn sync     # Pull from remote Core, push local events
```

**How it works:**

1. **Pull** — fetch new events from remote Core (skip events that originated here)
2. **Push** — send local events to remote Core (skip events that came from remote)
3. Deduplication is idempotent — UUID tracking prevents duplicates even with timestamp overlap, plus `source_id` metadata prevents echo loops

**Multi-machine workflow:**

```bash
# Machine A                    # Machine B
cn task create "Auth" -p p0    cn task create "Docs" -p p2
cn sync                        cn sync          # pulls A's tasks, pushes B's
cn sync                        # pulls B's task
```

#### Remote mode

Point chronis at a shared Core instance. Writes go to the remote Core, reads use a local in-memory projection cache that's bootstrapped on startup by replaying all remote events. No sync step needed.

```toml
# .chronis/config.toml
mode = "remote"

[sync]
remote_url = "https://api.all-source.xyz"
```

#### Configuration

```toml
# .chronis/config.toml
mode = "embedded"                          # "embedded" or "remote"
instance_id = "a1b2c3d4-..."              # Auto-generated, identifies this machine

[sync]
remote_url = "https://api.all-source.xyz"  # Remote Core for sync target or primary backend
api_key = "..."                            # Optional; see "Authenticating to the hosted gateway"
```

#### Authenticating to the hosted gateway

`https://api.all-source.xyz` needs a credential on every request. Chronis sends one of two:

- **A registered client key (preferred).** The tenant's operator registers the public half of a P-256 key ([`docs/runbooks/CLIENT_KEY_ROTATION.md`](../../docs/runbooks/CLIENT_KEY_ROTATION.md)) and gives you the client id and kid. Chronis signs a fresh 60-second ES256 assertion with the private key for every HTTP request and every WebSocket connect, using the `allsource` SDK's `Es256AssertionProvider`. Only the `Authorization` header is sent.
- **An API key** (`api_key`), sent unchanged as `Authorization: Bearer <key>`.

When a signing key is configured, `api_key` is ignored.

```toml
# .chronis/config.toml
[sync]
remote_url = "https://api.all-source.xyz"
client_id = "my-team-chronis"              # assertion iss
tenant_id = "my-tenant"                    # assertion sub
client_kid = "q_OqpJGB..."                 # the kid the operator gave you (RFC 7638 thumbprint)
signing_key_path = "~/.config/chronis/client-key.pem"
# audience = "https://api.all-source.xyz"  # default
```

`config.toml` is tracked in git, so `signing_key_path` must be a path; chronis refuses a PEM pasted into it. Each setting can be overridden per machine with `ALLSOURCE_CLIENT_SIGNING_KEY` (a PEM, or a path to one), `ALLSOURCE_CLIENT_ID`, `ALLSOURCE_TENANT_ID`, `ALLSOURCE_CLIENT_KID` and `ALLSOURCE_ASSERTION_AUDIENCE`, the same variables `allsource-mcp` reads. `cn init --remote <url> --signing-key <path> --client-id <id> --tenant-id <tenant> --client-kid <kid>` writes the section for you.

API keys minted by the old onboarding flow (HS256 keys with no registration record) stop working once the gateway's `ALLSOURCE_LEGACY_KEY_SUNSET` passes, with `401` and reason `legacy_key_sunset`. Dashboard-created keys and registered client keys keep working.

### Visualization

```bash
cn tui                        # Interactive ratatui TUI (j/k nav, Tab view, c/d/a actions)
cn serve [--port=3905]        # Embedded web viewer (Axum + HTMX)
cn serve --open               # Auto-open browser
```

`cn serve` has a Roadmap tab (`/roadmap`) over the same tree as `cn roadmap`. A link
renders as an anchor only when its target passes the `https` URL check at render time;
any other target renders as text.

### Migration from beads_rust

One command migrates your existing beads issues to chronis — preserving IDs, status, priorities, dependencies, and parent-child relationships:

```bash
cn migrate-beads              # Import issues from .beads/ directory
cn migrate-beads --beads-dir=/path/to/.beads
```

Both `.beads/` and `.chronis/` can coexist during transition. Nothing is deleted.

## Roadmap: goals, bets and confidence

A record can carry a **level** and a **confidence**. Both are optional; a record
without them behaves as before.

| Level | Meaning | Parent |
|-------|---------|--------|
| `goal` | An outcome | none, or another goal |
| `bet` | A shaped piece of work for one goal | a goal |

Confidence says how well the work is understood, never how long it takes:

| Confidence | State | Next step |
|------------|-------|-----------|
| `rock` | Understood; the unknowns are named | Can be bet |
| `sand` | Scope will move once work starts | Shape it first |
| `water` | Unmapped | Spike it first |

### Level rules

Checked on `cn task create`, `cn task reparent` and `cn task edit --level/--type`:

1. A goal's parent is none or a goal.
2. A bet's parent is a goal.
3. A goal's children are goals or bets.
4. A record with a level has type `epic`.

A write that breaks a rule is refused with the rule's text. `--force` records it
anyway; `cn roadmap` then lists the record under "unanchored". With `--level` and
no `--type`, `cn task create` makes an epic. `cn task reparent` does not warn
about a nested epic or a non-epic parent when the move satisfies the level
rules (a bet under a goal, an epic under a bet).

```bash
$ cn task create "Cut onboarding time" --level goal --toon
created:epic:t-a9b100:Cut onboarding time
$ cn task create "Self-serve workspace setup" --level bet --confidence sand --parent t-a9b100 --toon
created:epic:t-b1a988:Self-serve workspace setup
$ cn task create "Setup wizard" -t epic --parent t-b1a988 --toon
created:epic:t-389127:Setup wizard
$ cn task create "Wizard step 1" --parent t-389127 --toon
created:task:t-882246:Wizard step 1

$ cn task create "Loose task" --parent t-a9b100 --toon
Error: refusing the new record: it breaks the level rules; pass --force to record it anyway:
  - the new record: rule 3: a goal's children are goals or bets
$ cn task create "Loose task" --parent t-a9b100 --force --toon
created:task:t-bb9b9e:Loose task

$ cn task edit t-389127 --level bet
Error: refusing t-389127: it breaks the level rules; pass --force to record it anyway:
  - t-389127: rule 2: a bet's parent is a goal
```

`cn task edit` sets or clears the fields; each edit is one `task.updated`:

```bash
$ cn task edit t-b1a988 --confidence rock --toon
ok:edited:t-b1a988
$ cn task edit t-882246 --confidence water --toon
ok:edited:t-882246
$ cn task edit t-882246 --clear-confidence --toon
ok:edited:t-882246
```

`--clear-level` removes the level. `--level` conflicts with `--clear-level`, and
`--confidence` with `--clear-confidence`.

`cn list --level` and `cn list --confidence` filter by the fields. Each takes a
comma-separated list (OR within the flag) and ANDs with the other filters:

```
$ cn list --level bet --confidence rock --toon
[id|type|title|pri|status|claimed|blocked_by|parent|archived|stale]
t-b1a988|epic|Self-serve workspace setup|p2|open|||t-a9b100|false|-
```

### `cn roadmap`

`cn roadmap` prints the tree from goals through bets (placed first, then
candidates) and epics to tasks. Each row shows the level or type, title,
status, done/total of its descendants, confidence, placement, claim holder,
stale flag and link count, where they apply.

The roadmap is goal-anchored. A standalone task with no goal ancestor is not on
it; `cn list` shows it. A record goes under "unanchored" when it breaks a level
rule at read time, or when it is a bet or an epic with no goal ancestor. Each
unanchored entry carries its subtree, so the tasks under an orphan epic appear
with it.

```bash
$ cn task create "Standalone chore" --toon
created:task:t-b0ef6f:Standalone chore
$ cn task create "Orphan epic" -t epic --toon
created:epic:t-675c62:Orphan epic
$ cn task create "Orphan epic task" --parent t-675c62 --toon
created:task:t-eb46ec:Orphan epic task
$ CN_AGENT_ID=agent-1 cn claim t-882246 --lease 60
Claimed task t-882246 (agent: agent-1)
# agent-1 claims t-eb46ec (see Leased claims); t-b1a988 has two links (see Links)

$ cn roadmap
t-a9b100 [goal] Cut onboarding time (open, 0/4 done)
  t-b1a988 [bet] Self-serve workspace setup (open, 0/2 done, rock, candidate, 2 links)
    t-389127 [epic] Setup wizard (open, 0/1 done)
      t-882246 [task] Wizard step 1 (in-progress, 0/0 done, held by agent-1)

Unanchored:
  t-bb9b9e [task] Loose task (open, 0/0 done) [rule 3: a goal's children are goals or bets]
  t-675c62 [epic] Orphan epic (open, 0/1 done) [no goal ancestor]
    t-eb46ec [task] Orphan epic task (in-progress, 0/0 done, held by agent-1)
```

`t-b0ef6f` is not on the roadmap. With `--toon` (or `--format toon`) the tree is
one table with a `depth` column, followed by `unanchored:<count>` and a table
with a `reason` column:

```
$ cn roadmap --toon
[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement]
0|t-a9b100|goal|Cut onboarding time||open||-|0|0|4|
1|t-b1a988|bet|Self-serve workspace setup|rock|open||-|2|0|2|candidate
2|t-389127|epic|Setup wizard||open||-|0|0|1|
3|t-882246|task|Wizard step 1||in-progress|agent-1|no|0|0|0|
unanchored:2
[depth|id|kind|title|confidence|status|claimed|stale|links|done|total|placement|reason]
0|t-bb9b9e|task|Loose task||open||-|0|0|0||rule 3: a goal's children are goals or bets
0|t-675c62|epic|Orphan epic||open||-|0|0|1||no goal ancestor
1|t-eb46ec|task|Orphan epic task||in-progress|agent-1|no|0|0|0||
```

`--format json` nests the same tree under `goals` and `unanchored` and adds a
`warnings` array (read and fold warnings, see [Compatibility](#compatibility-with-cn-093)).
`--goal <id>` limits the tree, and the unanchored list, to one goal's subtree:

```
$ cn roadmap --goal t-a9b100 --format json
{
  "goals": [
    {
      "children": [ ... ],
      "claimed_by": null,
      "confidence": null,
      "done": 0,
      "id": "t-a9b100",
      "level": "goal",
      "links": 0,
      "stale": null,
      "status": "open",
      "title": "Cut onboarding time",
      "total": 4,
      "type": "epic"
    }
  ],
  "unanchored": [
    {
      "children": [],
      ...
      "id": "t-bb9b9e",
      "reasons": [
        "rule 3: a goal's children are goals or bets"
      ],
      ...
    }
  ],
  "warnings": []
}

$ cn roadmap --goal t-b1a988
Error: task t-b1a988 is not a goal; `cn roadmap --goal` takes a record with level goal
```

The Roadmap tab in `cn serve` shows the same tree.

## Betting

A bet is a **candidate** until a person places it with `cn bet place`. Placing
commits to the bet; it is the one roadmap write an agent cannot make through its
own tool calls.

```bash
cn bet place <bet-id>                        # asks you to type the bet id
cn bet withdraw <bet-id> --reason "<text>"   # asks you to type the bet id
```

Both commands run these checks in order and write nothing when one fails:

1. **Record**: the record exists, is not done or archived, has level `bet`, and
   its parent is a goal.
2. **State**: for `place`, confidence is `rock` and the bet is not placed; for
   `withdraw`, the bet is placed.
3. **Terminal**: standard input and standard output are terminals.
4. **Agent marker**: none of these environment variables is set:
   `CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_ENTRYPOINT`,
   `CLAUDE_CODE_CHILD_SESSION`, `CN_AGENT_ID`, `CODEX_SANDBOX`,
   `CODEX_SESSION_ID`, `CODEX_THREAD_ID`, `AI_AGENT`. The refusal names the
   marker and how to unset it.
5. **Confirmation**: the command prints the bet's id, title, goal and links,
   then reads one line. It proceeds only when the line is exactly the bet id.

At a terminal the prompt reads:

```
place bet <bet-id>: <bet title>
  goal <goal-id>: <goal title>
  link <target>
Type the bet id to confirm:
```

Each refusal names the failed check. From an agent's shell (not a terminal):

```bash
$ cn bet place t-b1a988
Error: refusing `cn bet place t-b1a988`: check 3 (terminal) failed: standard input is not a terminal; a person runs this in an interactive shell
$ cn bet withdraw t-b1a988 --reason "scope moved"
Error: refusing `cn bet withdraw t-b1a988`: check 2 (state) failed: the bet is not placed
$ cn bet place t-389127
Error: refusing `cn bet place t-389127`: check 1 (record) failed: the record is not a bet (level: none)
```

`task.bet.placed` records `placed_by` as `<user>@<host>` (host from the
operating system, not `HOSTNAME`), the bet's parent, `level: bet` and
`confidence: rock`. `cn show` prints `Placement: placed by <user>@<host> at <time>`
or `Placement: candidate (<reason>)`.

**Placement is decided at read time.** A bet is placed when its latest placement
event is a `task.bet.placed` and its current parent, level and confidence still
equal what that event recorded. Moving the bet to another goal, clearing its
level or changing its confidence unplaces it, and the reason names the field
(`confidence changed after placement`). Changing the field back does not
re-place it; run `cn bet place` again.

**Limits.** The guard stops an agent from placing a bet through its own tool
calls. It does not stop a process that drives a pseudo-terminal with a clean
environment, or keystrokes sent into a person's shell pane by a terminal
multiplexer (`tmux send-keys`, orchestrators that drive panes): that is a real
terminal with no agent markers. It is not authentication.

## Leased claims

Every claim records a **lease** in seconds. A claim whose last renewal plus its
lease is earlier than the reader's clock is **stale**, and another actor can take
it over.

| Setting | Value |
|---------|-------|
| `--lease <secs>` | `0` (unleased, never stale) or `60` to `604800` |
| `[claims] lease_secs` in `.chronis/config.toml` | Used when `--lease` is absent; same bounds |
| Default | `7200` |

```toml
# .chronis/config.toml
[claims]
lease_secs = 1800
```

A value outside the bounds is refused when a claim is written:

```bash
$ cn claim t-eb46ec --lease 30
Error: lease 30s is out of range: use 0 (unleased) or 60 to 604800 seconds (--lease or [claims] lease_secs)
```

`cn show` prints the claim id, lease and expiry:

```
$ cn show t-b0ef6f
Task: t-b0ef6f
Type: task
Title: Standalone chore
Priority: p2
Status: in-progress
Claimed by: agent-1
Claim id: 7af4802420a0d87b6cd1a079d6c574a8
Lease: 7200s
Lease renewed: 2026-12-18T00:50:09.840Z
Lease expires: 2026-12-18T02:50:09.840Z
...
```

In TOON the same fields are `claim_id`, `lease_secs`, `lease_renewed_at` and
`lease_expires_at`.

**Renew.** `cn renew <id>` extends your own leased claim. `--cascade` also renews
every in-progress descendant you hold; the record named must itself be yours.

```bash
$ CN_AGENT_ID=agent-1 cn claim t-eb46ec --lease 60 --toon
ok:claimed:t-eb46ec
$ CN_AGENT_ID=agent-2 cn renew t-eb46ec
Error: task t-eb46ec is held by agent-1, not agent-2; its lease expires at 2026-12-18T00:50:55.421Z
$ CN_AGENT_ID=agent-1 cn claim t-389127 --lease 0 --toon
ok:claimed:t-389127
$ CN_AGENT_ID=agent-1 cn renew t-389127
Error: task t-389127 has no leased claim to renew
$ CN_AGENT_ID=agent-2 cn renew t-675c62
Error: task t-675c62 is open, not claimed: nothing to renew; use `cn claim t-675c62`
```

**Stale.** `cn list` and `cn ready` have a `stale` column: `yes`, `no`, or `-` for
an unclaimed or unleased record. `cn list --stale` keeps only stale claims;
`cn ready --stale` appends them after the ready rows. Plain `cn ready` is unchanged.

```
$ cn list --stale --toon
[id|type|title|pri|status|claimed|blocked_by|parent|archived|stale]
t-eb46ec|task|Orphan epic task|p2|in-progress|agent-1||t-675c62|false|yes
t-882246|task|Wizard step 1|p2|in-progress|agent-1||t-389127|false|yes
```

**Steal.** `cn claim <id> --steal` takes over a stale claim. It refuses a live
claim and a record that is not claimed. It writes a release of the old claim and
a new claim, and prints the writer time it used.

```bash
$ CN_AGENT_ID=agent-2 cn claim t-eb46ec --steal        # while the lease is live
Error: the claim on t-eb46ec by agent-1 is live until 2026-12-18T00:50:55.421Z (caller clock 2026-12-18T00:49:57.659Z); wait until it is stale, or `cn release t-eb46ec --force --reason <text>`
$ CN_AGENT_ID=agent-2 cn claim t-eb46ec --steal --toon # after it expired
ok:stolen:t-eb46ec:agent-1
$ CN_AGENT_ID=agent-2 cn claim t-882246 --steal --lease 3600
Stole task t-882246 from agent-1 (agent: agent-2, at 2026-12-18T01:00:53.391Z)
$ CN_AGENT_ID=agent-2 cn claim t-675c62 --steal
Error: task t-675c62 is open, not claimed: nothing to steal; use `cn claim t-675c62`
```

The stolen claim takes its lease from `--lease`, the config or the default, like
any claim. agent-2 now holds `t-eb46ec` and can renew it together with its epic:

```bash
$ CN_AGENT_ID=agent-2 cn claim t-675c62 --toon
ok:claimed:t-675c62
$ CN_AGENT_ID=agent-2 cn renew t-675c62 --cascade --toon
ok:renewed:t-eb46ec:1797556884
ok:renewed:t-675c62:1797556884
```

Two actors can steal the same expired claim on different machines. After
`cn sync` exactly one steal applies; the other actor's `cn claim --steal` fails
with `StealLost`, or, when the race is seen only after a sync, `cn show` and
`cn list` print `warning: steal of <id> did not apply: the claim is held by <holder>`.

**Release.** `cn release` of your own claim, a stale claim or an unleased claim
works as before. Releasing another actor's live leased claim needs `--force`
and a reason:

```bash
$ CN_AGENT_ID=agent-2 cn release t-eb46ec
Error: the claim on t-eb46ec by agent-1 is live until 2026-12-18T00:50:55.421Z (caller clock 2026-12-18T00:49:58.697Z); wait until it is stale, or `cn release t-eb46ec --force --reason <text>`
$ CN_AGENT_ID=agent-2 cn release t-eb46ec --force
Error: releasing t-eb46ec with --force needs a non-empty --reason <text>
$ CN_AGENT_ID=agent-2 cn release t-b0ef6f --force --reason "agent-1 session died" --toon
ok:released:t-b0ef6f
```

**Ordering.** Every event cn 0.10 writes carries the writer's clock as `at`
(RFC 3339, milliseconds, `Z`) and a random 128-bit `nonce` (lowercase hex). The
fold orders claims, releases, renewals, completions, field updates, links and
placements by `(at, nonce)`, never by arrival, so every replica holding the same
events reaches the same holder, lease and fields. A steal writes its release and
its claim one millisecond apart so the release orders first. An event without
`at` and `nonce` (written by cn 0.9.3) orders by record time and event id, which
is stable on one replica only. Clock skew moves expiry by the skew: a writer
whose clock runs ahead makes its claims expire later.

## Links

`cn link add` attaches a typed pointer from a record to a document. A target is
either:

- an `https` URL with a host, no user name or password, at most 2,048 bytes; or
- a path relative to the repository root: not absolute, no `..` segment, no
  control character, at most 512 bytes, and the file exists when the link is
  added.

The kind is one of `adr`, `doc`, `report`, `pr`, `url`. Without `--kind` it is
inferred:

| Target | Kind |
|--------|------|
| path under `docs/adr/` | `adr` |
| path under `docs/reports/` | `report` |
| any other path | `doc` |
| `https://github.com/<owner>/<repo>/pull/<number>` | `pr` |
| any other `https` URL | `url` |

```bash
$ cn link add t-b1a988 docs/adr/001-onboarding.md
Linked task t-b1a988 to docs/adr/001-onboarding.md (adr)
$ cn link add t-b1a988 https://github.com/acme/app/pull/42
Linked task t-b1a988 to https://github.com/acme/app/pull/42 (pr)
$ cn link add t-b1a988 https://example.com/spec --kind doc --toon
ok:linked:t-b1a988
$ cn link remove t-b1a988 https://example.com/spec --toon
ok:unlinked:t-b1a988

$ cn link add t-b1a988 http://example.com/spec
Error: refusing link "http://example.com/spec": a URL link must use https, not "http"
$ cn link add t-b1a988 docs/missing.md
Error: refusing link "docs/missing.md": no file at this path under the repository root
```

`cn link remove` takes the target as `cn show` prints it, and refuses when there
is no such link. `cn show` lists links under `Links:`:

```
$ cn show t-b1a988
Task: t-b1a988
Type: epic
Level: bet
Confidence: rock
Placement: candidate
Title: Self-serve workspace setup
Priority: p2
Status: open
Parent: t-a9b100

Links:
  [adr] docs/adr/001-onboarding.md
  [pr] https://github.com/acme/app/pull/42
...
```

## Compatibility with cn 0.9.3

cn 0.9.3 (the release on crates.io) keeps listing, readying and showing a store
written by cn 0.10. Every addition is a new payload field or a new `task.*`
/ `workflow.*` event type, and 0.9.3 ignores both. 0.9.3 shows goals and bets
as epics and does not see leases, links or placements. In a cross-machine race
between two steals, or a steal racing a late renewal, a 0.9.3 reader can name a
different holder than cn 0.10; outside a race both agree. Claims written by
0.9.3 carry no lease and never go stale.

`scripts/compat-0.9.3.sh [path/to/new/cn]` installs 0.9.3 into a cache dir,
writes a store with cn 0.10 (levels, links, a leased claim, a renewal, an
edit), adds writes from 0.9.3 on top, and checks that both versions agree on
status, holder and parent for every record.

Reads are tolerant. An enum value cn 0.10 does not know reads as a fallback
and prints one warning per distinct value to stderr:

```
warning: unknown level "<raw>" read as absent; a newer cn wrote it
```

An unknown `task_type` reads as `epic` (the raw value is kept as `task_type_raw`
and shown by `cn show` and JSON output); an unknown `level` or `confidence`
reads as absent; an unknown link kind reads as `other`. A payload field the
fold reads that is missing or ill-typed is dropped from the row with a warning
(`<id>: <event> field <name> missing or ill-typed; the fold dropped it`); the
event stays in the stream. Any other malformed row still fails the command and
names the row.

## Chronis vs beads_rust

| Feature | beads_rust (`bd`) | Chronis (`cn`) |
|---------|-------------------|----------------|
| Storage model | SQLite + JSONL snapshot | Event-sourced (WAL + Parquet) |
| History | Current state only | Full temporal event stream |
| Agent output | JSON / human text | **TOON** (~50% fewer tokens) |
| Cascade operations | Manual scripting | `--cascade` flag |
| Archiving | Not available | `cn archive --all-done` |
| Approval workflows | Not available | `cn approve` with event trail |
| Sync | `git commit && push` (fails with dirty worktree) | HTTP sync via remote Core (works anytime) |
| Undo | Manual re-open | Replay from event stream |
| TUI | Separate binary (beads_viewer) | Built-in (`cn tui`) |
| Web UI | Separate project | Built-in (`cn serve`) |
| Queryable timeline | No | `cn show <id>` with full event history |
| Data durability | SQLite | CRC32 WAL + Snappy Parquet |

Both tools share the same core workflow: `ready -> claim -> done`. If you're coming from beads_rust, the transition is straightforward — and `cn migrate-beads` handles the data.

## Workflow

```
cn ready  -->  cn claim <id>  -->  (do work)  -->  cn done <id>  -->  cn archive --all-done  -->  cn sync
```

For agent orchestration, set `CN_AGENT_ID` to identify which agent claims tasks:

```bash
export CN_AGENT_ID=agent-1
cn claim <id>     # Records "agent-1" as the claimer
```

## Best Practices

### Git Ignore for `.chronis/`

Sync is now HTTP-based (no git involvement), so the gitignore is simple — ignore everything except config:

```gitignore
# Chronis (all data is local or synced via HTTP — only config needs tracking)
.chronis/wal/
.chronis/storage/
.chronis/sync/
```

| Path | Contents | Git? | Why |
|------|----------|------|-----|
| `.chronis/wal/` | WAL segments (binary, CRC32) | **Ignore** | Machine-local binary data |
| `.chronis/storage/` | Parquet files (binary, Snappy) | **Ignore** | Machine-local, rebuilt from WAL |
| `.chronis/sync/` | Sync state (timestamps, dedup) | **Ignore** | Machine-local sync cursor |
| `.chronis/config.toml` | Workspace config | **Track** | Shared settings (mode, remote URL) |

### When to Use TOON

**Use `--toon` when the consumer is an LLM or a script. Don't use it when a human is reading.**

| Use `--toon` | Don't use `--toon` |
|---|---|
| AI agents consuming output (MCP, orchestration) | Interactive terminal use by humans |
| CI/CD pipelines parsing task state | Debugging with `cn show` |
| Piping to `cut`, `awk`, or scripts | Demos and screenshots |
| Large task lists (50+) where savings compound | Onboarding new team members |
| Repeated polling (`cn ready` in a loop) | TUI (`cn tui`) or web viewer (`cn serve`) |

For agent environments, set the flag once:

```bash
alias cn='cn --toon'
```

See [docs/BEST_PRACTICES.md](docs/BEST_PRACTICES.md) for the full guide.

## Architecture

Chronis wraps [AllSource](https://all-source.xyz)'s embedded library. Every mutation (create, claim, done, approve, dependency change) emits an event into the WAL. A `TaskProjection` folds these events into queryable task state stored in a DashMap (~12us reads).

```
cn CLI (clap)
    |
    v
TaskRepository trait
    |
    v
CoreBackend (Embedded | Remote)
    |                        |
    v                        v
EmbeddedCore           HttpCoreClient
    |                   (remote Core API)
    +--> WAL (CRC32, fsync) --> Parquet (Snappy)
    +--> DashMap (in-memory reads)
    +--> TaskProjection (event folding)
```

In **embedded mode**, data lives in `.chronis/` at the project root. In **remote mode**, all data lives on the remote Core instance.

```
.chronis/
  wal/            # Write-ahead log segments (embedded mode only)
  storage/        # Columnar event storage (embedded mode only)
  sync/           # Sync state — timestamps and dedup cursors
  config.toml     # Workspace config (mode, instance_id, remote_url)
  .gitignore      # Excludes local data directories
```

## Event Types

All state is derived from these events:

| Event | Emitted by |
|-------|-----------|
| `task.created` | `cn task create` (may carry `level`, `confidence`) |
| `task.updated` | `cn task edit`, `cn task reparent` (a present-and-null `parent`, `level` or `confidence` clears it) |
| `task.dependency.added` | `cn dep add` or `--blocked-by` flag |
| `task.dependency.removed` | `cn dep remove` |
| `task.link.added` | `cn link add`: `{target, kind, agent_id, at, nonce}` |
| `task.link.removed` | `cn link remove`: `{target, agent_id, at, nonce}` |
| `task.bet.placed` | `cn bet place`: `{placed_by, agent_id, confirmation: "tty", parent, level: "bet", confidence: "rock", at, nonce}` |
| `task.bet.withdrawn` | `cn bet withdraw`: `{withdrawn_by, reason, agent_id, confirmation: "tty", at, nonce}` |
| `workflow.claimed` | `cn claim`, and the second half of `cn claim --steal` |
| `workflow.released` | `cn release`, and the first half of `cn claim --steal` |
| `workflow.lease.renewed` | `cn renew`: `{agent_id, claim_id, at, nonce}` |
| `workflow.step.completed` | `cn done` |
| `workflow.approval.granted` | `cn approve` |
| `task.archived` | `cn archive` |
| `task.unarchived` | `cn unarchive` |

Payload fields cn 0.10 adds to existing events. cn 0.9.3 ignores them.

| Field | On | Meaning |
|-------|----|---------|
| `at` | every event | Writer's clock, RFC 3339, milliseconds, `Z` |
| `nonce` | every event | Random 128-bit value, lowercase hex; with `at`, the order key |
| `lease_secs` | `workflow.claimed` | The lease; absent for an unleased claim |
| `pair` | `workflow.claimed` | For a steal: the `nonce` of its paired release; the claim applies only if that release did |
| `claim_id` | `workflow.released`, `workflow.lease.renewed` | The `nonce` of the claim being released or renewed; a mismatch does nothing |
| `steal` | `workflow.released` | `true` for a steal; applies only if the claim is stale at the release's `at` |
| `released_from`, `reason` | `workflow.released` | The holder released; the `--reason` text, or `lease expired at <expiry>` for a steal |

A claim's id is the `nonce` of its `workflow.claimed`. A claim or release
written by cn 0.9.3 has no `claim_id` and follows the 0.9.3 rules: the claim
applies when the record is open, the release when it is in progress.

## Quality Gates

```bash
cargo fmt --check                            # Formatting
cargo clippy --locked --all-targets -- -D warnings   # Lints (zero warnings)
cargo test --locked                          # 351 tests: 187 unit + 164 in 18 suites
scripts/compat-0.9.3.sh target/debug/cn      # Mixed-version store against cn 0.9.3
```

### Test suites

Counts from `cargo test --locked` on cn 0.10.0.

| Suite | Tests | What it covers |
|-------|-------|----------------|
| unit (`src/`) | 187 | Domain rules (levels, bets, lifecycle fold, links, order keys, tolerant reads), filters, projections, agent id, sync git, web tree |
| `task_lifecycle` | 21 | Create, claim, release, done, approve, dependencies, epics, reparent, ID collisions, timeline |
| `sync_state` | 15 | CoreBackend (embedded + remote), projections, entity filtering, dedup (UUID + metadata), sync state roundtrip, workspace init |
| `bet` | 15 | `cn bet place` / `withdraw`, the guard checks, read-time placement |
| `leases` | 14 | Lease bounds, config and flag, cascade leases, writer clock, web API claims |
| `lease_commands` | 12 | `cn renew`, `cn release --force`, `cn claim --steal`, stale views, `cn list --level/--confidence` (built binary) |
| `roadmap` | 12 | `cn roadmap` tree, unanchored list, TOON/JSON/human renderers, built binary |
| `levels` | 11 | Levels, confidence and the level rules on create, edit and reparent |
| `config` | 9 | Config parsing, defaults, TOML roundtrip, mode handling, file loading |
| `remote_auth` | 8 | `[sync]` client key settings and the bearer assertion |
| `roadmap_web` | 8 | The `cn serve` roadmap tab and escaping in every web partial |
| `links` | 7 | `cn link add` / `remove` and links in `cn show` |
| `convergence` | 6 | Steal, renewal, release and done races converge on every replica |
| `toon_escaping` | 6 | TOON escape contract and round trip through the CLI |
| `claim_plan` | 4 | `cn claim` on a held or done task names the reason |
| `fold_warnings` | 4 | Fold-dropped payload fields reported on stderr, JSON and web |
| `live_reload` | 4 | Live-reload subscription path |
| `terminal_sanitizer` | 4 | Control characters sanitized before the terminal |
| `tolerant_reads` | 4 | Unknown enum values read with a fallback and one warning |

## Acknowledgments

Chronis exists because [beads_rust](https://github.com/Dicklesworthstone/beads_rust) proved that agents can self-manage tasks through a simple CLI. The `ready -> claim -> done` workflow that beads_rust pioneered is the foundation chronis builds on. We're grateful to [@Dicklesworthstone](https://github.com/Dicklesworthstone) and the beads community for blazing that trail.
