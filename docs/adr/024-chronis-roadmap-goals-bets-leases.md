# ADR-024: Chronis Roadmap: Goals, Bets, Confidence, Links and Leased Claims

**Status:** Proposed
**Date:** 2026-12-17
**Builds on:** [ADR-001](001-embedded-core-library.md) (embedded Core) · [ADR-007](007-domain-value-objects.md) (event type format) · [ADR-017](017-chronis-prime-integration.md) (Chronis and Prime) · [Research: agentic roadmaps on Chronis](../research/2026-12-17-agentic-roadmap-landscape.md)

## Decision

Chronis carries a roadmap in the same event stream as its tasks. A record may be a **goal** (an
outcome) or a **bet** (a shaped piece of work committed to a goal), set by a new `level` field on
records that stay `task_type: epic` on the wire. Any record may carry a **confidence**
(`rock`, `sand`, `water`) and **links** to the documents behind it. A bet counts only once a
human **places** it with `cn bet place`, which refuses unless it runs at an interactive terminal,
outside an agent environment, on a `rock`, and the person types the bet's id back. A claim carries
a **lease**; its holder renews it with `cn renew`; past expiry the claim reads **stale** and
another actor may take it with `cn claim --steal`.

Every event this release writes carries the **writer's clock and a writer-generated nonce in its
payload**, because every replica re-stamps events and mints new event ids when it ingests them.
The fold orders the events it reasons about by that `(time, nonce)` key, never by arrival, and a
claim is named by its own id, never by its holder's label. So all replicas running this release
fold the same set of events to the same claim, placement and link state whatever order the events
arrived in. Readers tolerate enum values they do not know, so the stream
can later gain `goal` and `bet` as real task types without breaking this release. Every new fact
is a new field or a `task.*` / `workflow.*` event that cn 0.9.3 ignores, so 0.9.3 keeps listing,
readying and showing the stream; where 0.9.3's arrival-order fold can disagree with this release
(a cross-machine steal race), the design says so. `cn roadmap` and a roadmap tab in `cn serve`
read the tree from goals down.

## Context

Chronis (`apps/chronis`, crate `chronis`, binary `cn`, 0.9.3 on crates.io) folds an AllSource
event stream into task state.

- **Task model.** `Task` (`src/domain/task.rs:107-126`) has id, title, priority, status,
  `task_type` (`task | epic | bug | feature`), parent, `claimed_by`, `blocked_by`, approval flags,
  description and `archived`. There is no level above an epic, no confidence and no link field;
  links today are free text in descriptions.
- **Projection.** `TaskProjection` (`src/infrastructure/projection.rs:35-190`) folds
  `task.created`, `task.updated` (last write wins per present field, in arrival order),
  dependency events, `workflow.claimed` (applies only while `open`), `workflow.released`
  (applies only while `in-progress`, to any holder), `workflow.step.completed`, approval and
  archive events. Any other event type falls through `_ => {}` (`projection.rs:186`). It stores
  `task_type` as the raw string (`projection.rs:60-64`) and stamps `created_at` and `done_at`
  from `event.timestamp()` (`projection.rs:81, 161`).
- **Record time is not writer time.** `IngestEvent` has no timestamp; Core assigns record time at
  ingest. `cn sync` pull re-ingests every remote event (`src/application/sync_http.rs:102-111`);
  remote mode replays the whole remote stream into a fresh in-memory Core on every `cn` start
  (`src/infrastructure/workspace.rs:104-135`) and again for each WebSocket frame
  (`src/infrastructure/remote_stream.rs:204-213`). Each replica therefore stamps each event with
  its own arrival time, and folds events in its own arrival order (local writes first, pulled
  events in pull order, `sync_http.rs:82-115`).
- **Strict reads.** `CoreTaskRepository::value_to_task` deserializes each projected row with
  serde (`src/infrastructure/core_task_repo.rs:30-33`), and every list, ready and children query
  collects a `Result` over all rows (`core_task_repo.rs:49, 61, 87, 114, 122`). One row with a
  `task_type` the build does not know fails the whole command. `Task` has no
  `deny_unknown_fields`, so unknown extra fields are ignored.
- **Claims.** `TaskRepository::claim_task(id, agent_id)` (`src/domain/repository.rs:63-67`) is
  called by `cn claim`, its `--cascade` loop (`src/presentation/dispatch.rs:393-401`), the TUI
  (`src/presentation/tui/app.rs:207-208`), the web API `POST /api/tasks/{id}/claim`
  (`src/presentation/web/handlers/api.rs:37-44`) and `migrate-beads`. It refuses a task that is
  not `open` and names the holder (`src/application/claim_task.rs:37-72`). A claim never ends on
  its own. `cn release` has no holder check and records `released_from`
  (`core_task_repo.rs:208-238`).
