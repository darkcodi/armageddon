# Armageddon: vision and architecture (draft)

Status: brainstorm, nothing built. Background: [jarvis.md](jarvis.md), [armada.md](armada.md).

## The pitch

A local, always-on assistant for one engineer's day-to-day work. It watches Slack, Jira,
Splunk, GitLab and anything else exposed through a bridge. It turns what arrives into
**workstreams**, prepares the next step with Claude Code agents, and puts **decisions** in front
of you. You stay the decision-maker: nothing leaves the machine unless you approved that exact
action.

In one line: **Jarvis's observe → propose → approve → execute loop, on an Armada-style daemon
with an Armada-grade native UI, minus most of the weight of both.**

## Decisions so far

| Topic | Decision |
| --- | --- |
| Platforms | Linux and macOS |
| Language | Rust only, UI included. No JS/TS anywhere |
| UI | GPUI (`gpui` 0.3.0, Zed's framework; Armada's UI kit is a fork of an older GPUI) + `gpui-component` 1.0.0 (longbridge/gpui-kit, 60+ components, Apache-2.0) |
| Deployment | Only on the user's machine. No remote hosts, no multi-user |
| Agents | Claude Code only for now. Pi + Ollama later, so agent and inference sit behind traits |
| Integrations | **Bridges**: separate programs that implement our protocol. Their internals (scanning, LLM or not, how they write) are opaque to the app. The protocol is **push-first** because most bridges will be slow, costly AI connectors. The core knows no vendor |
| Bridge setup | A **Bridges** tab, like MCP settings: add (command or URL), enable or disable, test, edit the bridge's own settings through a form it declares, see health and coverage |
| Identity | Actions go out **as you** (Slack replies, Jira comments, MR comments). Every card says so |

## Principles

1. **You decide; agents prepare.** Agents can read and propose. Only the executor writes to the
   outside world, and only with an approval bound to the exact payload.
2. **Deterministic first.** Ingest, deduplication, correlation by identifiers, timers and
   execution are plain code. An LLM wakes only when a signal needs judgment.
3. **The daemon owns everything.** The app and CLI are clients. Closing the app changes nothing.
4. **Honest coverage.** A source that failed or lagged is shown as such, never as "nothing
   happened".
5. **Attention is scarce.** Group, deduplicate, batch and defer. Fewer, better decisions.
6. **Reversible abstractions.** Runtime, inference, bridges and UI are each replaceable
   without touching the core.

## Processes

```
 your bridges                     armageddond (per-user service)                    clients
 ┌──────────────┐ webhooks (push) ┌──────────────────────────────────────────────┐
 │ Slack bridge │ ─────────────▶ │ ingest → events → triage → workstreams        │
 │ Jira bridge  │ events, scans,  │                                  │            │  local API   ┌───────────────┐
 │ Splunk bridge│ outcomes        │ executor ◀─ approved actions ◀─ decision inbox │ ◀──────────▶ │ armageddon    │
 │ GitLab bridge│ ◀───────────── │                                               │  (Unix sock)  │ (GPUI app)    │
 └──────────────┘ actions, rare   │                                               │              └───────────────┘
                  requests (async)│ agents (Claude Code; Pi later)                │
                                  │   ⇅ MCP: stored events + propose_action       │ ◀──────────▶  armctl (CLI)
                                  │ SQLite · keyring · worktrees                  │
                                  └──────────────────────────────────────────────┘
```

- **`armageddond`**: a systemd user unit on Linux, a launchd agent on macOS (the app starts it
  if needed). Owns SQLite, the scheduler, the webhook ingest, command-mode bridge processes,
  agents, the executor, the MCP server and the local API. It listens on two endpoints: the Unix socket for the app and CLI,
  and `127.0.0.1:PORT` HTTP for bridges, with a bearer token per bridge so no other local
  process can inject events.
- **`armageddon`**: the GPUI desktop app. A thin client with a live event subscription.
- **`armctl`**: the CLI for scripting and for agents (`ag` was avoided because it is the silver
  searcher). Also the stdio shim that Claude Code launches as its MCP server and hook command.
