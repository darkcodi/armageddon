# Armageddon

A local, always-on engineering assistant written in Rust — native GPUI desktop app, background daemon, CLI, built-in bridges, and build tooling.

Armageddon connects to your tools through [Bridge Protocol v1](protocol/v1/SPEC.md) (with built-in bridges for **GitLab**, **Jira**, **Sentry**, **Slack**, and **Splunk**, plus any custom command or URL bridge). It triages incoming activity into **workstreams**, runs your plain-English **playbooks** with governed Claude Code agents, and puts **decisions** in front of you. **Nothing leaves your machine unless you approved that exact revision, payload, and preconditions** (or set an explicit autonomy policy for it).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/inbox.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/inbox.light.png">
    <img alt="Armageddon Decision Inbox showing a proposal ready for review and approval" src="docs/screenshots/inbox.light.png" width="100%">
  </picture>
</p>

## Why Armageddon

- **You decide; agents prepare.** Agents can read and propose actions, never execute them. The daemon's executor binds every approval to the exact RFC 8785 (JCS) payload hash, sender account, and preconditions — verifying live state (including cross-bridge checks via `POST /v1/check`) before sending, and never blindly retrying uncertain outcomes.
- **Plain-English playbooks & inspectable triage.** Incoming events pass through debounced, two-stage triage: mechanical noise is skipped first, then a batched model call evaluates open work and your enabled plain-English playbooks (`When` criteria + optional `Do` instructions, model, and per-playbook rate/concurrency/spend budgets). Every decision is inspectable in the **Event Triage Audit** panel and re-runnable with **Triage Replay**.
- **System-agnostic core & dynamic MCP tools.** Neither the core, daemon, agents, nor UI hardcode any external product. Bridges declare their metadata, read requests, write actions, and typed preconditions in `Hello`. Armageddon dynamically synthesizes `bridge_read__*` and `bridge_propose__*` MCP tools from those declarations, so adding a new bridge unlocks agent reads and approval-gated proposals automatically.
- **Stale-proposal detection & re-check.** Proposals carry provenance-checked preconditions and watched `depends_on` refs. When underlying state changes or a precondition fails, the proposal is marked stale and re-checked to either withdraw, draft an updated revision for fresh approval, or ask you.
- **The daemon owns everything.** `armageddond` runs as a per-user service (`systemd` on Linux, `launchd` on macOS) over SQLite and the OS keyring. The native GPUI app (`armageddon`) and CLI (`armctl`) are thin clients over a peer-credential-checked Unix socket; closing the app changes nothing.
- **Honest coverage.** A bridge that failed, disconnected, or lagged is always surfaced as behind or degraded — never shown as "nothing happened".

## Built-in Bridges

Armageddon ships five built-in bridges dispatched by `armctl bridge run <kind>` and selectable directly in **Settings → Bridges → Add bridge**, alongside any custom command or URL bridge:

| Bridge | Reads & Preconditions (`POST /v1/check`) | Proposed Actions | Auth |
| --- | --- | --- | --- |
| **GitLab** (`gitlab`) | MRs, diffs, threads, pipelines, search; `gitlab.exists`, `gitlab.head_sha` | `change.comment`, `change.approve` | Personal access token (OS keyring) |
| **Jira** (`jira`) | Issues, history/comments, search; `jira.exists`, `jira.ticket_status` | `ticket.comment`, `ticket.transition`, `ticket.assign` | Jira Cloud API token (OS keyring) |
| **Sentry** (`sentry`) | Issues, stack traces, activity, search; `sentry.exists`, `sentry.ticket_status` | `ticket.comment`, `ticket.transition`, `ticket.assign` | Sentry auth token (OS keyring) |
| **Slack** (`slack`) | Threads, search; `slack.exists`, `slack.not_replied_since`, `slack.thread_quiet_since` | `message.reply`, `message.send`, `message.react` | Claude Code `claude.ai Slack` connector (zero model turns)* |
| **Splunk** (`splunk`) | SPL search, table queries, surrounding logs, objects; `splunk.exists` | Read-only (monitoring & investigation) | Splunk token (OS keyring) |

