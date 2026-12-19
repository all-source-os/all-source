# Post-merge review and proof of #496 (web lint pass and three search titles)

all-source-os/all-source#496 landed on `main` as `6d1dfb1f` before review. This
records a fresh-context review of that commit, a proof run of every surface whose
markup it changed, and the two regressions the run found and fixed.

## Setup

- Code: `origin/main` at `e74fb812` (contains `6d1dfb1f`), then the fix on top.
- `bun run build` and `bun run start` in `apps/web`, port 3100, `.env.local` copied
  from `.env.example`.
- No Core or Query Service was running locally. Dashboards were reached with a
  placeholder `auth_token` cookie (the proxy checks only that it exists) and
  `QUERY_SERVICE_URL` pointed at a throwaway mock that served six fixture events, a
  fixture user and tenant. Dashboard screenshots therefore show fixture data, not a
  real tenant.
- Chrome, 1800 CSS px wide viewport. Keyboard checks used real key presses; state
  was read from the DOM (`aria-pressed`, `document.activeElement`, inline styles).

## Search titles and descriptions

Rendered `<title>`, description and canonical from the production build. Live
`www.all-source.xyz` still serves the previous copy, so `6d1dfb1f` is not deployed.

| Page | Title (chars) | Description (chars) | Canonical |
|---|---|---|---|
| `/what-is-an-event-store` | Event Store Database: The Stored Record of Events (49) | 150 | unchanged |
| `/what-is-allsource` | AllSource: Event Store Database, Explained (42) | 154 | unchanged |
| `/pricing` | AllSource Pricing: Hosted Event Store Plans (43) | 149 | unchanged |

No title template adds a suffix (`constructMetadata` passes the string through).
Every claim in the new copy is backed on its page: Rust for Core only, the five
parts, the Esri ArcGIS disambiguation, the 14-day trial with no card, Apache-2.0
Core, event quotas and MCP access in the pricing matrix.

## Surfaces checked on `6d1dfb1f`

| Surface | Check | Result | Screenshot |
|---|---|---|---|
| Home release console (`fieldset`) | Tab from 2.5.0 to 2.5.1, Enter | ✅ `aria-pressed` moves, panel shows 2.5.1, focus ring visible | [01](assets/2026-12-19-web-496-postmerge/01-release-console-keyboard.png) |
| Event Explorer | renders with fixture events | ✅ | [02](assets/2026-12-19-web-496-postmerge/02-events-dashboard.jpg) |
| Event row select | Enter on a focused row; Escape | ✅ drawer opens and closes | [03](assets/2026-12-19-web-496-postmerge/03-event-drawer-centre-click.jpg) |
| Event row select | mouse click on the row's top padding | ❌ nothing selected (fixed below) | |
| Event timeline | zoom in, focus the section, ArrowLeft ×2 | ✅ `translateX(0px)` → `translateX(80px)` | [04](assets/2026-12-19-web-496-postmerge/04-timeline-keyboard-pan.png) |
| Command palette | Cmd+K, Escape | ✅ opens and closes; backdrop button has `tabindex=-1` | [05](assets/2026-12-19-web-496-postmerge/05-command-palette.jpg) |
| Team, agent keys | Enter on New Key | ✅ focus lands on the input (`aria-label="Agent key name"`) | [06](assets/2026-12-19-web-496-postmerge/06-agent-key-focus.jpg) |
| Demo Zone, MCP Showdown | switch view by keyboard | ✅ `section aria-label="MCP Showdown comparison"` | [07](assets/2026-12-19-web-496-postmerge/07-mcp-showdown.jpg) |
| Demo Zone, Prime playground | labels tied to controls | ✅ Type, Name, Domain all resolve; ❌ Domain input uncontrolled (fixed below) | [08](assets/2026-12-19-web-496-postmerge/08-prime-playground.jpg) |

## Regressions found and fixed

**Event row click target.** Before `6d1dfb1f` the whole row `div` (`px-4 py-3`)
selected the event. The commit moved selection to an inner button that was 20px
tall inside a 48px row, so clicks on the top, bottom and right padding and on the
gap beside the chevron selected nothing. The fix moves the padding onto the select
button (`self-stretch py-3.5 pr-4 pl-3`, row keeps `pl-4`), so the button fills the
row and the row stays 48px. After the fix, hit tests at the top, bottom, right edge
and former gap all land on the button; a real click on the top padding opens the
drawer ([09](assets/2026-12-19-web-496-postmerge/09-after-top-padding-click.jpg),
[10](assets/2026-12-19-web-496-postmerge/10-after-event-rows.png)). The 16px left
gutter and the strip above and below the chevron still do not select.

**Prime playground Domain input.** The commit dropped `value={nodeDomain}`, turning
the input uncontrolled. Nothing reset it, so no visible bug yet, but any future reset
would not show. Restored; after typing, React mirrors the value attribute
([11](assets/2026-12-19-web-496-postmerge/11-after-domain-controlled.jpg)).

## Review

A fresh-context reviewer read `6d1dfb1f` against the repo rules and the SEO copy
rules. Findings: the two regressions above (minor), plus two nits left as they are:

- Arrow keys pressed on a timeline event button bubble to the section and pan it.
- The command palette search input is not focused on open and the palette has no
  `role="dialog"`. Both predate `6d1dfb1f`.

Clean: every added `type="button"` sits outside a form; `useId` ids are unique per
instance; the `fieldset` has a CSS reset; hook dependencies unchanged; the unsafe
biome fixes keep semantics; `features-horizontal` and `features-vertical` have no
references at HEAD; both `biome-ignore` comments are scoped to one node and
justified (Satori needs a plain `img`; `C4Graph` re-runs on `level` on purpose).

A second fresh reviewer checked the fix: row height stays 48px, nothing in the row
lost, `nodeDomain` initialises to a string. It suggested making the chevron gap
clickable, which the fix does.

## Not verified

- Any dashboard against a real Query Service or tenant data.
- Billing and overview usage chart, live metrics, live feed (markup-only changes:
  `role="img"`, `aria-hidden`), feedback widget, demo banner, cost calculator,
  API key usage dialog, event-history routes, API route handlers.
- Screen-reader output; light theme; mobile widths.
- The deployed site: `6d1dfb1f` is not live yet.
