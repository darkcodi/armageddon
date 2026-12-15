# Armageddon: UI design brief

For the designer. Send this file together with the `reference/` folder next to it.

---

## TL;DR

- **What:** a native desktop app (Linux and macOS) for one software engineer. It watches the
  places where work arrives (Slack, Jira, GitLab, Splunk and more), has AI agents prepare the
  next step (a draft reply, a code-review comment, a fix, an investigation), and asks the user
  to **approve each outward action**. The user stays the decision-maker; the app does the
  legwork.
- **The heart of the product is the Inbox of decision cards** (§7.1). If you perfect one thing,
  perfect that.
- **What we need back:** high-fidelity mocks of the screens in §7, in dark and light themes,
  plus a component sheet and design tokens (§11). It will be rebuilt natively in Rust, so
  **PNG exports and written tokens are required**; code is not needed.
- **Constraints:** it is built with GPUI and the `gpui-component` library (a shadcn/ui-style
  component set). Design with those building blocks in mind (§4).

---

## 1. The product

### The loop

```
something happens            the app notices         an AI agent            you decide          the app acts
(Slack mention, Jira   ───▶  and files it under ───▶ prepares the    ───▶   approve / edit  ──▶  exactly that,
ticket, MR review,           a workstream            next step              / reject / defer     as you, then
Splunk alert…)                                       (draft, review,                             keeps watching
                                                      fix, findings)
```

### Promises the UI must make visible

1. **Nothing goes out without your approval of the exact thing.** Every outward card shows
   exactly what will be sent, where, and as whom ("Posts as @zzz in #team-payments").
2. **It is honest about what it can see.** If a source is down or behind, the UI says so. An
   empty inbox must never be mistaken for "all is well" when a source is broken.
3. **It respects attention.** Few, grouped, prioritized decisions; a focus mode; quiet when
   nothing needs you.
4. **You can always see why.** Evidence, sources and uncertainty, plus "Walk me through".
5. **You can look over an agent's shoulder** and step in.

---

## 2. Who uses it: a day with Armageddon

**Zed Ward (@zzz)**, a backend engineer on a payments team. Five or six things run in
parallel: Slack all day, Jira tickets, GitLab merge requests (MRs) to write and review, and an
on-call rotation with Splunk alerts.

- **08:45** Opens the laptop. A morning briefing: "While you were away: 31 events, 3 need you.
  Dana asked about PAY-42 at 18:20; the release is Thursday. The Splunk source had a 40-minute
  gap overnight."
- **08:50** Inbox:
  - Approves a drafted reply to Dana after changing one word.
  - Approves a code-review comment on MR !118.
  - Dismisses a low-value suggestion with "Don't bring me things like this".
- **11:05** A Splunk alert: checkout latency doubled right after a deploy.
  - An investigation card appears, and an agent asks permission to run a Splunk query.
  - Zed clicks *Allow once*. The agent finds the cause.
  - A new card proposes a message to #checkout-oncall with the numbers and a chart.
- **14:00** Focus mode for 2 hours. Cards keep collecting; only urgent things break through.
- **17:30** End-of-day summary: what got done, what waits on whom, promises due tomorrow.

---

## 3. Vocabulary

These are the words used in the UI.

| Term | What it is |
| --- | --- |
| **Workstream** | One piece of ongoing work ("PAY-42 refund rounding"). It ties together a Jira ticket, MRs, Slack threads and alerts. States: *Needs you, Doing, Waiting, Next, Done* |
| **Decision** (card) | Something the app asks you to decide. Two families: **outward actions** (post a reply, comment on an MR, move a ticket) and **internal suggestions** (start a workstream, adopt a rule) |
| **Action** | The outward thing a decision would do: "Reply in thread", "Comment on MR", "Move ticket" |
| **Event** | Something that happened in a source: a message, a comment, a pipeline failure, an alert |
| **Bridge** | A connection to one outside system (Slack, Jira, …), added and configured by the user. The app knows nothing about the system beyond its name; any system can be bridged |
| **Scope** | What a bridge watches: a channel, a search ("mentions of me"), a project, a saved query |
| **Coverage** | How current each scope is: *Fresh*, *Stale* (behind) or *Broken* (failing) |
| **Agent** | An AI worker doing one task for a workstream: *Reviewer, Investigator, Coder, Drafter*, and the *Assistant* you chat with |
| **Pin** | A small live dashboard panel ("My MRs", "On-call: checkout p95") |
| **Activity** | The feed of everything that happened that concerns you |
| **Rule** | A learned or explicit preference ("Don't bring me naming-only review comments") |
| **Autonomy level** | Per kind of action: *Ask* (default), *Countdown* (sends after N seconds unless cancelled), *Auto*, *Never* |
| **Commitment** | Something you promised someone ("Review by Thursday for Dana") |
| **Watch** | "Tell me when X happens" ("when Dana replies", "when the pipeline passes") |