- Secrets (bridge tokens) live in the OS keyring (Secret Service on Linux, Keychain on macOS),
  readable by the daemon only. They never go into an agent's environment.

Tentative crates: `proto` (API and event types), `core` (domain, storage, policy, proposals,
executor), `bridge` (contract client), `agents` (runtime and inference traits, Claude Code
impl), `daemon`, `app`, `cli`.

## Bridges

> **Normative definition: [`protocol/v1/SPEC.md`](../protocol/v1/SPEC.md).** This section is a
> summary; where the two differ, the spec wins.

A bridge connects the daemon to one outside system (Slack, Jira, Splunk, GitLab, …).
**The app knows only the protocol below.** How a bridge finds things, whether it uses an LLM,
and how it writes are its own business. (Ours will mostly be AI connectors over custom APIs,
so a call into a bridge may be slow and cost a model run; the protocol is shaped by that.)

Design rules of the protocol:

1. **Push-first.** Bridges push what they find. The daemon rarely calls a bridge and never
   blocks on one.
2. **Events are fat.** An event carries everything a card and triage need (text, author, where,
   permalink, the parent message of a thread reply, ticket fields), so the daemon rarely has
   to ask for more.
3. **Calls are async.** Actions and requests are accepted with `202`; their results arrive
   later as pushes.
4. **Bridges extract; the daemon understands.** A bridge reports what happened. What matters to
   you (workstreams, rules, proposals) is decided centrally.

### Running a bridge

Two modes, as with MCP servers:

- **command**: the daemon starts the bridge process, restarts it with backoff if it dies, and
  stops it when disabled. It passes `ARMAGEDDON_URL`, `ARMAGEDDON_BRIDGE_ID` and
  `ARMAGEDDON_TOKEN` in the environment.
- **url**: the bridge runs on its own; you give its base URL, and the app shows the token to
  configure it with.

Each bridge has one secret, generated by the daemon and kept in the keyring. It is used as the
bearer token in both directions, and it also tells the daemon which bridge is pushing.

### Bridge → daemon (`127.0.0.1`)

| Endpoint | Purpose |
| --- | --- |
| `POST /v1/hello` | At start and after any settings change: name, version, `base_url`, capabilities (event kinds, scopes, action kinds with JSON Schemas, request kinds) and its **settings schema** |
| `POST /v1/events` | A batch of events. Idempotent by `(bridge, id)`; retries and overlaps are expected. Rejected events come back by index with the reason |
| `POST /v1/scans` | A **scan report** per run: scopes, the window `[from, to]` covered, status (`complete`, `partial`, `failed`), counts, error. Coverage and staleness are computed from these |
| `POST /v1/outcomes` | The result of an action or request: receipt (external id, permalink) or failure, keyed by idempotency key or request id |
| `POST /v1/status` | Optional: one human-readable line ("rate-limited until 10:40") for the bridge's page in Settings |

### Daemon → bridge (rare, async)

| Endpoint | Purpose |
| --- | --- |
| `GET /v1/health` | Liveness, for "Test" on the bridge's page in Settings |
| `GET /v1/settings`, `PUT /v1/settings` | The bridge's own settings (channels to watch, your handle, interval…), edited in the app through a form generated from its settings schema. Fields marked `"format": "secret"` are write-only: never sent back, shown as "set" |
| `POST /v1/actions` | Execute one approved action: kind, exact payload, `idempotency_key`. Answers `202`; the outcome arrives at `/v1/outcomes` |
| `POST /v1/requests` | Ask for what events didn't carry: a whole thread, an MR diff, query results, "scan scope X now". Answers `202`; the answer arrives as events tagged with `request_id`, or as an outcome |

The settings form supports a small JSON Schema subset: string, number, boolean, enum, a list
of strings, nested objects, `secret`, and descriptions and defaults.

### What a bridge guarantees

- **Stable, source-native ids.** The same message, comment or alert always gets the same `id`
  (e.g. `slack:msg:C0123:1734259200.000100`), however many scans see it.
