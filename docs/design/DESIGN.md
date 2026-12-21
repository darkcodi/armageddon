# Armageddon: design

## Current design

The native app draws the version 3 screens with GPUI, always in the Light theme (no dark mode).
It embeds the [theme and state tokens](tokens/) and needs no canvas runtime.
[The contrast report](tokens/contrast.md) covers the Light tokens. The version 2 reference
below and its [PNGs](mock/png/) are historical. Keep the approval, safety and accessibility
requirements where the new frames leave details open.

Use Inter, warm neutral surfaces, 1 px borders, 8 px controls and 12 px cards. The main
action has a solid near-black fill on white.
Use a blue focus ring. Use the flaming comet/asteroid Armageddon icon for the app tile, taskbar,
sidebar brand, onboarding mark and Settings → General. Use the bundled native bridge logos
(GitLab, Jira, Sentry, Slack and Splunk) for the built-in bridges. Other sources keep their own
initials. Each window has a resizable navigation column (232 px default). Below 1120 px the main
sidebar can overlay the work area.

| Export frames | Native behaviour |
| --- | --- |
| FirstRun | Welcome, connect tools, review approval levels, then check the service. Connecting opens setup. Only an explicit choice can enable a bridge. |
| Main | Home shows proposed workstreams with their evidence, then existing work that needs attention. Approve gives five seconds to Undo or Create now before the service can move events and start a Lead. Open it appears after confirmation. |
| Events, Palette | Search the event table, filter by source or status, inspect a row and change links. The shared palette also finds commands. Use ⌘K on macOS or Ctrl+K on Linux. |
| NewWorkstream | Add a title, goal, priority, links and write folders. Retry reuses the original request. A confirmed creation opens its workstream. |
| Workstream | A single expanded approval or agent request sits among the other pending items. Details, editing and postponement keep the action and its destination together. Investigation commands prepare a question in chat. |
| WsAgents, WsPins, WsActivity | Switch tabs under the workstream header (Inbox, Events, Notes, Agents, Pins, Activity). Filter and relink workstream events, read and add Markdown workstream notes, open a Markdown transcript below the agent table, inspect the pin grid or expand an activity row. Lead chat stays on the right, renders GitHub-Flavored Markdown safely (headings, lists, tables, code blocks with copy, safe `http(s)` links; raw HTML and images stay literal) and can be resized or hidden. Enter adds a line. ⌘Enter or Ctrl+Enter sends. |
| Bridges, Bridge, AddBridge | The navigation lists built-ins and registered bridges. Health, actions, coverage and settings reflect the bridge's capabilities. Add bridge starts with a choice of URL or program. |
| Autonomy | Review action levels by bridge. Only Apply writes edits. |
| AgentsSettings, Tools, Guidelines | Configure agent models, timing, concurrency and spend caps; set global defaults (`Off` / `Ask` / `Allow`) for optional built-in tools and user-level Claude Code MCP servers (overridable per workstream from its header `Tools` chip); and edit free-text **Guidelines** in two sections — **Categorizer** (injected only into the Categorizer) and **General** (injected into Workstream Leads and Subagents) — with only a name, text, on/off toggle, Save and Delete. Changes stay in the editor until Save. |
| General | Check the installed version and locate the data folder. |

For visual checks use the isolated examples in [`crates/app/examples`](../../crates/app/examples).
`workstream --board` includes pending proposals and pins. `settings-pages --page general`
also accepts `bridges`, `tools` and `guidelines`. The specialised settings examples provide
populated matrices, agent settings and bridge history. Use separate development config,
cache and socket paths.

## Version 2 reference

The [original brief](BRIEF.md) and [mock renderer](mock/README.md) explain these older frames.

The first version was declined as a wall of text. Version 2 started from one idea.

> **Show what will be sent, and one button to send it. Everything else waits one click away.**