- **Actor identity.** `agent_id()` (`src/infrastructure/mod.rs:31`) derives a display label from
  the environment: `CN_AGENT_ID` wins, then a Claude Code session, then `<user>@<host>` with the
  host from `HOSTNAME`. It is a label, not an identity: any process can set it.
- **Hierarchy.** `check_reparent` (`src/domain/hierarchy.rs`) warns `NestedEpic` when an epic
  with children moves under an epic and `ParentNotEpic` for a non-epic parent; `--force` records
  it anyway. `cn task create` runs no hierarchy check and has no `--force`
  (`src/presentation/cli.rs:228-252`), and its `--type` defaults to `task` (`cli.rs:241-243`).
  `TaskTree::build` makes every epic a top-level group (`src/presentation/shared.rs:82-107`).
- **Transport.** In embedded mode writes go to the local store and leave through `cn sync` (HTTP
  to the hosted Core) or `cn sync --git` (a commit of `.chronis/` pushed to the git remote,
  `src/application/sync_git.rs:64-79`). In remote mode every write goes to the hosted Core at
  command time (`src/infrastructure/backend.rs:90-100`), and the client subscribes to `task.*`
  and `workflow.*` only (`remote_stream.rs:81-84`). The hosted Core stores events and does not
  fold `chronis_tasks` (`backend.rs:136-140`). Event types are lowercase letters, digits, dots
  and underscores (ADR-007).
- **Web viewer.** `cn serve` renders HTML by string building. `html_escape`
  (`src/presentation/web/handlers/html.rs:3-8`) escapes `& < > "`, not `'`; several helpers put
  task ids into text and `hx-get`/`hx-post` attributes unescaped (`html.rs:59, 62, 79, 98, 104`).
  `cn serve` also writes: claim, done and approve over `POST /api/tasks/{id}/…`
  (`src/presentation/web/mod.rs:30-32`).
- **Terminal output.** TOON escaping covers `\ | \n \r` only (`src/presentation/toon.rs:15-20`);
  control characters in stream strings reach the terminal as written.

## Design

### Terms

| Term | Meaning |
|---|---|
| goal | A record with `level: goal`: an outcome. Parent: none or another goal. |
| bet | A record with `level: bet`: a shaped piece of work for one goal. Parent: a goal. |
| placed | A bet a human committed to through `cn bet place`; until then it is a candidate. |
| confidence | `rock` (understood, can be bet), `sand` (shape first), `water` (spike first). Never a duration. |
| link | A typed pointer from a record to a document: repo-relative path or `https` URL. |
| writer time | The UTC clock of the process that wrote an event, carried in its payload as `at`: RFC 3339, millisecond precision, `Z`. |
| nonce | A random 128-bit value the writer puts in the payload as `nonce`, lowercase hex. Survives re-ingest, unlike the event id. |
| order key | `(at, nonce)`, compared lexicographically. For an event without them (written by 0.9.3): `(record time, event id)`, which is stable on one replica only. |
| claim id | The `nonce` of the `workflow.claimed` event that started a claim. |
| lease | How long a claim lives without renewal, in seconds, recorded on the claim. |
| stale | A leased claim whose latest renewal writer time plus its lease is earlier than a given clock. |
| roadmap | The tree from goals through bets and epics to tasks. |

### 1. Writer time and convergence

Every event this release writes (`task.*` and `workflow.*`, old types and new) carries `at` and
`nonce` in its payload. The projection never reasons about record time or event id for an event
that has them. An event without them (written by 0.9.3) gets the fallback order key and the row is
marked `at_inferred`, so a reader can tell.

The fold reaches the same state from the same set of events in any arrival order, by these rules:

- **Fields.** Each field of `task.updated` (title, priority, description, type, parent, level,
  confidence) takes the value from the update with the greatest order key that carries it. A
  late-arriving older update never overwrites a newer one.
- **Claim lifecycle.** Per record, the fold keeps every `workflow.claimed`, `workflow.released`,
  `workflow.lease.renewed` and `workflow.step.completed`, and derives status, holder, claim id,
  lease and renewal by replaying them in order-key order under the rules in §5. Arrival order
  never decides who holds a claim.
- **Placement.** Derived at read time (§4), from the placement event with the greatest order key
  and the record's current fields.