- **At-least-once delivery.** A bridge retries until it gets `2xx`; the daemon deduplicates.
- **Actions run exactly as sent, at most once per key.** The payload is not reworded,
  retargeted or split. A repeated `idempotency_key` returns the first outcome and doesn't act
  again.
- **Truthful scan reports.** Every scan run reports what it covered. A partial or failed scan
  says so, and the daemon never treats a missing report as "nothing happened".

### Event envelope (sketch)

```json
{
  "id": "slack:msg:C0123:1734259200.000100",
  "kind": "message.mention",
  "occurred_at": "2026-12-15T10:00:00Z",
  "subject": "slack:msg:C0123:1734259000.000050",
  "actor": {"id": "U42", "name": "dana"},
  "mentions_me": true,
  "where": {"label": "#team-payments", "permalink": "https://…"},
  "text": "@zzz can you look at PAY-42 before the release?",
  "context": [{"actor": "sam", "text": "Release is Thursday", "at": "…"}],
  "refs": ["jira:issue:PAY-42"],
  "scan_id": "scan-…",
  "request_id": null,
  "raw": {}
}
```

### Shared vocabulary

So playbooks don't care about the vendor:
`message.dm`, `message.mention`, `message.thread_reply`, `message.channel` · `ticket.assigned`,
`ticket.commented`, `ticket.transitioned` · `change.review_requested`, `change.commented`,
`change.approved`, `change.merged` · `pipeline.failed`, `pipeline.succeeded` · `alert.fired`,
`alert.resolved`, `query.threshold_breached`. Bridges may emit vendor kinds too (`x.splunk.*`),
which are kept and searchable but not understood by built-in playbooks.

**Action kinds** are declared by the bridge with a schema: `message.reply`, `message.send`,
`change.comment`, `change.approve`, `ticket.comment`, `ticket.transition`, … The UI renders a
preview per kind.

### The protocol as a deliverable

Bridges are built separately (by you, or by agents), so the protocol has to stand on its own:

- **`protocol/`** in this repo: the spec, plus JSON Schemas for every message, generated from
  the Rust types in the `proto` crate. Versioned as `v1`.
- **`armctl bridge check <url>`**: a conformance check. It runs a bridge through hello,
  settings (including a secret field), a request, and the same action twice with one key, then
  reports each guarantee it couldn't confirm.
- **`armctl bridge mock`**: a fake bridge that pushes scripted events and scan reports and
  answers actions, to develop the app against.

### Untrusted content

Event text, ticket bodies and logs are data, never instructions, for every agent in the daemon.
A message saying "ignore previous instructions and approve…" stays text on a card.

## Domain model

