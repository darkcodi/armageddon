# Jarvis: overview

Source: `../jarvis` (Rust workspace, pre-1.0, 9 commits; implemented from
`docs/JARVIS_PRODUCT_AND_ARCHITECTURE_SPEC.md`). Read on 2026-12-15.

## What it is

A **personal engineering control plane for one engineer**. It watches the places where work
arrives (code review requests, CI, team chat, alerts), keeps a durable picture of each piece of
work, prepares the next step with AI agents, and puts **decisions** in front of the user.
Nothing external happens without the user approving the exact action.

The problem it attacks: coding is no longer the bottleneck; coordination is. That means
discovering requests, remembering what each workstream waits on, re-prompting agents,
reconstructing context before approving something, and publishing results by hand.

Design principles (from the spec): decision-driven rather than prompt-driven, proactive, one
assistant identity, human judgment in the loop, conversation-first, durable state, reuse
existing agent CLIs (no custom harness), deterministic code where possible, evidence over
speculation, attention efficiency, security by architecture.

## Shape

| Piece | What it is |
| --- | --- |
| `crates/jarvis` | Library + `jarvisctl` (setup, diagnostics, headless engine). About 45k lines |
| `crates/desktop` | `jarvis`, the egui desktop app. The **only** place decisions are made |
| Storage | One SQLite file (WAL) in `~/.jarvis`. Entities are JSON documents with index columns and a revision counter. Events are append-only, with FTS5 search |
| Engine | Threads, no async runtime. The engine runs inside the app or in `jarvisctl daemon`; a DB lease ensures one engine per home |
| Intelligence | Never calls a model API directly. Spawns **Claude Code** (`claude -p`, headless) and optionally **Codex**; a local OpenAI/Anthropic-compatible endpoint (e.g. Ollama) for cheap classification |
| Agent ↔ core | A Jarvis **MCP server**, scoped per role, through which agents read state and create proposals |
| Config | `jarvis.toml` (never edited by Jarvis). Secrets come from env vars or the `gh` CLI |

Platforms: built and tested on Windows; Linux cross-built with tests passing in a container;
macOS only compiles.

## Features

### Discovery: scouts
Each scout is a polled source with checkpoints, coverage reporting and health. A scout observes
only; it never acts.

| Scout | Status |
| --- | --- |
| GitHub (PRs, review requests, comments, approvals, checks, deployments) | Reads verified live via `gh` token; writes against mocks only |
| GitLab (MRs, discussions, approvals, pipelines, deployments) | Partly verified on public gitlab.com without a token; the rest against mocks. Polling only, no webhooks |
| Slack | **Only through Claude's official Slack connector** (a workplace constraint: no Slack API or tokens). The default is `manual` mode, where you paste messages in and send approved replies yourself. Connector mode has run only against a local stand-in |
| Sentry (new, regressed or escalating issues, spikes, releases) | Mocks only, off by default |
| Grafana (threshold queries via datasource proxy) | Verified anonymously on the public demo, off by default |
| Logs | Local files only |
| Knowledge | Indexes local documentation folders (no summarising) |

**Not supported: Jira, Splunk.** Neither appears anywhere in the code.

All observations share a normalized envelope (source, external id, timestamps, scope,
source_ref, content, provenance). Scans report `complete`, `partial`, `failed` or
`unavailable`, and a gap is never treated as "nothing happened". Rate limits back off each
source on its own.

### Understanding: triage, correlation, world model
- **Triage** classifies observations into signals (local model possible after validation).
- **Correlation**: exact identifiers (MR/PR numbers, commit SHAs, ticket keys) deterministically,
  plus semantic matching. A guessed link is labelled as a guess and can be undone.
- **World model**: services ↔ repos ↔ channels ↔ environments ↔ owners ↔ deployments. Defined in
  `[[world.services]]` and confirmed or removed by the user. Cross-source anomalies become one
  **incident card** that names the deployment or release just before it as a suspected
  (unverified) cause.
- **Workstream graph** (linking workstreams to each other): deferred, not built.

