# Armageddon

A local, always-on engineering assistant written in Rust — UI, daemon, CLI, and build tooling included (with one narrow exception: the built-in Slack bridge embeds an 84-line Claude Code plugin hook in `bridges/slack/mod/hooks/register.js` to invoke Claude Code's `claude.ai Slack` connector with zero model turns).

Armageddon ships with built-in bridges for **GitLab**, **Jira**, **Sentry**, **Slack**, and **Splunk** (`armctl bridge run <kind>`), and also supports any custom [Bridge Protocol v1](protocol/v1/SPEC.md) command or URL bridge. It turns incoming activity into **workstreams**, prepares replies, reviews, incident reports, and code fixes with governed Claude Code agents, and puts **decisions** in front of you. **Nothing leaves your machine unless you approved that exact revision, payload, and preconditions** (or set an explicit autonomy level for it).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/inbox.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/inbox.light.png">
    <img alt="Armageddon Decision Inbox showing a Coder git.push proposal with full commit diff ready for approval" src="docs/screenshots/inbox.light.png" width="100%">
  </picture>
</p>

## Why Armageddon

- **You decide; agents prepare.** Agents can read and propose. Only the daemon's executor sends to the outside world, bound to the exact approved payload and checked preconditions — never blindly retried on uncertain outcomes.
- **Deterministic first.** Ingest, deduplication, workstream correlation, coverage tracking, rules, timers, and execution are synchronous, deterministic Rust backed by SQLite. An LLM wakes only when a signal needs judgment.
- **The daemon owns everything.** `armageddond` runs as a per-user service (`systemd` on Linux, `launchd` on macOS). The native GPUI app (`armageddon`) and CLI (`armctl`) are thin clients over a local Unix socket; closing the app changes nothing.
- **Honest coverage.** A source that failed, disconnected, or lagged is always surfaced as behind or degraded — never shown as "nothing happened".
- **Vendor-neutral bridges.** External integrations are separate processes implementing the push-first [Bridge Protocol v1](protocol/v1/SPEC.md) over loopback HTTP, authenticated with per-bridge bearer tokens stored in the OS keyring (Secret Service on Linux, Keychain on macOS).

## Tour

### Workstreams Board

Incoming messages, tickets, merge requests, and alerts correlate into workstreams organized into **Needs you**, **Doing**, **Waiting**, **Next**, and **Done**. Each card shows the single thing it waits on and any active agent.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/board.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/board.light.png">
    <img alt="Armageddon Workstreams Board" src="docs/screenshots/board.light.png" width="100%">
  </picture>
</p>

### Pins

Built-in live cards (**My MRs**, **Today**) sit alongside Investigator **On-call** metric charts and interactive agent questions or plans. When an agent finishes, its pin rests automatically with no amber indicator or active controls.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/pins.dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/pins.light.png">
    <img alt="Armageddon Pins view" src="docs/screenshots/pins.light.png" width="100%">
  </picture>
</p>

### Governed Agents

Specialized roles (**Drafter**, **Reviewer**, **Investigator**, **Coder**, and **Assistant**) run behind strict concurrency limits, MCP tool scopes, and filesystem/network sandboxing — with live transcripts, explicit permission prompts, and embedded terminal takeover (`Open live`).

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
 your bridges                     armageddond (per-user service)                    clients
 ┌──────────────┐ webhooks (push) ┌──────────────────────────────────────────────┐
 │ Slack bridge │ ─────────────▶  │ ingest → events → triage → workstreams       │
 │ Jira bridge  │ events, scans,  │                                  │           │  local API   ┌───────────────┐
 │ Splunk bridge│ outcomes        │ executor ◀─ approved actions ◀─ inbox        │ ◀──────────▶ │ armageddon    │
 │ GitLab bridge│ ◀─────────────  │                                              │  (Unix sock) │ (GPUI app)    │
 └──────────────┘ actions, rare   │ agents (Claude Code; trait-backed)           │              └───────────────┘
                  requests (async)│   ⇅ MCP + PreToolUse hook via armctl         │ ◀──────────▶  armctl (CLI)
                                  │ SQLite · OS keyring · isolated worktrees     │
                                  └──────────────────────────────────────────────┘
```

### Workspace crates

| Crate | Purpose |
| --- | --- |
| [`crates/proto`](crates/proto) | Bridge Protocol v1 types, JCS canonical JSON, local API wire types, and payload bounds |
| [`crates/core`](crates/core) | Synchronous domain logic, SQLite store & migrations, ingest, coverage, correlation, policy, rules, and executor state machine |
| [`crates/bridge`](crates/bridge) | Daemon HTTP client for bridges and reusable Bridge SDK (server, durable outbox, idempotency journal) |
| [`crates/agents`](crates/agents) | `AgentRuntime` / `Inference` traits, Claude Code driver, prompt framing, playbooks (Drafter, Reviewer, Investigator, Coder, Assistant), and sandboxed Git checkout/push |
| [`crates/daemon`](crates/daemon) | `armageddond` — bridge supervisor, HTTP ingest, local Unix-socket API, executor, scheduler, MCP server, and agent host |
| [`crates/app`](crates/app) | `armageddon` — native GPUI desktop application (Linux Wayland/X11 and macOS); never links `core` |
| [`crates/cli`](crates/cli) | `armctl` — CLI (`status`, `bridges`, `events`, `coverage`, `scan`, `service`, `doctor`, `bridge run`, `bridge mock`, `bridge check`) plus MCP and hook shims |
| [`bridges/*`](bridges) | Built-in Bridge Protocol v1 implementations (`gitlab`, `jira`, `sentry`, `slack`, `splunk`) dispatched by `armctl bridge run <kind>` |
| [`crates/term`](crates/term) | Embedded GPUI terminal (`alacritty_terminal` PTY) for live agent takeover |
| [`crates/desktop`](crates/desktop) | Platform integration (OS notifications, service files, desktop helpers) |
| [`crates/mock`](crates/mock) | Deterministic mock bridge engine and fixture scenarios |
| [`crates/check`](crates/check) | Bridge Protocol v1 conformance checker (`armctl bridge check`) |
| [`xtask`](xtask) | Pure-Rust build and release automation (`ci`, `schemas`, `icons`, `install`, `bundle`) |

## Getting Started

### Prerequisites

- **Rust**: pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`1.100.1`, edition 2024, `clippy` and `rustfmt`).
- **OS**: Linux (Wayland or X11, Secret Service keyring) or macOS (Keychain).
- **Git ≥ 2.32.0**: required for the local Coder and `git.push` execution (verified at startup and by `armctl doctor --probe`).
- **Claude Code**: required to run live agent sessions (`armctl doctor --probe` verifies your installation).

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

# Check your local environment (Git floor + Claude Code capabilities)
armctl doctor --probe
```

### Bridges & Local Testing

```sh
# Run a built-in bridge (gitlab, jira, sentry, slack, splunk) — normally managed by armageddond
armctl bridge run gitlab

# Run the built-in mock bridge against the fixture scenarios
armctl bridge mock --help

# Verify a bridge implementation against Bridge Protocol v1
armctl bridge check --help

# Inspect a running daemon
armctl status
armctl bridges
armctl coverage
```

## Documentation

- [`SECURITY.md`](SECURITY.md) — security invariants, trust boundaries, hardening controls, and vulnerability reporting
- [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md) — architecture, invariants, milestones, and landing log
- [`protocol/v1/SPEC.md`](protocol/v1/SPEC.md) — normative Bridge Protocol v1 specification and JSON Schemas ([`protocol/v1/schemas/`](protocol/v1/schemas/))
- [`docs/design/DESIGN.md`](docs/design/DESIGN.md) — UI design system, frames, and theme tokens
- [`docs/vision.md`](docs/vision.md) — product vision and core principles

## License

Armageddon is licensed under the [MIT License](LICENSE). The vendored `third_party/gpui_platform_linux` crate retains its upstream [Apache-2.0 license](third_party/gpui_platform_linux/LICENSE-APACHE).