Contents: [Principles](#principles) · [Answers to §13](#answers-to-13) · [Layout](#layout) ·
[Colour](#colour) · [Type](#type) · [Spacing, radii, shadows](#spacing-radii-shadows) ·
[Icons](#icons) · [Keyboard](#keyboard) · [Behaviour](#behaviour) ·
[Accessibility](#accessibility) · [Frames](#frame-index)

---

## Principles

1. **One decision per screen.** A card is a title, one line of where and as whom, the exact
   preview, and Approve. Nothing else is on it until you ask.
2. **Words only where the content can't speak.** No labels on things that explain themselves,
   no counts nobody acts on, no keyboard hints on buttons (they live in tooltips, menus and the
   palette), no status bar, no badges for decoration.
3. **One click to the reasoning.** Why now, sources, what was and wasn't checked, and who
   prepared it sit behind *Details*. Secondary actions sit behind ⋯. Nothing is lost; it is
   just not in the way.
4. **Quiet until it matters.** Source health shows only when something is behind. Amber
   shows only when something needs you. A good state is mostly the absence of noise.
5. **Type and space make the hierarchy.** Four text sizes, three greys, hairlines only inside
   grouped lists. No boxes around everything and no edge bars.

## Answers to §13

1. **Structure.** A sidebar and a main view; the Ask panel opens on the right when you call
   it. There is no title strip and no status bar: the traffic lights sit on the sidebar, three
   tools (Focus, Search, Ask) sit at the top right. *Bridges and all settings move to a
   Settings window*, like accounts in Apple Mail: they are configuration, not daily work.
   The sidebar keeps four places (Inbox, Agents, Pins, Activity) and the workstreams, one row
   each, ordered by state. *Workstreams* opens the board.
2. **The Inbox.** List and detail by default. Triage is the same card with the sidebar and the
   list hidden (`⌘\`); J and K walk the cards. There is no mode switch to learn.
3. **Stale vs needs you.** Amber is a filled dot. Degraded is a violet *dashed* ring, and
   hatching in charts. Different hue, different shape, and never on the same element.
4. **Long payloads.** A message folds after about six lines with *Show all N lines*. Code
   shows the changed line and a few lines around it. The full text is one click away, never a
   scrolling box inside a scrolling page.
5. **Generic source badges.** A two-letter monogram on a colour hashed from the bridge's name
   (FNV-1a into eight identity colours, none of them amber). They appear only where the source
   isn't obvious: details, bridges, ticket headers. A real logo can replace one later.
6. **The Ask panel at 1024 px.** It overlays the card from the right and the sidebar is
   hidden. Esc closes it.

## Layout

| Part | Size | What |
| --- | --- | --- |
| Window | 1440 × 900 (works to 1024 × 680) | One surface. Content is `background`; the sidebar and the Ask panel are `chrome` |
| Sidebar | 240 | Traffic lights and the sidebar toggle in its top 52 px. Inbox (amber count), Agents, Pins, Activity. *Workstreams*, one 28 px row each with its state glyph. At the bottom: a one-line health note (only when a source is behind) and Settings. Its head and its foot stay put; the rows between them scroll |
| Tools | top right | Focus (shows `1 h 32 min` when on), Search `⌘K`, Ask `⌘.`. On Linux the window controls follow them |
| Pane bar | 52 | Each pane's top. A list pane puts its title here (15/600); a single page puts a 22/600 title in its content instead |
| Inbox list | 360 | Rows of 52: title (13/500) and age, one quiet line under it. Grouped by workstream; suggestions last |
| Card | column of 680, centred | Title 22/600, one meta line, the preview, the buttons right-aligned under it, *Details* |
| Ask panel | 360 | Right side, `chrome` background. An overlay at narrow widths |
| Settings window | same shell | Its own sidebar: Bridges (each bridge as a sub-row with its state glyph), Autonomy, Rules and memory, Attention, Agents, Appearance, General. Its head and its foot stay put; the rows between them scroll |

Narrow (1024 × 680): the sidebar hides (the toggle brings it back as an overlay), the list
stays, side columns fold away. Below a window width of 1360 (the sidebar, the list and the card's
column side by side), the layout goes narrow. Wide (1920 × 1080): Details sit beside the card as an inspector
column instead of under it.

## Colour

Neutral graphite surfaces, so content carries the colour. Every value is in
[`tokens/armageddon-theme.json`](tokens/armageddon-theme.json) (gpui-component keys) and
[`tokens/armageddon-states.json`](tokens/armageddon-states.json) (states, identity, extras),
generated from [`mock/src/app.css`](mock/src/app.css).

| Role | Dark | Light | Used for |
| --- | --- | --- | --- |
| `background` | `#19191b` | `#ffffff` | Content |
| `chrome` | `#222224` | `#f2f2f4` | Sidebar, Ask panel |
| `surface` | `#242427` | `#f5f5f7` | Previews, grouped lists, cards |
| `popover.background` | `#2b2b2e` | `#ffffff` | Menus, dialogs, palette, toasts |
| `foreground` | `#ececee` | `#1d1d1f` | Text 1 |
| `muted.foreground` | `#a0a0a6` | `#626267` | Text 2 |
| `foreground.subtle` | `#95959b` | `#6e6e73` | Text 3 (still AA on every surface) |
| `border` | `#2e2e31` | `#e3e3e6` | Hairlines inside grouped lists, separators |
| `primary.background` | `#0a6cf0` | `#0071e3` | The one primary button per view; the accent |
| `list.active.background` | `#2c2c2f` | `#e9e9ed` | Selected row (no edge bar, ever) |

### States (§9)

| Token | Means | Shape | Solid (dark / light) |
| --- | --- | --- | --- |
| `state.needs_you` | Waiting for your decision, answer or settings | **Filled dot**, amber | `#ff9f0a` / `#d97e00` |
| `state.working` | Running, sending, scanning | Half-filled circle or spinner, blue | `#0a6cf0` / `#0071e3` |
| `state.good` | Sent, fresh, OK | Check, green | `#30d158` / `#1f8238` |
| `state.waiting` | On someone or something outside | Clock, neutral | `#8d8d93` / `#6e6e73` |
| `state.degraded` | Stale, partial, rate-limited, not verified | **Dashed ring**, violet; hatching in charts | `#bf5af2` / `#9a45c4` |
| `state.failed` | Failed, broken | Cross in a circle, red | `#ff453a` / `#e0281f` |
| `state.quiet` | Done, dismissed, archived | Hollow ring, grey | `#6e6e73` / `#8a8a8f` |

Each state also has `background`, `foreground` (AA as text) and `border`. Amber is never
decoration, never a fill behind text, and never a stripe: a dot, a count, or a word.
`warning.*` in the library maps to degraded, so a stock component can never turn amber.

## Type

Inter for text (static Regular, Medium and SemiBold, up to 15 px) and Inter Display SemiBold from
20 px; JetBrains Mono for code, paths and IDs, with its ligatures off, so `>=` and `->` read as
typed. Static faces, not the variable font: GPUI can't set
a variable font's axes, so its weights would all draw as 400. The mock pins the same optical
sizes, so its frames set text as the app does.

| Size / line | Weight | Used for |
| --- | --- | --- |
| 22 / 28 | 600, −0.01 em | Card and page titles |
| 15 / 22 | 600 or 400 | Pane titles (600), the text you are approving (400) |
| 13 / 20 | 400, 500 | Everything else. 500 for row titles and buttons |
| 12 / 16 | 400, 500 | Meta lines, section labels, ages |
| 28 / 32 | 600, tabular | Big figures only (pins, briefing) |
| Mono 12 / 20 | 400 | Code, paths, commits, logs, payload keys |

Sentence case everywhere. No full stop on labels, buttons and one-line messages. Durations are
`6 min`, `2 h`, `3 d`. Numbers are tabular wherever they line up.

## Spacing, radii, shadows

- **Grid:** 4 px. Bars pad 20 px, pages 40 px. Groups of rows sit 24 px apart; rows in a group
  touch, with an inset hairline between them.
- **Heights:** controls 28 (32 for a card's buttons, 24 small), sidebar rows 28, list rows 52,
  grouped rows 44 minimum.
- **Radii:** controls 8 (`radius`); previews, groups and cards 12 (`radius.lg`); menus 10;
  dialogs 14; avatars round (a rounded square inside a Slack preview, as Slack draws them).
- **Shadows:** only on things that float: menus, dialogs, toasts, a dragged card. Nothing on
  the page casts one.

## Icons

Lucide at 16 px with a 1.75 stroke (14 px / 2, 20 px / 1.5, 28 px / 1.25, so every size draws
the same ~1.2 px line). Icons take the colour of their text; only state glyphs carry a state
colour. Custom icons in [`mock/src/icons/`](mock/src/icons/) follow the same grid.

| Place | Lucide names |
| --- | --- |
| Sidebar | `inbox` · `square-terminal` (Agents) · `layout-grid` (Pins) · `history` (Activity) · `settings` · `panel-left` (toggle) |
| Workstream states | needs you: an 8 px filled dot · `ws-doing` (custom, half-filled) · `clock` · `circle` (next) · `circle-check` (done) |
| Tools | `moon` (Focus) · `search` · `message-circle` (Ask) · `minus` `square` `x` (Linux window controls) |
| Inbox | `list-filter` · `ellipsis` · `chevron-right` (Details) · `arrow-up-right` (open in source) · `check` / `circle-dashed` (checked / not checked) |
| ⋯ menu | `footprints` (Walk me through) · `search-code` (Investigate) · `clock` (Defer) · `x` (Reject) · `archive` (Dismiss) · `eye-off` (Don't bring me this) · `message-square` (Feedback) |
| Card states | ring and spinner (drawn) · `circle-check` · `circle-x` · `circle-slash` (not sent, withdrawn) · `circle-dashed` (stale) · `timer-off` (expired) · `clock` (deferred) · `eye-off` (hidden) |
| Previews | `hash` (channel) · `arrow-right` (transition, assign) · `git-commit-horizontal` · `user` (unassigned) |
| Agents | `square-terminal` · `search` `git-compare` `file-text` (tool rows) · `circle-pause` (paused) · `keyboard` (you're driving) |
| Ask | `arrow-up` (send) · `square` (stop) · `x` (drop the context) · `git-pull-request` (context chip) |
| Workstream | `message-square` · `pen-line` (drafted) · `send` (as you) · `git-pull-request` · `thumbs-up` · `user-round-plus` · `eye-off` (noise hidden) · `handshake` (promised) |
| Settings | `cable` (Bridges) · `shield-check` (Autonomy) · `list-checks` (Rules and memory) · `bell` (Attention) · `square-terminal` (Agents) · `sun-moon` (Appearance) · `settings` (General) |
| Bridges | `lock` / `lock-open` (secret) · `eye` (reveal) · `copy` · `rotate-cw` (regenerate) · `circle-alert` (field error) · `info` |
| Palette | `search` · `reply` · `arrow-right` · `external-link` · `eye` (watch) · `message-circle` (ask) |
| Custom | `app-mark` (flaming comet/asteroid), `ws-doing`, `needs` (a filled dot) in [`mock/src/icons/`](mock/src/icons/) |

## Keyboard

Shortcuts appear in tooltips, menus and the palette, not on buttons.

| Keys | Does |
| --- | --- |
| `⌘K` / `Ctrl K` | Search and commands; type a question to hand it to Ask |
| `⌘.` | Ask panel |
| `⌘⇧F` | Focus |
| `⌘⌥S` | Sidebar |
| `⌘\` | Card only (hide the list) |
| `⌘,` | Settings |
| `⌘W` | Close the window; on Linux the app quits with its last |
| `⌘Q` | Quit |
| `G` then `I` `A` `P` `V` `W` | Go to Inbox, Agents, Pins, Activity, Workstreams |
| `J` / `K` | Next / previous card |
| `A` | Approve (`⌘↩` while editing) |
| `E` | Edit |
| `D` | Defer until tomorrow 9:00 (`⇧D` for the menu) |
| `R` / `X` | Reject / Dismiss |
| `W` | Walk me through |
| `I` | Investigate further |
| `Space` | Details |
| `C` | Cancel a countdown |
| `Esc` | Close, cancel editing |
| `N` | New workstream |
| `⇧←` / `⇧→` | Move a workstream between columns |
| `⌘S` | Save a bridge's settings |
| `⌘L` | A command bridge's log |
| `⌘⇧C` | Copy all, in the log |

On Linux, `⌘` is `Ctrl` and `⌥` is `Alt`.

## Behaviour

**Titles.** A card's title is the app's words over what the card does: its kind, whom it
answers, where it lands and the payload's target ("Reply to Dana", "Move PAY-42 to In Review",
"Comment on src/client.rs:118"). Never words a model wrote, so a title can't describe anything
but what is approved. A reply that also posts to the channel is titled `Reply in thread and channel`,
including while editing, showing raw text and counting down. A kind the app doesn't know takes
the bridge's own label for it, as text.

**Previews.** Every text that came from an event or an agent is drawn as text: nothing in it is
markup, a link or a command. The one exception is a body written as Markdown for a target that
renders it: an MR's comment always, a ticket's comment or a message when its `text_format` is
`markdown`. Its bold, italic, inline code and code blocks are drawn as the target will draw
them, and everything else, links and HTML included, stays literal. Nothing
in a preview is clickable, and ⋯ › *Show raw* shows the source. Your own @handle is tinted where
it appears; no other mention is.

An inline review comment keeps its numbered code excerpt while editing, in *Show raw* and
in group review. Highlight the line on the requested side, naming the head for new code
and the base for old code. A rename also shows the previous path. If the destination,
required head or line cannot be verified from the supplied context, explain why and
withhold approval until a fresh review. Countdown cancellation and unknown outcomes
remain available.

A push shows exactly what leaves the machine: where it goes, the commit's author, committer and
message, and every changed line. It has no Edit, no countdown and no group approval.

**Approve.** Approves exactly what is on screen. If the kind is set to *Countdown*, the card
shows `Sends in 0:24 unless you cancel` with a ring; otherwise it sends at once, shows
*Sending…*, then *Sent* with a link, and moves to Decided. A toast confirms it.

**Edit.** The text becomes a field in place, at the same size and spot. The buttons become
*Cancel* and *Approve*: approving while editing approves the edited text (version 3; version 2
stays in the history under Details). Leaving without approving keeps the edit as a draft.
Edits also teach the drafter; there is no checkbox for it.

**Details.** Collapsed by default. Holds Why now, Summary (only when the preview doesn't
already say it), Sources, Checked (verified / not checked), Risk and alternatives (collapsed
again), and who prepared it, with *View session*. When something wasn't checked, the collapsed
row says so: `Details · 1 claim not checked`.

**Countdown.** Only for kinds set to Countdown in Autonomy. The ring empties over the window;
`C` or *Cancel* stops it and returns the card to pending.

**Unknown outcome.** The card asks *Did it post?* with *Check in Slack* and No / Yes. It counts
as needing you (amber) until answered.

**Withdrawn.** When a bridge is removed, what it held undecided is withdrawn: the row leaves the
Inbox, and a card open on it says `Withdrawn at 23:28 · GitLab was removed`, with no button,
until you move on. A changed sender says `Withdrawn at 23:28 · The sending account changed`.
When an upgrade cannot verify the original sender, the explanation is
`The previous sending account couldn’t be verified`. A suggestion no longer needed says
`No longer needed at 23:28`.
An old action no longer tied to its original sender never shows a replacement account.
A dismissed or rejected action in this state gives the reason in place of *Restore*.
Receipts and *Did it post?* remain available.
When the last row leaves, the Inbox shows its empty state at once.

**Defer.** A deferred card comes back to the Inbox, needing you, with its draft and never sent
by it: a defer until a time at that time, and a defer until something happens when it happens,
or after 14 days.

**Focus.** On for a duration. The tools show the time left. Cards keep arriving; only what
matches the break-through rules (high-severity alerts, DMs from chosen people) appears, the
rest is held behind one line with a count.

**Source health.** When a bridge is behind, one line appears at the bottom of the sidebar
(`GitLab is behind`; with more than one, `2 sources are behind`, which fits the sidebar where
names don't), and an empty Inbox says what may be missing instead of "all clear". A bridge is
behind when it is degraded, when a scope of it is stale or failing, or when it is in a failed
state (see Bridge states). When everything is fresh, nothing is shown. While the service is
down, it isn't shown: the pill says so.

**Offline.** If the background service stops, the window stays readable at its last known
state, buttons that act are disabled, and one pill at the top of the content offers *Start*:
"Armageddon isn't running · showing 10:58" (on another day, "· showing 14 Dec, 10:58"; in
another year, "· showing 3 Nov 2025, 10:58"). A
Start that fails, or that doesn't connect within 10 s, reads "Armageddon couldn't start ·
showing 10:58" with *Start again*. When the app or the service was updated under the other,
the pill reads "Armageddon was updated", with *Restart* once the new version is in place.
Settings shows the same pill over its column. What was never known isn't shown as empty: an
Inbox not yet read says "The Inbox shows once Armageddon is running", as Settings says "Settings
show once Armageddon is running".

At launch, if the service socket is missing or refuses the connection, the app tries once
to start its matching enabled user service. If setup is needed, the pill offers *Set up…*.
It opens *Install the Armageddon user service?* with *Cancel* focused. Only *Install and
start* can install or enable the service. A different service file stays untouched.

**Agents.** A permission request or question appears at the end of the transcript, in place of
the message field, and as a card in the Inbox. *Open live* hands you the terminal; the agent
pauses until *Hand back*.

**Terminal** (Open live). JetBrains Mono 12/20, ligatures off, on `code.background` in a panel
of radius 12, padding 16/20 and a 1 px inset `border.subtle`. Text is `foreground`, dim text
`foreground.subtle`, the cursor a `foreground` block, hollow while the window is inactive, and
the selection `selection.background` over `code.background`. The 16 colours are tokens, each at least 4.5 on
`code.background` but black and bright black in dark and the two whites in light, as in every
terminal palette:

| # | Dark | Light |
| --- | --- | --- |
| 0 black | `input.border` | `foreground` |
| 1 red | `base.red` | `state.failed` fg |
| 2 green | `base.green` | `base.green` |
| 3 yellow | `base.yellow` | `state.needs_you` fg |
| 4 blue | `ring` | `link` |
| 5 magenta | `base.magenta` | `base.magenta` |
| 6 cyan | `terminal.cyan` | `terminal.cyan` |
| 7 white | `muted.foreground` | `state.quiet` solid |
| 8 bright black | `state.quiet` solid | `muted.foreground` |
| 9 bright red | `state.failed` fg | `state.failed` fg |
| 10 bright green | `state.good` fg | `state.good` fg |
| 11 bright yellow | `state.needs_you` fg | `state.needs_you` fg |
| 12 bright blue | `link` | `link` |
| 13 bright magenta | `state.degraded` fg | `state.degraded` fg |
| 14 bright cyan | `terminal.cyan` | `terminal.cyan` |
| 15 bright white | `foreground` | `input.border` |

16–255 are xterm's. Any other dim colour is two-thirds of it over `code.background`. A program's own colours (OSC
4, 10, 11, 12) win. Box-drawing and block characters are drawn as shapes, so lines join across
rows.

**Board.** Drag a workstream between columns; the drop slot shows where it lands. A
workstream with pending decisions stays in Needs you until they're decided. A moved workstream
lands at the end of its column; the keyboard moves it with ⇧← and ⇧→.

## Accessibility

- Text meets WCAG AA on every surface it sits on, in both themes (checked pair by pair from the
  tokens).
- Every interactive element has a 2 px `ring` focus outline with a 2 px gap.
- No state is colour alone: each has a shape (dot, ring, dashed ring, check, clock, cross) and
  a word.
- Hit targets are at least 28 × 28; a card's buttons are 32 tall.
- Motion is brief: rings and spinners respect reduced motion (they become static).

## Bridge states

The frames `bridges`, `bridge-overview`, `bridge-coverage` and `bridge-add-3*` word a few
states; this table words every one. The daemon sends states and facts; every word here is the
app's, except the bridge's own message `{msg}` and the problems in a refused hello.

- **Glyphs.** ✓ good (circle-check), ◌ degraded (circle-dashed, violet), ● needs (the needs
  dot), ✕ failed (circle-x), ⟳ working (spinner), – none.
- **Which row.** The status first. A bridge that is ok or starting without a refused hello
  takes its line from its scopes, failing first, then stale, then fresh. A disabled bridge is
  `stopped`. Exit 75 or 78 takes precedence over a refused hello.
- **until.** A state with an end adds " until 11:40" (on another day, " until 14 Dec, 11:40";
  in another year, " until 3 Nov 2025, 11:40").
- **acts as.** The head line adds " · acts as @zzz" whenever the bridge's hello named an
  account.
- **Add bridge's steps.** A command bridge takes two: "1 of 2" the program, "2 of 2" connecting.
  Its token goes into the program's environment by itself, so it has no token step. A URL
  bridge takes three: "1 of 3" its name and address, "2 of 3" its access token, "3 of 3"
  connecting. The last step is worded as below in both.
- **The keyring in Add bridge.** When register can't use the keyring, one line says so at the
  top of the first step, in failed red after circle-alert, and Continue tries again: absent
  "Armageddon can't reach the keyring, so it can't keep the bridge's token"; no_answer "The
  keyring didn't answer: unlock it, then Continue"; refused "The keyring refused to keep the
  bridge's token"; unreadable "The keyring gave back a token Armageddon can't read"; failed, or
  a value this build doesn't know, "The keyring couldn't keep the bridge's token". An
  `unavailable` with no keyring detail is the daemon stopping: "Armageddon couldn't add it".
- **Durations.** Under 10 s with one decimal ("0.4 s"); under a minute in seconds; under an
  hour "25 min"; then "1 h 9 min" (or "3 h"); from 48 h, "2 d".

| State | List line | Head line (under the page's title) | Add bridge, last step | Its action |
| --- | --- | --- | --- | --- |
| starting, command | ⟳ Starting | ⟳ Starting | ⟳ Waiting for {name} to connect… / This usually takes a few seconds | – |
| starting, URL | ⟳ Waiting for it to connect | ⟳ Waiting for it to connect | ⟳ Waiting for {name} to connect… / It connects once it has the token | – |
| starting, hello refused | ✕ Hello refused | ✕ Its hello was refused: {path}: {message} | ✕ Couldn't connect to {name} / Its hello was refused: {path}: {message} | Restart (page, command), Try again (last step) |
| ok, every scope fresh | ✓ 4 scopes, all fresh (1 scope, fresh; with none, Connected) | ✓ Connected, or ✓ {msg} | ✓ {name} is connected / Version 1.4.2 · acts as @zzz | – |
| ok, a scope stale | ◌ No complete scan for 25 min | the same | as ok | – |
| ok, a scope failing | ✕ 1 scope keeps failing (2 scopes keep failing) | the same | as ok | – |
| degraded | ◌ {msg} until 11:40, else Working partly | the same | as ok | – |
| needs_settings | ● Needs settings | ● {msg}, else Needs settings | ● {name} is connected / Version 0.3.1 · it needs its settings | Open settings (the last step's main button) |
| error | ✕ {msg}, else Not working | the same | ✕ Couldn't connect to {name} / {msg}, else It says it isn't working | Try again |
| stopped | – Off; the row dimmed, its switch off | – Off | – | – (the switch) |
| unreachable | ✕ Not answering | ✕ Not answering since 11:05 · {why} | ✕ Couldn't connect to {name} / It stopped answering | Try again |
| unreachable, token refused | ✕ Token refused | ✕ Refusing Armageddon's token since 11:05 | ✕ Couldn't connect to {name} / It refused Armageddon's token | Regenerate…, through its dialog |
| exited, hello refused | ✕ Hello refused | ✕ Its hello was refused: {path}: {message} | as starting, hello refused | as its exit |
| exited, a status, before hello | ✕ Stopped before it said hello | ✕ The program stopped before it said hello | ✕ Couldn't connect to {name} / The program stopped before it said hello | Try again |
| exited, a status, after hello | ✕ Stopped with status 2 | ✕ The program stopped with status 2 | ✕ Couldn't connect to {name} / The program stopped with status 2 | Try again |
| exited, status 75 | ✕ Another copy is running | ✕ Another copy of the program holds its folder | ✕ Couldn't connect to {name} / Another copy of the program holds its folder | – (it restarts by itself) |
| exited, status 78 | ✕ Not set up right | ✕ The program says it isn't set up right | ✕ Couldn't connect to {name} / The program says it isn't set up right | Restart (page), Try again (last step) |
| exited, a signal | ✕ Ended by signal 9 | ✕ The program was ended by signal 9 | ✕ Couldn't connect to {name} / The program was ended by signal 9 | Try again |
| exited, program not found | ✕ Program not found | ✕ Armageddon couldn't find {program} | ✕ Couldn't connect to {name} / Armageddon couldn't find {program} | Back, then Continue |
| exited, not allowed to run | ✕ Not allowed to run | ✕ Armageddon isn't allowed to run {program} | ✕ Couldn't connect to {name} / Armageddon isn't allowed to run {program} | Back, then Continue |
| exited, couldn't start | ✕ Couldn't start | ✕ Armageddon couldn't start {program} | ✕ Couldn't connect to {name} / Armageddon couldn't start {program} | Try again |
| exited, starting again | the line | the line · starting again at 10:41 (within a minute, · starting again) | as its exit | – (it restarts by itself) |
| exited, waiting for you | the line | the line | as its exit | Restart (page) |
| blocked, token missing | ✕ Token missing | ✕ Its token is gone from the keyring | ✕ Couldn't connect to {name} / Its token is gone from the keyring | Regenerate…, through its dialog |
| blocked, missing command secret | ✕ Secret missing | ✕ Secret missing. Edit the connection to replace or remove it. | ✕ Couldn't connect to {name} / Secret missing. Edit the connection to replace or remove it. | Edit… under Connection |
| blocked, no keyring (absent) | ✕ No keyring | ✕ Armageddon can't reach the keyring, so it can't read its token | ✕ Couldn't connect to {name} / Armageddon can't reach the keyring, so it can't read its token | – |
| blocked, keyring unreadable | ✕ Token unreadable | ✕ The keyring gave back a token Armageddon can't read | ✕ Couldn't connect to {name} / The keyring gave back a token Armageddon can't read | Regenerate…, through its dialog |
| blocked, keyring failed or unknown | ✕ Keyring failed | ✕ The keyring couldn't give its token | ✕ Couldn't connect to {name} / The keyring couldn't give its token | – |
| blocked, keyring locked (no_answer, refused or no detail) | ◌ Waiting for the keyring | ◌ Waiting for the keyring to unlock | ◌ Waiting for the keyring to unlock / It goes on by itself once the keyring opens | – |
| removing | ✕ Removal didn't finish | ✕ Removing it didn't finish | – | Remove, with no dialog: it was confirmed once |

**A refused hello.** The head shows the first problem. Without a path, only the message
follows “Its hello was refused”. The last step does the same for one problem. For several,
it says “Its hello was refused” and lists them all (up to five) once in mono above the log,
one per line. They wrap as plain text. The buttons stay in reach while the body scrolls.

**Not answering.** The head adds ` · {why}` when the daemon gives a reason. The words are
“it answered 500” (with the actual status), “nothing answers on its port”, “it didn't answer
in time”, “the connection broke”, “its answer wasn't valid” or “its answer was too large”.

**Restart.** If the new process exits or its hello is refused before it runs, the head's
words also appear 8 px below the actions, aligned to the right, in failed red with circle-x
14. They wrap at 13/18 and stay until the bridge runs, Restart is pressed again or the page
is left.

**The last step holds.** Once it says it couldn't connect, it stays so until a hello comes or Try again
is pressed, even while the daemon starts the program again on its own.

**Under the words, the last step shows the end of the log**: the bridge's last lines as they came, a
leading level word in its colour, then the app's line for how the program ended: `exited with
status 2 after 0.4 s`, `ended by signal 9 after 1 h 9 min`, or the system's own words when it
couldn't be started.

**Test** shows its result on the head line for 10 s: ✓ "Answered in 120 ms", or ✕ "Test
failed:" and why: "couldn't reach it", "no answer in time", "the connection broke", "it refused
the token", "it answered 503", "its answer wasn't valid", "its answer was too large". A bridge
that can't be called now: "Can't test it now".

**A URL bridge's token.** Its page's Connection has an *Access token* row, as step 2 draws it:
masked, *Reveal* and *Copy*, and under the group "Paste it into the bridge's settings.
Regenerate…". A command bridge's token is in its environment and never shown; *Regenerate…*
appears for it when the token is missing, unreadable or refused.

### A bridge's page

Its order, top to bottom: the head, Coverage, Settings, What it can do, Connection with its
actions, and Remove bridge…. `bridge-settings-full` draws all of it; Recent joins it with M4.
Every word below is the app's, except a bridge's own problem messages, shown as they came.

**Settings** is the form generated from the bridge's schema (protocol §14), Revert and Save
under it, and *Edit as JSON* folded below. A form not yet read says "Settings show once
Armageddon is running" with no daemon, else "{name}'s settings can be read once it's
connected".
- **Fields.** A list adds with "Add {singular}" (its title made singular: Projects, Add
  project), "Add" when it has none. A secret shows lock "Set" or lock-open "Not set", then
  *Replace…* and *Clear*; Replace… opens a masked field, "New value", and what is typed is sent
  once with Save, then dropped. A field the values leave out shows its default and isn't sent
  until it is set: an empty one has its default as its placeholder (else its first example),
  a switch, dropdown, checks or list shows the default's state.
- **Checked here,** under the field, in failed red with circle-alert: "Needs a value", "A whole
  number", "A number", "At least 3 characters", "At most 5 characters", "At least 0.5", "At most
  300 per minute" (with the field's unit), "At least 1 tag", "At most 2 tags", "Already in the
  list". A multi-select counts in its title's word as a list does, else "items". Patterns are
  left to the bridge.
- **The bridge's 422** puts each problem under its field; one the form can't place goes at the
  top, "{path}: {message}".
- **Save's other errors,** at the top: "{name} can't be reached, so nothing was saved", "{name}
  didn't answer in time. Its settings may have changed", "This app can't change settings",
  else "Couldn't save: {code}".
- **⌘S** when Save can't save brings the reason into view, 16 px under the bar: the first field
  with a problem, else the JSON's problem line. From inside the JSON, that line is already in
  view and nothing moves. A Save started while Save is out of view brings Save into view, where
  its spinner and then its answer show.
- **Bars** over the form, as `.banner`: rotate-cw "**Restart required** · the new base URL is
  used after a restart" (one field, by its title; with more, "the new settings are used after
  a restart"), with *Restart* for a command bridge; a URL bridge's says "…is used once {name}
  restarts where it runs", with no button. "**Changed elsewhere** · these settings changed
  while you were editing them", with *Reload*, which drops the edits; with no edits, the form
  reloads by itself.
- **Edit as JSON** shows the values in the form's order, coloured as code; a secret is
  "••••••••". Its problems: "Not JSON: {why}", "Not an object", "{key}: a secret is changed
  with Replace… or Clear, not here", "{key}: can't be changed", "{key}: not a value this field
  takes", "{key}: not a setting of {name}", and a value its field refuses, in the field's own
  words ("{key}: At most 60 min"). A key left out goes back to its default, and a group left
  with none of its keys is left out too. Folded shut, text that doesn't parse is dropped: the
  form keeps what was read before it.
- **Offline, or without the capability,** Save, Revert, Replace…, Clear, Restart and Reload
  are disabled; the form stays readable. Edits are the window's until Save: they outlive
  leaving the page, and go with the window.

**What it can do** has three rows from the hello, each its words joined by commas, the first
capitalised. *Reports*: its event kinds, in hello order, each once, mentions last; `test.*`
kinds left out, and a vendor kind as its id.

| Kinds | Words |
| --- | --- |
| message.dm | Direct messages |
| message.channel | Channel messages |
| message.thread_reply | Thread replies |
| message.mention, ticket.mentioned | mentions of @{handle} (Mentions, with no account) |
| ticket.created, assigned, transitioned, updated | Tickets |
| ticket.commented, change.commented | Comments |
| change.* | Merge requests (gitlab), Pull requests (github), else Changes |
| pipeline.* | Pipelines |
| deploy.* | Deploys |
| alert.* | Alerts |
| query.* | Query results |

*Can do*: its action labels. *Answers*: its request labels.

**Connection**: Mode (Command or URL); Program in mono, truncated; Version; Running, "Since
08:02", or for a URL bridge Last heard from.

**Review projects** appears for a bridge that answers `object` and `change.diff` and declares
`change.comment` with `change_head_sha`, or has connected projects. Each row shows the project
ref, local repository and *Disconnect*. *Connect a project…* asks for the exact *Project ref*
and the absolute path to a *Local bare repository*. Before *Connect*, show the bridge, project
and directory and say “Future review requests let Reviewer read files at the requested commit
and send their contents to the configured model.” *Disconnect* remains available when the
bridge is disabled. It asks “Stop future reviews for this project? Your local files will stay
where they are.” Both confirmations focus *Cancel* first.

**Alert investigations** on a Splunk bridge holds one saved search. Choose a watched scope
and enter the exact `splunk:search:<app>/<name>` ref, query, metric and unit. A matching alert
can check up to 30 minutes of observed data with 60-second samples and up to 50 results.
Show whether Investigator asks before searching. Slack is optional and starts with no draft.
*Review* shows the full query and any chosen channel and sender before *Save*. A draft still
needs approval. *Remove…* works even if the source or destination is unavailable. Both
confirmations focus *Cancel* first.

**Edit connection.** *Edit…* opens the Add bridge form with *Cancel* and *Save*. The bridge
id and mode stay fixed. A kept secret says "Kept". Type a replacement or remove the variable
to stop passing it to the command. Changing its name requires a new value. Removing a variable
leaves the bridge’s Settings alone. "A running command restarts. The new command receives any
secrets you keep." For a disabled command, "When you enable this bridge, the new command receives
any secrets you keep." A missing revision or unsupported edit leaves the connection read-only.

If Regenerate fails for a command, the daemon's recovery advice determines the words.
"Re-enter missing secrets in Edit connection, then regenerate the token." Or "Restore this
bridge’s keyring item. Removing and adding the bridge again deletes its settings and state."
The Remove dialog warns that removing this bridge deletes its settings, state and token.

**Show log** (command bridges, at the left of the actions) opens "{name} log": time with
milliseconds, level and message in mono, warn and error in their state colours. The daemon's
own lines take a level too. An anomaly is error, with its explanation capitalised. A secret
left out of its settings is warn. The rest are info, including "Ended the copy the last run
left (pid N)", "Another copy holds its folder (pid N)" (without the pid if unknown),
"Started", "Stopping (restart)", "Killed 5 s after it was asked to
stop", "Exited with status 2 after 0.4 s", "Ended by signal 9 after 1 h 9 min", "Starting again
at 11:40", "Couldn't start: {os_error}". A long line wraps, its time and level at its top; one
the daemon cut short ends with "…". Search marks every
match and says "2 of 3"; Enter and ⇧Enter move between them. Copy all copies what is shown.

**Add bridge's Open settings** opens the page with its first empty field that needs a value
focused.

## Frame index

<!-- frames -->

Each frame is `mock/png/<frame>.dark.png` and `mock/png/<frame>.light.png`, at 2×.

### P0 · Inbox

| Frame | Size | What it shows |
| --- | --- | --- |
| [`inbox`](mock/png/inbox.dark.png) | 1440×900 | Inbox · reply to Dana |
| [`inbox-countdown`](mock/png/inbox-countdown.dark.png) | 1440×900 | Inbox · a reaction counting down |
| [`inbox-edit`](mock/png/inbox-edit.dark.png) | 1440×900 | Inbox · editing the reply |
| [`inbox-empty-degraded`](mock/png/inbox-empty-degraded.dark.png) | 1440×900 | Inbox · empty, but two sources are behind |
| [`inbox-filter`](mock/png/inbox-filter.dark.png) | 1440×900 | Inbox · filter menu |
| [`inbox-full`](mock/png/inbox-full.dark.png) | 1440×900 | Inbox · reply to Dana, details open |
| [`inbox-linux`](mock/png/inbox-linux.dark.png) | 1440×900 | Inbox · Linux window controls |
| [`inbox-loading`](mock/png/inbox-loading.dark.png) | 1440×900 | Inbox · loading |
| [`inbox-many`](mock/png/inbox-many.dark.png) | 1440×900 | Inbox · 54 decisions, approving a group at once |
| [`inbox-more`](mock/png/inbox-more.dark.png) | 1440×900 | Inbox · the ⋯ menu, defer open |
| [`inbox-move`](mock/png/inbox-move.dark.png) | 1440×900 | Inbox · move a Jira ticket |
| [`inbox-mr`](mock/png/inbox-mr.dark.png) | 1440×900 | Inbox · comment on an MR line |
| [`inbox-mr-full`](mock/png/inbox-mr-full.dark.png) | 1440×1120 | Inbox · MR comment, details open |
| [`inbox-post`](mock/png/inbox-post.dark.png) | 1440×900 | Inbox · post in a channel, with a chart |
| [`inbox-quiet`](mock/png/inbox-quiet.dark.png) | 1440×900 | Inbox · all quiet |
| [`inbox-suggestion`](mock/png/inbox-suggestion.dark.png) | 1440×900 | Inbox · a suggestion (nothing leaves this machine) |
| [`inbox-triage`](mock/png/inbox-triage.dark.png) | 1440×900 | Inbox · one card at a time |

### P0 · Workstreams

| Frame | Size | What it shows |
| --- | --- | --- |
| [`workstream`](mock/png/workstream.dark.png) | 1440×900 | Workstream · PAY-42 Refund rounding |
| [`workstream-full`](mock/png/workstream-full.dark.png) | 1440×1300 | Workstream · PAY-42, the whole page |

### P0 · Bridges

| Frame | Size | What it shows |
| --- | --- | --- |
| [`bridge-add-1`](mock/png/bridge-add-1.dark.png) | 1440×900 | Add bridge · 1 of 2 Program (command mode) |
| [`bridge-add-2`](mock/png/bridge-add-2.dark.png) | 1440×900 | Add bridge · 2 of 3 Access token (URL mode) |
| [`bridge-add-3`](mock/png/bridge-add-3.dark.png) | 1440×900 | Add bridge · 2 of 2 Connected (command mode) |
| [`bridge-add-3-error`](mock/png/bridge-add-3-error.dark.png) | 1440×900 | Add bridge · 2 of 2 Couldn't connect (command mode) |
| [`bridge-add-3-waiting`](mock/png/bridge-add-3-waiting.dark.png) | 1440×900 | Add bridge · 2 of 2 Waiting for the bridge (command mode) |
| [`bridge-coverage`](mock/png/bridge-coverage.dark.png) | 1440×900 | Bridge · Splunk coverage (stale, with an overnight gap) |
| [`bridge-log`](mock/png/bridge-log.dark.png) | 1440×900 | Bridge · Slack log (command mode) |
| [`bridge-overview`](mock/png/bridge-overview.dark.png) | 1440×900 | Bridge · Slack (command mode, all fresh) |
| [`bridge-settings`](mock/png/bridge-settings.dark.png) | 1440×900 | Bridge · GitLab settings (a generated form) |
| [`bridge-settings-full`](mock/png/bridge-settings-full.dark.png) | 1440×2560 | Bridge · GitLab, the whole page (changed elsewhere) |
| [`bridges`](mock/png/bridges.dark.png) | 1440×900 | Bridges · list |
| [`bridges-empty`](mock/png/bridges-empty.dark.png) | 1440×900 | Bridges · none yet (first run) |

### P0 · Global

| Frame | Size | What it shows |
| --- | --- | --- |
| [`focus`](mock/png/focus.dark.png) | 1440×900 | Focus · an urgent card breaks through |
| [`notifications`](mock/png/notifications.dark.png) | 1440×900 | Notifications · after approving: toast and system banner |
| [`offline`](mock/png/offline.dark.png) | 1440×900 | Service offline · read-only last known state |
| [`palette`](mock/png/palette.dark.png) | 1440×900 | Command palette · searching "pay-42" |

### P1 · Board & Briefing

| Frame | Size | What it shows |
| --- | --- | --- |
| [`board`](mock/png/board.dark.png) | 1440×900 | Board · dragging PAY-57 into Doing |
| [`briefing`](mock/png/briefing.dark.png) | 1440×900 | Morning briefing (08:45) |
| [`briefing-eod`](mock/png/briefing-eod.dark.png) | 1440×900 | End of day (17:30) |
| [`ws-new`](mock/png/ws-new.dark.png) | 1440×900 | New workstream |

### P1 · Agents & Ask

| Frame | Size | What it shows |
| --- | --- | --- |
| [`agent-live`](mock/png/agent-live.dark.png) | 1440×900 | Agent session · Open live (you're driving) |
| [`agent-question`](mock/png/agent-question.dark.png) | 1440×900 | Agent session · Coder asks a question |
| [`agent-session`](mock/png/agent-session.dark.png) | 1440×900 | Agent session · Investigator asks permission |
| [`agents`](mock/png/agents.dark.png) | 1440×900 | Agents · sessions |
| [`ask-chat`](mock/png/ask-chat.dark.png) | 1440×900 | Ask panel · what am I blocking |
| [`ask-walkthrough`](mock/png/ask-walkthrough.dark.png) | 1440×900 | Ask panel · Walk me through (MR comment) |
| [`ask-working`](mock/png/ask-working.dark.png) | 1440×900 | Ask panel · working and streaming |

### P1 · Pins & Activity

| Frame | Size | What it shows |
| --- | --- | --- |
| [`activity`](mock/png/activity.dark.png) | 1440×900 | Activity · what happened |
| [`pins`](mock/png/pins.dark.png) | 1440×900 | Pins · live panels |
| [`pins-blocks`](mock/png/pins-blocks.dark.png) | 1440×1680 | Pin blocks |

A press on a pin only answers its agent. Anything it leads to comes as its own card.

### P1 · Settings

| Frame | Size | What it shows |
| --- | --- | --- |
| [`settings-appearance`](mock/png/settings-appearance.dark.png) | 1440×900 | Settings · Appearance |
| [`settings-attention`](mock/png/settings-attention.dark.png) | 1440×900 | Settings · Attention |
| [`settings-autonomy`](mock/png/settings-autonomy.dark.png) | 1440×900 | Settings · Autonomy |
| [`settings-general`](mock/png/settings-general.dark.png) | 1440×900 | Settings · General |
| [`settings-rules`](mock/png/settings-rules.dark.png) | 1440×900 | Settings · Rules and memory |

Add rule also says what it does: guide drafts, never send to a place a bridge declared, or
always ask for one kind at one scope.
A rule's history opens in place under its row, newest change first, with Undo on the newest.
A removed rule or memory stays in its place as "Removed", with Undo, until the page is left or
read again.

Appearance is System, Light or Dark. System follows the system's setting, and a choice re-themes
every open window at once.
General shows the app's version and the data folder, with Show in Files (Show in Finder on macOS).

### P1 · First run

| Frame | Size | What it shows |
| --- | --- | --- |
| [`first-run-1`](mock/png/first-run-1.dark.png) | 1440×900 | First run 1 · Welcome |
| [`first-run-2`](mock/png/first-run-2.dark.png) | 1440×900 | First run 2 · Add your first bridge (connected) |
| [`first-run-3`](mock/png/first-run-3.dark.png) | 1440×900 | First run 3 · Autonomy starts at Ask |

### Narrow & wide

| Frame | Size | What it shows |
| --- | --- | --- |
| [`narrow-ask`](mock/png/narrow-ask.dark.png) | 1024×680 | Ask panel at 1024×680 (over the card) |
| [`narrow-inbox`](mock/png/narrow-inbox.dark.png) | 1024×680 | Inbox at 1024 × 680 |
| [`narrow-workstream`](mock/png/narrow-workstream.dark.png) | 1024×680 | Workstream at 1024×680 (no sidebar) |
| [`wide-inbox`](mock/png/wide-inbox.dark.png) | 1920×1080 | Inbox at 1920 × 1080 · details beside the card |

### Sheets

| Frame | Size | What it shows |
| --- | --- | --- |
| [`dialogs`](mock/png/dialogs.dark.png) | 1440×900 | Confirmation dialogs |
| [`sheet-card-states`](mock/png/sheet-card-states.dark.png) | 1440×1720 | Card states |
| [`sheet-components`](mock/png/sheet-components.dark.png) | 1440×2020 | Components and their states |
| [`sheet-previews`](mock/png/sheet-previews.dark.png) | 1440×1720 | Action previews, every kind |

### Extras

| Frame | Size | What it shows |
| --- | --- | --- |
| [`app-icon`](mock/png/app-icon.dark.png) | 1440×900 | App icon |

64 frames, 128 PNGs.