- **Links.** Per target, the `task.link.added` / `task.link.removed` event with the greatest order
  key decides presence and kind.

Convergence holds among events written by 0.10. A record whose lifecycle or fields were also
written by 0.9.3 orders those writes by the fallback key, which is stable on one replica but can
differ between replicas, so for that record the version-mixed behaviour is today's
arrival-dependent behaviour, no worse.

Clock skew between writers moves expiry by the skew: a writer whose clock runs ahead makes its
claims expire later. `cn renew` and `cn claim --steal` print the writer time they used.

### 2. Fields and events

New fields on the projected row and on `Task`; all optional, a row without them reads as today.

| Field | Type | Written by |
|---|---|---|
| `level` | `goal \| bet` | `task.created`, `task.updated` |
| `confidence` | `rock \| sand \| water` | `task.created`, `task.updated` |
| `links` | list of `{target, kind}` | `task.link.added`, `task.link.removed` |
| `bet_placed_by`, `bet_placed_at` | string, writer time | derived at read time (§4) from `task.bet.placed` |
| `bet_unplaced_reason` | string | derived at read time (§4): the withdrawal reason or the field that no longer matches |
| `claim_id` | nonce | `workflow.claimed` (§5) |
| `lease_secs` | integer, §6 bounds | `workflow.claimed` payload |
| `lease_renewed_at` | writer time | `workflow.claimed`, `workflow.lease.renewed` (§5) |
| `task_type_raw` | string | set when `task_type` is unknown to this build (§3) |

New event types. All sit under `task.*` or `workflow.*`, so the remote-mode subscription
(`remote_stream.rs:81-84`) delivers them to a running `cn serve` or TUI; 0.9.3's projection
ignores all of them.

| Event | Payload | Projection |
|---|---|---|
| `task.link.added` | `{target, kind, agent_id, at, nonce}` | §1 links rule |
| `task.link.removed` | `{target, agent_id, at, nonce}` | §1 links rule |
| `task.bet.placed` | `{placed_by, agent_id, confirmation: "tty", parent, level: "bet", confidence: "rock", at, nonce}` | kept for §4 |
| `task.bet.withdrawn` | `{withdrawn_by, reason, agent_id, confirmation: "tty", at, nonce}` | kept for §4 |
| `workflow.lease.renewed` | `{agent_id, claim_id, at, nonce}` | §5 |

Payload additions on existing types: `workflow.claimed` gains `lease_secs` and, for a steal,
`pair` (the nonce of its steal-release); `workflow.released` gains `claim_id` and, for a steal,
`steal: true`; every type gains `at` and `nonce`. 0.9.3 ignores the added fields.

**Payload shape is checked in the fold.** A payload with a missing or ill-typed field the fold
reads (any new field above, `level` or `confidence` on `task.created` / `task.updated` that is not
a string, a `lease_secs` that is not an integer) has that field dropped from the row; the event
stays in the stream and the drop is counted in the fold's warnings (§3). One foreign event can
never make a row fail to deserialize.

### 3. Tolerant reads

`task_type`, `level`, `confidence` and `links[].kind` deserialize through a tolerant reader:

- An unknown `task_type` reads as `epic`; `task_type_raw` holds the raw value and appears in JSON
  output, the web API and `cn show`. An unknown `level`, `confidence` or link `kind` reads as
  absent (`kind` as `other`) with the raw value kept beside it.
- The reader returns warnings with the rows; it never prints. The CLI prints each distinct warning
  once per command to stderr; `cn serve` and the TUI show a banner.
- Any other deserialize failure still fails the command, naming the row. Tolerance covers enum
  values added by a newer writer and shapes the fold already dropped (§2); it never hides a
  malformed row the fold accepted.

Writes never round-trip a raw value: `cn task edit` sends only the fields given on its command
line (`core_task_repo.rs:264-296`).

### 4. Hierarchy

The level rules, checked on create, reparent, and `cn task edit --level/--type`:

1. A goal's parent is none or a goal.
2. A bet's parent is a goal.
3. A goal's children are goals or bets.
4. A record with a level has `task_type: epic`; `--type` other than `epic` on it is refused.