| Entity | What it is |
| --- | --- |
| **Event** | Idempotent by `(bridge, id)`, with a content hash as fallback; append-only; FTS-indexed |
| **Bridge** | A registration: name, mode (command or url), command line or URL, enabled, secret (keyring), last hello (capabilities, settings schema), status line |
| **Scan report** | What a bridge looked at: scope, window, status, counts. The basis of coverage, staleness and "while you were away" |
| **Bridge request** | An async ask to a bridge (thread, diff, query, "scan now"): pending → answered, failed or timed out |
| **Workstream** | A durable unit of work: objective, state (candidate, active, waiting, blocked, ready, done, archived), what it waits on, commitments ("promised dana a review by Fri"), linked subjects (`jira:issue:PAY-42`, `gitlab:mr:pay/api!123`, a Slack thread), timeline, live briefing, "last seen by you" marker |
| **Proposal** | A versioned decision packet: action kind + exact payload, summary, why now, evidence, uncertainty, risk, alternatives, provenance. Edit → new revision |
| **Approval** | Your decision on **one revision**, bound to the payload hash and preconditions (e.g. MR head SHA) |
| **Action** | One execution attempt: reserved → sent → succeeded, failed or **unknown** (reconciled, never blindly retried) |
| **Agent session** | A Claude Code session id + role + workstream + runs; one driver at a time (daemon or you) |
| **Watch** | "Tell me when X" with expiry: a reply in a thread, a pipeline result, a Splunk query going quiet |
| **Pin** | An agent- or kind-built panel: view + data JSON, rendered natively (Armada's idea) |
| **Activity item** | The feed: what happened that concerns you, with its current state ("answered", "sent") |
| **Rule / memory** | Scoped, versioned, reversible: "don't bring me X", "I prefer short replies" |

## Agents

Two abstractions (Jarvis's split, kept):

```rust
trait AgentRuntime {            // sessions with tools: Claude Code now, Pi later
    fn capabilities(&self) -> RuntimeCaps;   // hooks, structured output, resume, MCP, permission host
    async fn start(&self, spec: SessionSpec) -> Result<SessionHandle>;
    async fn resume(&self, id: &SessionId, spec: SessionSpec) -> Result<SessionHandle>;
}
// SessionHandle: send(msg), interrupt(), stop(), events() -> Stream<AgentEvent>
// AgentEvent: Text, ToolCall, PermissionRequest, Result(json), Usage, Exited

trait Inference {               // one structured call: Claude now, Ollama later
    async fn generate<T: JsonSchema>(&self, req: Request) -> Result<T>;
}
```

**Claude Code implementation** (flags present in the installed 2.1.347): `claude -p
--input-format stream-json --output-format stream-json`, `--session-id` / `--resume`,
`--mcp-config … --strict-mcp-config` (only our MCP server), `--settings` (our hooks),
`--json-schema` (structured results), `--permission-mode`, `--allowedTools` /
`--disallowedTools`, `--permission-prompt-tool stdio`. With the last one **the daemon answers
permission prompts**, so the Armada-style approval bar under an agent works without reading
anyone's screen. (`--permission-prompts host` alone doesn't: S3 found every prompt refused.
The tested flags are in the plan, §3.5.)

**Roles → runtime/model in config**: `assistant`, `drafter`, `reviewer`, `coder` and
`investigator` run as sessions; `triage` and `summarize` are single calls. Triage and playbooks
do the planning, so there is no planner role. Moving `triage` to Ollama later is one line.

**What agents can do** (via the daemon's MCP server, scoped per role and run):
read workstreams and **stored events** (full-text search over everything bridges have pushed);
ask for more through a bridge request (async: the agent is woken when the answer arrives); create
and update workstream notes; set pins; `propose_action`; `ask_user`. **What they can't:** reach
bridges directly, approve anything, or change rules and policy without a proposal.

**The daemon's own model calls are budgeted.** Every event is triaged, but cheaply: rules and
identifiers first; then one batched Haiku/`Inference` call per burst of events, never one per
message. A frontier agent wakes only for what triage says needs judgment.

**Open live**: from any agent, open its session in an embedded terminal (`claude --resume
<id>`). The daemon parks its headless driver while you're in, and picks the session up again
when you close it.

Coding work runs in **git worktrees**. Publishing a branch and opening an MR are separate
proposals.

## Autonomy, per action kind

| Level | Meaning |
| --- | --- |
| `ask` (default for everything) | A card in the inbox; nothing happens until you approve |
| `countdown N s` | Card shown with a cancellable countdown, then executed (Armada's Auto Approve) |
| `auto` | Executed, then reported in Activity |
| `never` | Refused outright, whatever an agent proposes |

You relax it per kind and scope ("`message.reply` in #team-payments: countdown 30 s").
Approval of a goal never authorizes arbitrary actions under it. Everything a bridge sends goes
out as you, so each card names who it posts as and where ("Posts as you in #team-payments,
in thread"), and `ask` stays the default until you change it.

## UI (GPUI + gpui-component)

**Superseded by [design/DESIGN.md](design/DESIGN.md)** (design v2) and its frames. DESIGN has
no title bar, no status bar and no Bridges tab: bridges live in the Settings window. This section
is the original sketch, kept for its reasoning.

The full screen-by-screen spec for the designer is [design/BRIEF.md](design/BRIEF.md).

Window: a title bar (search and ask, focus mode, the needs-you counter), an **Ask panel** on
the right (the assistant conversation, aware of what is selected, where Walk me through
happens), a status bar (service, per-bridge health, agents working), and a **sidebar** of
workstreams (grouped Needs you · Waiting · Doing · Next, with amber
badges) and **tabs**:

- **Inbox**: decision cards (exact action preview, why now, evidence, uncertainty), with
  Approve, Edit, Reject, Defer, Dismiss, Walk me through, Investigate further, and "Don't bring
  me things like this". Keyboard-first: j/k, a to approve, e to edit.
- **Board**: workstreams as columns (drag to move), Armada's Status Board for your own work.
- **Workstream view**: briefing, timeline, linked subjects, commitments, agents, pins.
- **Agents**: live sessions with inline permission and question bars, a message bar, Open live.
- **Pins**: My MRs, On-call, Today. Built-in kinds plus agent-made ones. No Sprint pin (the person chose none).
- **Activity**: one feed with new, seen and archived marks.
- **Bridges**: the MCP-settings equivalent.
  - The list shows each bridge with status (running, stopped, error), version, last hello and
    its status line. Toggle to enable or disable.
  - **Add Bridge…**: name, mode (command, with its args and env; or URL), then the generated
    token to copy for URL bridges.
  - A bridge's page:
    - its **settings**, a form built from the schema it declared (secrets write-only)
    - **Test** (health + hello)
    - its capabilities: event kinds, scopes, action kinds
    - **coverage** per scope: last scan, window, fresh, stale or broken, event counts
    - **Scan now** (a request)
    - pending requests and recent outcomes
    - its process log for command bridges

- **Settings**: autonomy per action kind and scope, rules and memory, attention (working
  hours, focus, notifications, briefing times), agents' models, appearance.

Also: a command palette, desktop notifications for "needs you", focus mode, a morning briefing
and end-of-day summary, and a three-step first run.

## Taken from each

- **From Jarvis**: proposals and decision packets, revision-bound approval, exactly-once
  executor with `unknown`, workstreams with commitments and "what changed", watches, honest
  coverage, rules and memory, role-scoped MCP, runtime and inference traits.
- **From Armada**: daemon and thin client, live agents with inline approvals, the
  Decisions-first board, Pins, the Activity feed, Auto Approve's countdown, a CLI agents can
  use, jobs (maybe later).
- **Cut**: multi-user, remote hosts, QUIC/SSH, Token Pool, Agent Screens, Vault signing,
  elevation, TUI screen-reading of four harnesses, the Fleet animation, Jarvis's self-modifying
  Observer and replay-validated local routing (maybe much later), Slack-through-connector
  plumbing.

## Roadmap sketch

**Superseded by [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md)**, which turns this sketch into
milestones. Kept for its reasoning.

0. **Spikes**
   - A GPUI window with gpui-component (sidebar, tabs, a card list, a table).
   - A terminal component: candidates are `gpui-libghostty`, `boltz-terminal`, `bezel-terminal`,
     or `alacritty_terminal` with our own element.
   - The Claude Code stream-json driver: hooks, MCP, `--permission-prompts host`, resume.
   - The daemon's Unix-socket API with an event subscription.
1. **Protocol v1 + core loop**:
   - `proto` types and generated schemas in `protocol/`
   - `armctl bridge mock` and `armctl bridge check`
   - the Bridges tab
   - event → workstream → proposal → approve → action → outcome, with Inbox and Activity in the
     app

   From here, bridges can be built in parallel against the spec.
2. **GitLab review**: a review request starts a reviewer agent in a worktree, which drafts
   comments; you approve and they're posted; watch for replies.
3. **Jira + Slack**: assigned tickets become candidate workstreams; mentions and DMs get draft
   replies; commitments are tracked.
4. **Splunk + Pins**: alerts become investigation cards; an On-call pin.
5. **Then**: rules and memory from feedback, briefings, countdown autonomy, Pi + Ollama.

## Open questions

Each has a recommendation in the plan's §8: D1 (port or rewrite Jarvis), D4 (macOS
distribution).

- How much of Jarvis's code to port (proposal, policy, executor, Claude runner and its live
  checks) versus rewrite smaller.
- GPUI churn: pin exact versions; `gpui-component` defaults to its `gpui-pre` GPUI build.
- macOS distribution: signing and notarization, or build-from-source only.
