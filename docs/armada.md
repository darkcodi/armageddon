# Olo Agent Armada: overview

Source: `../olo` (the Olo desktop monorepo, `benmyles/olo`). Armada lives in `apps/armada`
(GUI), `apps/armadad` (daemon + `oa` CLI), `crates/armada-*` and `tools/armada-elevation`.
The fullest reference is `.claude/skills/olo-agent-armada/SKILL.md` (117 KB). The product page
is `website/armada/index.html`. Read on 2026-12-15.

## What it is

A **persistent multi-agent fleet manager**. It runs Claude Code, Codex, Antigravity and Pi as
long-lived **agent trees** (a lead plus the workers it spawns) on your own machine or a Linux
server. It keeps them working while you're away and puts every terminal, board, panel and
approval in one native desktop window. It is a beta, MIT-licensed, and ships with Olo Desktop
and as a standalone x86_64 Wayland AppImage.

It is an **orchestration cockpit for coding agents**. It does **not** watch Slack, Jira, CI or
alerts by itself. Proactivity comes from the agents you instruct: a lead agent loops on
`oa wait`, and "Keep It Going" nudges idle agents.

## Shape

| Piece | What it is | Size |
| --- | --- | --- |
| `olo-armadad` | Host daemon (systemd service, dedicated `olo-agent-armada` account). Owns agents, PTYs, jobs, events, board, pins, vault, files | `apps/armadad` about 19k lines + `armada-core` about 100k |
| `oa` | CLI for people **and agents**. Every app action has an `oa` verb, every verb has `--json` | in `apps/armadad` |
| `olo-armada` | Desktop client, multi-host and multi-user | `apps/armada` about 89k lines |
| `armada-proto` | Wire protocol, event types, pin kinds (JSON shape and view per kind) | about 13k lines |
| `armada-pty` | PTY sessions, per-run init, process trees, stats | about 4.5k lines |

About **225k lines** in total. The UI is built on **Olo's own toolkits** (`olo-kit`,
`olo-interface`, a BeOS-inspired kit), Olo Terminal's engine (`olo-rex-term`, `olo-rex-vt`),
`olo-theme`, `olo-folder-view` and others. Transport: **QUIC with post-quantum TLS**,
bootstrapped over SSH (falling back to SSH tunnelling), with pinned host keys. The daemon
**hot-upgrades in place** (SIGURG handoff) without stopping agents or closing terminals.

## Features

### Hosts and setup
- "Set Up New Host…" takes an SSH address, inspects the server, previews every command, and
  waits for approval. It creates the dedicated account, installs the daemon and `oa`,
  optionally enables rootless podman, and can update the host later.
- Several hosts per app ("This Computer", build servers…). Auto-reconnect on network changes.
- **Multi-user**: several people connect to one host; presence is shown on agents (`oa who`).
  Every action is attributed to a person or an agent.
- Port forwarding from the host to a person's machine. Temporary **sudo elevation** of one run,
  granted by a person.

### Projects, agents and trees
- A **project** (tree) is a name plus a folder on the host, with one **lead** and child agents.
  It can be reproduced from a TOML manifest (`oa tree create/export`).
- Supported harnesses: `claude`, `codex`, `agy` (Antigravity), `pi`, plus `command` (any
  supervised program in a PTY). Agents run as **live interactive TUI sessions in PTYs**, not
  headless runs.
- Lifecycle: start, stop, prune, and tree up/pause/drain/restore (filtered by tag, provider or
  account; swap to a backup account on quota exhaustion).
- **Verified resume**: before talking to a resumed agent, Armada proves the conversation id
  from the harness's own hook or record. A mismatch is flagged. Forks open **read-only**
  until adopted. Sessions can be imported from another home.
- Change harness or model live, with a handover note and transcript paths.
- Per-agent settings: model, effort, tags, env, denied tools, Full Permissions, Token Pool,
  account MCP connectors on or off.
- **No sandbox by design**: agents run as the dedicated account; the harness's own auto mode
  is the guard.

### Talking to agents
- Message bar per agent, with attachments and message-history cycling. Messages carry a
  daemon-stamped sender line ("[Message from ben, a person, …]").
- Delivery through the harness's own hooks for Claude Code (at tool end, turn end or idle
  wake), or typed safely: only into an empty field, never over a half-typed draft. Undeliverable
  messages are queued with a reason (`kept_because`).
- **Reminders**: standing instructions re-given after every context compaction.
- **Keep It Going**: nudge an idle agent after N minutes of quiet, up to M times, then rest.
- Send keys (Esc, Ctrl-C, arrows, F-keys), compact, set effort.

### Approvals and questions: inline
- Approval prompts and questions are read from the harness's hooks (or its screen) and shown
  as a panel under the terminal, with buttons ("Monday", "Friday", "Write…", "Later";
  Allow Once, Always Allow, Deny).
- **Auto Approve**: an optional countdown (0–120 s) shown over the terminal that a person can
  stop. **Allow rules** in the manifest. Dangerous choices (mode changes, folder trust, Full
  Permissions) are reserved for a person.
- `oa approve` / `oa answer` let a lead agent answer its children's boxes.

### Leads and orchestration
- `oa wait`: the lead's loop. It blocks until a child finishes a turn, asks something or
  exits, and returns its last words in full. No polling.