A write that breaks a rule is refused with the rule's text; `--force` records it anyway. `cn task
create` gains `--force`. A parent that satisfies the level rules (bet under goal, epic under bet)
suppresses `NestedEpic` and `ParentNotEpic`. `cn roadmap` re-checks the rules at read time and
lists every record that breaks them under `unanchored`, whether it was forced, written by 0.9.3,
or edited into a level-on-non-epic state by 0.9.3 (`cn task edit -t task`).

**Placement is a read-time function.** A bet is placed iff the placement event with the greatest
order key is a `task.bet.placed`, and the record's current parent, level and confidence equal the
`parent`, `level: bet` and `confidence: rock` that event recorded. Otherwise it is a candidate,
and `bet_unplaced_reason` names the withdrawal reason or the field that no longer matches. The
fold never stores "placed", so placement converges whenever the fields and the placement events
do (§1), and a bet that is not a rock under its recorded goal is never shown as placed.
Re-placing after a mismatch needs `cn bet place` again.

The existing tree tab, TUI grouping and `TaskTree` stay flat (every epic a group); the roadmap
(§9) is the levelled view.

### 5. Leases, renewals and steals

**Every claim path records a lease.** `claim_task` takes `lease_secs: Option<u64>`. `cn claim`
(and each child of `--cascade`), the TUI and the web API record the lease from `--lease`, else
`[claims] lease_secs` in `.chronis/config.toml`, else 7200, clamped to §6 bounds; `--lease 0`
records an unleased claim. `migrate-beads` records unleased claims. Claims written by 0.9.3 carry
no lease and never go stale.

**The lifecycle fold.** Per record, replay the record's lifecycle events in order-key order
(§1), starting from `open` with no claim:

| Event | Applies when | Effect |
|---|---|---|
| `workflow.claimed` without `pair` | status `open` | `in-progress`; holder, `claim_id` (its nonce; none when written by 0.9.3), `lease_secs`, `lease_renewed_at` = its `at` |
| `workflow.claimed` with `pair` (a steal) | status `open` and the release whose nonce is `pair` applied | as above |
| `workflow.released` with `claim_id` | status `in-progress`, `claim_id` equals the current claim id, and for `steal: true` the claim is stale at the release's own `at` | `open`; claim cleared |
| `workflow.released` without `claim_id` (0.9.3) | status `in-progress` | `open`; claim cleared (today's rule) |
| `workflow.lease.renewed` | `claim_id` equals the current claim id | `lease_renewed_at` = max(current, its `at`) |
| `workflow.step.completed` | always | `done`; claim cleared |

Every rule reads only the state built from events earlier in the order, so every replica holding
the same events reaches the same status, holder and lease. A claim written by 0.9.3 has no claim
id: a 0.10 `cn release` of it writes no `claim_id` and falls under the 0.9.3 release rule, and it
is unleased, so it is never renewed or stolen.

**Renew.** `cn renew <id> [--cascade]` refuses unless the record is `in-progress` and the caller's
`agent_id()` equals `claimed_by`; the refusal names the holder and the expiry. It writes the
current `claim_id`. `--cascade` renews every in-progress descendant the caller holds.

**Release.** `cn release` writes the current `claim_id`. On a live (not stale) leased claim held
by another actor it refuses unless `--force`, and `--force` records `reason` (required).
Releasing one's own claim, a stale claim, or an unleased claim works as today.

**Steal.** `cn claim <id> --steal` refuses on a record that is not `in-progress` (use `cn claim`)
and on a claim that is not stale at the caller's clock. Otherwise it writes, the claim's `at` one
millisecond after the release's so the pair always orders release first:

1. `workflow.released {agent_id, released_from: <holder>, claim_id: <current claim id>, steal: true, reason: "lease expired at <expiry>", at, nonce: n1}`
2. `workflow.claimed {agent_id, lease_secs, pair: n1, at, nonce: n2}`

Among steals of one expired claim, the first in order key releases it and its paired claim
applies; every later steal-release names a claim id that is no longer current and does nothing,
and its paired claim does not apply because its release did not. A renewal written before the
steal's `at` that arrives late makes the claim not stale at that `at`, so the steal does not
apply on any replica. A steal of an old claim never touches a later claim by the same label,
because it names the claim id. After writing, the command reads the record back and fails with
`StealLost` when the local fold names another holder; after a later `cn sync`, `cn show` and
`cn list` print a `StealLost` warning to an actor whose steal did not apply.

cn 0.9.3 folds the same events in arrival order with its own rules: in a cross-machine race
between two steals, or a steal racing a late renewal, a 0.9.3 reader can name a different holder
than 0.10 readers. Outside a race, both versions agree.

### 6. Bounds

- `lease_secs`: 0 (unleased), or 60 to 604800. The CLI and config values outside this range are
  refused at write; the fold clamps a stream value into range and ignores a non-integer.
- Expiry arithmetic is checked; an overflow reads as not stale.
- Link targets: §8.

### 7. Commands

| Command | Behaviour |
|---|---|
| `cn task create … --level <l> --confidence <c> [--force]` | `--type` becomes optional: absent with `--level` means `epic`, absent otherwise means `task`; a level with an explicit non-epic type is refused |
| `cn task edit <id> --level <l> --confidence <c> --clear-level --clear-confidence` | one `task.updated`; clearing sends present-and-null, as `parent` does (`projection.rs:107-111`) |
| `cn link add <id> <target> [--kind adr\|doc\|report\|pr\|url]` | §8, then `task.link.added`; kind inferred when omitted (`docs/adr/` → adr, `docs/reports/` → report, a GitHub pull URL → pr, other `https` → url, other path → doc) |
| `cn link remove <id> <target>` | `task.link.removed`; refuses when no such link |
| `cn bet place <id>` | §10 guard, then `task.bet.placed` |
| `cn bet withdraw <id> --reason <text>` | §10 guard, then `task.bet.withdrawn` |
| `cn claim <id> [--lease <secs>] [--steal]` | §5 |
| `cn renew <id> [--cascade]` | §5 |
| `cn release <id> [--force --reason <text>]` | §5 |
| `cn list --level <l> --confidence <c> --stale` | filters; TOON and table output gain a `stale` column (`yes`, `no`, `-` for unleased or unclaimed) |
| `cn ready --stale` | appends stale claims after the ready rows; plain `cn ready` is unchanged |
| `cn roadmap [--goal <id>] [--toon\|--format json]` | §9 |

Action lines (`ok:renewed:…`, `ok:stolen:…`) pass every non-final field through
`escape_action_field` (`toon.rs:22-23`) and print times as epoch seconds.

TOON gains these new fields as new columns only on `cn roadmap` and in `cn show`; the columns of
`cn list` and `cn ready` change only by the added `stale` column.

### 8. Links

A link target is valid when it is either:

- an `https` URL, parsed with the `url` crate: scheme `https`, a host, no userinfo, at most 2,048
  bytes; or
- a repo-relative path: not absolute, no `..` segment, no control character, at most 512 bytes,
  and the file exists in the working tree at the time of `cn link add`.

The same URL check runs again at render time (§9), so a target that reached the stream from
another writer is judged where it is shown. Kinds are a closed set
(`adr`, `doc`, `report`, `pr`, `url`) on write; on read an unknown kind is `other` (§3).

### 9. Roadmap view

`cn roadmap` folds the rows into:

```
goal → bets (placed first, then candidates) → epics → tasks
unanchored: records that break §4 at read time
```

Each row shows id, level or type, title, confidence, status, claim holder, stale, link count, and
done/total of its descendants. TOON output is one table with a `depth` column; JSON output nests
and carries `task_type_raw` and the fold warnings. `--goal <id>` limits the tree to one goal.

`cn serve` gains a roadmap tab over the same fold:

- every interpolated value, task ids included, passes through `html_escape`, which gains `'`;
- ids inside URL attributes (`hx-get`, `hx-post`, `href`) are percent-encoded and then escaped;
- every attribute is double-quoted;
- a link renders as an anchor only when its target passes the §8 URL check at render time; any
  other target renders as text.