---

## 4. Platform and constraints

- **A native desktop app**, on Linux (Wayland/X11) and macOS. Not web, not mobile. One main
  window.
- **Built with GPUI** (the UI framework of the Zed editor) and **`gpui-component`**
  (<https://gpui-kit.com>), whose look is close to shadcn/ui. It already provides:
  - **Layout**: sidebar, title bar, status bar, tabs, dock with resizable panels, sheet (side
    drawer), dialog, popover, hover card, tooltip
  - **Lists and data**: lists and virtual lists, data table (sortable, resizable columns), tree,
    accordion, collapsible, description list, group box
  - **Forms**: input, select, combobox, checkbox, radio, switch, slider, date and time picker,
    form layout, settings pages
  - **Content**: Markdown rendering, code highlighting, **diff viewer**, charts (line, bar, area,
    pie, sankey)
  - **Feedback**: badge, tag, avatar, progress, spinner, skeleton, notifications, alerts,
    keyboard hints (kbd)
  - **Commands**: a command palette
- Custom components are fine where we need them (the decision card, the coverage timeline,
  source badges), as long as they are made of boxes, text, icons, lines and simple charts.
  Avoid effects that only browsers do well: heavy blur or glass, video, complex gradients.
- **Theme tokens.** The library's theme is JSON with semantic colors:
  - base: `background`, `foreground`, `border`, `input`, `ring`
  - `primary`, `secondary`, `muted` and `accent` (each with a `foreground`)
  - `danger`, `success`, `warning` and `info` (each with a `foreground`)
  - groups: `sidebar.*`, `tab.*`, `table.*`, `list.*`, `title_bar.*`, `status_bar.*`
  - `chart.1`–`chart.5`
  - and also `radius`, `radius_lg`, the UI font, the mono font, the base font size, and shadows
    on or off

  Please express your tokens in those terms, plus our state tokens (§9).
- **Icons**: **Lucide** (<https://lucide.dev>) is built in. Name icons by their Lucide names.
  Custom icons should be 24 px SVG matching Lucide's stroke style.
- **Fonts** must be freely licensed (e.g. SIL OFL), because we bundle them on both platforms:
  e.g. Inter, Geist, IBM Plex Sans, plus a mono such as JetBrains Mono, Geist Mono or IBM Plex
  Mono. We need one UI family and one monospace family.
- **Light and dark themes** are both first-class. The app follows the system by default.
- **Window size**: design at **1440×900**. It must work down to **1024×680**: the sidebar
  collapses and the side panel becomes an overlay. Check 1920×1080 too.
- **Title bar**: drawn by the app.
  - On macOS, leave about 80 px at the top left for the traffic-light buttons.
  - On Linux, the app draws the window controls at the top right.
  - One design should work for both.
- **Motion**: modest. State changes, the countdown, cards arriving, toasts.
- **Accessibility**:
  - WCAG AA contrast
  - a visible focus ring on everything, since this is a keyboard-first app
  - never color alone for a state: always an icon or shape plus text

---

## 5. Look and feel

- **A calm, dense, professional tool.** Think Linear, Zed or Superhuman. Our sibling app
  *Armada* is in the references: we like its consistency, its amber "needs you" accents, the
  answer bar under an agent, its board with Decisions as the first column, and its pins.
- **Amber means "needs you", and only that.** It is used consistently: sidebar counts, card
  accents, the title-bar counter, permission bars. Nothing decorative is amber.
- **Trust through precision.** Exact payloads use the monospace font where it is code, and
  appear as they will look in the target system where they are messages. Every outward card
  names who it posts as and where.
- **Quiet when there's nothing to do.** An empty Inbox is a good, reassuring state: "Nothing
  needs you. Watching 4 sources — all fresh, last checked 2 min ago."
- **Keyboard-first.** Every main action has a shortcut, shown in tooltips and menus.
- **Density**: medium-high. A base size around 13–14 px, with fast-scanning lists.

---

## 6. App structure (the shell)

Our proposal. Improve it if you see a better arrangement.

```
┌──────────────────────────────────────────────────────────────────────────────────────┐
│ ● ● ●  Armageddon        [ ⌘K  Search or ask…            ]      ◐ Focus   ▲ 3   ☰ Ask │  title bar
├────────────────┬────────────────────────────────────────────────┬────────────────────┤
│ ▲ Inbox      3 │                                                │  ASK PANEL         │
│   Board        │                                                │  (the assistant;   │
│   Agents     2 │                 MAIN VIEW                      │   knows what is    │
│   Pins         │   Inbox · Board · Workstream · Agents · Pins   │   selected;        │
│   Activity   5 │   · Activity · Bridges · Settings              │   collapsible)     │
│   Bridges    ! │                                                │                    │
│ ────────────── │                                                │                    │
│ WORKSTREAMS  + │                                                │                    │
│ Needs you      │                                                │                    │
│  ▲ PAY-42 Refu…│                                                │                    │
│  ▲ Checkout p9…│                                                │                    │
│ Doing          │                                                │                    │
│  ● Billing min…│                                                │                    │
│ Waiting        │                                                │                    │
│  ◷ OPS-7 Rotat…│                                                │                    │
│ Next           │                                                │                    │
│  ○ PAY-57 Webh…│                                                │                    │
├────────────────┴────────────────────────────────────────────────┴────────────────────┤
│ ● Running · Slack ✓  Jira ✓  GitLab ⚠  Splunk ⚠ · 2 agents working · Focus off       │  status bar
└──────────────────────────────────────────────────────────────────────────────────────┘
```

| Part | Contents |
| --- | --- |
| **Title bar** | Search and ask (opens the command palette), focus-mode toggle (shows time left when on), the amber **needs-you counter** (click → Inbox), and the Ask panel toggle |
| **Left sidebar** | Navigation with counts. Below it, the **workstream list** grouped by state. Each row: state icon, title, a sub-line (what it waits on or what changed), source badges. A "+" to create one. Collapsible |
| **Main view** | The selected screen (§7) |
| **Ask panel** | A conversation with the assistant, aware of what is selected (§7.3). Toggles open and closed; an overlay at narrow widths |
| **Status bar** | The background service state, a health dot per bridge (click → Bridges), agents working, focus mode, "last checked" |

**Keyboard** (our proposal; refine it):

| Keys | Does |
| --- | --- |
| `⌘K` / `Ctrl+K` | Command palette |
| `G` then `I`, `B`, `A`, `P`, `V`, `S` | Go to Inbox, Board, Agents, Pins, Activity, Settings |
| `J` / `K` | Next / previous item |
| `A`, `E`, `R`, `D`, `X` | Approve, Edit, Reject, Defer, Dismiss |
| `W` | Walk me through |
| `⌘.` / `Ctrl+.` | Toggle the Ask panel |
| `/` | Search |

---

## 7. Screens

Priorities: **P0** must be in the first delivery, **P1** in the second, **P2** later.

### 7.1 Inbox (P0): the heart

**Purpose:** everything waiting for your decision, most important first. Get through it fast
and with confidence.

**Layout:**
- a list on the left (about 380 px) and the selected card in full on the right
- filters: *Needs you* · *Deferred* · *Hidden by rules* · *Decided* (history)
- related cards are grouped ("3 decisions · PAY-42")

**A list row** shows:
- a kind icon (reply, comment, move, approve, suggestion…)
- a title ("Reply to Dana in #team-payments")
- the workstream and a source badge
- its age
- urgency markers ("Dana waiting 2 h", "due today")
- a running countdown, if any
- a stale marker, if any

**The card, top to bottom:**

1. **Header**: the title; the kind ("Reply in thread"); the target with its source badge;
   **"Posts as @zzz"**; the revision ("v2"); the state.
2. **Exact action preview.** The most important block. It is drawn differently for each kind of
   action (§7.1.1) and can be edited in place.
3. **Why now**: one or two lines ("Dana asked 2 h ago; the release is Thursday").
4. **Summary**: what and why, briefly.
5. **Evidence**: a list of quoted messages, code locations (snippet), links to the ticket or MR,
   test results and numbers. Each has a source badge and opens the original.
6. **Uncertainty**: markers for verified and unverified claims, assumptions, and what wasn't
   checked.
7. **Risk and alternatives**: collapsed by default.
8. **Where it came from**: which agent and when, and from which events. "View agent session".
9. **Action bar**:
   - **Approve** (primary), Edit, Reject
   - Defer ▾ (1 h, tomorrow 9:00, until something happens), Dismiss
   - **Walk me through**
   - Investigate further (with a text field: "what should be looked into?")
   - Feedback ▾
   - a "Don't bring me things like this" option when dismissing or rejecting

**Two card families:**
- **Outward actions** (they post as you): the full anatomy, with an exact preview and
  "Posts as".
- **Internal suggestions** (nothing leaves the machine): "Start a workstream for PAY-57?",
  "Adopt rule: …?", "Stop watching #random?". They are lighter and need no "Posts as".

#### 7.1.1 Action previews (design each)

| Kind | Preview |
| --- | --- |
| Slack reply in thread | The last 2–3 messages of the thread (older ones collapsed), then **your reply as it will appear**, with your name and avatar |
| Slack message | The channel, then the message |
| Slack reaction | The message, then the emoji to add |
| Jira comment | The ticket header (key, summary, status), then the comment |
| Jira move | A status change "In Progress → In Review", with an optional comment |
| Jira assign | The assignee change |
| MR inline comment | File path and line, a 5–10 line code snippet with the line highlighted (diff context), then the comment. Shows the MR's current commit |
| MR comment or reply | The discussion so far, then the comment |
| MR approve | The MR header (title, branches, latest commit, pipeline status), then "Approve as @zzz" |
| Unknown kind (from a new bridge) | The payload as a clean key–value table |

Text that is Markdown is rendered, with a "show raw" toggle.

#### 7.1.2 Card states (design each)

| State | What the user sees |
| --- | --- |
| Pending | The normal card |
| Editing | An inline editor. "Saving creates version 3, which needs your approval" |
| Countdown | Auto-send is armed for this kind: "Sending in 0:24 — **Cancel**" |
| Sending | A progress indicator: "Sending to Slack…" |
| Sent | A done mark, "View in Slack", then it moves to *Decided* |
| Failed | What went wrong, and *Try again* (which needs a new approval) |
| Not sent: conditions changed | e.g. "Not sent: you already replied in this thread at 10:04" |
| Unknown | "Couldn't confirm whether it was posted. **Check in Slack** · Mark as sent · Mark as not sent" |
| Stale | "The MR has new commits since this was prepared. **Re-check** · Dismiss" |
| Expired | "The approval window passed before it could be sent" |
| Deferred, Dismissed | In their filters, with "until …" and "restore" |
| Hidden by a rule | Says which rule; "Show anyway" and "Edit rule" |

#### 7.1.3 Walk me through

A step-by-step explanation of a card. It opens in the Ask panel, attached to the card. For a
review comment the steps are:
1. what the MR changes
2. how it behaved before and after
3. where the problem is and when it matters
4. how it was found and what supports it
5. why the comment is worth posting

Each step expands. The user can ask follow-ups or click "Investigate further".

#### Inbox states

- empty, and the "all quiet" state
- loading
- **the background service offline**: a read-only view with a banner
- many cards (50+)
- **batch approve** for related cards, with every payload visible (P1)

---

### 7.2 Workstreams

#### Sidebar list (P0)

Described in §6. Rows need distinct icons per state.

#### Workstream page (P0)

| Section | Content |
| --- | --- |
| Header | Title, state, priority. Edit, Defer, Mark done, Archive |
| **Since you last looked** | 2–5 short bullets of what changed; reading them marks them seen |
| Waiting on | Who or what ("Dana's reply", "pipeline #456", "review from Sam"), each with its watch ("We'll tell you when Dana replies") |
| Commitments | "You promised Dana a review by Thu", with due dates; overdue ones stand out |
| Linked items | Chips for the Jira ticket, MRs, Slack threads and Splunk searches, each with live status (ticket status, MR state and pipeline) |
| Decisions | This workstream's pending cards, as a compact list |
| Agents | Who is working on it, with a one-line status each |
| Timeline | Events (messages, comments, pipeline results), **actions taken as you**, agent runs and decisions, newest first. Filter by type; noise collapsed |
| Notes | Free text by you or the agents |

#### Board (P1)

- Columns: **Needs you · Doing · Waiting · Next**, with *Done* collapsed.
- A card shows the title, linked chips, a "waiting on" line, an agents indicator and its count
  of decisions.
- Cards are dragged between columns.

#### New workstream dialog (P1)

Title, goal, links (paste a URL or "PAY-42"), priority.

---

### 7.3 Ask panel (P1): the assistant

- **One assistant.** You can ask, instruct or think aloud:
  - "What needs me?", "What am I blocking?", "Summarize since yesterday"
  - "Focus on MRs today", "Watch payment errors after the deploy"
- **It knows what is selected.** A context chip at the top shows what you are looking at (a
  card, a workstream), and answers are about that.
- **Messages can embed** compact decision cards and links to workstreams and events.
- **State changes are confirmed** with an undo chip: "Deferred 4 decisions until Monday ·
  Undo".
- **It never approves outward actions itself.** Approval happens only through the card's
  buttons.
- **States**: thinking (streaming text), working ("Looking at pay/api!118…"), error.
- **Walk me through** (§7.1.3) lives here.

---

### 7.4 Agents (P1)

**List** of sessions. Each shows:
- its role (Reviewer, Investigator, Coder, Drafter, Assistant) and its workstream
- its status: Working · **Needs you** (permission or question) · Idle · Done · Failed · Stopped
- its current activity ("Reading src/client.rs")
- elapsed time, and cost or tokens

**Session page:**

- **Header**: role, model, workstream link, status. *Stop*, *Interrupt*, **Open live**.
- **Transcript**, structured: the agent's text; tool calls as collapsible one-line rows with an
  icon and summary ("Read src/client.rs", "Ran cargo test -p billing — passed"); files changed
  shown as a diff.
- **Permission bar** (amber, at the bottom), when the agent wants to do something not
  pre-allowed:

  ```
  ▲ Investigator wants to run:  splunk search 'index=checkout earliest=-1h | stats p95(duration) by endpoint'
    [Allow once]  [Always allow in this workstream]  [Deny]  [Deny and explain…]
  ```

  See `reference/armada-agent-inline-question.webp`.
- **Question bar**: the agent asks something. Its choices are buttons, plus *Write…* and
  *Later*.
- **Message bar**: send the agent a note, or attach a file.
- **Open live**: an embedded terminal shows the actual agent session (a text interface). A
  banner says "You're driving this session — Armageddon paused it", with **Hand back**. Design
  it as a split or full-height pane.

**States**: none running (show recent ones), long transcripts, failed (error and Retry).

---

### 7.5 Pins (P1)

- **A grid of live panels**, each a small dashboard made by an agent or from a template.
- **The panel header**: title, owner (an agent, or you), "updated 3 min ago", and a menu
  (collapse, full width, refresh, remove).
- **A panel waiting for you** (an unanswered question, an unapproved plan) is marked amber.

**Block library.** Pins are assembled from these blocks; design each one:

| Block | Notes |
| --- | --- |
| Stat | Label, a big number, an optional change ("▲ 12%") |
| Progress | A bar with "14 of 22" |
| List | Items with status icons and an optional side note |
| Table | Sortable, compact |
| Chart | Line, bar or area, with an optional threshold line |
| Facts | Key–value pairs |
| Text | Markdown |
| Section | A titled, collapsible group |
| Button, Text field | For notes and commands to the agent |
| Choice buttons | A question with options; becomes "You chose X" after a click |
| Checklist | Tickable items |
| Status pills | A row of small states |
| Image | A picture with a caption |

**Pins to show in mocks:**
- **My MRs**: a table of MR, pipeline, approvals, waiting on
- **On-call: checkout p95**: a line chart with its threshold, the current value as a stat, and
  the last alert
- **Sprint 48**: progress and a burndown line
- **Today**: a checklist
- a **decision pin**: two questions with choice buttons
- a **plan pin**: steps, with *Approve* or *Ask for changes*

See `reference/armada-pins.png`.

---

### 7.6 Activity (P1)

- **A feed of everything that concerns you**:
  - actions sent as you, decisions made
  - agents finished or failed
  - bridge health changes, rules applied
  - notable events
- **Each item shows** an icon, what happened, who (you, an agent, or a person in the source),
  the source, when, and its **current state** ("sent", "answered by Dana").
- **Marks**: new, seen, archived. Filter by kind. Grouped by day. A preview pane for the
  selected item.

See `reference/armada-activity.webp`.

---

### 7.7 Bridges (P0)

This is where the user connects outside systems, similar to how apps manage plug-ins or MCP
servers.

**List.** Each row shows:
- a source badge and name
- its mode (*Command*: the app runs it; *URL*: it runs on its own)
- its state: *OK · Degraded · Needs settings · Error · Unreachable · Starting · Stopped*
- a one-line status ("Rate-limited until 10:40")
- its version
- a summary of scope freshness ("3 fresh · 1 stale")
- an enable switch

Plus **+ Add bridge**.

**Add bridge** (a dialog or a few steps):
1. Name and mode. For *Command*: program, arguments (a list), environment variables (key–value,
   each can be marked secret), working folder. For *URL*: the address.
2. **The access token**: masked, with Reveal, Copy and Regenerate (for URL mode the user copies
   it into the bridge).
3. "Waiting for the bridge to connect…", then success (a summary of what it can do) or an error.

**Bridge page** (tabs or sections):

| Section | Content |
| --- | --- |
| Overview | State, status line, version, **"Acts as @zzz"**. *Test*, *Scan now*, *Restart* (command mode), enable or disable, *Remove* |
| **Settings** | **A form generated automatically from what the bridge declares.** It must look good with any combination of fields: text, **secret** (write-only: shows "set" or "not set", *Replace*, *Clear*), number, switch, dropdown, multi-select, editable list of strings, multi-line text, grouped sections, and a raw-JSON editor as a fallback. Field errors come from the bridge. *Save*, plus a "changed elsewhere — reload" state and a "restart required" notice |
| **Coverage** | One row per scope: label, kind, how often it is scanned, the last complete scan, the state (*Fresh / Stale / Broken*), events in 24 h, late events. Plus **a coverage timeline** per scope over the last 24 h, showing complete, partial and failed stretches and **gaps**. This is a key custom visual: it is where "honest about what it can see" is shown |
| What it can do | The kinds of events it reports, the actions it can perform, the requests it answers |
| Recent requests and results | Recent requests (kind, asked by, status, duration) and sent actions (sent, failed, unknown; with links) |
| Log | Command mode only: a monospace scrolling log with search and copy |

**States**:
- **no bridges yet** (first run): explain what a bridge is, with *Add bridge*
- needs settings (it needs the user, so amber is right here)
- error, unreachable, stopped

---

### 7.8 Settings

Uses the library's settings-page pattern.

| Section | Priority | Content |
| --- | --- | --- |
| **Autonomy** | P1 | A table of action kind × scope → level: *Ask · Countdown (N s) · Auto · Never*. Everything starts at *Ask*. Overrides can be added ("Reply in #team-payments → Countdown 30 s"). Clear warnings when an outward action is set to Auto |
| **Rules and memory** | P1 | **Rules**: text, scope, origin ("you said" or "learned from your feedback"), times applied, enabled switch, history and undo. **Memory**: "Prefers short Slack replies", with its origin; edit and delete. Suggested rules arrive as Inbox cards |
| **Attention** | P1 | Working hours; focus-mode defaults and what may break through (e.g. alerts of high severity, DMs from chosen people); OS notifications per kind; briefing times |
| Agents | P2 | The model per role, budgets, how many run at once |
| Appearance | P2 | Theme (system, light, dark), density, text size |
| General | P2 | Background service status, data location, retention |

---

### 7.9 Briefing (P1)

- **Two variants**: morning ("While you were away") and end of day.
- **A readable page** that opens as a sheet the first time the app is opened each day.
- **At the top**: headline numbers (needs you, new events, coverage gaps).
- **Sections**: Needs you · Changed in your workstreams · Promises due · Waiting on others ·
  Sources with gaps. Every item links to where it lives.

---

### 7.10 Global elements

| Element | Priority | Notes |
| --- | --- | --- |
| **Command palette** | P0 | Search everything (workstreams, decisions, events, people, refs like "PAY-42" or "!118"), run commands ("Focus for 2 h", "New workstream", "Add bridge", "Go to …"), and hand a question to the assistant |
| **Notifications** | P0 | OS notifications for "needs you" (title plus one line; a click opens the card). In-app toasts for results ("Reply posted in #team-payments · View") |
| **Focus mode** | P0 | Turned on with a duration. The title bar shows "Focus · 1 h 32 m left". Cards keep collecting; urgent ones break through with a distinct look |
| **Service offline** | P0 | "Armageddon's background service isn't running — **Start**", over a read-only view of the last known state |
| Search results | P1 | Full-text search over events, with filters (source, kind, person, date) |
| First run | P1 | Welcome → add your first bridge → autonomy starts at "Ask for everything" → done. Three steps at most |
| Dialogs | P1 | Confirmations: remove bridge, regenerate token, set an outward kind to Auto |
| Tray or menu-bar icon | P2 | The needs-you count; Open, Focus, Quit |

---

## 8. Components to design

- **Source badge**: generic for any system. The app knows only a name such as "slack" or
  "jira", so design a monogram-and-color scheme. Room for a real logo later.
- **Ref chip**: "PAY-42", "pay/api!118", "#team-payments thread", "checkout p95 alert", with a
  status dot.
- **Person chip and avatar**, with initials as a fallback.
- **State badges** for workstreams, decisions, agents, bridges and scope freshness.
- **The needs-you counter.**
- **The decision list row**, the **decision card**, and **action previews** for each kind
  (§7.1.1).
- **The countdown** control.
- **Evidence items**: quoted message, code snippet, link, metric with a mini chart.
- **Verified / unverified** markers.
- **Timeline items** (one variant per type).
- **The coverage timeline** bar.
- **Agent pieces**: tool-call row, permission bar, question bar.
- **The pin block library** (§7.5).
- **Settings form fields**, including the secret field.
- **Empty states**: friendly and simple. Small illustrations are optional.
- **Keyboard hints**, toasts, and banners (info, warning, error, offline).

---

## 9. States and colors

| Meaning | Used for | Color |
| --- | --- | --- |
| **Needs you** | Pending decisions, permission requests, questions, bridges needing settings, unknown outcomes | **Amber. Reserved for this** |
| Working | Agents running, actions sending, scans in progress | The accent (e.g. blue) |
| Good | Sent, fresh, OK | Green |
| Waiting | Waiting on others or on an outside event | Neutral, with a clock icon |
| **Degraded / stale** | A stale scope, a degraded bridge, a partial scan | **Must be clearly different from amber**: your call how (another hue, an outline, hatching) |
| Failed / broken | Failed actions, broken scopes, errors | Red |
| Quiet | Done, dismissed, archived | Muted |

Please deliver these as tokens, each with `background`, `foreground` and `border`, for light and
dark: `state.needs_you`, `state.working`, `state.good`, `state.waiting`, `state.degraded`,
`state.failed`, `state.quiet`.

---

## 10. Sample data for mocks

Please use realistic content like this, not lorem ipsum.

**People**: Zed Ward (@zzz, the user), Dana Kim (@dana, product manager), Sam Patel (@sam,
engineer), Priya Nair (@priya, site reliability), Marco Rossi (@marco, engineer).

**Bridges**

| Bridge | State | Scopes |
| --- | --- | --- |
| Slack | OK | #team-payments, #checkout-oncall, DMs, mentions of @zzz: all fresh |
| Jira | OK | Projects PAY and OPS: fresh |
| GitLab | **Degraded**: "Rate-limited until 10:40" | pay/api, pay/web |
| Splunk | **Stale**: "No complete scan for 25 min" | Saved searches checkout-p95, payments-5xx |
| Confluence | **Needs settings** | (none yet) |

**Workstreams**

| Workstream | State | Details |
| --- | --- | --- |
| PAY-42 Refund rounding | Needs you | Jira PAY-42 (In Progress); MR pay/api!123 (pipeline passed, 1 of 2 approvals); a Slack thread where Dana asks about it; promised Dana "before Thursday's release" |
| Review: pay/api!118 retry budget | Needs you | Review requested by Sam 26 h ago; the reviewer agent found 1 issue and held 2 nitpicks back |
| Checkout latency after v2.31.0 | Needs you | Splunk alert: p95 went from 420 ms to 910 ms at 11:02, 4 min after v2.31.0 reached production; the investigator agent is waiting for permission |
| Billing: move to minor units | Doing | MR pay/api!120: pipeline failed (`test_proration`); the coder agent is preparing a fix |
| OPS-7 Rotate staging certificates | Waiting | Waiting on Priya's reply since yesterday |
| PAY-57 Refund webhook retries | Next | Just assigned to you by Dana |

**Inbox cards**

1. **Reply to Dana in #team-payments** (Slack reply).
   - Thread: Sam: "Release is Thursday, anything blocking?" · Dana: "@zzz can you look at
     PAY-42 before the release?"
   - Draft: "Yes, I'm on PAY-42 now. The rounding fix is in pay/api!123 and I'll have it
     reviewed by Wednesday end of day."
   - Why now: Dana asked 2 h ago; the release is Thursday.
2. **Comment on pay/api!118 at `src/client.rs:118`** (MR inline comment).
   - Comment: "The retry loop in `PaymentClient::charge` has no upper bound when the budget is
     refilled concurrently. Could we cap attempts at `max_retries` regardless of the budget?"
   - Evidence: the loop's code; `tests/retry.rs` only covers one thread.
   - Unverified: the concurrent refill wasn't reproduced.
3. **Move PAY-42 to In Review**, with the comment "Fix in pay/api!123." (Jira move).
4. **Post in #checkout-oncall** (Slack message):
   - Message: "Checkout p95 rose from 420 ms to 910 ms at 11:02, 4 min after v2.31.0 reached
     prod. Top contributor: /payments/authorize. Suggest rolling back v2.31.0; I'm checking
     the DB pool change in !121."
   - Evidence: a Splunk chart.
5. **Start a workstream for PAY-57?** (internal suggestion; Accept / Not now).
6. **Suggested rule** (internal): "You dismissed 5 naming-only review findings this week. Stop
   bringing these? Correctness and security findings will still be shown."
7. A **countdown** example: "👀 reaction on Priya's deploy message — sending in 0:18 · Cancel".

**Agents**

| Agent | State | Activity |
| --- | --- | --- |
| Reviewer · pay/api!118 | Done | 4 min, 1 finding |
| Investigator · Checkout latency | **Needs you** | Permission request (the Splunk search in §7.4) |
| Coder · Billing minor units | Working | "Running cargo test -p billing" |
| Assistant | Idle | |

**Pins**: as listed in §7.5. **Activity**: "Reply posted in #team-payments", "pay/api!120
pipeline failed", "Splunk is stale", "You dismissed 'Rename `amt` to `amount`'", "Rule applied:
2 findings hidden".

---

## 11. What to deliver

1. **P0 screens in dark and light at 1440×900:**
   - the shell (title bar, sidebar, status bar)
   - the Inbox with **every action-preview variant** and **every card state**
   - the workstream page
   - Bridges: list, add, and the bridge page with the settings form and coverage
   - the command palette, notifications, focus mode, the offline state
2. **P1 screens in at least one theme (both is better):**
   - Board, the Ask panel with Walk me through, Agents with the permission bar and the live
     terminal
   - Pins with the block library, Activity
   - Settings: Autonomy, Rules and memory, Attention
   - the Briefing, First run
3. **Narrow-window variants (1024×680)** of the Inbox and the workstream page.
4. **A component sheet**, with each component's states: default, hover, pressed, focused,
   disabled, loading.
5. **Tokens**: colors for each mode, named as in §4 and §9; a type scale (family, sizes,
   weights, line heights); a spacing scale; radii; shadows (if any). **JSON or a Markdown
   table**.
6. **An icon map**: Lucide names per place, plus any custom SVGs.
7. **A keyboard map**, final.
8. **Short notes on behavior** where a picture isn't enough: the countdown, edit creating a new
   version, handing a live terminal back, dragging on the board.

**Format.**
- **PNG exports at 2× of every frame are required**, and the tokens must be in text (JSON or
  Markdown). The implementation works from those directly.
- A Figma link is welcome on top.
- An HTML/CSS mock is acceptable as a visual reference, but it won't be shipped.

**Not needed**: production code, a marketing site. An app icon proposal is a nice extra.

---

## 12. Out of scope

Mobile or web versions, several users, remote servers, a tutorial beyond the three-step first
run, and Armada's "fleet of ships" picture (it's in the references for flavor only).

---

## 13. Where we want your opinion

1. **Structure**: is a sidebar (nav plus workstreams), main view and Ask panel right? Or
   something else?
2. **The Inbox**: list and detail, or a one-card-at-a-time "triage" mode as in Superhuman?
   Perhaps both?
3. **Telling "stale" apart from "needs you"** without diluting amber.
4. **Long exact payloads** (multi-paragraph replies, code) that stay readable without giant
   cards.
5. **Generic source badges** for systems the app has never heard of.
6. **Where the Ask panel goes** in narrow windows.

---

## 14. References

These are in `reference/`, next to this file.

| File | What it shows | Why it's here |
| --- | --- | --- |
| `armada-agent-inline-question.webp` | A question shown as buttons under an agent's terminal | The pattern for our permission and question bars |
| `armada-board.png` | A board whose first column is Decisions, with an amber "1 decision for you" | Decisions-first; amber as the attention color |
| `armada-pins.png` | Agent-built panels: stats, progress, lists, a burndown chart, a note field with buttons | The pin concept and blocks |
| `armada-activity.webp` | An activity feed with a preview pane | Feed layout |
| `armada-fleet.png` | Agents drawn as ships | Flavor only; not in scope |
| `jarvis-decisions.png` | An earlier prototype's decision card: exact action, why now, evidence | **The content is right; the visuals are what we want improved** |
| `jarvis-chat.png` | The same prototype's chat with inline cards | Shows a mistake to avoid: raw JSON in the UI |

The Armada images are screenshots of the open-source Olo project (MIT licence), included for
reference only. The Jarvis images are from our own earlier prototype.