\* The built-in Slack bridge requires no separate Slack API token; it embeds a small 100-line Claude Code plugin hook (`bridges/slack/mod/hooks/register.js`) to invoke six allowlisted `claude.ai Slack` MCP tools directly with zero model turns. Everything else in the repository is pure Rust.

## Tour

### Workstreams Board

Incoming messages, tickets, merge requests, and alerts correlate into workstreams organized into **Needs you**, **Doing**, **Waiting**, **Next**, and **Done**. Each card surfaces the single thing it waits on, any active agent, and inline Event Triage Audit & Replay inspection on timeline events.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/board.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/board.light.png">
    <img alt="Armageddon Workstreams Board" src="docs/screenshots/board.light.png" width="100%">
  </picture>
</p>

### Pins

Built-in live cards (**My MRs**, **Today**) sit alongside agent-owned pins (metric charts, plans, checklists, and interactive questions). When an agent finishes, its pin rests automatically with no amber indicator or active controls.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/pins.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/pins.light.png">
    <img alt="Armageddon Pins view" src="docs/screenshots/pins.light.png" width="100%">
  </picture>
</p>

### Playbooks & Governed Agents

Configure plain-English playbooks in **Settings → Playbooks** (from five starter presets — *Reply drafting*, *Code review*, *Alert investigation*, *Track my commitments*, and *Update linked ticket on fix* — or your own `When` / `Do` rules). Matching runs execute as governed Claude Code sessions (**Assistant**, **Drafter**, **Reviewer**, **Investigator**, **Coder**) with dynamic bridge MCP tools, concurrency and spend limits, OS sandboxing, explicit permission prompts, and embedded terminal takeover (`Open live`).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/agents.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/agents.light.png">
    <img alt="Armageddon Agents view" src="docs/screenshots/agents.light.png" width="100%">
  </picture>
</p>

### Rules & Memory

Set **hide**, **never**, **ask**, and **guide** rules (or accept rules Armageddon suggests after repeated dismissals) alongside personal memories — all versioned in SQLite with full history and undo. Correctness and security findings can never be hidden.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/rules.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/rules.light.png">
    <img alt="Armageddon Settings — Rules and memory" src="docs/screenshots/rules.light.png" width="100%">
  </picture>
</p>

## Architecture

```text
 built-in & custom bridges             armageddond (per-user service)                       clients
 ┌────────────────────────┐  push HTTP ┌─────────────────────────────────────────────────┐
 │ GitLab · Jira · Sentry │ ─────────▶ │ ingest → 2-stage triage (audit + replay)        │
 │ Slack · Splunk         │ events,    │             │                                   │  local API   ┌───────────────┐
 │ + custom v1 bridges    │ scans,     │         playbooks & workstreams ──▶ inbox       │ ◀──────────▶ │ armageddon    │
 │                        │ outcomes   │                                       │         │  (Unix sock) │ (GPUI app)    │
 │                        │ ◀───────── │ executor (POST /v1/check + idempotent dispatch) │              └───────────────┘
 └────────────────────────┘  actions,  │                                                 │
                             requests, │ agents (Claude Code; trait-backed)              │ ◀──────────▶  armctl (CLI)
                             /v1/check │   ⇅ dynamic bridge MCP + PreToolUse hook        │
                                       │ SQLite · OS keyring · isolated worktrees        │
                                       └─────────────────────────────────────────────────┘
```

### Workspace crates