### 10. The bet guard

`cn bet place` and `cn bet withdraw` run these checks in order and emit nothing when one fails:

1. The record exists, is not done or archived, has `level: bet`, and its parent is a goal.
2. For `place`: `confidence` is `rock` and the bet is not placed. For `withdraw`: it is placed.
3. Standard input and standard output are terminals.
4. No agent marker is set: `CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, `CN_AGENT_ID`,
   `CODEX_SANDBOX`. The refusal names the marker found and says to run the command from a shell
   where it is unset. *Assumption:* these are the markers the agent runtimes used with Chronis
   set today; the list is a domain constant that grows as runtimes are added.
5. The command prints the bet's id, title, goal and links, each passed through the terminal
   sanitizer (§11), and reads one line from the terminal. It proceeds only when the line equals
   the bet's id exactly.

The checks live behind a domain port, `HumanPresence` (is-terminal for stdin and stdout, read an
environment variable, read one line), with its adapter in presentation and a fake in tests.

The event records `placed_by` as `<user>@<host>` with the host from the operating system's host
name, not `HOSTNAME`, and `confirmation: "tty"`.

**Limits.** This stops an agent from placing a bet through its own tool calls. It does not stop:
a process that controls a pseudo-terminal and clears its environment; or keystrokes sent into a
human's existing shell pane by a terminal multiplexer (`tmux send-keys`, orchestrators that drive
panes), which is a real terminal with no agent markers. Both need a signed bet, out of scope here
(Alternatives).

### 11. Terminal output

Every string derived from the stream that `cn` writes to a terminal, on stdout or stderr, passes
through a sanitizer that replaces C0 and C1 control characters, ESC and DEL with `?`. That covers
human output of every command, fold and read warnings (§3, including raw enum values), error
texts (§12, including holders and reasons) and action lines. The sanitizer sits at the
presentation boundary where text is written, not at each call site. TOON output is unchanged
beyond its existing escaping, because it is read by programs.

`cn bet place` and `cn bet withdraw` print nothing derived from the stream other than the
sanitized prompt until the guard has finished; warnings are held and printed after it.

### 12. Errors

| Error | Raised by | Text names |
|---|---|---|
| `BetGuard(reason)` | `cn bet` | the failed check; for check 4, the marker and how to unset it |
| `NotLeaseHolder` | `cn renew` | holder, caller, expiry |
| `NotStale` | `cn claim --steal`, `cn release` | holder, expiry, the caller's clock |
| `NotClaimed` | `cn claim --steal` | the record's status |
| `StealLost` | `cn claim --steal`; warning on later reads | the holder found |
| `LeaseOutOfRange` | claim paths, config load | the bounds |
| `InvalidLink` | `cn link add` | the rule the target broke |
| `LevelRule` | create, reparent, edit | the rule in §4 and `--force` |

### 13. Release

This is chronis 0.10.0. A later release adds `goal` and `bet` to `TaskType` once 0.10 is the
oldest reader in use; 0.10 reads those records as epics with `task_type_raw` (§3). That release
has its own ADR.

## Semantic ISA

### Side-effect inventory

| # | Effect | Where | Reversible |
|---|---|---|---|
| 1 | `task.created` / `task.updated` with `level`, `confidence` | embedded: local event store; remote: hosted Core at command time | by a later `task.updated`; events stay |
| 2 | `task.link.added` / `task.link.removed` | as 1 | by the opposite event |
| 3 | `task.bet.placed` / `task.bet.withdrawn` | as 1 | by the opposite event |
| 4 | `workflow.claimed` with `lease_secs` from CLI, TUI, web API, cascade | as 1 | by release or done |
| 5 | `workflow.lease.renewed` | as 1 | n/a (superseded by later renewals) |
| 6 | Steal pair `workflow.released` + `workflow.claimed` | as 1 | by release |
| 7 | `workflow.released` with `--force` on a live claim | as 1 | by claim |
| 8 | Push of all the above to the hosted Core through `cn sync` (embedded mode) | network, api.all-source.xyz | no: events are append-only |
| 9 | Commit of `.chronis/` with all the above, pushed by `cn sync --git` | git history on the remote | no: history |
| 10 | Read a file's existence for a path link | local filesystem | n/a |
| 11 | Read one line from the terminal; read environment; read host name | process | n/a |
| 12 | Print stream strings to a terminal | TTY | n/a |
| 13 | Render roadmap HTML in `cn serve` | local HTTP response | n/a |
| 14 | `cn serve` `POST /api/tasks/{id}/claim` now records a lease | as 4 | by release |
| 15 | Read `[claims] lease_secs` from `.chronis/config.toml` | local file, git-tracked | n/a |

### Instructions

| Core | Instruction | Governance property |
|---|---|---|
| Write | `place_bet(id)`, `withdraw_bet(id, reason)` | §10 guard |
| Write | `claim(id, lease_secs)` on every path | lease within §6 bounds |
| Write | `renew(id)` | caller is the holder |
| Write | `steal(id)` | claim stale at the caller's clock; deterministic fold (§5) |
| Write | `release(id, force, reason)` | live leased claim of another actor needs force and reason |
| Write | `add_link(id, target, kind)`, `remove_link(id, target)` | §8 |
| Write | `set_level`, `set_confidence` | closed sets; §4 rules |
| Read | `roadmap(goal?)`, `list`, `ready --stale`, `show` | tolerant reads (§3); fold shape checks (§2) |
| Render | `roadmap_html`, terminal output | §9 escaping; §11 sanitizer |
| Sync | `cn sync`, `cn sync --git` | unchanged transport and auth |

### Bindings

| Instruction | input_schema | output_schema |
|---|---|---|
| `place_bet` | `{id: TaskId}` plus TTY line `String` | `ok:bet:<id>` or `BetGuard(reason)` |
| `withdraw_bet` | `{id: TaskId, reason: NonEmptyString}` plus TTY line | `ok:withdrawn:<id>` or `BetGuard(reason)` |
| `claim` | `{id: TaskId, lease_secs: 0 \| 60..=604800}` | `ok:claimed:<id>` or `AlreadyClaimed` / `LeaseOutOfRange` |
| `renew` | `{id: TaskId}` | `ok:renewed:<id>:<expiry epoch>` or `NotLeaseHolder` |
| `steal` | `{id: TaskId, lease_secs}` | `ok:stolen:<id>:<holder escaped>` or `NotClaimed` / `NotStale` / `StealLost` |
| `release` | `{id: TaskId, force: bool, reason: String?}` | `ok:released:<id>` or `NotStale` |
| `add_link` | `{id: TaskId, target: LinkTarget, kind: LinkKind}` | `ok:linked:<id>` or `InvalidLink` |
| `remove_link` | `{id: TaskId, target: String}` | `ok:unlinked:<id>` |
| `set_level` | `{id: TaskId, level: goal \| bet \| null, force: bool}` | `ok:edited:<id>` or `LevelRule` |
| `set_confidence` | `{id: TaskId, confidence: rock \| sand \| water \| null}` | `ok:edited:<id>` |
| `roadmap` | `{goal: TaskId?}` | `RoadmapTree` (TOON or JSON) plus warnings |

### Taint and sinks

Sources: CLI arguments, the environment, the terminal line, `.chronis/config.toml` (git-tracked,
editable by any agent), event payloads from the stream (written by any actor on a synced store,
including agents and other people, through any version), file paths, the local clock.

| Sink | Tainted input reaching it |
|---|---|
| S1 `task.bet.placed` / `withdrawn` write | id, environment, terminal line |
| S2 steal pair write | id, holder, lease and times from the stream, local clock |
| S3 `workflow.lease.renewed` write | id, actor label from the environment |
| S4 `task.link.added` / `removed` write | target string |
| S5 roadmap HTML response | ids, titles, holders, link targets, reasons from the stream |
| S6 level and confidence on create/update | CLI values, parent from the stream |
| S7 claim with lease, every path | CLI value, config value |
| S8 terminal output, stdout and stderr | titles, holders, link targets, reasons, raw enum values in warnings, error texts |
| S9 forced release of a live claim | id, reason |
| S10 the fold | every payload from the stream, including `at`, `nonce`, `claim_id` and `pair` |

### VERIFY before every sink

| Sink | VERIFY |
|---|---|
| S1 | §10 checks 1 to 5, in order |
| S2 | write side: record `in-progress`; `now > lease_renewed_at + lease_secs` with checked arithmetic on the freshly folded row; after the write, re-read and compare holder. Fold side: the §5 lifecycle rules (claim id match, stale at the release's `at`, claim applies only after its paired release) |
| S3 | row is `in-progress` and `agent_id() == claimed_by`; the event names the current claim id |
| S4 | §8 grammar; for paths, reject absolute and `..`, then `exists` under the repo root |
| S5 | §9: `html_escape` (with `'`) on every value, percent-encoding in URL attributes, double-quoted attributes, render-time URL check before `href` |
| S6 | closed enums at parse time; §4 rules on the folded parent and children |
| S7 | `lease_secs == 0` or `60 <= lease_secs <= 604800`, for CLI and config alike |
| S8 | §11 sanitizer |
| S9 | `--force` and a non-empty `reason` present |
| S10 | §2 shape check per payload (an `at` that does not parse, or a `nonce` that is not 32 hex characters, makes the event take the fallback order key); §6 clamp; §1 and §5 order-key rules |