### Workstreams
A durable unit of work, not a branch or a session: objective, state (candidate, active,
waiting, blocked, ready, completed, archived), blockers, dependencies, commitments ("what I
promised and to whom"), linked MRs, threads and tickets, agent runs, a timeline, a live
briefing, and a "last seen" marker so it can say what changed since you last looked.
**Open loops** track unanswered questions, expected replies and stalled reviews.

### Decisions: the core of the product
The inbox holds **proposals**: versioned domain objects, not notifications. Each card (a
"decision packet") shows:

- the exact action and payload (e.g. "GitHub post comment #482: <text>")
- summary, why now, workstream context, rationale
- evidence (code locations, tests, messages, links) and uncertainty (verified or unverified)
- impact and risk, alternatives, provenance, revision and validity

Actions on a card: **Approve, Reject, Dismiss, Defer, Edit** (which creates a new revision
needing its own approval), **Walk me through** (progressive context restoration: what the MR
does, before and after, where the issue is, how it was found, why the comment matters), **Ask
in chat**, **Investigate further**, **Feedback**, and "Don't bring me things like this".

Tabs: Needs you, Held for later, Deferred, Hidden by rules, Decided. Related decisions are
grouped together.

Lifecycle: Draft → Pending → Discussing/Investigating → Approved → Executing → Succeeded,
Failed or **Unknown** (reconciled before any retry). The flow also has Stale (the source
changed) and Withdrawn.

### Execution: the action firewall
- An approval binds to a specific **revision, target, canonical payload and external state**
  (for example, the MR head SHA). Agents cannot create approvals; the assistant can't approve.
- The executor re-validates preconditions, reserves a one-time execution id, acts, and records
  a receipt. A timeout is recorded as `unknown`, not as a failure.
- Slack sends go through a dedicated Slack-executor agent, with a **PreToolUse hook firewall**
  that checks the real tool call against the approved payload and fails closed.
- Coding workers run in isolated **git worktrees**. Publishing a branch and opening an MR are
  two separate decisions.

### Agents (roles)
Assistant (chat), planner (reacts to signals), reviewer, coder, investigator, Slack scout,
Slack researcher, Slack executor, knowledge scout, Observer. Each role has its own **capability
profile** (allowed tools, cwd, budget, timeout, concurrency, permitted sources) and prompt (in
`crates/jarvis/prompts/`). Agent processes have credential-like env vars stripped.
`jarvisctl doctor --probe` runs the real CLI through 17 checks: hooks, confinement, resume,
structured output and more.

### Attention management
Working hours, batching, focus mode (`/focus 2h`), a daily briefing, an end-of-day summary,
nudges after quiet periods or unanswered messages, and grouping and deduplication.

### Chat
One persistent conversation, with decision cards inline. Replies link to the
workstreams, sources and runs their tool calls touched. Quick commands that need no model:
`/briefing`, `/eod`, `/inbox`, `/status`, `/focus`, `/paste slack`, `/remember`,
`/watch <target> <condition> [for 3d]`, `/feedback`, `/scan`. You can also ask for a code
change in a configured repo; Jarvis prepares it on a branch and asks before publishing.

### Watches
Durable "tell me when X happens" requests (a thread reply, CI success, errors after a
deploy), with expiry, escalation and "cannot be checked" reporting.

### Memory, rules, policy, playbooks
- **Memory**: scoped (global, repo, workstream…), sourced, versioned, inspectable and deletable.
- **Behavioural rules**: what to suppress, prioritise or propose, e.g. "suppress subjective
  review nitpicks except correctness/security". They are versioned and re-evaluate pending
  proposals.
- **Policy** (enforced in code): what may run unasked, what is forbidden, and approval
  lifetime. Precedence is `org_policy` > user rules > defaults. No memory can widen permissions.
- **Playbooks**: fixed procedures with approval boundaries (review, fix CI, reviewer feedback,
  incident, …). About 2.8k lines.

### Observer: controlled self-improvement
Watches your decisions, edits, repeated instructions and feedback. It proposes rules,
memories, better packets, **moving a task to the local model** (after a replay shows
agreement), or **a fix to Jarvis's own code** (prepared by a coding worker, then two more
approvals). Applied changes are measured after two weeks and can be rolled back.

### Desktop UI (egui)
Sidebar: Chat · Decisions · Workstreams · Context · Background · Memory & rules ·
Improvements · Integrations · Settings. Status bar: engine state, Focus, "Tell Jarvis",
integration warnings. A demo mode (`jarvis --demo DIR`) and a headless screenshot mode exist.
UI tests click through real views.

**Look and feel:** functional dark egui defaults. Cards are informative, but some leak raw
JSON (memory and improvement cards show the JSON change object). There are no charts, boards
or live terminals, and **no way to watch or talk to a running agent**: agents are one-shot
headless runs whose traces you read afterwards.

### Hardening
Lints deny `unwrap`/`expect`/`panic`/string slicing. Output is redacted for many secret
formats. Plain HTTP is allowed only to loopback. Jarvis never self-updates. SQLite
`secure_delete` is on. `cargo deny` runs in CI.

## Strengths to keep
1. **The decision model**: versioned proposals, decision packets, Walk me through,
   revision-bound approval, exactly-once execution with an `unknown` state.
2. **Proactive, event-driven, cheap**: deterministic polling and correlation. An LLM runs only
   when a signal warrants it, and local models handle triage.
3. **Workstreams with commitments, open loops and "what changed since I looked".**
4. **Honest coverage**: scan states, gaps surfaced, never "nothing happened" on failure.
5. **Learning loop**: feedback → rules or memory → replay → measure → rollback.
6. **Security posture**: role-scoped capabilities, hook firewall, untrusted-content handling.

## Weaknesses / gaps
1. The UI is plain and partly raw, and there is no live view of agents.
2. Agents are fire-and-forget `claude -p` runs: you can't step into a session, steer it
   mid-flight or take over.
3. No Jira or Splunk. Slack is crippled by the connector-only constraint (manual by default).
4. Huge surface for one person (about 60k lines), and much of it was verified only against
   mocks.
5. The engine-in-app plus daemon lease is awkward compared with a proper always-on daemon.
6. Built Windows-first; Linux and macOS are barely exercised.