- `oa watch`: a durable event inbox with a cursor. Standing approvals come first, then
  events: about 30 kinds (`approval_needed`, `agent_idle`, `job_finished`, `board_updated`,
  `resume_mismatch`, …).
- `oa send`/`tell` with tags, delivery receipts and relayed-from-person.
- Cross-project lead-to-lead messages.

### Status board (Status tab)
- Sections: **Decisions (for the owner)**, **Blocked**, **Doing**, **Next**. Both agents
  (`oa board add/move/rm`) and people edit it.
- Views: **List**, **Board** (four columns, drag and drop), **Fleet** (an animated
  map of the tree: each agent a ship, sails up while working, messages animate between ships,
  dashed lines for dependencies, an amber ring on anyone waiting for you, a harbour with Vault,
  Token Pool and Jobs crane), **Jobs**, **Ports**.
- A header count shows "N decisions for you · N blocked".

### Agent Pins: agent-built native panels
- An agent defines a **view** (a tree of blocks: stat, progress, list, table, chart, text
  field, button, sections…) once and pushes **data** JSON as often as it likes. The app renders
  pins with native themed widgets. Button presses and form input go back to the owning agent
  as events.
- **Kinds** (the host builds the view from data alone): `progress`, `tracker`, `report`,
  `decision` (questions with choice buttons), `plan` (approve or ask for changes), `alert`,
  `job`, `checklist`, `files`, `team`. Data is validated against the kind's schema.
- A pin that waits on the person (an unanswered decision, an unapproved plan) is counted in
  amber, with one Activity item and one desktop notification. Pins can be collapsed, made
  wide, and carry pictures and files.
- Examples from the docs: a standup pin, a burn-down chart with a sprint picker, release
  checklists.

### Activity
- One feed of what concerns you: files sent, pins changed, approvals, questions or decisions
  asked, agents stopped on failure or out of quota, jobs failed or ended, and what each person
  did. Each item shows where it stands now ("answered by sam").
- New/seen/archive marks per person, filters, sorting, and a preview pane (images and text) for
  files.

### Jobs, slots and locks
- `oa job run`: daemon-owned commands that outlive a turn, on their own PTY, with kept logs.
  The requester is told when a job ends. A job "**asking**" for input (a password, a
  confirmation) is detected and surfaced; it can be answered or rerun.
- **Slots** (N places, FIFO) for heavy commands shared between agents, and **locks** for
  one-at-a-time work (landing on main, a port).

### Files both ways
Paste or drop files into an agent's terminal and they land in its folder. Agents send files
back (`oa file send`) with a note, and you save them locally. A **file manager** browses the
host's home live.

### Vault, providers, integrations
- **Vault**: per-project secrets, shared only as chosen (timed sharing). SSH keys are used
  through the run's SSH agent and never read out. Release-signing grants. Import from
  1Password or Olo Passwords. Runs in its own isolated system account.
- **Providers / Token Pool**: a host-side proxy sharing Claude and ChatGPT subscriptions across
  agents. Direct sign-in per harness, with auto-restart and resume of live agents.
- **Integrations tab**: manage **MCP servers per project** (`oa mcp add/test/enable`, secrets
  from Vault fields, per harness) and **skills** (import, update, reload). The account's own
  connectors (Slack, Calendar…) are off for agents unless a person enables them.

### Agent Screens (out of scope for us)
Headless, software-rendered Olo desktops with Chrome for agents to drive GUIs. You can watch
them live, take control, and scrub recordings.

### Terminal UX
Olo Terminal's engine: themes, inline images, scrollback, copy and paste, local echo over slow
links, a lock to stop accidental typing, and Super+click on `path:line` to open the file.
Plain shells can be opened beside agents.

## Strengths to keep
1. **Polished, dense, native UI** with a consistent visual language: tabs with badges, amber
   for "needs you", inline answer panels, board, fleet, pins.
2. **A daemon that owns everything**, so the UI is just a client. Agents survive closing the
   app, losing the network, or upgrading the daemon.
3. **Live, steerable agent sessions**: watch the terminal, type, answer inline, take over.
4. **Agent Pins**: agents build live, interactive dashboards for you, a powerful general
   mechanism.
5. **One status board shared by humans and agents**, with Decisions as the first column.
6. **Activity feed** as the single "what concerns me" list, with per-item current state.
7. **The CLI as the agent API** (`oa`, with `--json` everywhere), harness-agnostic and taught
   by a skill.
8. Jobs, slots and locks, Vault, and per-project MCP management.

## Weaknesses / gaps (for our purposes)
1. **Not aware of the outside world**: no Slack, Jira, GitLab, CI or alert scouts, no
   correlation, no workstream model beyond the board.
2. Its "decisions" are agent-raised items. There's no versioned proposal, exact-payload
   approval or exactly-once executor for external writes; agents act directly with full account
   rights.
3. **No sandbox**: safety relies on the harness's auto mode and a dedicated account.
4. **Tied to Olo**: its own UI kit, terminal and Wayland-only standalone build (no macOS or
   Windows). It can't be lifted out cheaply.
5. Enormous complexity, much of it spent on **TUI screen-reading** of four harnesses (menus,
   dialogs, quota screens, update prompts) and on multi-user and remote hosting.
6. Proactivity depends on keeping LLM agents running and looping, which costs more than
   deterministic polling.