### Violations

| Violation | Evidence recorded | Recovery |
|---|---|---|
| Bet guard refusal | stderr names the failed check; no event | run it as a human at a terminal, or raise confidence to rock first |
| Renew by a non-holder | stderr names holder and expiry; no event | `cn claim --steal` once stale, or ask the holder |
| Steal lost a race | both pairs stay in the stream; `StealLost` now or after the next sync | the loser picks other work |
| Live claim released without `--force` | stderr names holder and expiry; no event | wait for expiry, or `--force --reason` |
| Lease out of range | stderr names the bounds; no event | pick a value in range |
| Invalid link | stderr names the rule; no event | fix the path or URL |
| Level rule | stderr names the rule; no event unless `--force` | reparent, or `--force` and fix later from `unanchored` |
| Malformed payload in the stream | fold drops it from the row; one warning | fix the writer; the event stays for audit |
| Unknown enum value on read | one warning per distinct value | upgrade cn |

## Alternatives

- **`goal` and `bet` as task types now.** Self-describing, but every 0.9.3 reader of a synced
  store fails its whole list on the first such row (`core_task_repo.rs:30-33`). Deferred to a
  release after this one, when tolerant readers are the floor.
- **Convention lines in descriptions** (`roadmap-level: goal`), as the `ritual-` lines do. Works
  with no code, but filters stay text search and nothing enforces who places a bet.