| Crate | Purpose |
| --- | --- |
| [`crates/proto`](crates/proto) | Bridge Protocol v1 wire types (`Hello`, `POST /v1/check`, open preconditions), JCS canonical JSON, local API contract, and payload bounds |
| [`crates/core`](crates/core) | Synchronous domain logic, SQLite store & migrations, ingest, coverage, playbooks, per-event triage audit, rules, preconditions/staleness, and executor state machine |
| [`crates/bridge`](crates/bridge) | Daemon HTTP client for bridges and reusable Bridge SDK (server, `POST /v1/check`, durable outbox, idempotency journal) |
| [`crates/agents`](crates/agents) | `AgentRuntime` / `Inference` traits, Claude Code driver, two-stage triage, plain-English playbooks, dynamic MCP bridge tools, provenance verification, stale-proposal re-check, and sandboxed Git checkout/push |
| [`crates/daemon`](crates/daemon) | `armageddond` — bridge supervisor, HTTP ingest, local Unix-socket API, executor, scheduler, MCP server, triage/replay engine, and agent host |
| [`crates/app`](crates/app) | `armageddon` — native GPUI desktop application (Linux Wayland/X11 and macOS); never links `core` |
| [`crates/cli`](crates/cli) | `armctl` — CLI (`status`, `bridges`, `events`, `coverage`, `scan`, `service`, `doctor`, `bridge run`, `bridge mock`, `bridge check`) plus MCP and hook shims |
| [`bridges/*`](bridges) | Built-in Bridge Protocol v1 implementations (`gitlab`, `jira`, `sentry`, `slack`, `splunk`) dispatched by `armctl bridge run <kind>` |
| [`crates/term`](crates/term) | Embedded GPUI terminal (`alacritty_terminal` PTY) for live agent takeover |
| [`crates/desktop`](crates/desktop) | Platform integration (OS notifications, service files, desktop helpers) |
| [`crates/mock`](crates/mock) | Deterministic mock bridge engine and fixture scenarios |
| [`crates/check`](crates/check) | Bridge Protocol v1 conformance checker (15 protocol checks via `armctl bridge check`) |
| [`xtask`](xtask) | Pure-Rust build and release automation (`ci`, `mac-check`, `schemas`, `icons`, `install`, `bundle`) |

## Getting Started

### Prerequisites

- **Rust**: pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`1.100.1`, edition 2024, `clippy` and `rustfmt`).
- **OS**: Linux (Wayland or X11, Secret Service keyring) or macOS (Keychain).
- **Git ≥ 2.32.0**: required for isolated Git worktrees and `git.push` execution (verified at startup and by `armctl doctor --probe`).
- **Claude Code**: required to run live agent sessions and the built-in Slack bridge (`armctl doctor --probe` verifies your installation).

### Build & Verify

```sh
# Build the daemon, desktop app, and CLI
cargo build --locked

# Run the full local CI suite (fmt, schemas, icons, clippy, macOS clippy check, tests, cargo-deny)
cargo xtask ci
```

### Install & Run

```sh
# Linux: install binaries, systemd user unit, .desktop entry, and icons
cargo xtask install

# macOS: build Armageddon.app bundle and launchd agent
cargo xtask bundle

# Manage the background daemon service
armctl service install
armctl service status

# Verify your local environment (Git floor + Claude Code capabilities)
armctl doctor --probe
```

### Bridges & Local Testing

```sh
# Verify any bridge implementation against Bridge Protocol v1 (15 checks)
armctl bridge check --command "armctl bridge mock --scenario slack"

# Built-in and mock bridge options (normally launched by armageddond)
armctl bridge run --help
armctl bridge mock --help

# Inspect a running daemon
armctl status
armctl bridges
armctl coverage
armctl events search
```

## Documentation

- [`SECURITY.md`](SECURITY.md) — security invariants, trust boundaries, hardening controls, and vulnerability reporting
- [`protocol/v1/SPEC.md`](protocol/v1/SPEC.md) — normative Bridge Protocol v1 specification and JSON Schemas ([`protocol/v1/schemas/`](protocol/v1/schemas/))
- [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md) — architecture, invariants, milestones, and landing log
- [`docs/design/DESIGN.md`](docs/design/DESIGN.md) — UI design system, frames, and theme tokens
- [`docs/vision.md`](docs/vision.md) — product vision and core principles

## License

Armageddon is licensed under the [MIT License](LICENSE). The vendored `third_party/gpui_platform_linux` crate retains its upstream [Apache-2.0 license](third_party/gpui_platform_linux/LICENSE-APACHE).