- **Signed bets.** The bet event carries an ES256 signature from the person's registered client
  key, and the hosted Core rejects unsigned bets. A real boundary that also closes the
  multiplexer route, but it needs key enrolment per person and a Core-side check, and does
  nothing for a store that never syncs.
- **Approval as the bet step** (`cn approve` on a bet). Reuses an event, but approval already
  means design approval in the ritual flow, and it has the same environment-trust gap.
- **Auto-renewing leases** on any `cn` command by the holder. Agents forget heartbeats, but a dead
  agent session's shell often keeps running unrelated commands under the same label, which would
  keep a stranded claim alive.
- **Steals decided at one ordering point** (route `--steal` through the hosted Core with an
  expected-holder precondition). Gives one answer for every version, but needs a conditional
  append the Core does not offer today and refuses steals offline. The order-key fold gives one
  answer for every 0.10 replica without either.
- **Arrival-order fold with a holder-label fence** (a steal-release applies only when it names the
  current holder's label). Smaller, but replicas still diverge when a steal race meets a normal
  release, a done or a re-claim by the same label, and the event-id tie-break differs per replica.
- **A single new steal event** that 0.9.3 ignores. Avoids the 0.9.3 race disagreement, but 0.9.3
  then shows the dead holder forever, which is the strand this design exists to end.
- **Record time instead of writer time.** Needs no payload field, but every replica re-stamps on
  ingest, so remote-mode claims would never go stale and a pull would refresh every lease.
- **A background reaper** that releases stale claims. A write nobody asked for, from a process
  that must stay alive; staleness as a read-time fold needs neither.

## Security and privacy

- **Read:** the event stream, `.chronis/config.toml`, the environment (agent markers, actor
  label), the host name, one terminal line, and file existence for path links.
- **Stored:** new events in the local store; in remote mode, directly on the hosted Core; through
  `cn sync`, on the hosted Core; through `cn sync --git`, in the git remote's history. They hold
  titles, link targets, actor labels (`<user>@<host>`), writer times and reasons. Link targets and
  labels can name internal paths, hosts and people, and are visible to everyone who can read the
  stream or the repository.
- **Leaves the machine:** in remote mode at every write; in embedded mode through `cn sync` and
  `cn sync --git`; through `cn serve` to whoever reaches its bind address, which is unchanged.
- **Trust:** the bet guard and the actor label are not authentication. Anyone with a shell and a
  terminal, or a multiplexer driving one, can place a bet under any label. The guard exists to
  keep agents from betting through their own tool calls. Stream data is untrusted wherever it is
  shown (S5, S8) and folded (S10).

## Consequences

- People and agents read one tree from goals to tasks, with confidence and the documents behind
  each record, from the CLI, TOON and the web viewer.
- A dead session's claim becomes visibly stale and can be taken without a person noticing first;
  every 0.10 replica agrees who took it.
- 0.9.3 and 0.10 share a stream: 0.9.3 shows goals and bets as epics, never sees leases, links or
  placements, and can name a different winner of a cross-machine steal race.
- Lease expiry follows the writer's clock, so clock skew between writers shifts it.
- Placing a bet from an agent is refused, so a flow that wants an agent to propose bets stops at a
  candidate and needs a person.
- Every claim path now records a lease by default, so a claim from the web viewer or TUI also goes
  stale when not renewed.
- The projection keeps every lifecycle event of each record in memory to replay it in order, and
  re-derives that record's claim state when a lifecycle event arrives out of order. Memory grows
  with lifecycle events per record, which archiving does not reduce.
- `task.updated` fields written by 0.10 resolve by writer time, not arrival: a late-synced older
  edit no longer overwrites a newer one. Edits from 0.9.3 keep today's behaviour.
- Adding `goal` and `bet` types later is a reader-safe change; removing `level` then needs its own
  migration.
