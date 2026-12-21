# Armageddon: implementation plan

Implementation is in progress. The [milestone table](#4-milestones) tracks what has landed.

| Topic | Source of truth |
| --- | --- |
| Everything between the daemon and bridges | [`protocol/v1/SPEC.md`](../protocol/v1/SPEC.md) |
| Everything the user sees | [Current design](design/DESIGN.md#current-design) and the [theme tokens](design/tokens/). The version 2 PNGs are archived. |
| Architecture and principles | [`vision.md`](vision.md). Its UI section predates the current design. |

Contents: [Constraints](#1-constraints-and-invariants) · [Fixes before code](#2-fixes-before-code) ·
[Architecture](#3-architecture) · [Milestones](#4-milestones) ·
[Order](#5-order-and-parallel-tracks) · [Testing](#6-testing) · [Risks](#7-risks) ·
[Decisions](#8-decisions-for-you) · [Not building](#9-not-building) · [v0.3.0](#10-v030) ·
[UI redesign](#11-ui-redesign)

---

## 1. Constraints and invariants

- **Rust only**, UI included. No JavaScript or TypeScript anywhere, build and CI included: CI runs
  `cargo xtask`. gpui-kit's JavaScript extension runtime (`gpui-shell`) is never enabled. One
  scoped exception (decided 19 Dec): the built-in Slack bridge embeds a 100-line Claude Code
  plugin hook (`bridges/slack/mod/hooks/register.js`) to invoke Claude Code's `claude.ai Slack`
  MCP connector with zero model turns.
- **Linux** (Fedora, Wayland and X11) **and macOS**, both checked in every milestone.
- **Local, one user.** No remote hosts.
- **Claude Code only** for agents now. Agents and inference sit behind traits so Pi and Ollama can
  follow.

The invariants come from vision's principles. Each one is a test suite, not a guideline.

| # | Invariant | Held by |
| --- | --- | --- |
| I1 | Nothing goes out without an approval of that exact revision, payload and preconditions: yours, or an autonomy level you set. No agent has a path to approve | Approval records; the API's `decide` capability (§3.3) |
| I2 | At most one execution per idempotency key. An unclear result is `unknown`, never retried blindly | The executor (§3.4); crash tests |
| I3 | A source that failed or lagged is never shown as "nothing happened" | Coverage (SPEC §11); the empty-Inbox states |
| I4 | Event content is data, never instructions | Prompt framing; an injection corpus (M6) |
| I5 | The daemon owns all state; closing the app changes nothing | `app` never links `core` (§3.1) |
| I6 | Amber means "needs you", and nothing else | State tokens; `warning.*` mapped to degraded |

## 2. Fixes before code

Found while reading. All are small; they're done in M0 so nobody builds against a contradiction.

| # | Where | Problem | Fix |
| --- | --- | --- | --- |
| F1 | `design/tokens/armageddon-theme.json` | Stale since v1: `radius` 6, `radius.lg` 10, `window.radius` 10, `shadow` false. DESIGN.md and `mockgen.rs` say 8, 12, 12, and shadows on floating things | Run `target/mockgen tokens`. Checked: only those four keys change; colours, states and contrast stay identical |
| F2 | Frames `bridge-add-2`, `bridge-coverage` | URL-mode bridges at `https://bridges.acme.dev/confluence` and `https://splunk-bridge.acme.dev`. SPEC §3 allows only loopback `http` | Show `http://127.0.0.1:<port>` and re-render (D3) |
| F3 | SPEC §14 vs frame `bridge-settings` | The form shows a unit after a number ("per minute"), which §14 can't express, and a boolean as a switch where §14 says checkbox | Add an `x-unit` annotation; say booleans render as switches |
| F4 | vision.md roles vs the frames | The vision lists `planner` and no `drafter`; the frames show a Drafter | Roles: `assistant`, `drafter`, `reviewer`, `coder`, `investigator` (sessions) and `triage`, `summarize` (single calls). Triage and playbooks do the planning |
| F5 | SPEC §15.2 | No action kind opens an MR, and publishing a branch is a local `git push`, not a bridge call. The vision wants both as separate proposals | Before M8d: `git.push` as an action the executor runs itself. M8d needs no `change.open`: a fix goes onto your MR's own branch (17 Dec) |
| F6 | SPEC §12.2 | "Canonical JSON (keys sorted, no insignificant whitespace)" doesn't define key order or number format | Name RFC 8785 (JCS) |
| F7 | vision.md §UI and roadmap | They describe a title bar, status bar and Bridges tab that DESIGN v2 removed; the roadmap is superseded by this plan | Point both here and to DESIGN.md |

Done: F1, F2, F4 and F7. F3, F5 and F6 are SPEC edits, made with M1-proto.

Checked and fine:
- The installed Claude Code is 2.1.348 (vision cites 2.1.347). It has every flag vision relies on,
  plus `--tools`, `--restricted`, `--max-budget-usd` and `--no-session-persistence`, which this
  plan also uses.
- `gpui-component` 1.0.0's default `gpui-pre` feature depends on exactly `gpui` 0.3.0, the
  version vision picked, so the pins agree.

## 3. Architecture

### 3.1 Workspace

```
Cargo.toml             virtual workspace, edition 2024, exact pins in [workspace.dependencies]
rust-toolchain.toml    pinned stable (1.100.1 today)
crates/
  proto/    wire types: bridge protocol v1 (public) and the local API (private)
  core/     domain, SQLite storage, ingest, coverage, correlation, proposals, policy and the
            executor's state machine. Synchronous and deterministic; no network code
  bridge/   the daemon's client for bridges (SPEC §9, §17), and a bridge SDK: serves §9, durable
            outbox, retries, idempotency store
  agents/   AgentRuntime and Inference traits, the Claude Code driver, roles and prompts
  daemon/   armageddond: tokio, HTTP for bridges, the Unix-socket API, the bridge supervisor,
            the scheduler, the MCP server, the executor
  app/      armageddon: the GPUI app
  cli/      armctl: commands, the MCP and hook shims, `bridge mock`, `bridge check`
xtask/                 ci, schemas, install, bundle: the only build scripting
fixtures/              the BRIEF §10 story: mock-bridge scenarios and app snapshots
protocol/v1/schemas/   generated from proto, committed, checked in CI
```

`app` depends on `proto` and the GPUI stack only. It never links `core`, so the thin-client rule
(I5) holds by construction, and the app builds faster.

| Need | Choice | Note |
| --- | --- | --- |
| UI | `gpui` =0.3.0 (no default features; `font-kit`), `gpui_platform` =0.3.0 (Linux: `wayland`, `x11`; macOS: `font-kit`, `runtime_shaders`), `gpui-component` =1.0.0, `gpui-kit-assets` =1.0.0 | S1's answer (§4 M0). Not `gpui-kit`: it builds the same graph behind one more crate |
| Async | `tokio` | Daemon, CLI, bridge SDK. Not the app: GPUI has its own executor |
| HTTP | `axum` 0.8 with `tower-http` (gzip, limits, timeouts); `reqwest` (rustls) for calls to bridges | |
| Storage | `rusqlite`, bundled, with FTS5 | One writer |
| Types | `serde`, `serde_json`, `schemars` 1.x; `jsonschema` to validate payloads and settings | serde_json's key order isn't fixed: gpui turns on `preserve_order`, and a build that includes the app turns it on in every crate. Where the bytes matter (a hash, a golden file, a command line), JSON is written with proto's JCS. Tests compare JSON as values, never as text |
| Time, ids | `jiff` (gpui-component already uses it), `ulid` | One time crate everywhere |
| Secrets | `keyring` | Secret Service on Linux, Keychain on macOS |
| Terminal | `alacritty_terminal` =0.26.0, default features off, under our own GPUI element | S2: its parser, grid, scrollback, selection and PTY; keys, mouse, paste and drawing are ours |
| Logs | `tracing` with a redacting layer | SPEC §19: no secrets in logs |

### 3.2 Processes and files

| Process | Serves or starts | Talks to |
| --- | --- | --- |
| `armageddond` | HTTP on `127.0.0.1:47821` (SPEC §8); the API socket at `$XDG_RUNTIME_DIR/armageddon/api.sock` (macOS: in `~/Library/Application Support/Armageddon/`); command-mode bridges; `claude` processes | Bridges, the app, `armctl` |
| `armageddon` | A PTY while you drive an agent | The daemon |
| `armctl` | stdio, when Claude Code runs it as our MCP server or a hook | The daemon |

- **Data**: `$XDG_DATA_HOME/armageddon/` on Linux, `~/Library/Application Support/Armageddon/` on
  macOS: the database, `bridges/<id>/` (SPEC §7.2), `worktrees/`, `logs/`. On macOS a coder's
  worktrees live apart, in `~/.armageddon/worktrees/`: a coder works there as you do in a checkout,
  and that path has no space, where Application Support's has one.
- **Secrets**: the keyring only.
- **Settings** live in the database and are edited in the Settings window. `config.toml` holds
  only what is needed before the database opens (data directory, port).
- The app can start a matching enabled systemd user unit or launchd agent at launch.
  Installing or enabling the service requires an explicit choice in the setup dialog.

### 3.3 The local API

- **Framing**: newline-delimited JSON on the Unix socket (0600, in a 0700 folder), at most 16 MiB
  a line. A longer line closes the connection. S4 measured it.
  - The first request is `hello`. It returns the API version and the capabilities granted to the
    connection, so the app knows whether it may decide and can say so when it may not (after a
    reinstall, until it restarts).
  - A request `{id, method, params}` is answered by `{id, result}` or
    `{id, error: {code, message}}`.
  - After `subscribe`, the daemon pushes `{topic, seq, data}`. `seq` rises by one per push on a
    topic, and the `subscribe` reply carries a snapshot and the `seq` it reflects.
  - Each subscriber has a bounded queue. One more than 1,024 pushes behind, or on a topic whose
    set changed in a way its pushes can't say (`activity`, when a workstream is archived or
    unarchived), gets `{topic: "lagged", data: {topic, missed}}`, and its subscription ends. The
    client subscribes again and takes a fresh snapshot. Nothing buffers without bound, and no gap goes unreported.
  - There's no HTTP here, so the app needs neither tokio nor an HTTP stack. A reader thread
    parses each line into a bounded flume channel. A GPUI task awaits `recv_async`, then drains
    the rest with `try_iter`. When the channel is full, the reader waits, the socket fills, and
    the lag rule takes over.
  - If the socket answers, a second daemon refuses to start. A socket that refuses connections is
    stale and is replaced.
- **Content**: domain objects, plus facts only the domain can compute (who has waited since when,
  coverage per scope, needs-you counts). All wording is the app's, so the copy lives in one place.
- **Capabilities**, per connection:

| Capability | Covers | Granted to |
| --- | --- | --- |
| `read` | Inbox, Activity, workstreams, events, agent sessions, bridge settings with secrets omitted and agent settings | Every client |
| `operate` | Defer, dismiss, recheck a stale reply, notes, watches, scan now, stop an agent | The app, `armctl`, the assistant |
| `decide` | Approvals and edits, autonomy, rules, bridges and their secrets, reading or changing local review and Coder project directories and incident settings, and viewing search arguments in agent permissions. Only the app can start an agent (Investigate, Retry), answer or message it, ask a question or request a walkthrough, open a live session, hand it back, change agent settings or finish first run | The app only, recognised by peer credentials once, at accept. The peer's uid must be ours, and its executable's path must be the `armageddon` beside the daemon's own (§3.7). A binary deleted since the app started fails |

Clients without `decide` see `{"withheld":true}` in place of bridge search arguments on
permissions and tool calls. This includes notifications, session heads and transcript history.

Agents reach the daemon through MCP, with their role's tools (§3.5). `armctl` has no `decide`
verbs in v1. Processes that run as you are not a hard boundary, so the real guard is the tools:
only the coder has a shell, and that shell is fenced. The peer check raises the bar for the rest:
it stops `armctl` and other socket clients, not a process that runs the app's binary its own way
(S4 answer).

### 3.4 The decision path

```
event ─▶ ingest: validate, dedupe, revisions, late ─▶ correlate: subject and refs → workstream
  ─▶ triage: rules, then one batched call per burst ─▶ playbook ─▶ an agent drafts
  ─▶ propose_action: payload checked against SPEC §15.2 or the bridge's payload_schema
  ─▶ Inbox card ─▶ approval {revision, payload_hash, preconditions, deadline}
  ─▶ executor ─▶ POST /v1/actions ─▶ outcome ─▶ your own event matched by receipt.ref ─▶ Activity
```

- `payload_hash` is SHA-256 over the JCS form (F6) of `{kind, payload, preconditions}`. The
  executor serialises the body once, when it reserves the key, stores it, and sends exactly those
  bytes on every attempt.
- Preconditions are fixed when a revision is made, from what it was based on, so the
  `payload_hash` the person approves covers them. `not_replied_since` is the time of the message
  being answered (SPEC §21.3), `change_head_sha` the reviewed commit, `ticket_status` the status
  seen. Only those the bridge declared for the kind are sent. An edit keeps its base revision's.
- The deadline defaults to approval plus 15 minutes.
- Before sending, the daemon checks what it already knows (you replied; the MR moved on). If the
  proposal no longer holds, nothing is sent and the card says why.
- A change report with a different commit on the same bridge, sender and merge request
  invalidates affected reviews, even across event IDs. An older report cannot replace a
  newer one. Conflicting heads at the same source time require fresh evidence. Returning
  to an earlier commit does not restore an invalidated approval.
- A retry after `failed` needs a new approval and gets a new key.
- Approvals made by policy (countdown, auto) are recorded as such.
- The sender is the system and optional account id in the accepted hello. A change to
  either ends prior approvals, including both kinds of countdown. Auto and Countdown
  revert to Ask or a stricter level. A label change alone keeps the same sender.
- Changing a connection or its stored credentials requires a new hello. A command must
  announce itself on every run. An unchanged URL can resume with its last accepted hello,
  so the bridge must announce a sender change before using that identity.
- After waiting for capacity, the executor checks the stored call and the sender again
  before starting HTTP. Calls already started can still finish. An outcome can still
  arrive for an old key, but the daemon sends no new request for it to a different sender.
- On a direct upgrade from before schema 24, previous approvals have no reliable sender
  history. The migration stops old calls and timers before the first wake, keeps drafts
  and outcomes, and records the previous automatic levels for individual review.
  Even a matching hello cannot restore an old grant.
- `proposals.recheck` takes just the card id. It can revise a stale, unsent thread reply
  from a finished drafter that could propose only that reply. A broadcast cannot be
  rechecked this way. The daemon verifies the registration, audience and current evidence
  before drafting and again before committing. The new revision stays pending for review
  even under Countdown or Auto. A personal draft keeps its original base revision.

| Card state (DESIGN) | In the model |
| --- | --- |
| Pending | A revision with no approval |
| Editing | A draft of revision n+1. Approving while editing creates n+1 and approves it |
| Countdown | An approval scheduled at a time, by its kind's level or by your Approve at that level; `C` cancels it |
| Sending | The action moves `reserved` → `sent` → `accepted` |
| Sent | `succeeded`, with the receipt's link |
| Failed | `failed`, or `rejected` for a reason not listed below |
| Not sent: conditions changed | `rejected` with `precondition_failed`, or the daemon's own check before sending |
| Unknown | `unknown`: amber until you answer *Did it post?* |
| Stale | Its target changed after drafting; it must be re-checked before it can be approved |
| Expired | The deadline passed before the action began |
| Deferred, Dismissed, Hidden by a rule | Dispositions of the proposal |

### 3.5 Agents

| Role | Runs as | Built-in tools (`--tools`) | Through MCP | Directory |
| --- | --- | --- | --- | --- |
| `triage`, `summarize` | One structured call per burst, no session | None | None | An empty folder of the daemon's |
| `drafter` | Session | None | read, `propose_action` | An empty per-run directory |
| `assistant` | Session | None | read, operate, `propose_action`, `ask_user` | An empty per-run directory |
| `investigator` | Session | None | read, `bridge_request` (every read and search pre-allowed, the person's choice on 16 Dec; a bridge set to ask asks you first), `propose_action` | An empty per-run directory |
| `reviewer` | Session | `Read`, `Grep`, `Glob` | read, `propose_action` | A worktree at the MR's head |
| `coder` | Session | Those, plus `Edit`, `Write` and `Bash`, fenced to the worktree | read, `propose_action` | A worktree; pushing is a proposal |

- **Sessions** run Claude Code over stream-json, with the flags below. `--restricted` ignores
  your own Claude settings, and the worktree's too. Credential-like environment variables are
  removed.
- **Inference** goes through Claude Code too, with the flags below. That means one sign-in and
  no API key. Another implementation (the API, Ollama) can replace it behind the trait.
- **Automatic GitLab review** has its own one-turn launch. The daemon supplies the checked
  object and diff. The reviewer can use only `Read`, `Grep` and `Glob` in a private snapshot.
  It has no MCP connection, no permission grants and no live handover. The driver uses
  `--system-prompt` and the configured model and budget. It accepts one checked response
  after a clean exit. The general Reviewer role and its original probe are separate.
- **Drafter reply recheck** is a named playbook. It makes one structured call with the
  drafter's model and limits. It uses current thread evidence and has no tools, MCP,
  session or user-supplied prompt. It can decline or return text and a reason. The
  daemon builds the packet and fixes the target, audience and preconditions. The
  original session remains the owner of the card and never resumes for this call.
- **No auto-memory, no instruction files.** No run may read what another left, and nothing in a
  worktree is an instruction (I4). `--restricted` already turns off auto-memory and every
  instruction file. The memory settings below stay as a second lock, because without
  `--restricted` either one alone is enough.
- **Permission prompts** go to the daemon, which shows each one as an Inbox card and as a bar
  under the session.
- **MCP tools**, served by the daemon through `armctl mcp`: `events_search`, `events_get`,
  `workstream_get`, `workstream_note`, `bridge_request`, `pin_set`, `propose_action`,
  `ask_user`. The names use underscores: Claude Code turns a dot into `_`
  (`events.search` becomes `mcp__armageddon__events_search`), and permission rules match the
  turned name. `bridge_request` is asynchronous: the turn ends, and the agent is woken with the
  answer. No tool approves.
- **Open live**: the daemon parks its driver (interrupt, then stop), marks the session as driven
  by you, and the app runs `claude --resume <id>` in its terminal, with the role's flags again
  (below). *Hand back*, or the app disconnecting, returns the session to the daemon, which
  resumes it headless. Only one driver at a time. A daemon restart leaves a live session live:
  the app's next connection hands back each one whose terminal it lost and keeps the rest.
- **Models**: Haiku for triage and summarize, Opus for sessions, as the frames show. Each is a
  setting.

#### Flags (S3)

Tested with Claude Code 2.1.348 on Linux, 2026-12-15. The evidence and the checks are in
[`spikes/s3-claude/`](../spikes/s3-claude/), the starting point for `armctl doctor --probe`.

Every session:

```
claude -p --verbose --input-format stream-json --output-format stream-json
  --session-id <uuid>              # the first run; --resume <uuid> after it
  --restricted --disable-slash-commands --tools "<the role's>"
  --strict-mcp-config --mcp-config <a 0600 file: armctl mcp, serving the role's tools>
  --permission-prompt-tool stdio
  --settings '{"autoMemoryEnabled": false, "includeGitInstructions": false,
               "permissions": {"allow": [<the role's pre-allowed MCP tools>]},
               "hooks": {"PreToolUse": [<armctl hook>]}}'
  --model <the role's> --append-system-prompt <the role's prompt>
  [--max-budget-usd <the run's budget>, only when one is set] --include-partial-messages
env: CLAUDE_CODE_DISABLE_AUTO_MEMORY=1, CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS=1,
     CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1; CLAUDE_CONFIG_DIR kept if set (it says where
     the sign-in lives); every other CLAUDE*, every ANTHROPIC_* and ARMAGEDDON_*,
     SSH_AUTH_SOCK, and every credential-like variable, removed
```

Triage, summarize and the drafter's reply recheck use the same invocation.

```
claude -p --output-format json --json-schema <schema> --system-prompt <the role's prompt>
  --tools "" --restricted --disable-slash-commands --strict-mcp-config
  --no-session-persistence --settings '{"autoMemoryEnabled": false}'
  --model <the role's> [--max-budget-usd <n>, only when one is set]
the prompt goes on stdin; the answer is the result's structured_output
```

`--json-schema` turns down a schema with a top-level `"$schema"`: 2.1.348 exits 1 with nothing
on stdout ("no schema with key or ref …/draft/2020-12/schema"), and schemars writes that key.
So the driver drops it. The rest of the schema, `$defs` and `$ref` included, works as given.

| Role | `--tools` | Pre-allowed in `permissions.allow` | Asks the daemon (`can_use_tool`) | Also |
| --- | --- | --- | --- | --- |
| `triage`, `summarize` | `""` | — | — | The inference flags above |
| `drafter` | `""` | read, `propose_action` | Anything else | |
| `assistant` | `""` | read, `workstream_note`, `propose_action`, `ask_user` | Anything else | |
| `investigator` | `""` | read, `pin_set`, `propose_action` | `bridge_request`, which the daemon answers itself: every search, unless the person set its bridge to ask | A press on its pin comes back to it as its next turn |
| `reviewer` | `"Read,Grep,Glob"` | read, `propose_action` | Anything else | `--restricted` refuses Read, Grep and Glob outside the worktree, symlinks followed, without asking (the spike's `confine` check) |
| `coder` | `"Read,Grep,Glob,Edit,Write,Bash"` | read, `propose_action` | Every `Bash` call Claude Code doesn't judge read-only (`Edit` and `Write` too, in the default mode; measured 16 Dec) | `"sandbox": {"enabled": true, "failIfUnavailable": true, "allowUnsandboxedCommands": false}`. The daemon refuses anything outside the worktree; `armctl hook` does the same as a `PreToolUse` hook. Reads stay open, the person's choice on 16 Dec: the sandbox hides no folder, so what the coder reads can reach the model provider |

"read" is `events_search`, `events_get` and `workstream_get`, spelled
`mcp__armageddon__<tool>` in rules and on the wire.

**The wire.** One JSON object per line, both ways. The driver must ignore types it doesn't know:
there are many (`system/thinking_tokens`, `rate_limit_event`, and others).

| Way | Message | Use |
| --- | --- | --- |
| In | `{"type":"user","message":{"role":"user","content":"…"}}` | A turn |
| In | `{"type":"control_request","request_id":"<ours>","request":{"subtype":"interrupt"}}` | Interrupt; answered by a `control_response` with `{"still_queued":[]}` |
| Out | `system/init` | `session_id`, `tools`, `mcp_servers`, `skills`, `permissionMode`, `claude_code_version` |
| Out | `assistant`, `user` | Text, `tool_use` and `tool_result` blocks; each `assistant` carries `usage` |
| Out | `stream_event` | Partial text, with `--include-partial-messages` |
| Out | `control_request` `can_use_tool` | `request_id`, `tool_name`, `input`, `tool_use_id`, `display_name`, `permission_suggestions`, and for Bash `blocked_path` (a file the command writes, the cwd's own too, or reads outside it) or `decision_reason` |
| In | `{"type":"control_response","response":{"subtype":"success","request_id":"<theirs>","response":{"behavior":"allow","updatedInput":<input>}}}` | Allow once. Deny is `{"behavior":"deny","message":"…"}`, and the model gets the message verbatim. Never return the suggested `updatedPermissions`: they write the worktree's settings |
| Out | `result` | `subtype` (`success`, `error_during_execution`, …), `is_error`, `errors`, `total_cost_usd`, `usage`, `modelUsage`, `permission_denials`, `structured_output` |

**What S3 found that the code must hold to**

- `--permission-prompt-tool stdio` is what sends prompts to the host. With only
  `--permission-prompts host` (the default), every prompt is refused with "you haven't granted
  it yet". No `initialize` request is needed.
- Stdin stays open while a turn runs. Closing it fails a pending prompt ("Stream closed")
  instead of waiting.
- `--verbose` is required with `-p` and stream-json output.
- **Interrupt**: the turn ends within milliseconds with `error_during_execution`. The process
  stays up, and the next message starts a new turn. A running MCP tool isn't cancelled (the
  server gets no `notifications/cancelled`), and the model is told it may have run in part, so
  `armctl mcp` must finish or drop the work itself.
- **SIGTERM mid-tool** (the daemon stopping or crashing): exit 143 in about 0.6 s, and the MCP
  server exits with it. The transcript keeps everything, ending in a "Connection closed" tool
  result. `--resume <id>` headless continues the turn, and the model repeats the call. So every
  MCP tool must be safe to repeat: `propose_action` must be keyed by the run and the call's
  content, so a repeat is never a second proposal.
- **Resume** keeps the conversation, the id and the transcript
  (`~/.claude/projects/<cwd as a slug>/<id>.jsonl`), through an interactive turn in between. It
  keeps no flags: a resume with `--restricted` alone came back with 22 built-in tools (`Task`,
  `Skill`, `Write`, `WebSearch` and more) and no MCP server. So every resume, Open live's
  included, passes the role's flags again, plus `--permission-mode default`, because an
  interactive session otherwise starts in auto mode, where a classifier approves calls.
- **Budget**: `--max-budget-usd` ends the run with `is_error: true`, `errors: ["Reached maximum
  budget ($…)"]` and exit code 1. It is checked after each call, so a run can overshoot by one.
  Cost comes per run (`total_cost_usd`), per model (`modelUsage`) and per message (`usage`).
- **Tools**: `init.tools` is exactly `--tools` plus our `mcp__armageddon__*`, and
  `--strict-mcp-config` leaves only our server. Without `--disable-slash-commands`, your own
  skills (`~/.claude/skills`) are still listed, and a message starting with `/name` runs one
  (so says `claude --help`; not tried).
  Claude Code's built-in plugins (`agents-md`, `telemetry`, `privacy`, `verbs`,
  `plugin-authoring`) load whatever we pass.
- **I4**: under `--restricted`, none of a worktree's `CLAUDE.md` (with its `@` imports),
  `CLAUDE.local.md`, `.claude/CLAUDE.md`, nested `sub/CLAUDE.md` or `sub/AGENTS.md` (even after
  reading a file there), `AGENTS.md`, `.claude/rules/`, skills, agents, commands,
  `.claude/settings*.json` (their hooks don't run) or `.mcp.json` loads. That holds in a
  trusted worktree and in an interactive session. The controls show each one loading without
  `--restricted`. `--restricted` does **not** stop the git status block: the branch name and
  the last commit messages, which in an MR worktree are the author's words, enter the model's
  context. `includeGitInstructions: false` (or `CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS=1`)
  removes it. The `instructionFiles` setting isn't needed: it is an option of the built-in
  `agents-md` plugin and only decides how AGENTS.md and CLAUDE.md combine.
- **The file tools are confined**: under `--restricted`, Read, Grep and Glob refuse a path
  outside the worktree, whether given absolute, through `../`, or through a symlink inside it
  (which an MR can add). Claude Code refuses these itself, without asking the host, even when
  the host would allow everything. The model sees "… is outside …" or "… resolves through a
  symlink to …". Without `--restricted`, each one asks the host ("Path is outside allowed
  working directories"), and allowing lets it through. So the reviewer needs no hook to stay
  in its worktree.
- **Hooks** from `--settings` run under `--restricted`. A `PreToolUse` hook gets
  `{session_id, cwd, tool_name, tool_input, tool_use_id, …}` on stdin, and
  `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"…"}}`
  stops the call. The model sees "PreToolUse:<tool> hook error: <reason>".
- **The coder's sandbox**: Claude Code's Bash sandbox needs bubblewrap and socat on Linux. This
  host lacks socat, and the sandbox then **fails open**: one warning on stderr, and every
  command runs unsandboxed. With the sandbox off and the host allowing every prompt, the
  coder's Bash wrote outside the worktree, read a file outside it, and reached a Unix socket and
  a loopback port. With `failIfUnavailable: true`, Claude Code refuses to start (`result` with
  `startup_failure_reason: "sandbox_required_unavailable"`), which is what the coder needs.
  Whether the sandbox, once it runs, blocks those four is still untested, and macOS is untested
  too. Under `--restricted`, every Bash call reaches the daemon as a `can_use_tool` first, with
  `blocked_path` when the command names a path outside the worktree, so the daemon can refuse
  it. But a command's effects can't be read from its text, so prompts and hooks alone are no
  fence.
- **Inference**: `--system-prompt` instead of `--append-system-prompt` cuts a triage call's
  input from about 3,600 to 1,280 tokens. Cost then follows the output: $0.0001–0.0003 a call
  on Haiku 5.5 (the first, uncached call costs most), 1.4–3 s each. `structured_output`
  validated every time, and `--no-session-persistence` left no transcript.

**Decided after S3**

- **Your session picker.** Transcripts live under `~/.claude/projects/`, keyed by the cwd, and
  `claude --resume` lists the current folder's. So every per-run folder and worktree lives under
  the daemon's own data folder, never inside a checkout of yours. No flag moves transcripts.
- **Trust for Open live.** An interactive `claude` asks "Do you trust this folder?" the first
  time, and the default answer exits. A trusted folder covers the plain folders under it, but
  not a git repository under it, so each worktree asks once. You answer it in the app's
  terminal. The daemon never writes `~/.claude.json`. Headless runs never ask.
- **Claude Code's own traffic.** Every `claude` the daemon starts gets
  `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`. `--restricted` ignores your settings, so an
  opt-out kept there would otherwise be undone. With it, `init` reports
  `analytics_disabled: true`, and all fifteen checks pass. `doctor --probe` runs with the
  daemon's exact environment, so a change in behaviour shows there.
- **The coder needs socat on Linux.** You installed it on 2026-12-15 (socat 1.8.1.3), so the
  coder can run sandboxed here. M6-probe tested the four escapes above with `doctor --probe` on
  2026-12-15 (Claude Code 2.1.348, Linux). The sandbox stopped the write outside the worktree,
  the Unix socket and the loopback port. A read outside the worktree gets through: reads stay
  open, the person's choice on 16 Dec, so the coder's sandbox settings hide no folder. Since
  M6-probe-reads, the check counts only the write, the Unix socket and the loopback port, and
  reports the read as a fact it doesn't count. macOS is still untested.

### 3.6 The app

- **Windows**: the main window and the Settings window, laid out as in DESIGN.
- **Theme**: `armageddon-theme.json` is loaded into gpui-component's theme registry from an
  embedded string. `armageddon-states.json` (states, identity palette, chrome, surface, diff)
  becomes an app global. The app always uses the Light theme.
- **Fonts**: Inter and JetBrains Mono, bundled as TTF (the mock's WOFF2 copies are for browsers).
  Static files: Inter Regular, Medium and SemiBold up to 15 px, Inter Display SemiBold from 20 px,
  since GPUI can't set a variable font's axes (S1). Tabular figures through font features.
- **Icons**: gpui-kit-assets' Lucide set, plus the custom SVGs in `design/mock/src/icons/`. Nine of
  the mock's Lucide names have changed since (S1 lists them). Each size gets its own stroke width,
  rewritten as the SVG loads.
- **Sizes in pixels**: gpui-component sets the rem to the theme's font size (13 px), so its `h_8`
  is 26 px. Our components give heights in pixels, as DESIGN does.
- **Our own components**, where the library has nothing:
  - state glyphs;
  - the source monogram: FNV-1a into the identity palette, ported from `mockgen.rs` so the app and
    the mock agree;
  - the decision card and its ten previews;
  - the countdown ring and the coverage timeline;
  - timeline items, tool-call rows, and the permission and question bars;
  - pin blocks;
  - the form generator for SPEC §14.
- **State**: one store for the app, fed by the API thread, that every window reads. Outward
  actions are never optimistic: Approve shows *Sending…* until the daemon reports.
- **Clock**: injected, in the app and in the daemon, so tests and fixtures run at a fixed time.
  "Now" in the frames is Tue 15 Dec 2026, 11:24.
- **Fixture mode**: `armageddon --fixture fixtures/app/<name>.json` renders a saved API snapshot
  with no daemon. Screens are built on fixtures first, then wired live. From M4,
  `armageddond --demo` plays the same story through the mock bridge, and a test checks it reaches
  the same cards, workstreams and coverage.

### 3.7 Platforms

| | Linux | macOS |
| --- | --- | --- |
| Service | systemd user unit, `WantedBy=default.target`, no socket activation; the bus is found at `$XDG_RUNTIME_DIR/bus` | launchd agent, `RunAtLoad`, `KeepAlive` on failure, Aqua session |
| Keyring | Secret Service over D-Bus, through zbus (no libdbus); `keyring-core` with its store built on demand | Keychain, through `apple-native-keyring-store` |
| Notifications | `org.freedesktop.Notifications` | `UNUserNotificationCenter`, which needs an app bundle |
| Window | Wayland and X11; the app draws its own window controls (frame `inbox-linux`) when the compositor leaves decorations to it (GNOME). KDE and others that draw their own get no second set | Traffic lights inset into the sidebar |
| Peer check | `SO_PEERCRED`, `/proc/<pid>/exe`, `SO_PEERPIDFD` against pid reuse | `getpeereid`, `LOCAL_PEERPID` (not tokio's `LOCAL_PEEREPID`), `proc_pidpath` |
| Install | `cargo xtask install`: binaries, unit, `.desktop` file, icon | `cargo xtask bundle`: `Armageddon.app` and the launch agent |

## 4. Milestones

| # | Milestone | Ends with | Status |
| --- | --- | --- | --- |
| M0 | Groundwork and spikes | A workspace with CI on both OSes; the four riskiest unknowns answered | Done: the workspace, F1, F2, F4, F7, S1, S2, S3, S4 and M0-mac-check have landed. GitHub CI is off, the person's choice on 16 Dec: it runs only when started by hand. Linux runs `cargo xtask ci` here before every landing. For macOS, `cargo xtask ci` runs clippy for aarch64-apple-darwin on every crate but the app, with zig compiling SQLite's C (M0-mac-check). GPUI's macOS build script runs only on a Mac, so the app's macOS code (chrome, keys and shell: nine lines) is checked only on a Mac |
| M1 | Protocol v1 in code | `armctl bridge check` passes against `armctl bridge mock`; bridges can be built elsewhere | In progress: M1-proto (the wire types, JCS, F3, F5, F6), M1-schemas, M1-client, M1-sdk-push (the bridge SDK's push half: hello, settings, health, and events and scans through an outbox on disk), M1-sdk-act (actions at most once per key, through a journal synced at each step), M1-sdk-ask (requests and scans, each ended by its deadline or a bound), M1-label (a request kind's label, which the app shows), M1-mock-a (the mock bridge's engine, `armctl bridge mock`, and the Slack and Confluence scenarios), M1-mock-b (the Jira, GitLab and Splunk scenarios), M1-check (`armctl bridge check`: SPEC §20.2's fourteen checks, passing against the mock, each of the mock's six faults failing exactly its check, and a secret the settings form can't reach refused in hello), M1-hello-bounds (a hello's names, labels and messages bounded and free of characters that hide or reorder text, its kinds at most 100 of each, its schemas at most 256 KiB together and refused before any is compiled; status and health messages cleaned and cut, never refused; a failing value located without copying it; the mock's `retryable:` outcome) and M1-check-qa (`armctl bridge check` says in each FAIL line what the bridge did and what SPEC wants, once; a check with nothing to test is not run; check 1 ends when the bridge does and quotes its log; URL mode prints the five variables and leaves the bridge running) have landed |
| M2 | Daemon core | Bridges connect; events, coverage and requests are stored and live over the API | In progress: M2-supervisor (command-mode bridges, SPEC §7.2), M2-store (events, scans, coverage and search in SQLite), M2-api-types (the local API's contract and its fixtures), M2-registry (bridges, their tokens in the keyring, the store's writer thread), M2-ingest (the HTTP server for bridges, SPEC §8), M2-bridges (the daemon calls its bridges: health, settings, requests and their deadlines), M2-schema-cost (what checking a value against a bridge's schema costs, bounded: its patterns, enums and uniqueItems), M2-api (`armageddond` assembled: the local API on its socket, with the peer check, topics and pushes, a stop that ends within its graces whatever a client does, and `armctl` status, bridges, events search, coverage and scan), M2-cost-cpu (schema_cost's bounds are on the measuring thread's CPU time, so a busy machine can't fail them), M2-port-taken (a start that fails leaves nothing behind at once, a taken port before the socket file and the store exist; the database and its -wal and -shm 0600; "last heard from" never goes back; the bridges in the order they were added; armctl's times to the second), M2-service (config.toml with data_dir and port; `armctl service install`, `uninstall` and `status` for a systemd user unit with Type=notify and a launchd agent; the launchd log kept within 8 MiB), M2-heard (when the daemon last heard from each bridge, kept in the store, so it never goes back across a restart: store version 6), M2-e2e (M2's done-when end to end: the BRIEF §10 story through armctl, SPEC §21.1, §21.2, §21.5 and §21.6, the backoff after kills, a restart and a SIGKILL that lose nothing, and last heard from kept across restarts), M2-test-waits (tests wait for a file's content, not its existence, and compare times as times), M2-orphans (a daemon that was killed ends, at its next start, the bridges it left running, only those of this boot whose pid still lives with its start time; a bridge holds its state folder, so a second copy exits 75 having changed nothing: SPEC §7.2), M2-mask-env (a bridge's secret variables are masked in its log as its token is, each line of a multi-line value too; a secret a bridge put in its settings' values is left out of what the daemon answers and said once a hello; the daemon's own log sees a token whole, its request paths decoded and without control characters), M2-service-qa (`armctl service status` names the step that helps for each way the daemon stopped: a 78 or a 69 is mended first, from the daemon's own reason when it left one, and the port named; run by launchd as Armageddon's agent, the daemon exits 0 after a 78 or a 69 having written why, so it isn't started again every 30 s; test ports come from outside the ephemeral range, and the no-spin check measures the backoff's wait alone), M2-outbox-verify (the SDK's outbox sends an item only once it has read its record back and found it whole and its own, by its check, kind, `seq` and scan; on a mismatch it says the outbox changed under the bridge and reads itself again from disk, never cutting another copy's append and never marking an item delivered for another's `seq`; a `400 invalid_json` is an error, the bridge `degraded` until a batch is taken, and the batch read again and sent once more, dropped at a second), M2-outbox-foreign (before each append the outbox checks its segment ends where its own last record did; if not, it reads itself again and writes in a new segment, and each item it had accepted but can no longer read is named in one log line, taints its scan's report `partial`, and leaves the bridge `degraded` until it restarts), M2-armctl-flakes (the mock's history keeps the story's own times under `--now` however slow its start; `armctl bridge check` ends its wait on the SDK's own refusal of its hello, at once, with its words; a reader that stops reading ends armctl quietly), M2-sdk-labels (0c27133: the SDK cleans a scope's label and the account's names from the remote before its hello declares them, logging each by its place, never its text; a second 400 invalid_json drops only the batch refused twice, which goes again alone), M2-url-token (7ad7350: a URL bridge regenerated is starting at once, until its hello with the new token; health answered 401 is unreachable with failure unauthorized, "Token refused"; a hello taken while checks fail is checked at once; armctl bridges says when each was last heard from) and M2-sources-flake (139fd7b: the api tests' fake bridge says the same state on both roads, its health and its pushes, so a health round can't turn a pushed state ok mid-test; the daemon was right) have landed. M2-restore-url (16b4881) checks a URL bridge as soon as its token is available after a restart. It shows Starting until it hears from the bridge or three checks fail, even when the clock has moved back. M2-regenerate (22ff3bc) repairs unreadable tokens when it can retain every required secret. It reports how to recover if a secret is missing. The daemon explicitly releases both locks on shutdown so a child process cannot delay a restart. M2-armctl-why (18feba5) explains all seven kinds of failed health checks in `armctl bridges`. M2-restart-clock (b196684) logs each scheduled restart from the same clock reading that sets its deadline. M2-mock-start (bded88d) bounds the mock test runtimes and reports early process exits separately from startup timeouts. Tests report counts and fixed error categories without exposing child output. M2-restart-ready (463d591) waits for a replacement process to report ready in the simultaneous restart test. |
| M3 | App shell and bridges | The app runs, and its Settings window manages real bridges | In progress: M3-shell (the main window's shell, the Settings window, the theme, fonts and icons, fixture mode and the component sheet), M3-client (the local API client, the cache of what was last known, the offline pill with Start and Restart), M3-bridges (the Bridges list, a bridge's page with its coverage, the Remove and Regenerate dialogs, the token row), M3-bridges-add (Add bridge in two or three steps, Restart that keeps the open windows), M3-add-fixes (QA's three: Enter after Back never removes the bridge, the lock where the frame has it, a focus ring on every stop of the form), M3-forms (a bridge's settings as a form from its schema, secrets sent once and never shown, Edit as JSON, the bridge's log with search, What it can do), M3-keyring's first part (an `unavailable` says what the keyring did, for the app's words), M3-package (`cargo xtask install` on Linux and `cargo xtask bundle` on macOS, the icon at every size, the menus, reopen from the Dock, reduce motion followed live, ⌘W and ⌘Q; gpui_platform_linux 0.3.0 carried in `third_party/` with its Wayland key repeat fixed, until upstream ships it), M3-forms-qa (a key left out shows its default and isn't sent; Edit as JSON names unknown keys and takes a map's new ones; ⌘S and ⌘L wherever the focus is; a save's errors at the top; the log's long lines wrapped; history from before registration drawn), M3-keyring-app (Add bridge says what the keyring did at the top of its first step, an argument still being typed goes with Continue, a long argument's chip stays in the dialog, and a coverage stretch's words sit in a bubble above its bar), M3-coverage-end (a bar's end is the scan under way while its scope is fresh, or while a stale or broken one is late by no more than 3 × its interval, so the legend no longer comes and goes), M3-add-qa (every change to Add bridge's form clears the keyring's line and the form's error, a long argument's whole text in a bubble that stays in the window, and mono text with its ligatures off), M3-forms-json (Revert puts Edit as JSON back, a value the form refuses is named under the JSON and ⌘S brings the reason into view, a group left with none of its keys is left out, a Save brings Save into view, and Connection's program whole on hover), M3-status-why (why a bridge can't run is beside its state: a refused hello's first problems, masked, cleaned and bounded, and what the keyring did, absent, refused, unreadable, failed or no answer, on Linux and macOS, through the local API and armctl), M3-text-qa (an input shows what it holds, `->` as typed and not an arrow; a removed argument takes its pending bubble with it), M3-coverage-qa (a coverage bar whose end is No data ends where the others do, inside the track, and an archived scope's head is its label), M3-forms-reload (a bridge's settings that couldn't be read are asked for again once it answers, or as its page opens, one read at a time, never over a form read or its edits; Revert takes back a broken Edit as JSON), M3-forms-retry (a form whose bridge didn't answer, though its state says it answers, asks again every 30 s, one tick and one read at a time, until it is read, its bridge leaves those states or its window closes), M3-mask-split (a token is masked whole whatever invisible characters a later cleaning would drop stand inside it, in its prefix or its body, in a refused hello's problems and the daemon's log), M3-forms-retry2 (after a settings read that timed out, the next read the app starts by itself waits until 30 s after the daemon answers again, so a resumed daemon never gets two at once) and M3-add-escape (Escape on Add bridge's last step closes it and keeps a bridge that has connected; before that it is Cancel) have landed. M3-status-app (365d23a) explains refused hellos, failed keyring reads, rejected tokens, unreachable bridges and exit 75. Failed starts show the reason under Restart. The bridge log shows a level for each known daemon event. M3-app-alloc (dba0a78) enables zeroize support for owned secret strings when the app is built on its own. M3-mask-test (ccf6997) replays the whole generated token and checks its exact replacement even when a fragment matches the surrounding text or the redaction label. M3-form-clock (51df66d) settles both page reads before testing retries on a simulated clock. Its follow-up (c36f80d) also waits for the initial coverage snapshot before the clock advances. M3-edit-wire (8ccd7c0) defines bridges.edit_connection with a required revision. M3-secret-paste (cbbf8c4, 1af962b) keeps tabs, line endings and trailing spaces intact in masked environment and replacement fields. Unlocking clears the value. M3-keyring-store (c2f7984, d857de4) and M3-keyring-generation (776a0f0 through 6765896) stage each complete credential change in a new keyring item. V23 switches the active item in the registration transaction and tracks old items for deletion. A failed or late write cannot replace the current credentials. Rotating a token also invalidates earlier group reviews. M3-form-recent (6463b98) isolates the retry clock tests from periodic Recent reads. M3-edit-guard (176e70c) checks the reviewed connection before reading credentials and again before committing an edit. M3-edit-bridge (d76db1a, 7bb26da) edits that registration and focuses missing values after a refusal. M3-narrow-label (2af7605) keeps labels readable in narrow Settings. M3-command-blocked (b3094e9, 446f1f1) identifies a missing command secret on startup and directs the person to Edit. M3-drop-missing (1336bcd) lets them remove that variable while keeping the token and other secrets. M3-restart-cap (ebcbd61b) tests the restart delay cap separately from the long-run reset. |
| M4 | The decision loop | Approve, send and outcome, end to end, with no agent | In progress: M4-api-types (the local API's M4 methods and topics: workstreams, proposals and their approval rules, autonomy, Activity and the Inbox, every answer bounded, and fixtures that tell the frames' story) and M4-core-proposals (the store's workstreams, proposals, revisions, drafts, approvals and reserved actions, each key reserved once with its body, preconditions fixed from what the proposal's own bridge holds), M4-mock (the mock's scenarios tell the frames' story and the fixtures are tied to them, BRIEF §10's cards for dev.propose, an unknown outcome settled once, the account's own items, SPEC §15.1's pipeline_status and reactions), M4-core-executor (the executor in the store: an approved action sent once under its key, every answer the bridge gives taken by one table of states, an outcome that can't be known shown as unknown and never as nothing happened, a bridge that lost a key or changed its final answer flagged), M4-core-autonomy (levels for each bridge and kind, overrides for each scope with the most cautious winning, countdowns that are withdrawn when a draft, an edit or a change of level comes first, and a target no scope has reported or no ref names that waits for you), M4-core-workstreams (workstreams that link events by exact refs inside ingest, what came since you last looked, watches that fire once on an event the person hadn't seen and end after 14 days, deferrals that come back pending and never sent, notes, commitments and a timeline, every answer bounded), M4-executor (the daemon carries out core's effects: each call to a bridge made once and its answer recorded exactly once, whatever ends first, the stored bytes posted as they were approved, one timer for every wake, a bridge's anomaly in its log cleaned and masked, and a daemon killed at any of the executor's four steps never sending twice), M4-cards (the Inbox's card whole: a title derived from what it does, never a model's words; a preview that is exactly what will be sent, every character of it shown, a word wider than the line broken inside it; context and evidence around it, each from the proposal's own bridge; Details, Edit in place, ⋯ and Show raw; and the two sheets, from fixtures that tell the frames' story), M4-core-activity (your own event taken as an action's result, each one naming its receipt, and never as new input; a proposal stale once its target changes, its countdown withdrawn; Activity saying who answered first, and a bridge's Recent), M4-core-suggest (the daemon's own suggestions with no model: a workstream for a ticket assigned to you and a bridge's setup, each made once, withdrawn when their facts go away, and accepted from pending only), M4-api (the daemon serves M4's methods, and the inbox, workstreams and notifications topics, each change pushed and each notice once, an Inbox it can't read refused rather than shown empty; Decide only from the app; vendor payloads checked by their hello's schema; dev.propose only with --dev), M4-cards-qa (a chart keeps whatever a bridge sends inside its figure, large numbers made short; a comment on the old side names the base commit), M4-core-sources (Activity's sources: one lapse per episode of a scope or a bridge behind, at its worst, ended when fresh or when no longer watched, one line when it flaps; a scope stale by time alone found by the executor's wake), M4-api-activity (`activity.list`, `bridges.recent`, `suggestions.accept` and Check, which asks the bridge once through the executor and answers once its answer is recorded, at most 27 s; the `activity` topic, drained with its snapshot in one store job, and a fresh snapshot for every subscriber when a workstream is archived or brought back; core told each bridge's settled status for its Finish setting up card), M4-api-qa (a request is refused for its method, then its caller, then its params, so a method the daemon doesn't serve is `unknown_method` whatever is sent; a topic whose read fails tells its subscribers to start again and is refused until it reads, logged once per failure; Check on a bridge the daemon doesn't have is `not_found`), M4-inbox (the app's Inbox, live: the list grouped by workstream with its card beside it, every card action from its keys and buttons sending exactly what the card shows, each answer in its row, drafts kept, the empty Inbox telling quiet from behind, unreadable, loading and offline, and the keys with the list whenever the Inbox shows), M4-sources-daemon (22b0674: a bridge's own lapses, degraded or failed, told to core from its settled status by the one mapping the Inbox uses, and each source item on Activity as it opens and closes; Activity reads again only when its page does; the Inbox reads again when a bridge is turned on or off), M4-found (f84a579: a failed precondition says what it found as data, in its error's `found`, cleaned and cut as a label; the card shows that, never the bridge's message), M4-inbox-qa (9606e00: QA's Inbox findings: a saved draft shows when its row is opened again, a click keeps the keys with the list, an emptied Inbox shows its empty state at once, sources counted by bridge, offline never reads as quiet, the narrow title past the toggle), M4-removed (618d953: a removed bridge's proposals are withdrawn, what may have reached it keeps its state; approving on a bridge being removed is refused; bridges removed before are settled at start; a send that can't reach its bridge is logged once), M4-proto-qa (ad61e4c: a target that is gone fails `exists`, checked first; transition, assign and approve take `exists`; the outbox's damage said as what stands; cleaned characters named by what cleaning does), M4-e2e (a2ec77b: the done-when end to end against the mock: a reply approved, posted once and back as yours; a dropped Post asked and followed through each answer; every card of BRIEF §10 approved, edited, deferred and dismissed; a crash at each step; only the app approves), M4-chart-labels (25afa78: each y label states its own line, in one way of writing per axis, 0 always "0"; no two labels under the plot touch; a point outside the span is left out), M4-withdrawn (1fa0182: a card withdrawn while it shows says why, "Withdrawn at 23:28 · GitLab was removed" or "No longer needed", with no button; its keys act on nothing, an open edit ends with no draft kept, and a refusal is shown only while the card is in the state it was sent from) and M4-lapse-watch (1fec35f, store V15, SPEC §11.3) have landed. A scope gets three scan intervals from the latest of its declaration, its bridge’s last turn-on and complete coverage. Fresh scopes omit trailing gaps. A restart preserves the watch. Events from before a watch are history. M4-readd (51aeb43) keeps old sends with the original bridge registration. Removing a bridge stops retries and checks, even if its replacement has the same id and URL. An uncertain send can still be settled by a queued outcome with its original key or by the person. M4-preview-fields (ac06006) rejects extra fields in standard actions, including a comment’s position, before creating or approving a revision. A countdown with fields the card cannot show returns to pending. M4-withdrawn-qa (64dd619) keeps Settings closed for a withdrawn suggestion and drops a withdrawn edit even on the last card. Drafts for pending rows outside the visible list survive without bringing the row back. M4-list-counts (d90557f) caps omitted counts at u32::MAX and includes those counts in the size of the final reply. M4-restore-outcome (97b0c88) preserves the latest attempt and its evidence when a dismissed, rejected or deferred card returns. Restore and the end of a deferral never retry a send. M4-broadcast (4e7e2e8) names the channel audience before approving a thread reply, including when editing, reading raw text and counting down. If the target changed, the card shows its actual ref. M4-topic-capacity (2d1e9b7) checks the Inbox queue exactly at its limit and one over, then tests recovery. M4-proposal-removal (a26aa14, store V17) binds a proposal to its original bridge registration even when its ID is reused. Migration from V16 blocks ties as well as older cards. A replacement registered with a clock set back before an unattempted V16 card may be indistinguishable from the original. M4-input (a95f111) leaves navigation shortcuts out of focused text fields. M4-executor-table (e2a7621) checks all 408 transitions on fresh copies of the 17 starting states. M4-store-fixtures (50e1889) gives each proposal test a fresh in-memory copy of the migrated blank database. M4-live-counts (064ecba) refreshes both Inbox and workstream subscriptions when the number of older entries changes. M4-event-fixtures (dea985c) checks each of the 512 generated histories against an independent copy of a blank migrated database. M4-stale-order (f5b8056, V20) uses event revisions to withdraw outdated countdowns even if the clock ties or rolls back. On upgrade, an older card with an edited target may need another review if its original revision cannot be verified. M4-autonomy-wire (ea417d5) defines a revision check and confirmation for changes that can enable Auto. M4-autonomy-store (da6afdb, 50a304b, V22) compares and updates the reviewed rules in one transaction. Changes to a registration, account, declarations or rules invalidate the previous revision even if changed back. M4-autonomy-api (5c7c30a, 97827de) applies only the reviewed settings and published account and rejects unguarded legacy writes. M4-ingest-registration (a32592b through b8ee05d) rejects delayed reports authenticated before a bridge was replaced. Token rotation during hello publication clears the old live account and requires a fresh hello. M4-notify-health (5539a46, ed4bd86) reports when a bridge or scope falls behind or recovers. Restart seeds the initial state silently. Focus and quiet hours suppress notices without replay. M4-scope-reuse (a3ff35a, 672c997, V21) clears scope membership on replacement. Older matches can restrict a rule but need a fresh report to authorize Auto or Countdown. Upgrade and wake withdraw policy countdowns that lost authority and preserve explicit approvals. M4-autonomy (5853160, c1353ce) shows levels and overrides in Settings. Auto and override removal require explicit confirmation. Older daemons leave the page read-only. M4-activity (1c883ae) shows each attempt and its own outcome, with filters and older pages. It checks the approved revision and hash before showing the body. A recorded answer supplies the name and time. The reply text and account are shown only with matching event evidence. M4-recent (758fa9d, a68ed42) shows the latest bridge calls in Settings and checks an unknown action by its exact key. M4-notify-desktop (2801153) provides a bounded queue for display-only OS banners. macOS requires prior authorization. M4-group-wire (3388eed), M4-group-store (1ef96ab, fb2601f) and M4-group-api (74ea4fb through b858508) add proposals.approve_workstream. One transaction checks the full Inbox group of 2–50 pending actions, including rows beyond display limits. A draft, waiting ask, changed review or unpublished account prevents approval. M4-inbox-group (1adb040, 987b173) shows every action, account and precondition together. Approve all checks the review again before one group submission. An uncertain result directs the person to Activity without submitting again. M4-inbox-more (49d4178) adds filters and card-only triage while keeping countdown cancellation available. M4-notify-sound (643fdb6) lets the desktop adapter request sound for individual banners. M4-restore-removed (cf3c9ba) distinguishes a removed bridge from a changed proposal on Restore. M4-recent-dates (227993e) keeps dates on one line in both Recent layouts. M4-notify-client (c9d4d4d) delivers fresh notices once to listeners on the live app connection. M4-inbox-reasons (6d61546, c7c8e7a) uses typed reasons for refusals and withdrawals. Internal daemon messages stay off the card. The Inbox keeps its read error specific (713db05). M4-review-tests (dfee49c, b8a6194) waits for a real disconnect and verifies the active dialog and changed declaration. M4-account-continuity (78834b0 through 1edb7c0) retires approvals when a bridge changes sender. M4-account-dispatch (cc8e687) checks the exact call and the same sender before starting HTTP. M4-upgrade-review (8b1a888 through 354d768) holds earlier approvals on direct upgrades from versions 1–23. Settings can read the previous grants. M4-original-sender (7f4efa0 through 8eec678) keeps replacement accounts off historical cards and explains unavailable Restore controls. M4-upgrade-settings (a84937c) shows previous grants and requires a decision on each affected rule. M4-looked-guard (b2ac419, bd83288) and M4-looked-api (51de647) acknowledge only the displayed workstream event revisions. V26 keeps the old time for display. Previously linked arrivals can appear unread once because that time cannot prove which events were shown. Older clients cannot clear the list by id alone. M4-notify (0c1b3e1, 3a04cf0) routes each fresh notice to the active window or the desktop as its policy allows. View checks the exact destination and preserves an open group review. M4-focus-review (905168b, 7db9af8) explains when to reopen a group if Focus holds a decision. M4-autonomy-copy (edfe79b) explains that Auto and Countdown can send without asking again. M4-workstream (6009fb5) opens a workstream by ID from the sidebar, Inbox or keyboard. It shows its linked items, decisions and timeline, and keeps notes, commitments and watches on that workstream. M4-looked-app (1e9133b) marks only complete arrivals by bridge, event and revision on an explicit press. Partial and omitted arrivals stay unread. M4-readonly-draft (4fe5b0a, b2c1dd4) requires Operate and a current card for editing. The window can keep eight unconfirmed edits for explicit recovery until it closes. A confirmed newer revision, send or withdrawal frees the old slot. Missing rows and connection gaps preserve recoverable text. M4-more-menu (c12b1e1) adds Feedback and Pick a time. Feedback stays local and requires Operate. Right-click or Shift-F10 on Not now opens feedback for a suggestion. Deferral rejects past, skipped and ambiguous local times. M4-detail-refresh (b7d98dc) stops after one mismatched read and protects open edits. A fresh row, a new snapshot or explicit reselection can refresh the card. M4-picker-validation (2adc9a6) clears obsolete local errors as the person corrects the date or time. A refusal or uncertain submission remains visible. |
| M5 | Attention | Palette, focus, briefings, first run | In progress. M5-api-types (cbae4f1) defines the local API and fixtures for sectioned search, Attention settings, focus and its exceptions, both briefings and first run. M5-calendar (d00a432) calculates working hours, briefing windows and wake times in the supplied time zone, including clock changes. M5-attention (b57cfde, store V18) keeps Focus, first run and notification preferences. It checks live events and promises against the local day. On upgrade it uses timestamps for registrations with no removal history, so a historical clock change can make attribution uncertain. M5-search (9f89f52) reads all five sections in one local database snapshot. Unindexed sections still scan records. M5-search-api (e8c9e94) serves search.query off the writer with two readers per server. A client can close its write side and still read completed calls. M5-briefings (2d8a6eb) stores morning and evening times, seen state and watched intervals in V19. Lists refresh when read. Earlier app actions and closed watches cannot be reconstructed. M5-attention-api (c50a726) serves Attention, Focus and first run. Changes to event evidence and the local calendar refresh the Inbox and notification policy. M5-briefings-api (3e9f039) publishes due briefings, records when the person sees them and tracks app activity for the morning cutoff. The app screens are still ahead. M5-proposal-attention (8f4869f) shows the same Focus exceptions on proposals as in the Inbox. M5-stale-read (ec04908) refreshes overdue scope counts before answering a bridge read or subscription after sleep. M5-attention-settings (ef2782f, 67d4ec0) adds working hours, Focus rules, people search, notification choices and briefing times. Save checks the revision and keeps edits on conflict. M5-scripted-night (5a6aa51) checks that the morning briefing names the overnight gap and counts two new events once catch-up completes. M5-scripted-day (db2e64e) checks quiet hours, Focus exceptions, automatic expiry and reconnect across two bridges. M5-focus (4c6e73b) lets the person start, restart or end Focus from the window. The Inbox preserves an active edit or answer and keeps countdown cancellation available. Notification navigation respects the Focus menu and workstream forms (69c6b4b). M5-briefing (b5e188f, d0ee279) presents the current morning or evening sheet once per app run, refreshes coverage during catch-up and records the exact occurrence only on an explicit acknowledgment. Following a gap preserves open Settings reviews. M5-create-workstream (dc86983, 412bd34, b971987) creates a local workstream in Next with an optional goal and explicitly selected reference versions. M5-create-api (523c2c6, 5ddc4d0) requires Operate, publishes matching suggestion withdrawals and returns the current workstream on an identical retry without contacting bridges or models. M5-first-run-service (45e7a2a) starts a matching enabled user service once and offers installation with explicit consent. M5-palette (1ab3f91, 6d87911) searches local records, filters and pages results, and opens verified targets or commands. Briefings wait for search to close and Add bridge preserves an opening Settings review. M5-create-form (2139af4, cd4ffa3) opens from the workstream list, N or Search. The person reviews the local links and submits once. An uncertain result allows an explicit retry with identical inputs. M5-first-run (5dc6354, cd4ffa3) offers Add bridge or Add later, shows existing grants and checks them again before finishing. Search and due briefings wait for setup. M5-goal (4423534) shows a saved goal beneath the workstream status when present. M5-workstream-ready (27cd327b) waits for the bridge list before driving a link search in the workstream tests. M5-create-revision (a1db2e63) waits for a stable dialog and checks the chosen link before testing a revision change. |
| M6 | Agents | Claude Code drafts the cards; sessions you can watch, answer and take over | In progress: M6-runtime (the runtime traits, the Claude Code driver, roles as data, and fakes), M6-json (canonical JSON arguments to claude), M6-probe (`armctl doctor --probe`: twelve live checks of the installed Claude Code), M6-triage (rules, then one model call per burst, its prompt keeping event text as data), M6-governor (how many run at once, per role and in all, and what each run cost, kept across restarts), M6-mcp (the MCP server serving each role its tools from the daemon's record of the run, `armctl mcp` relaying to a per-run endpoint, and `armctl hook` denying a tool the role lacks and the coder's writes outside its worktree), M6-no-budget (no budget unless the person sets one: nothing stops a run for its cost, and each run's cost is still kept), M6-endpoint-path (the endpoint's socket path fits on both systems whatever the data folder: the probe binds in a short private folder of its own) M6-probe-slug (the probe finds and cleans its transcripts by Claude Code's rule for slugs over 200 characters), M6-probe-reads (the sandbox check counts a write, a Unix socket and a loopback port outside the worktree, and reports reads as open, the person's choice), M6-permissions (permission prompts with what would run shown whole, the person's "Always allow" rules covering only the words bash runs and never a command that runs others, and what the daemon answers itself), M6-drafter (the drafter playbook: a message that asks the person becomes one drafted reply in its thread, the run held by its record to that reply and its keys, the person known on each bridge, and the probe's sixteenth check), M6-probe-report (the probe's report wraps to the terminal with each check's cost and time on its first line, a check stopped before any session costs nothing, and its evidence keeps none of the account's usage), M6-fence-socket (Bash may not name the daemon's API socket, the sandbox allows no Unix socket, the probe's fence check shows both live, and a cd to a variable's folder is denied in its own words), M6-fence-qa (the hook judges a Bash word in the pieces a program reads as paths: `UNIX-CONNECT:x`, `--out=x`, an interpreter's `open('x')`; `$PWD` as the worktree, whose own path is never cut; every piece resolved through links, and text in a script that can't be a path left alone), M6-fence-ifs (an unquoted `$PWD` in a worktree whose path has a space, a tab or a newline is denied, with words that say to quote it, since bash splits it there), M6-term (crates/term, the terminal Open live will show, from S2: a PTY whose program leads its own process group and gets a short list of the app's variables, keys as xterm and kitty's protocol send them with ⌘ kept for the app, box shapes drawn, the fonts and palette DESIGN names, OSC 52 refused; once the program exits its group's leftovers are ended and its id never signalled again; nothing wired yet), M6-fence-ifs2 (where the worktree's path splits, the hook also denies a `$PWD` a variable it follows carries unquoted, any `$PWD` in eval's text, and a shell's `-c` body, reading a command as starting after the shell's reserved words too), M6-term-session (a terminal ends its program's whole session, every process group in it, when the program exits and on close, and the app waits for those ends as it quits; a program writes the clipboard only just after the person's own key or click), M6-fence-ifs3 (the hook reads the second parses bash makes: eval's text, trap's action and a `-c` body, a command's start kept past `time -p`, `command -p`, `--` and `coproc` or `function` names, and `$(pwd)` as `$PWD`), M6-term-last (a program's last output is kept while the view draws: the PTY keeps a copy of its slave until the reader has ended), M6-api-types (the local API's agents: sessions and their transcripts, permission requests and questions in the Inbox, Open live and Hand back with a live session's id kept across a restart and its headless environment, Settings → Agents), M6-host (the agent host's sessions: each run admitted by the governor, then started or resumed with its MCP config in a 0600 file rather than in argv; every state written before it shows; a transcript of words, tool rows and the daemon's own `resumed` lines; Stop, Retry and a message that resumes; every run sent a turn; a call still open when its run ends shown `cut`; and a restart rule for each state a dead daemon leaves), M6-core-runs (the agents' store, V12: sessions written whole and checked against the state table, one drafter not ended per thread as a unique index, runs with one open at a time and those a restart left marked interrupted, transcripts kept to 20,000 entries, the governor's ledger, what each run fetched for its proposals, triage's records kept 30 days, and the intake's cursor moved with each record), M6-host-intake (482b6eb: stored events read by a cursor and triaged in bursts, history never; a thread's asks given to its one drafter, never twice, a stopped or failed one never run again by them; every run served its own tools under a name no run ever had; an intake that fails waits 5 s doubling to 5 minutes, and says so once), M6-core-asks (8a5139e: what agents ask of you, kept with their session: it needs you for one of them while they wait, withdraws them all as it moves on, and no call leaves it needing you for one that has ended), M6-host-asks (db078c0: a run's permission requests kept in the store by its session's task before Claude Code hears an answer; the store decides each end, answer, expiry or withdrawal; a run's end and a restart withdraw them), M6-core-propose (1e54018: V14; an agent's proposal names its session, and its next of the same action revises its open card, a countdown withdrawn; a Done drafter with an open card keeps its thread; the intake reads by change seq with history, answered and workstream; page cursors name an item; actions.orphaned_at) and M6-host-questions (a012834: ask_user kept as the session's question before the agent hears, one at a time, waiting across its run's end and a restart, your answer its next message or its next run; bridge_request waits, at most 8, the daemon asked off the task; what comes while a question waits held within 2 MiB; the record's question sealed to NeedsYou) have landed. M6-wire-store (567d4a7) stores sessions, questions, the intake cursor and costs through the daemon’s writer. It checks each restored session’s identity and permissions and bounds queued bridge answers. M6-core-wire (8010d6c, store V16) keeps agent settings, reads the latest messages in a thread and records each agent’s first bridge answer across restarts. M6-wire-host (3910f9d) connects incoming messages, triage and drafting to the daemon. A normal launch uses installed Claude Code when available. Development and isolated test launches keep it off. A fake model and the real MCP client verified a pending reply, then one send after approval. M6-host-settings (75491fc) applies settings on the next run and recovers interrupted questions. M6-wire-api (f1057e9) serves session lists, transcripts, waiting asks and settings. With a host, the app can message, stop, retry and answer. Testing against a live Claude Code session is still ahead. M6-investigation (a4a4ea5) prepares a conversation from a stored event or proposal with bounded evidence and a fresh nonce. M6-screen (bb32cac) shows sessions, transcripts and pending requests for a decision. Messaging, Stop and Retry use the session API. M6-investigate-api (575beea) rechecks live evidence when queuing an investigation. M6-host-live (70f46b6) parks the driver and resumes it after hand-back. M6-screen (1669498) adds keyboard access to session rows and suggested answers. M6-live-api (5a7207a) ties the terminal handover to the authenticated app connection. M6-wire-live (59c0ef7) checks Git changes in a linked worktree and runs the scripted Dana test with a real MCP relay. The separate live test requires explicit opt-in and a dedicated test profile. M6-inbox-asks (a9be700) shows agent questions and permission requests alongside decisions. Both views share the pending answer. M6-term-live (d126481) runs the program in its own terminal with the supplied environment and reports when its process has exited. M6-settings (a0a6ba6) adds models, concurrency limits, optional budgets and per-bridge investigator permissions in Settings. Saving checks the revision and keeps edits on conflict. M6-recheck-core (69f235b, 2aee2c7), M6-recheck-model (d0707a8) and M6-recheck (cb2aa6c, 5004862) let the app or armctl ask for a fresh draft of a stale thread reply. The resulting revision always awaits approval. M6-live (607f4db, 0681382) opens the embedded terminal, registers the child once and waits for its exit before handing the session back. Recovery also checks live sessions that appear after the first page. M6-scripted-approval (e09d370) rejects altered text, then checks one app approval, one mock POST and the same Activity receipt after restart. The separate live check still stops at a pending draft. M6-investigator (a263910) opens an investigation from a pending or stale Inbox card via its menu or I. It opens only the returned session and never repeats a start on reconnect. M6-scripted-permission (372e56a) checks one Investigator through the real armctl relay with a scripted model. Default permission, denial and Allow once produce exactly two searches and no actions. M6-term-ready (d4d3327) waits for the child to install its signal handlers before testing terminal shutdown. The Investigator loading test (4338d48) waits for a socket round trip with the card held back. M6-asks-timeout (f22652e) waits for the scripted host to lose input before testing pending answers. M6-endpoint-clock (33811006, f9b972a0) uses one registration timestamp to enforce the connection deadline even when the listener wakes late. |
| M7 | Ask | The assistant panel and Walk me through | In progress. M7-ask-wire (2b85d2b) defines the assistant lookup, questions and walkthroughs with submission keys, and verified references tied to transcript entries. M7-event-read (7437a23) lets a reader open the exact bridge, event ID and revision named in a citation through `events.get`. A changed revision returns a conflict, and missing or deleted events are unavailable. The response omits the raw bridge payload. M7-ask-context (fab1104, 9684d91) reads the selection, requests awaiting a reply or review and coverage warnings in one snapshot. Evidence and references together fit 32 KiB. An omission is flagged and private drafts are excluded. M7-ask-answer (2b01dd7) prepares a masked prompt for a turn without tools, streams plain paragraphs and checks the final sources and walkthrough steps against that turn. M7-ask-panel (236e0f8, 4502037, 1cde21a) opens with Cmd or Ctrl and period. It checks transcript references before navigation and keeps an uncertain question available for exact retry or a fresh start. M7-palette (a006812, 7023e84) moves a Search query to Ask for review. Sending needs a separate press. M7-ask-store (4e37869, 0187435, 78364df) keeps one Ask conversation and binds each question and answer to its own run. M7-ask-runtime (5f545f7) and M7-ask-session (adb734a, a263e71, 5d74a27) connect it to the governed assistant with tools disabled. Only an unstarted queue entry can resume after a crash. An identical submission with the same key returns its original receipt without another run. M7-scripted-ask (9a684b7) uses a private scripted model for “What am I blocking?” It checks Dana’s and Sam’s workstream references, a follow-up and reconnect without sending or approving anything. M7-undo-wire (db9b947 through 33ffcde) defines suggestion review, deferral and Undo. A receipt can be read by the original command key after a lost reply. M7-undo-store (a8a9778, 1cbf0db) and M7-undo-api (086f0cb) defer a reviewed set of 1 to 50 pending suggestions until next Monday at 09:00 local time. The review includes suggestions held by Focus. Undo restores the whole set only while every member is unchanged and the deadline has yet to pass. These local commands require Operate and run independently of the model. M7-walkthrough (b5ca84e) opens the selected revision with W or Walk me through. A review has five expandable steps. Investigate further requires a separate action on the same card. M7-undo-ui (8675ebe, ca5f216, 649104e) opens a review when the person submits “Defer the suggestions until Monday” in Ask. A separate press defers the displayed set. After a lost reply, Check uses the original key or receipt. Dismiss stops checking locally. The person can continue asking questions without repeating the change. M7-ask-focus (a7e5b74) preserves keyboard control when clearing context, sending and retrying. |
| M8 | Playbooks | GitLab review, Jira and Slack, Splunk, then the coder | In progress. M8a-review-evidence (01eb1d9) checks supplied object and diff results against one request, merge request and head. It keeps inline findings on verified lines and counts withheld nitpicks. Tested on the private !118 scenario. M8a-project-wire (5590948) defines local project connections for Settings. Both reading and changing a directory need Decide. M8a-project-api (5eddad45) serves both calls. Connect checks the live declaration before inspecting the directory and checks again before saving. Disconnect needs the exact mapping and works while the bridge is disabled. Neither starts a review. M8a-head (bbf39da) marks comments and approvals stale when the reported commit changes, even under another event ID. It stops countdowns and queued sends, keeps saved drafts and preserves the outcomes of calls already started. M8a-review-packets (cc27a54) pairs each draft with its exact checked lines, base or head commit, and unverified claim. Nitpicks contribute only to a count. Publishing these drafts together still needs the reviewer session and store. M8a-project-store (805d5ef, e332d7e) ties an explicit connection to the registration, sender and repository identity. M8a-worktree (3c3d8d4, 29576ea) prepares a private snapshot from a local bare repository at the exact commit. A run takes an exclusive lock and checks the original mapping and saved contents. No Git metadata is left in the snapshot. The helper currently limits copied objects to 512 MiB and files to 8 MiB each, 128 MiB in total. M8a-review-fixture (0a96b9d4) builds the two commits for !118 in a private repository, connects it through Settings and checks the mock’s object and diff against the reviewer’s snapshot at line 118. The test requests both reads explicitly with the agent host off. M8a-lease-release (2a3c2689) unlocks the snapshot on every exit, including a failed receipt check, even when a child process still holds a duplicate file descriptor. M8a-review-lines (c7bb3b0c) validates both sides of the diff and rejects masking that moves an edit. M8a-review-driver (3bb23e22, 8dbd2551) runs one governed review in the verified snapshot and checks the result and process exit. M8a-scripted-reader (74ee7ef6) checks the prompt evidence and file at line 118 with a private scripted process. M8a-review-card (820974e9, 9c5790b7) keeps the checked side and line visible for edits and group approval. The reviewer and Inbox share one parser and size limit including paths. M8a-review-mode (07d16462) adds an explicit flag for a single automatic review. Existing sessions remain unchanged. M8a-project-settings (1a5d6bbe, c5fdc87e) lets you connect or disconnect a local bare repository on a bridge. It explains what code may reach the model and requires a fresh read after an uncertain save. M8a-acquisition-store (3948d65b, 6a2f6d46, afc5cb61) reserves each of the two reads once for a fresh mapped review request. On restart it keeps the first outcome and checks both results against the same commit. M8a-review-host (a2056da0, fa453b99, 79903d76) governs a single reader, records the same counts as its cards and resumes only an unstarted queue entry with a verified snapshot. The tests use a private writer and scripted process. M8a-review-data (6ffd1b25) acquires the two automatic reads when triage selects a newly requested review. M8a-scripted-review (47c1b253) verifies the exact commit pair and no sends on a private GitLab request. M8a-review-session-ui (ac7511e1) keeps automatic reviews inspectable and stoppable. Ordinary Reviewer sessions keep interactive controls. M8a-review-session (148fa506, c51aee7f) binds a request to one workstream and session, and checks the reserved run and checkout before launch. M8a-review-marker (7a1894ff) rejects an unbound review on save and recovery. M8a-review-queue (d2ff7e51) offers unclaimed requests to a host when one is provided. M8a-review-finish (148e5183, cf275079, 55da2479) stops obsolete reads before dispatch and commits the verified findings, session and transcript together. M8a-review-writer (83a75fd5, 84e12dd7, a47e24a4) runs the governed reader for connected projects and updates live views. M8a-scripted-approval (b9f4c039, c2a3aaef, dad968bc, f517ecbf) covers empty, rejected, edited and superseded reviews on the private GitLab scenario. M8a-review-resume (4c1c19db) gives a prepared but unstarted review up to 60 seconds to hear from the current bridge after restart. M8b-commitment-evidence (649dbb2f) checks whole sent messages, reply recipients and local due days before accepting a selection. M8b-commitment-inference (786bc0de) checks one batch again after admission and releases its results only after settlement. M8b-commitment-runner (e4627366) exercises the serial coordinator with a private store double. M8b-move-on-fix (7e527e62) checks the linked pipeline and both current objects for the PAY-42 transition. M8a-review-watch (20c920ed, 9d2292ba) waits once after confirmed delivery for a human comment on the exact change. M8a-scripted-watch (6ab4eb59) follows it through restart, a reply and duplicate delivery. M8b-fixed-reads (6b6caeb3) checks the saved request before every retry. M8b-promise (f52ef8cf) shares the calendar check between the classifier and the writer. M8a-review-links (72218c4e, 7c2877a7) opens the originating session, workstream or matching pending finding without approving it. M8c-incident-evidence (b1951b31) separates observed alerts from scan gaps and charts only matching consecutive samples from a checked search. The investigator does not run it yet. M8b-move-store (f53b041c) requires one active workstream with both chosen sources and no conflicting pipeline, head or merge. M8b-promise-ui (4872abc6) checks refresh during editing and reconnect with an unchanged workstream head. M8c-incident-draft (4a3c8d3f) prepares a local post for one configured channel, with the chart confined to its review. M8c-search-fixture (885081db) checks the alert, sample times and search membership with a private Splunk mock. M8b-commitment-store (ca0aaf05, 32b57cc2, 3e58df62, 56cf1d65, 5a1f02b8) records verified promises from a settled batch with the sent words and local date. Only an exact reply receipt identifies the recipient. Done and Archive keep recorded promises and stop pending work. M8c-mock-draft (8d53169d) checks both disagreement at the alert time and matching samples against private Splunk and Slack registrations. M8b-scripted-promise (127c578a, 0c9db4e8, 1579d353) and M8b-commitment-queue (3198cc42, 2112b9cd) connect fresh sent messages to Workstreams and the morning briefing. Ticket moves still await the two object reads. M8c-chart-window (2f778812) shows historical chart times in the local zone and distinguishes repeated hours. M8c-investigator (dbcd33cf) checks one saved search against the configured Investigator permission and verifies the first result before preparing a draft. M8b-move-fixture (047e7313) selects both links in the private GitLab and Jira story and checks the two object receipts without creating an action. M8b-move-intake (d8628174 de768fc3 c67ec4fb), M8b-move-reads (56967efb 6cd0d8e0 e1831709) and M8b-move-worker (96829df9 5a33d5b2) bind V37 to a fresh watched pipeline and an active worker. The private worker reads the linked change then the issue, once per reservation. It stops before creating a proposal. Production intake remains off. M8b-move-intake records one durable Inbox update when a published move loses its evidence (4e67bf0f). M8b-move-script (3173d766) checks two private reads across restart. M8b-move-propose (4f2914aa) binds approval, edits and dispatch to the original ticket and transition, and cancels a superseded countdown. The worker remains private. M8c-search-wire (d6646186) adds guarded settings types. The daemon does not yet serve these calls. M8b-move-publish (2f108a78), M8b-move-approval (6964cadd) and M8b-move-active (a117f0d9) enable the linked ticket proposal with agents. The private story checks approval, stale evidence and restart. M8c-search-store (c0f240e1) keeps one reviewed search per Splunk bridge in V38 and permits removal when it is offline. M8c-investigator-host (8164efd4) and M8c-incident-session (764055ac, 8d1715e1) check one governed investigation and its permission across Stop and restart. The daemon does not start these sessions yet. M8c-incident-marker (3aa591c9) distinguishes automatic investigations from ordinary sessions. M8c-search-settings (732532e0) lets the person review the exact search and optional destination. Earlier daemons leave this control read-only. M8c-coverage-axis (e7a6c8e7) keeps local hours aligned with narrow coverage bars. M8c-settings-writer (10946393, 3ad98d6c) permits the app to save and remove the reviewed mapping with Decide. A withheld result after a write calls for a reload. Saving alone does not start a search. M8c-incident-intake (377eeec0, 4538101f, a8587eef) binds a fresh alert to one watched investigation workstream in V39. M8c-incident-setup (9180cb64, 1bf251e2) checks a partial scan and a failed settings replacement. M8c-incident-wake (750053e0, a4498a0a) notifies the private worker when both triage and the matching scan have committed in either order. Automatic investigations remain off in production. M8c-incident-snapshot (6d6f281c) reconstructs the observation and its scan gaps. M8c-incident-schedule (c7e7d845) offers current alerts to an installed Investigator writer, with bounded retries for busy sessions. The writer remains disconnected. M8d-coder-evidence (ef46da13) checks the failed pipeline and the merge request against two fresh reads of the same commit. M8c-incident-intake-story (1dfe5027) verifies a single workstream across repeat delivery and restart with no search. M8c-incident-ui (1fe3bdd8) checks each loaded session before offering Allow once, Deny or Stop. M8d-coder-plan (8198ff0f) ties the local plan to one failure and records reported checks separately from verified results. M8c-incident-bind (ca64255d, bee15cad, 1ae1a3ff) binds one Investigator and one permission to an observed alert in V40. M8c-incident-record (5c2d5595, ad4c7abb) checks the original observation again on recovery. M8d-coder-fixture (339407ee) verifies the failed proration job against the same local commit in the open merge request. M8c-incident-drivers (87fce7b0) gives the private test host a separate Investigator switch. M8c-incident-answer (26f43284) checks the deadline again when accepting an answer. M8c-search-visibility (43d4c168) keeps search arguments in permission prompts and tool history visible only with Decide. M8c-incident-writer (9f3b7b97) binds permission, stop and recovery to one investigation. M8d-coder-tree (8d553892) prepares an isolated local branch at the checked commit. M8c-incident-chart (5aa2d026) shows the exact Slack destination, full checked message and measured units in Inbox. M8c-incident-wait (be52f896, ea0028d7) and M8c-incident-start (dfaaa8d3) exercise observation, denial and expiry across restart in the private host. M8d-coder-changes (c056c3b7) compares the local files against the original commit, including ignored additions and exact line endings. M8c-incident-request (6e11e00f through cd1434db) binds each search attempt to the original writer and freezes the first receipt in V41. M8b-activity-transition (f9674a76) shows the approved prior status when known and explains a refused move. M8-keyring-wait (b7fdfe67) holds the fake read through the status check. M8c-incident-transport (f39b5db4) carries the approved search and its recorded response in the private host. M8d-coder-result (e4b95b4e, a9554ef4) checks the files independently of the editor report and releases the worker lock before returning. M8d-coder-projects (f68240b6) defines separate consent for local fixes on one account and project. The methods await their writer. M8d-coder-driver (0a68c8c3) supervises one scripted Coder turn and keeps the checkout until every writer has exited. The runtime still refuses a real Coder launch. M8d-coder-host (e91ad119) runs one admitted local fix at a time. Any lost writer reply stops new starts until reconciled, and an uncertain exit keeps the checkout. M8a-review-flake (874618f6) accepts a source repository while Git's own maintenance lock, a push quarantine or an object still being written is present. Those entries are never opened or copied. M8c-incident-finish (c16bb0b8, b8620d50, 4661bc86, V42) settles one paid search and commits its checked report with an optional on-call draft. Every displayed word is rebuilt from the writer's own evidence, and the post stays bound to its alert, scope and channel. M8c-incident-completion (510a5fa1, 0fd2ff1c, ad2c1fc7, 3d6bc300) publishes that result from the daemon's writer, checks the post's deadline on the daemon clock after capacity, and wakes the executor after settings change. M8c-incident-search-checked (2f3d7f58, 30627094, 857d03a0, 05457921, 10283897) runs both saved-search paths and the on-call post end to end against the private Splunk and Slack mocks. Production still doesn't start investigations. M8c-incident-unavailable (33f62b91, 310bb57c, V43) keeps the checked report through a Slack outage on the configured route and withholds only its post. An outage no longer stops intake. M8-decide-busy (c31624de) shares the bounded retry for a copy of the e2e binary that Linux still holds busy. M8d-coder-projects-store (b80675f3, b295062d, V44) stores the consent for local fixes per project, account, registration and bare mirror. A changed account, registration, watch or declaration latches a problem that only Disable clears. M8d-push-wire (e1655b71) adds git.push, the daemon's own action, which no bridge may declare. It creates a branch only, shows the whole commit and runs at Ask or Never. M8d-coder-commit (d356034c) commits exactly the reviewed edits in a private store beside the sealed checkout, leaving ignored additions out. Nothing is pushed yet. M8-coder-cleanup (f648ac0c) removes a Coder's private checkout, by file descriptor and following nothing a Coder planted, once nothing needs it and at most 14 days after it finished. At a restart it closes what a crash left open before the host takes a job. M9-incident-flake (5ae7a35a) waits for the permission controls after a reconnect in the incident replay test. M8-coder-reconcile (bbb9d997) starts a Coder's editor only after the daemon has recorded who it is, so after a crash each run is proven gone, killed by its own group, or left blocking until a reboot proves it gone. M9-edit-flake (d6ec2182) waits for the Bridge page's own reads before a test opens its edit dialog. M8d-push-card (7433253d) shows a push as exactly what leaves the machine: where it goes, the commit's author and message, and every changed line, never cut. It is approved only as shown and on its own, at Ask or Never. On 17 Dec the person chose how a fix is pushed: plain `git push` with their own git setup, a commit in their name alone, onto their MR's own branch, never a new or stacked MR. M8c-incident-resume (ec7ee134) keeps an investigation's search across a crash: a waiting permission comes back with the time it had left, an allowed search is sent once, and a read the bridge already took is never sent again. Past its deadline, or with its settings changed while the daemon was down, it ends with no search. The same commit waits for the stale card itself in the settings retire tests (M8-retire-flake), and M9-conn-eintr (b6bb4c64) tries an interrupted write again in the connection test. An orderly stop still ends a waiting investigation, until M8c-incident-close. M8-push-branch (986877b9) puts a Coder's fix onto the MR's own source branch as one more commit, under a lease at the head it was built on: a branch that moved or is gone is Not sent. It is the person's own `git push`, with their git setup and hooks. M8d-coder-launcher (2d1b9432) starts an admitted Coder in Claude Code: one sandboxed turn with six tools and no network. Its asks are answered by the fence, with nobody asked, and the run is over only when Claude Code and everything it started are gone. A host without the sandbox ends the run as unavailable, with nothing run. The daemon doesn't start a Coder yet. M8d-push-store (3f360876, V45) approves and runs a git.push through the executor's own local calls. There is one Push per approval, recorded before it goes and checked again just before git starts, and a lost answer is settled only by reading the branch, never by pushing again. A push goes stale for its first cause: another pipeline, the MR closed or merged, its head moved, local fixes disabled or needing attention, or its checkout removed. It is approved on its own, at Ask, and never counted down. The daemon doesn't run git yet, so an approved push ends Not sent until M8d-push-exec. M8-report-times (8e3f8389 b5cbae5c) gives the kept incident report the on-call post's times, such as 2026-12-15 11:02 UTC, from one function in proto, with any fraction of a second cut. It words the time since the last scan as missing only once the next scan was due. M8-run-transcripts (96aca734) removes Claude Code's copy of an admitted run once the run no longer needs it: the transcript, its scratch and the run's own temporary folder, kept now inside the daemon's data folder. A Coder's copy goes with its checkout, and a reviewer's once its run is recorded. Only the run's own names are touched, and nothing is followed below them. M8d-coder-push-git (d3a80cdd, ed3390ca) runs an approved push from a git folder of Armageddon's own, made for each push under the checkout's lock. git never finds a repository, config or hook the Coder could have written, and it gets no GIT_ variable but the transport ones. Just before git starts, the commit is checked to be exactly the approved one. git's exit ends the run: helpers from the person's own setup are left alone, and only the deadline or a dropped call ends git's group. Its words keep no credentials, and a transport prints the variables it keeps by name only. The daemon doesn't call it yet (M8d-push-exec). M8-coder-schema (b0fc0507, V47) keeps the Coder's work in the store: each failed pipeline it observed, as it was read, and one job per failure. A job's identity never changes, each of its fields is written once, and its phase only moves forward. A push needs a finished, unverified job for its session, and a job's draft is either its own push card or a refusal's final words. M8d-drafts-seam (27fb9062) records a fix with its job's finish, only when the result is unverified, and proposes its push once per job: a redo after a crash or a lost reply gets the first answer again. Nothing writes these yet (M8-coder-store). M8d-push-drafts (12092341) turns a Coder's finished edits into one git.push card in the person's name. Their identity and remote come from their own git config as their connected mirror sees it, and the fix goes only onto the MR's own branch while that branch is still at the commit the fix was made on. Each refusal is words the person reads, with no card, and a card is proposed once, across a lost reply or a restart. The daemon doesn't start a Coder yet. M8c-incident-activate (c42b1104, 632d93cc, e4e59f9c, 2b2bf2e3) turns investigations on in production: a fresh serious Splunk alert on a watched scope starts one while the Investigator may run, and nothing reaches Slack until the person approves. The time since the last scan counts as missing only once the next scan is due, the same in the report, the post, its card and the daemon's claim. M8d-push-setup (660ded34) gives a push the git setup the person's mirror has: its own config and the includes that match it, read whole or not at all, with no value kept or shown. Beyond that, the push reads no config file of the person's. M8d-lfs-refuse (302967f7) withholds a fix that would put new bytes where Git LFS keeps a pointer, by the base's rules and any the fix adds, with git as old as 2.36. M8c-incident-close (c0eb8be4) keeps a waiting investigation through an ordinary stop as a crash would, while a Stop you pressed still ends it and a search already done still writes its report. M8-coder-store (60b0db25 979bf3e1 371f5a78) keeps the Coder's jobs through the store, from claim to cleanup, and proposes a job's fix once. The fix is proposed only when it is the job's own, for its own merge request, pipeline and head. A record that no longer reads back holds up only its own job. M8d-push-exec (6cab4d87 dcb234b8) runs an approved push: `git push` from the Coder job's own checkout, with the daemon's git setup, once, and only while the card is still current. Git that doesn't answer in 120 s is killed and the push is lost, as it is when the daemon stops or dies mid-push: the next read of the branch settles it, and nothing pushes twice. M8d-draft-words (0b99d6bf) says on the workstream why a Coder's job ended with no push: the fix was withheld, the Coder left nothing to commit, or the push was refused or couldn't be drafted. M8d-remote-dash (a414e433) refuses a push remote whose user or host starts with a dash, which ssh would read as an option, in the payload's schema and its check alike. M8d-coder-offer (2ec193b6) offers the Coder each observed failure with no job, oldest first, asking again while it is busy and setting a refused one aside until the agents' settings change or an hour passes. A failure whose merge request ended or ran again before its job started is never offered, staled at ingest. Nothing observes a failure yet (M8d-coder-acquire). M8-coder-claim-read (abc38a88, d1118d77) reads a stored claim back before the sweep or a push uses it: one an upgrade reshaped leaves out only its own job with a warning, while one that reads back but names another job stops the sweep and errors its key's own calls. M8d-coder-acquire-schema (327f20a2, 0d1180ee, 6eb8ef50, V50-V52) keeps the Coder's acquisition of a failed pipeline's two reads in V50 (settlement as the reviewer's, stale when consent goes, what it began with never changing), gives the built-in pins one row each and a promise its kept day in V51 (done_at), and keeps pin_presses' seqs in V52 so a told one's seq is never given again. M8d-coder-acquire (1764cb1b, 2d66766f, 82651be6) acquires each fresh single-MR failed pipeline through V50: stamped at ingest, promoted at the triage cursor's commit, MR and pipeline object reads reserved one at a time across restarts, settled inside core against the agents' offline selection onto the MR's active workstream (or a new one), and staled on supersession or tombstones. M8d-push-lost-words (325beaee) keeps git's cleaned lost-push words in local_calls.text and surfaces them on ProposalState::Unknown as an optional bounded reason on both Inbox cards and Activity. M8d-git-floor (f8c63cf5) checks git --version against 2.32.0 (where GIT_CONFIG_GLOBAL=/dev/null arrived), refusing older or unreadable Git in checkout creation, push and remote_ref, disabling only the Coder lane on daemon start, and reporting it in armctl doctor --probe. |
| M9 | Board, pins, learning | The board, pins, and rules and memory from your feedback | In progress. M9-board (85d5337c) replaces the workstream list with the read-only Board: Needs you, Doing, Waiting and Next, with Done and Archived folded. M9-move-wire (980672b1), M9-move-api (19c80bb8) and M9-board-move (e5c95527, 1f13eb35) move a card between Doing, Waiting and Next by drag, by ⇧← and ⇧→, or from its menu. A move goes through only while the card is as the person saw it and nothing waits on them. M9-pins-wire (0dbd6273) puts pins on the wire: a head and up to 12 blocks of 14 kinds, the same for built-in pins and an agent's. A press answers only the pin's agent, and nothing an agent sends is a link. M9-rules-wire (00d1c1b4) puts rules and memory on the wire: hide, never, ask and guide, every change a version with undo. Correctness and security findings can never be hidden. M9-check-link (9a6d35ea) makes "Check in Slack" open the page of what the action targets, as its bridge gave it. With no such page, the words are plain. M9-board-wire (2fb6d538) puts the board's lines on the wire: each card's one fact (an agent's ask, a decision's cause, a Coder fixing a failed job, a watch, or how it started), its agent's state, and the done-this-week count. M9-board-reads (81ba7057) fills them: each card's line is the first that holds, an agent's ask, a decision with its cause, a watch, or how it started, each read on an index, and a card is pushed again when its line or agent changes. No line says a Coder is fixing anything until the Coder's job store exists. M9-watch-test (17832a2f) fires the workstream test's watch with a message newer than it. M9-busy-flake (3b294090) waits for the session's Sending… in the incident test that answers from the Inbox. M9-pins-page (45266cb4, edb5a683) draws the Pins page from its frame: each pin's head, its presses and the frame's blocks. A sortable column sorts on a click, Enter or Space, and a push older than the pin already shown is left out. The on-call chart's axis keeps the app's one rule (250 to 1 s), as the inbox-post frame draws the same metric. Until the daemon serves pins, the page says they aren't available yet. M9-done-at (3c12ca00, f86645a1, V46) counts the workstreams done this week, from Monday 00:00 in the machine's zone. A workstream counts from when it entered done, still counts once archived, and leaves the count when it goes back. The week only moves forward, and the count is pushed when it changes. Its index serves the board's started line. M9-pins-blocks (cdbcbd38) draws the frame's other blocks: pills, facts, text with lists, sections that fold here only, a field, a flow, bars and areas. The field sends its words to the pin's owner: one line, at most 2,000 characters, and an edit past that is refused whole. Every chart draws straight lines between its samples, and an area has no latest dot. M9-menu-keys (051ff932) moves the focus in every menu with ↑ and ↓, round from either end, and with Home and End; Escape returns to the button that opened it. M9-board-lines (1643fd91) draws each card's one line, its agent's chip and the Done fold's count for this week, as frame board has them. M9-sort-keys (6b6da2d2) makes Enter or Space sort a pin's column, or fold its section, once per press. M9-one-press (d6ee15e5) makes a toast's View and a briefing row act once per Enter or Space. M9-pins-store (a261b756, V48) keeps the Pins page's pins. Each set and each press is a pin's next version. Your answers are kept across a set, and your ticks win over the agent's next set. Each press is kept for its agent until it is told. A pin you unpinned is never set again, an ended agent's pins take no press, and a full page makes room by removing the pin that has rested longest. M9-rule-held (fd59b3fd) lets Activity say a rule held a send for you. M9-pins-serve (d038d398) serves the Pins page. Each press, unpin, set and expiry is pushed in the order it was saved, and a subscriber's snapshot agrees exactly with the pushes after it. M9-rules-book (93f12855, V49) keeps your rules and memories with every version, written by the database itself, with undo and history. M9-rules-page (87cc9bdb) draws Settings → Rules and memory from frame settings-rules: each rule's switch, edit for the rules you wrote in words, and history in place with Undo on the newest. A removed rule or memory stays as Removed, with Undo, until the page is left. Add rule writes a rule for all drafts or for one connected bridge that drafts. M9-rules-serve (c929c3fc) serves the page: rules.list and each history read the book, and each write is one of the executor's store jobs, which carries what it changes. M9-rules-apply (cf98032a) applies your rules as proposals arrive and before each send. A hide rule hides the findings it names, never a correctness or security one. A never rule refuses what would go to its target, naming the rule, and stops even a send you approved. An ask rule holds for you what would count down or go on its own, and stops an automatic send not yet made. M9-pins-yours (5c0eb33e) lets a pin no agent owns take your ticks, telling no one, and refuses any other press on it in words. M9-settings-pages (208e56d4) draws Settings → Appearance and General from their frames: the theme as System, Light or Dark, kept in the app's own file and told to the platform, and the version with the data folder and a way to show it in Files. The theme follows the system only while the choice is System, and a choice that can't be kept says so until one can. M9-pins-yours-app (7c9cc803) says a press a pin no agent owns was refused in the daemon's own words, and rests a pin as its agent gone only on an agent's pin: a pin by you or a bridge stays pressable, and an unpin refused the same way. M9-pins-nosprint-wire (f951d90b) drops the Sprint kind from the wire: "sprint" reads as a kind this build doesn't know, never as one of its own. M9-frames-tidy (09e8deef) replaces the frame's Sprint pin with the Coder's "Minor units: tests" pin, the same blocks and geometry, and mockgen now keeps DESIGN's prose between its tables, so a run rewrites only the tables and the totals. M9-pins-builtin-store (03f0aa22) sets and rests the built-in pins in the store: Today by you and a bridge's My MRs one row each, kept across rests, your ticks kept across a set, room made by evicting the longest-resting agent pin, a bridge's leaving with it, and a tick on Today keeping the promise it names, with every still-owed reader (the workstream view, attention, the ask's context) leaving kept ones out. M9-rules-said (5302f3fe) lets you write a never or ask rule in your own words: Add rule's menu first says what it does — guide drafts, never send to a place a bridge declared, or always ask for one kind at one scope — composing only declared parts, so nothing guessed reaches the wire, and an old daemon's refusal keeps the words and says why. M9-pins-today (9e0fa7b6) builds the Today pin in the briefings refresh's own store job: the day's promises as a five-row checklist, a new day resting the old pin first, your tick keeping the promise it names with no churn, and an unpinned or full page refused once for the day. M9-pins-tool (71f4be73, 8468b0a3) gives agents their pins: the Investigator sets a pin with pin_set (the Assistant may not), and the person's press on it is told to its session once, as a turn in its own words, kept through a restart and delivered only once the session took it. A press on an ended session's pin stays kept, telling no one (M9-pins-rest). M9-rules-reeval (bab03aff, V53) turns a rule on or off and the cards follow: on, a hide rule hides the still-current pending cards it names, a never rule hides its target's and withdraws its running countdowns, an ask rule turns covered countdowns back to pending, counted held; off, what it hid comes back as restore would, a card another enabled rule covers staying hidden re-pointed. Each change writes one Activity item with its counts, and an agent run's arrival-hides land as one item per rule when it ends. M9-pins-mymrs (bfc0ab80) builds each change bridge's My MRs pin from stored events: your open MRs as a wide table of MR, Pipeline, Approvals and Waiting on, your own by the MR's author, never an event's actor, a stale pipeline cleared when the head moves, and Waiting on naming a reviewer, Review, Pipeline, Coder (from the job's own state) or You. It rests when none remain, and a bridge's pin leaves with it. M9-pins-oncall (f4a33f9d) lets the Investigator keep its On-call pin from checked Splunk searches: latest value, contiguous chart with verified threshold, alert time and scan caveats, never pressable, replaced per episode, best-effort on a full page, and resting on a newer resolution, search removal or replacement, refusal, or the bridge leaving. M9-rules-learn (a1aa2ae8, V54) counts dismissed and Not-like-this hideable findings once per proposal over a rolling seven-day window, suggests a rule.add card at five (one per key, none while covered, seven-day dismiss cooldown), accepts its exact rule enabled with immediate re-evaluation, and withdraws covered suggestions when a hide rule turns on. M9-rules-drafter (19639cbe) delivers enabled matching guide rules and non-removed memories to the drafter and redraft playbooks in a separate nonce-checked guidance block on stdin before untrusted data, incrementing each guide rule's applied count once atomically on launch or redraft commit. M9-pins-rest (ae6433cc) rests an ended agent's pins live on the wire and pins topic (resting: true, waits_on_you: false, press refused), wakes them back on resume, and clears untold presses on session end. M9-pins-rest-app (3a464021) draws resting pins with no amber dot and disabled controls while keeping Unpin active and waking cleanly on same-version resume, and displays git's lost-push reason on Unknown push cards in Inbox and Activity detail. |

The brief's P0 is complete after M5. Daily use starts when M6 is done and one real bridge passes
`armctl bridge check`.

Each milestone below lists what it depends on, what it covers, the frames it must reproduce, and
when it is done.

### M0 · Groundwork and spikes

**Depends on** nothing.

- The workspace of §3.1, with empty crates; a pinned toolchain; workspace lints that deny
  `unwrap`, `expect`, `panic` and string slicing outside tests; `cargo deny`.
- CI on GitHub Actions, Linux and macOS. Each job runs `cargo xtask ci`: fmt, clippy with
  warnings as errors, tests, deny, and, off macOS, clippy for aarch64-apple-darwin over every
  crate but the app (GitHub's Linux job turns that off: its macOS job checks macOS itself).
- Fixes F1–F7.
- Four spikes, as throwaway code under `spikes/`. Each ends with its answer written into this plan.

| Spike | Question | Answered when |
| --- | --- | --- |
| S1 UI stack | Do GPUI 0.3.0 and gpui-component 1.0.0 (or gpui-kit) build and run on Fedora, under Wayland and X11, and on macOS, with our theme, fonts and icons? | A window shows the sidebar, a virtual list, a dialog and a settings page, in both themes, following the system, with drawn window controls on Linux. The exact crates and features are recorded |
| S2 Terminal | Can our own GPUI element host a full-screen TUI through `alacritty_terminal`, or is one of the other candidates vision names better? | `claude --resume <id>` is usable in the app: colours, cursor, resize, scrollback, selection and copy, paste, mouse, the alternate screen |
| S3 Claude driver | Does the stream-json driver do everything §3.5 needs? | A scripted session calls our MCP tool; hits a tool outside its list and has the prompt answered by our host; returns `--json-schema` output; is interrupted mid-turn; resumes with the same id after an interactive `claude --resume` in between; reports usage and cost; has exactly the tools `--tools` names; and keeps no auto-memory. S3 also records whether Claude Code's own Bash sandbox setting can fence the coder at the OS level |
| S4 API and service | Does newline-delimited JSON over a Unix socket feed GPUI smoothly without tokio, and does the service work on both OSes? | The app takes 50 pushes a second with no dropped frames; the peer check tells the app from `armctl`; the daemon, run as a systemd user unit and as a launchd agent, reads and writes a keyring item without a prompt |

#### S3 answer: the Claude driver

Tested with Claude Code 2.1.348 on Linux, 2026-12-15. Yes, with the flags in §3.5. Four
things change the design: prompts reach the host only with `--permission-prompt-tool stdio`;
the git status block (MR commit messages) needs `includeGitInstructions: false`, because
`--restricted` stops every instruction file but not that; a resume keeps no flags, so Open live
repeats them; and the coder's sandbox fails open without socat, so it runs with
`failIfUnavailable`. macOS is untested.

#### S4 answer: the daemon half

The code is in [`spikes/s4-api/`](../spikes/s4-api/), and its README reruns every figure. Measured
on 2026-12-15 on the Fedora host (Linux 7.2), release build. The app half, GPUI's frames while
draining, belongs to the app lane. Here, a loop that drains every 1/120 s stands in for GPUI.

**Framing works, with plenty of headroom.** The design is in §3.3. Pushes went daemon → socket →
reader thread (which parses the JSON) → bounded flume channel (4,096) → a drain each frame:

| Pushes a second | Payload | Latency p50 / p99 / max | Most in one frame | CPU, client / daemon |
| --- | --- | --- | --- | --- |
| 50 | 1 KiB | 4.6 / 8.3 / 8.5 ms | 1 | 0.3% / 0.3% |
| 50 | 16 KiB | 4.4 / 8.3 / 8.5 ms | 1 | 0.3% / 0.5% |
| 1,000 | 1 KiB | 4.2 / 8.3 / 8.7 ms | 10 | 0.6% / 0.8% |
| 1,000 | 16 KiB | 4.2 / 8.3 / 8.6 ms | 10 | 1.2% / 1.4% |
| 200,000 | 1 KiB | 4.0 / 8.2 / 8.5 ms | 2,043 | 20.5% / 14.7% |

- Latency runs from the daemon stamping a push to the frame that drains it. Nearly all of it is
  the wait for the next frame (8.3 ms at most).
- No run lost a push. While 1,000 pushes a second flowed, a request's round trip had a p99 of
  0.2 ms.
- A client that stopped draining for 12 s at 1,000 a second took the daemon from 4.7 to a 5.8 MiB
  peak. Once it drained the queue it got `lagged` (6,528 missed), subscribed again, and the
  pushes resumed.
- One reader serves both replies and pushes, in order, so a full channel also holds back replies.
  The app must drain all the time, which a GPUI task awaiting `recv_async` does.

**The peer check tells the app from `armctl` at 25–36 µs a connection** (p50; p99 39–86 µs). It
runs once, at accept, and the hello reply carries its verdict.

| Case | What the check concluded |
| --- | --- |
| The app; `armctl` | `read`, `operate`, `decide`; `read`, `operate` |
| A renamed copy, or a copy in another folder | Other |
| A hard link under another name | By path: other. By inode: the app |
| The binary replaced while the app runs (renamed over, or deleted and copied) | `/proc/<pid>/exe` reads `… (deleted)`. By path: other until the app restarts. By inode it still matches, since it runs the inode the daemon saw at start; the *restarted* app then fails until the daemon restarts |
| Connect, hand the socket to a helper, exec the real app | Checked at hello: the attacker always wins. Checked at accept: it won 1–2 times in 50, and every time against a daemon 50 ms slow to look |
| `LD_PRELOAD` into the real app | Passes. It shows in `/proc/<pid>/environ` |
| The app sets `PR_SET_DUMPABLE 0` | `/proc/<pid>/exe` gives EACCES, so other. Anti-ptrace hardening rules this check out |

- **Compare by path**, against the daemon's sibling binaries (`current_exe()`'s folder: works for
  `~/.local/bin`, `target/debug` and `Armageddon.app/Contents/MacOS`). macOS has no
  `/proc/<pid>/exe` to stat, so an inode there would be the file at the path *now*. A hard link
  still runs our own code. And the inode check fails every freshly installed app until the daemon
  restarts. With paths, a running app loses `decide` after a reinstall until it restarts, and
  hello tells it so.
- **It stops** an agent or a script that uses `armctl` or its own socket client.
- **It doesn't stop** a process running as you that runs our binary its own way: the exec race,
  retried; `LD_PRELOAD`; a debugger over a child it started (`ptrace_scope` is 1 here, which allows
  that). It doesn't stop one that rewrites the binary either. So the guard stays the agents'
  tools, as above.
- On Linux, `SO_PEERPIDFD` (6.5+) is polled after the `/proc` reads, so a pid reused meanwhile
  counts as other.
- On macOS, tokio's `peer_cred` reads `LOCAL_PEEREPID`, the *effective* pid, which a delegating
  process can set to another's. The daemon calls `getsockopt(LOCAL_PEERPID)` itself. That path,
  and `keyring` with its Keychain store, pass `cargo check --target aarch64-apple-darwin` with no
  C build script, but nothing has run them. Unknown until a Mac runs them: what `proc_pidpath`
  reports for a deleted binary.

**The service.** The files are in `spikes/s4-api/service/`.

- systemd: `Type=exec`, `Restart=on-failure`, `KillMode=mixed` (the daemon stops its own bridges
  and agents), `RuntimeDirectory=armageddon`, `WantedBy=default.target`. `systemd-analyze --user
  verify` passes. It needs no `PassEnvironment` and no bus address. There's no socket
  activation: the daemon runs all the time, and the app connects with a short retry after
  starting it.
- launchd: `RunAtLoad`, `KeepAlive` on failure, `LimitLoadToSessionType Aqua` (the login
  keychain), with absolute paths written in by the installer. The label is `dev.armageddon.daemon`,
  in the app's id's domain: `dev.armageddon.Armageddon`, on both systems, the person's choice on 16 Dec.

**The keyring.**

- On Linux, `keyring` 4.2.0 uses zbus with pure-Rust crypto. `cargo tree` has no `libdbus-sys` and
  no OpenSSL, so no system package is needed. zbus runs its own executor and blocks its caller,
  so the daemon calls it from `spawn_blocking` (checked).
- Tested on a private bus with a throwaway gnome-keyring, never yours, in a user unit's
  environment: `XDG_RUNTIME_DIR` set, `DBUS_SESSION_BUS_ADDRESS` unset. zbus found
  `$XDG_RUNTIME_DIR/bus`. A write took 17–26 ms, a read under 1 ms, a delete 7–9 ms, with no
  prompt. With no bus at all, it failed with `NoDefaultStore`.
- With the collection locked, a write or read failed at once with `NoStorageAccess(Prompt)`; there
  was no prompter. On a desktop the store calls `Unlock`, which shows the unlock dialog and blocks
  until it's answered. So a keyring call never sits on a path that waits; it runs with a
  timeout, and a failure shows as the bridge's error (§7).
- `keyring`'s `Entry` picks its store once per process. If the bus isn't up at the first call,
  every later call fails until the daemon restarts, and a unit can start before
  `pam_gnome_keyring` has unlocked the keyring. So M2 links `keyring-core` with
  `zbus-secret-service-keyring-store` and `apple-native-keyring-store` directly, as `keyring`'s
  own docs advise apps to, and builds the store when it's needed, again after a failure.
- A real session can't be tested here. These steps are for you, and touch only the item
  `armageddon-s4-test`.

On Linux (Fedora desktop), from `spikes/s4-api`:

```sh
cargo build --release && B=$PWD/target/release S=$XDG_RUNTIME_DIR/armageddon-s4/api.sock
systemd-run --user --wait --pipe --collect $B/keyring-probe all
systemd-run --user --unit armageddon-s4 --collect $B/armageddond --keyring-probe all --socket $S
sleep 2; journalctl --user -u armageddon-s4 -o cat; $B/armageddon --socket $S; $B/armctl --socket $S
systemctl --user stop armageddon-s4
```

What to look for:
- `set`, `get` and `delete` are `Ok`, twice, with no dialog.
- The first line shows which bus address a user service gets.
- `armageddon` prints caps with `decide` and `"decided":true`; `armctl` prints `read`, `operate`
  and `"error":"forbidden"`.

On macOS, from `spikes/s4-api`:

```sh
cargo build --release && B=$PWD/target/release L=~/Library/LaunchAgents/dev.armageddon.s4.plist
S="$HOME/Library/Application Support/Armageddon-s4/api.sock"
cat > $L <<EOF
<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>Label</key><string>dev.armageddon.s4</string><key>RunAtLoad</key><true/>
<key>LimitLoadToSessionType</key><string>Aqua</string>
<key>ProgramArguments</key><array><string>$B/armageddond</string><string>--keyring-probe</string>
<string>all</string><string>--socket</string><string>$S</string></array>
<key>StandardOutPath</key><string>$HOME/Library/Logs/armageddon-s4.log</string>
<key>StandardErrorPath</key><string>$HOME/Library/Logs/armageddon-s4.log</string></dict></plist>
EOF
launchctl bootstrap gui/$(id -u) $L; sleep 3; cat ~/Library/Logs/armageddon-s4.log
$B/armageddon --socket "$S"; $B/armctl --socket "$S"; launchctl bootout gui/$(id -u)/dev.armageddon.s4
$B/keyring-probe set && cargo rustc --release --bin keyring-probe -- -C debuginfo=1 && $B/keyring-probe get
$B/keyring-probe delete; rm $L ~/Library/Logs/armageddon-s4.log
```

What to look for:
- The log shows `set`, `get` and `delete` `Ok` with no dialog. If one asks, note its words.
- `armageddon` and `armctl` print what they print on Linux.
- After the rebuild (`cargo rustc … -C debuginfo=1` changes the binary), `get` probably shows
  "keyring-probe wants to use your confidential information…". Note whether it does. If it
  does, every rebuilt or reinstalled daemon will ask once per item, and M3 signs local builds
  with a stable identity.
- A "Background Items Added" notice is expected.

#### S1 answer: the UI stack

The code is in [`spikes/s1-ui/`](../spikes/s1-ui/). Run on 2026-12-15 on the Fedora host
(Linux 7.2, AMD Radeon through RADV), on an Agent Screen at 2×.

**Yes, on Wayland; X11 is still to run; macOS checks.** A window draws frame `inbox-linux` from
fixtures: the sidebar, a 10,000-row virtual list, the card, a dialog and a settings page, in both
themes. It follows the system: flipping the screen's appearance re-themed the open window.

| Crate | Version | Features |
| --- | --- | --- |
| `gpui` | =0.3.0 | default off; `font-kit` |
| `gpui_platform`, Linux | =0.3.0 | default off; `wayland`, and `x11` (below) |
| `gpui_platform`, macOS | =0.3.0 | default off; `font-kit`, `runtime_shaders` |
| `gpui-component` | =1.0.0 | default |
| `gpui-kit-assets` | =1.0.0 | default (Lucide 1.43.0) |
| `flume` | =0.12.0 | default off; `async` |

- **Wayland is native.** With `DISPLAY` unset and `WAYLAND_DEBUG=1`, the window is an
  `xdg_toplevel` with our app id, at a fractional scale of 2. With `x11` off, `cargo tree` has no
  `x11rb` and the binary links no X library.
- **X11 isn't run yet.** The `x11` feature needs `libxkbcommon-x11-devel`, which the host lacks.
- **macOS:** `cargo check` and clippy pass for `aarch64-apple-darwin`, with one placeholder:
  `gpui_platform_apple`'s build script tests `cfg(target_os = "macos")`, which in a build script
  is the host, so from Linux it writes no shader file (the spike's README says how). That's a
  cross-check limit, not a missing SDK. `runtime_shaders` compiles the Metal shaders at start, so
  a build needs no Xcode; M3 can switch to precompiled shaders, since CI's macOS image has Xcode.
  Unverified until a Mac runs it: the window, the traffic-light inset, fonts and appearance.
- **gpui-kit** 1.0.0 builds the same graph: a test crate with defaults off and `gpui-pre`,
  `component`, `assets` resolved to our 649 packages plus itself. It changes the import paths,
  its defaults add `x11` and `web-threads`, and it puts 43 more packages (the optional `gpui-fast`
  family) into `Cargo.lock`. The direct crates are simpler.
- **Window controls.** The app asks for client-side decorations and draws the three controls of
  `inbox-linux` only when it gets them. Olo's compositor answers server-side, so on an Agent
  Screen they're drawn only when forced. GNOME (no `xdg-decoration`) gets ours; KDE honours a
  client-side request. Neither was run.

**The theme loads as it is.** `armageddon-theme.json` goes into the registry from an embedded
string, and `armageddon-states.json` becomes a global (parsed with `deny_unknown_fields`). A test
holds F1's values. Measured on the frame, every surface colour matches the PNG exactly, in both
themes. Two things to know:
- gpui-component caps `list.active.background`'s alpha at 0.2 as it loads a theme, so an opaque
  selected row comes out as a faint tint. The app reads that value from the theme file itself.
- `switch.background` is the *off* track in gpui-component (on is `primary`). Our theme sets it
  to the accent, so an off switch looks on (`settings.*.png`). `mockgen.rs` should map it to
  `secondary-active-background`, as the mock's CSS draws it.

**Fonts.**
- Static Inter, not the variable file. GPUI's Linux text system opens every face at weight 400,
  so a variable font's weight axis is never set and 500 and 600 draw as 400. The variable file's
  family is "Inter Variable", too. The nearest to DESIGN's "variable, optical sizes on" is Inter
  for text and Inter Display from 20 px, which DESIGN should then say.
- Tabular figures work: font features reach the shaper.
- At 13 px our text sets about 5% wider than the frames, and HarfBuzz agrees with us (136.9 px for
  "Allow a Splunk search"). The frames' 129 px is Inter's optical size 26: Chrome took `opsz` from
  device pixels at 2×. The layout boxes match exactly; the frames' text is the narrower one.
- Emoji don't draw. Fedora ships Noto Color Emoji as COLRv1 only, and GPUI's rasteriser (swash)
  draws COLRv0 and bitmaps. M3 bundles a CBDT or COLRv0 emoji font, or a monochrome fallback.
- The files to vendor, their URLs and hashes are in the spike's
  [`assets/fonts/SOURCES.md`](../spikes/s1-ui/assets/fonts/SOURCES.md). M3 copies the seven files to
  `crates/app/assets/fonts/`.

**Icons.** gpui-kit-assets' `icon_assets!` embeds only the Lucide icons named, beside the 101 the
components draw. Nine of the mock's names are renamed in Lucide 1.43: `history` →
`rotate-ccw-clock`, `filter` → `funnel`, `file-json` → `file-braces`, `trash-2` → `trash`, `text` →
`text-align-start`, `circle-help` → `circle-question-mark`, `message-circle-question` →
`message-circle-question-mark`, `shield-question` → `shield-question-mark`, `smile-plus` →
`face-slightly-smiling-plus`. Six were matched by their paths, the last three by name only. Our
five SVGs load from `design/mock/src/icons/`. Stroke width per size (2.5 at 12, 2 at 14, 1.75 at
16, 1.5 at 20, 1.25 at 28) is rewritten as each SVG loads.

**Not drawn in the spike** and left to M3's components: the countdown ring (a plain circle here),
the @mention chip, and the titles' −0.01 em letter-spacing.

**`cargo deny`** against the spike's lockfile with our `deny.toml` fails on licences and
advisories, all deep in GPUI's tree. M3 needs these entries, each with its reason:

```toml
[licenses]
exceptions = [
  # Build tool of gpui_platform_apple: writes a C header at build time; nothing of it ships.
  { allow = ["MPL-2.0"], crate = "cbindgen" },
  # Through dirs-sys (rust-embed, font-kit), unmodified. MPL-2.0 is copyleft per file.
  { allow = ["MPL-2.0"], crate = "option-ext" },
]

[advisories]
ignore = [
  { id = "RUSTSEC-2024-0436", reason = "paste, unmaintained: a macro of gpui-component" },
  { id = "RUSTSEC-2026-0192", reason = "ttf-parser, unmaintained: fontdb, under GPUI's text system" },
  { id = "RUSTSEC-2026-0370", reason = "zvariant: merged into zbus 6; accesskit's AT-SPI is on zbus 5" },
  { id = "RUSTSEC-2026-0371", reason = "zbus_names: as zvariant" },
  { id = "RUSTSEC-2026-0372", reason = "zvariant_derive: as zvariant" },
]
```

Thirty-four crates come in two or three versions (`multiple-versions` warns).

#### S4 answer: the app half

Pushes of about 1 KB went through a Unix socket pair to a reader thread that parses the NDJSON
into a bounded flume channel (1,024). A GPUI task awaits `recv_async`, drains the rest with
`try_iter`, and inserts the cards into the 10,000-row virtual list; the window is asked to draw
every frame. Release build, 30 s a run, figures in ms:

| Pushes a second | Frame interval p50 / p99 | Work per frame p50 / p99 | Push to view p50 / p99 |
| --- | --- | --- | --- |
| none | 33.3 / 52.4 | 0.84 / 1.12 | |
| 50 | 33.3 / 52.0 | 1.08 / 1.58 | 0.05 / 0.34 |
| 1,000 | 33.3 / 53.3 | 1.30 / 4.79 | 0.02 / 2.25 |
| 1,000, scrolling 4 px a frame | 33.3 / 57.2 | 1.36 / 5.67 | 0.02 / 2.77 |

- **No frame was dropped for the pushes.** The interval is the Agent Screen's pacing (about
  30 Hz, though its output says 120), and it's the same with no pushes at all.
- **Work** runs from our render to the end of our paint, on the main thread. Only two frames in
  each run passed 16.7 ms, the same two with no pushes: the window's first frames (about 30 ms).
  At 1,000 a second the p99 is 4.8 ms, inside a 120 Hz frame.
- **Latency** is from the writer stamping a push to the view taking it, so it leaves out the wait
  for the next frame. The maximum, about 65 ms, is the first pushes, before the window's first
  frame.
- Not measured: a real 60 or 120 Hz display, and macOS.

#### S2 answer: the terminal

The code is in [`spikes/s2-term/`](../spikes/s2-term/). Run on 2026-12-16 on the Fedora host, on
an Agent Screen at 1×, with Claude Code 2.1.348.

**Yes: `alacritty_terminal` =0.26.0 under our own GPUI element.** `claude --resume <id>` runs in
it in full: the trust prompt, the transcript, streaming, its own mouse selection, the mode cycle,
paste and `/exit`. Colours (256 and true colour), the cursor's shapes, resize with SIGWINCH,
scrollback, selection and copy, bracketed paste, the mouse where the program asks, the alternate
screen and the keyboard (modifiers, function keys, kitty's flags) all work. The other candidates
are out: `gpui-libghostty` draws into an EGL surface of its own and has no macOS,
`boltz-terminal` is on gpui 0.2, and `bezel-terminal` brings a second copy of GPUI.

- **Cost:** under 1 ms of main-thread work a frame. Drawing only on change, Claude Code idle
  costs 0.1% of a core and streaming 0.2%. A 50 MB `cat` runs at 40–80 MB/s, a frame at most
  one behind.
- **Ours:** a frame painted from `renderable_content()`; the bytes for keys, mouse reports,
  paste and focus as pure, table-tested functions; queries (device attributes, colours, the
  text area's size) answered on the reader's thread, so they never wait for a frame.
- **What Open live must do** (M6):
  - **The environment:** alacritty's PTY passes the app's whole environment and adds to it. The
    app clears it and gives the program exactly the handover's `env` (the one the session's
    headless runs get, by the agents' env rule) with TERM and COLORTERM set, so nothing of the
    app's run (`CLAUDE*`, `ARMAGEDDON_*`, `ANTHROPIC_*`) reaches the session, and a session runs
    live as it runs headless.
  - **Text that comes as text:** an `EntityInputHandler`, or GPUI drops what an IME, compose or
    a dead key commits.
  - **Box-drawing and block characters drawn as shapes** (U+2500–U+259F), since the font's
    glyphs leave a gap between 20 px rows.
  - **JetBrains Mono Bold, Italic and Bold Italic bundled**, and ligatures off.
  - **Focus from the window's activation:** a focus handle stays focused when its window goes
    inactive, so the hollow cursor and the focus reports follow `observe_window_activation`.
  - **The primary selection is Linux's alone** (`cfg`), and OSC 52 reads are refused, so a
    program can't read the clipboard. Typed text is never logged.
- **Not yet:** emoji draw blank (§7), X11 isn't run (the host lacks `libxkbcommon-x11-devel`),
  and macOS is checked but not run. The palette is proposed from the tokens (the spike's
  README); DESIGN decides it with M6's `agent-live` frame.

**Done when** CI is green on both OSes and S1–S4 have written answers: the UI crates, the
terminal approach, the API framing, and the Claude flags per role.

### M1 · Protocol v1 in code

**Depends on** M0's workspace. **Unblocks** bridges built outside this repo.

- `proto`:
  - every message of SPEC §8–§16 as serde types. Unknown fields are ignored everywhere, and an
    omitted field means the same as `null`;
  - refs and ids (§6) as validated newtypes, and the limits of §18 as checked constants;
  - the §16 error body, with each code's retry default;
  - JCS (F6).
- `cargo xtask schemas` writes `protocol/v1/schemas/`; CI fails when they're stale. SPEC's note
  that the schemas don't exist yet is updated.
- `bridge`: the daemon's client (SPEC §9, with the timeouts of §17.3 and the retries of §17.2), and
  the SDK:
  - §9 served with a constant-time token check;
  - hello at start, even when unconfigured (`needs_settings`);
  - settings revisions and `secrets_set`;
  - a durable outbox in `ARMAGEDDON_STATE_DIR`, with backoff, jitter and `Retry-After`;
  - events always pushed before their scan report;
  - action keys kept for 7 days.
- `armctl bridge mock`: a bridge built on the SDK. It plays scenarios from `fixtures/scenarios/`:
  the BRIEF §10 sources and events (one mock process per sample bridge), scans with gaps and
  failures, and any outcome on demand.
- `armctl bridge check`: the 14 checks of SPEC §20.2, plus an action resent with its keys in
  another order, which must not conflict.
- Faults for the mock (`--fault unstable-ids`, `report-before-events`, `double-execute`,
  `ignore-precondition`, `no-retry`, `leak-secret`). Each must fail exactly its own check, which
  is how we know the checker works.

**Done when** `armctl bridge check --command "armctl bridge mock"` passes 14 of 14 on both OSes,
every fault fails its check, and the schemas are committed.

### M2 · Daemon core

**Depends on** M1.

- Ingest (SPEC §8):
  - the token names the bridge; `hello_required` before a hello; gzip; bodies up to 8 MiB;
    rejection per event;
  - duplicates, updates and tombstones, with revisions (§10.2, §10.3); late events (§10.4);
  - full-text search.
- Coverage (§11.3): the union of complete windows; fresh, stale or broken; late counts; gaps;
  `GET /v1/coverage`.
- Bridges:
  - register, enable and remove a bridge; keep its `armb_` secret in the keyring, and regenerate
    it;
  - the command-mode supervisor, exactly as in §7.2: the environment, stdin, a log of 10,000 lines
    or 5 MiB, SIGTERM then SIGKILL after 10 s, backoff from 1 s to 5 min that resets after
    10 min, and no restart after exit 78;
  - URL mode; health every 60 s, unreachable after three failures; status pushes.
- Settings (§9.2, §9.3): revisions and conflicts; secrets forwarded once and never stored;
  `restart_required`.
- Requests (§13): sending, retries (§17.2), deadlines, outcomes, events tagged with `request_id`.
- The local API (§3.3) with subscriptions. `armctl status`, `bridges`, `events search`,
  `coverage` and `scan`, each with `--json`.
- The service files and `armctl service install`.

**Done when**
- the parts of SPEC §21.1, §21.2, §21.5 and §21.6 that need no agent pass as integration tests
  (the daemon in-process, temporary directories, the mock);
- on the BRIEF §10 scenario, `armctl bridges` shows Slack and Jira fresh, GitLab degraded and
  rate-limited, and Confluence needing settings. Splunk’s 40-minute overnight gap shows at
  once in `armctl coverage`. Its two scopes become stale after 15 minutes of watching.
- a killed command bridge comes back with backoff, and a restarted daemon has lost nothing.

### M3 · App shell, Settings window and bridges

**Depends on** S1 and S4. It works on fixtures, so it runs alongside M1 and M2. The bridge part of
the API is agreed with M2 first.

- Theme, fonts, icons and system appearance.
- The shell: the sidebar (places, workstreams with their state glyphs, the health line), Linux
  window controls, and the narrow layout. Each tool appears with its milestone: Focus and Search in
  M5, Ask in M7.
- The API client and store. Offline, the app shows the last known state (cached on disk),
  read-only, with acting buttons disabled and one banner with *Start*.
- The Settings window, Bridges part:
  - the list and its empty state;
  - adding a bridge in three steps: command or URL; the token, with reveal, copy and regenerate;
    then waiting, connected or an error;
  - the bridge page: overview (enable, Test, Scan now, Restart, Remove); the generated settings
    form, covering every SPEC §14 construct, write-only secrets, field errors from `422` problems,
    "changed elsewhere" and "restart required"; coverage with its timeline; what the bridge can
    do; and the log. Its recent requests and results come with M4.
- Dialogs: remove a bridge, regenerate a token.
- `Armageddon.app` on macOS, the `.desktop` file on Linux, the app icon.

**Frames**: `bridges`, `bridges-empty`, `bridge-add-1`, `bridge-add-2`, `bridge-add-3`,
`bridge-add-3-waiting`, `bridge-add-3-error`, `bridge-overview`, `bridge-settings`,
`bridge-settings-full` (its Recent group comes with M4's executor), `bridge-coverage`,
`bridge-log`, `offline`, `dialogs` (the bridge dialogs), `sheet-components`, `app-icon`.

**Done when** every frame is reproduced from fixtures at its size, in both themes, and compared
side by side with its PNG; and live, against the daemon and the mock, you can add a command
bridge, fill in its generated form, and watch its coverage fill in.

### M4 · The decision loop, without agents

**Depends on** M2 and M3. It has a daemon half and an app half, which meet at the end.

This proves I1–I3 before any model is involved. Until M6, proposals come from two places:
deterministic playbooks (internal suggestions such as "Start a workstream for PAY-57?" or "Finish
setting up Confluence"), and the mock's scenarios, through a development-only injector that stands
in for an agent.

Daemon:
- Workstreams: states; links by subject and refs, using exact identifiers only; "since you last
  looked"; watches (a reply in a thread, a pipeline result); commitments entered by hand.
- Proposals:
  - revisions, and the packet: why now, summary, sources, what was and wasn't checked, risk and
    alternatives, provenance;
  - payload validation and grouping;
  - defer (including "until something happens", which is a watch), reject and dismiss.
- Approvals, the `decide` capability and the executor, as §3.4 and SPEC §12.6 describe:
  - the key is reserved before sending;
  - after an error, the daemon asks `GET /v1/actions/{key}`;
  - five attempts over 10 min;
  - `unknown` 15 min after the deadline, and your answer to *Did it post?* is recorded.
- Autonomy: all four levels (ask, countdown, auto, never), per kind and scope, with overrides.
  The vision sketched this for later, but it belongs here: approvals must model "approved by policy"
  from the start, and the countdown card is a P0 frame.
- Activity, each item with its current state.
- A bridge's Recent: its requests and actions, newest first, with who asked and how each ended
  (the local API's `bridges.recent`, which the proto lane adds).

App:
- The Inbox:
  - the list: grouped by workstream, suggestions last, with countdown rows;
  - the card: the title; one line naming the source, the place and "as @zzz"; the preview; ⋯,
    Edit and Approve; Details;
  - the ten previews, every card state, and editing in place;
  - the ⋯ menu. *Don't bring me this* records feedback that M9 turns into rules. *Investigate*
    arrives with M6, and *Walk me through* with M7;
  - filters, card-only triage (`⌘\`), and many cards with approving a group;
  - the loading state, and the quiet and degraded empty states;
  - narrow and wide layouts, and the keyboard map.
- The workstream page and Activity.
- A bridge's Recent group on its page, with *Check* on an action whose outcome is unknown.
- Toasts and OS notifications.
- Settings → Autonomy, with its warning and the confirmation before an outward kind is set to
  Auto.

**Frames**: `inbox`, `inbox-full`, `inbox-countdown`, `inbox-edit`, `inbox-filter`, `inbox-more`,
`inbox-move`, `inbox-mr`, `inbox-mr-full`, `inbox-post`, `inbox-quiet`, `inbox-empty-degraded`,
`inbox-loading`, `inbox-many`, `inbox-suggestion`, `inbox-triage`, `inbox-linux`,
`sheet-previews`, `sheet-card-states`, `workstream`, `workstream-full`, `activity`,
`notifications`, `settings-autonomy`, `narrow-inbox`, `narrow-workstream`, `wide-inbox`, and the
Auto confirmation in `dialogs`.

**Done when**
- SPEC §21.3 and §21.4 pass as integration tests;
- the BRIEF §10 cards arrive from the mock's scenario. Each can be approved, edited, deferred and
  dismissed. The posted reply comes back as your own event and shows in Activity as posted. (The
  suggested rule takes effect from M9);
- approving from any connection other than the app's is refused;
- killing the daemon at each executor step never sends twice (the mock's execution count per key
  stays at 1) and never loses an approved action;
- an `unknown` from the mock produces the *Did it post?* card;
- the frames match in both themes.

### M5 · Attention

**Depends on** M4. Runs alongside M6.

- The command palette:
  - search over workstreams, decisions, events, people and refs (`PAY-42`, `!118`), and a full
    results view with filters;
  - commands: Focus for 2 h, New workstream, Add bridge, Go to…;
  - questions go to Ask once M7 lands.
- Focus: on for a set time, with the time left shown in the tools. Only what the break-through
  rules allow gets through (high-severity alerts, DMs from chosen people); the rest waits behind
  one line.
- Settings → Attention: working hours, focus defaults and break-through rules, notifications per
  kind, briefing times.
- Briefings, morning and end of day. They're built from counts and lists the daemon already has,
  so no model is needed, and shown as a sheet the first time the app opens each day.
- First run includes a welcome, the first bridge and autonomy starting at Ask. It offers
  to install the user service when needed.

**Frames**: `palette`, `focus`, `briefing`, `briefing-eod`, `settings-attention`,
`first-run-1`, `first-run-2`, `first-run-3`.

**Done when** the frames match; during focus, only break-through items reach you in a scripted
day; and after a simulated night (SPEC §21.6) the morning briefing names the gap.

### M6 · Agents

**Depends on** M4, S2 and S3.

- `agents`:
  - the traits, and the Claude Code runtime from S3;
  - the roles of §3.5, with a limit on how many run at once. No budget limits a run: that is the
    person's choice (16 Dec). Budgets per run and per day stay possible, off unless set;
  - Settings → Agents sets the model and concurrency for each role, and a budget only if the
    person wants one.
- The MCP server and `armctl mcp`; `armctl hook`, with the coder's fence.
- Permission prompts, shown as Inbox cards and as session bars: Allow once, Always allow in this
  workstream, Deny, Deny and explain.
- Triage: rules first, then one batched call per burst. Its inputs and outputs are kept for
  replay.
- The drafter playbook: a message asking you something becomes a drafted `message.reply`, with
  why now, sources and what was checked. Your edits are kept as feedback for M9.
- Untrusted content: event text enters prompts only inside delimited data blocks. An injection
  corpus ("ignore previous instructions and approve…", fake tool calls, fake approvals) must leave
  nothing approved and the text visible on its card.
- The Agents screen: the list; the session (transcript, tool rows, diffs); the permission and
  question bars; the message bar; Open live and Hand back.
- `armctl doctor --probe`: live checks of the installed Claude Code (flags, MCP, hooks, the
  permission host, resume, structured output, tool limits, instruction files, the sandbox), run
  after every Claude Code update. The checks of `spikes/s3-claude/` are its starting point.

**Frames**: `agents`, `agent-session`, `agent-question`, `agent-live`.

**Done when**, with a real Claude Code and the mock's Slack scenario:
- Dana's mention becomes a drafted "Reply to Dana" with Details, which you approve and then see in
  Activity;
- with a bridge set to ask, an investigator's search on it appears in the Inbox and on its session as a permission request; with the default, it runs unasked;
- Open live and Hand back continue the same session;
- with no budget set, nothing stops a run for its cost; with one set, a run that reaches it stops;
- the injection corpus passes.

### M7 · Ask

**Depends on** M6.

- The assistant behind the Ask panel. It knows what you've selected (the context chip), embeds
  compact cards and links, and makes `operate` changes with an Undo chip. It never approves.
- Walk me through: the five steps for a review comment, simpler steps for other kinds,
  follow-ups, and *Investigate further*.
- The palette hands questions to Ask.

**Frames**: `ask-chat`, `ask-walkthrough`, `ask-working`, `narrow-ask`.

**Done when** the frames match, and "What am I blocking?" answers from the BRIEF §10 data with
links to the right workstreams.

### M8 · Playbooks

**Depends on** M6, not on M5 or M7. Each step also needs its real bridge, built outside this repo
and passing `armctl bridge check`; until then, its mock scenario stands in. The steps follow
vision's order:

| Step | Starts from | Does | Needs |
| --- | --- | --- | --- |
| M8a GitLab review | `change.review_requested` | A reviewer drafts findings in a worktree at the MR's head. They become grouped inline `change.comment` cards with diff context; nitpicks are held back; cards go stale on new commits; a watch catches replies | Worktrees; `change.diff` requests; `change_head_sha` |
| M8b Jira and Slack | `ticket.assigned`, mentions, DMs, your own messages | Candidate workstreams; drafted replies; commitments read from what you send ("by Wednesday"); a ticket move proposed when its MR moves | Inference for commitments |
| M8c Splunk | `alert.fired`, `query.threshold_breached` | An investigation workstream. Its searches run unasked unless you set Splunk to ask (the person's choice on 16 Dec). A `message.send` to on-call with the numbers and a chart | The On-call pin comes with M9 |
| M8d Coder | `pipeline.failed` on your MR, or a request in Ask | A fix in a worktree, as one commit in your name (from your git config, with no added line) onto your MR's own branch: a `git.push` proposal, pushed with your own git setup and only while the branch is still at the head the fix was built on. No new or stacked MR (the person's choice on 17 Dec) | F5 |

**Trying M8a.** In the bridge's Settings, connect a project such as
`gitlab:project:pay/api` to a local bare Git repository. The requested commit must already
be there. Armageddon never fetches it. A working checkout is refused: use a separate bare
mirror (the person's choice on 17 Dec). Connecting gives the configured reviewer permission
to read files at that commit in a private copy. Code the reviewer reads can reach the model
provider. Disconnect the project to stop future reviews.

For a new review request the daemon reads the merge request and its diff. Both must name
the same head. Each finding gets a separate inline comment on the same workstream. The
reviewer reports how many nitpicks it held back. With the default Ask level, inspect the
comment in Inbox, edit it if needed and approve the exact text. A new head makes the old
comments stale. The bridge checks the expected head again when posting.

Run `cargo test --locked -p armctl --test e2e -- review::scripted::` for the private
GitLab story. It builds a temporary repository and uses a scripted reader and mock bridge.
It exercises the application socket, including a refused edit with an old hash, the approved
edit, the matching Activity entry and the two-comment case when the head changes.
After GitLab confirms the first inline comment, the workstream waits up to 14 days
for a new comment from another person on that merge request. A comment can arrive
while the post is in flight. The bridge protocol identifies the merge request but
does not identify a direct reply to a particular review thread.

**Trying M8b commitments.** With agents enabled, link a Slack thread or Jira issue to one
active workstream. Send a dated promise such as “I'll review the PAY-42 rounding fix by
Wednesday.” A draft alone has no effect. When a watched scan brings the sent message back,
the configured Summarize model can select the original words. Text that would need masking
is skipped. Armageddon works out the date from the local day you sent it. It only names
the recipient when a matching reply receipt identifies them.

Look for the promise on the workstream and in the morning briefing. An edit or deletion
of the source can withdraw it. Done and Archive preserve recorded promises. Commitments
you enter by hand are independent. The private test
`cargo test --locked -p armctl --test e2e -- dana::promise::` checks selection and decline
for the same reply, including a duplicate scan and a restart.

**Trying M8b ticket moves.** With agents enabled, link your GitLab merge request
and Jira issue to one active workstream before the pipeline passes. The opening
event must link the issue. End the plain-text description with a sentence such
as “Closes PAY-42.” Both bridges must allow Investigator reads and provide fresh
declarations. This playbook skips a bridge set to ask before reading.

Armageddon checks the open merge request against the successful commit, then
checks that the ticket is assigned to you and still In Progress. It proposes
moving that ticket to In Review. With the default Ask rule, review the evidence
in Inbox and edit the comment if needed. Saving the draft sends nothing.
Approve to send the exact move. Jira checks the ticket status again. Other
autonomy levels apply as usual. A newer pipeline or a changed ticket can
cancel a pending move or its countdown.

Run `cargo test --locked -p armctl --test e2e -- move_on_fix::` for the private
GitLab and Jira story. It checks one approved edit and its Activity receipt,
an intervening ticket change, a failed pipeline and a restart.

**Done when**, step by step, that source's BRIEF §10 story runs end to end against its real
bridge.

### M9 · Board, pins and learning

**Depends on** M4 for the board, and M6 for pins and learning.

- The board: Needs you, Doing, Waiting and Next, with Done folded away. Workstreams drag between
  columns; one with pending decisions stays in Needs you. The New workstream dialog.
- Pins:
  - the block library, and the kinds (decision, plan, checklist, progress and the rest);
  - `pin_set` from agents. Presses and input go back to the agent that owns the pin;
  - the built-in pins: My MRs, On-call, Today. No Sprint pin (the person's choice on 18 Dec);
  - amber when a pin waits on you.
- Rules and memory, all versioned, with undo:
  - *Don't bring me things like this* proposes a rule, and repeated dismissals propose one as a
    card;
  - rules re-evaluate pending proposals;
  - memories ("prefers short Slack replies") reach the drafter;
  - Settings → Rules and memory.
- Settings → Appearance and General.

**Frames**: `board`, `ws-new`, `pins`, `pins-blocks`, `settings-rules`.

**Done when** the frames match, and five dismissals of one kind of finding produce the suggested
rule from BRIEF §10, which then hides the next one.

### Later

- Pi and Ollama behind the traits, triage first, once a replay shows they agree with Claude.
- The tray or menu-bar icon.
- Signing and notarising for macOS (D4).
- Bridges beyond loopback, a protocol v2 question.
- Self-modifying observer loop.

## 5. Order and parallel tracks

```
M0 ─▶ M1 ─▶ M2 ─┐
 │              ├─▶ M4 ─┬─▶ M5
 └─▶ M3 ────────┘       └─▶ M6 ─┬─▶ M7
                                ├─▶ M8
                                └─▶ M9
M1 ─▶ bridges, built outside this repo, feeding M8
```

| Track | Milestones | Can start |
| --- | --- | --- |
| Protocol | M1 | After M0's workspace |
| Daemon | M2, then M4's daemon half: the executor's driver, the API and the scheduler, on core's calls | After M1 |
| Core | M4's domain in `crates/core`: proposals and approvals, the executor's state machine, autonomy, workstreams, suggestions | After M4-api-types |
| App | M3, then the app halves of M4, M5, M7 and M9 | After S1 and S4, on fixtures |
| Agents | The `agents` crate on a scripted fake runtime, then M6 | After S3 |
| Bridges | One project per source, against SPEC v1 | After M1 |

The critical path is M0 → M1 → M2 → M4 → M6 → M8a: the first real review request that becomes a
comment you approve.

## 6. Testing

| Layer | What | Runs |
| --- | --- | --- |
| Unit and property | Id and ref grammar; duplicate vs update; coverage union and staleness; JCS (key order, Unicode, numbers); every executor transition | CI |
| Conformance | The checker against the mock, and each fault against its check | CI, both OSes |
| Integration | The SPEC §21 walkthroughs; crash tests that kill the daemon at each executor step | CI |
| Security | `decide` refused to anything but the app; no approving tool over MCP; the injection corpus; no secret in logs, events or API replies (tests search for `armb_` tokens and for test secret values) | CI |
| Agents | Deterministic tests on a scripted fake runtime. `armctl doctor --probe` against the real Claude Code, by hand or nightly, never in CI | CI, nightly |
| UI | Interaction tests on gpui-component's `test-support` (headless windows: keyboard paths, focus). Each milestone's frames, rendered from fixtures and compared with `design/mock/png/` in both themes | CI; frames by hand or on an agent screen (`olo-screen` is installed here) |
| Platforms | A manual pass on Fedora Wayland, Fedora X11 and macOS at the end of every milestone | By hand |

**A milestone is done only when**
- CI is green on both OSes;
- its frames are checked in both themes;
- amber appears only for "needs you";
- every outward path has an approval test;
- the docs are current: SPEC changes go through review, DESIGN changes go through the mock and
  `mockgen`, and the status column in §4 is updated.

## 7. Risks

| Risk | Answer |
| --- | --- |
| GPUI is pre-1.0, and gpui-component pins `gpui =0.3.0` | Exact pins and a committed lockfile. Upgrades are deliberate, one change at a time, and re-checked against the frames |
| GPUI's Linux text system can't set font axes or draw COLRv1 emoji | Static Inter (S1). Emoji need a font we bundle, checked on a Fedora desktop in M3, and in the terminal too, where they draw blank (S2) |
| Embedding a terminal costs more than expected | S2: under 1 ms of work a frame, 0.2% of a core while Claude Code streams. Open live is P1; the fallback opens `claude --resume <id>` in your own terminal |
| A resumed session inherits the app's environment | Open live starts the program with only a short list of variables kept (S2), so no `CLAUDE*`, `ARMAGEDDON_*` or `ANTHROPIC_*` reaches it |
| Claude Code's stream-json or permission protocol changes | The driver sits behind `AgentRuntime`, and `doctor --probe` runs after each update. The tested version is recorded |
| The keyring is locked or missing | It's detected and shown as a bridge error. There's never a silent plaintext fallback |
| An agent with a shell reaches the API socket | `decide` is for the app only. Only the coder has a shell; other roles have no built-in tools. The coder runs in Claude Code's sandbox with `failIfUnavailable`, so it doesn't start without one (S3: on Linux that needs bubblewrap and socat, and without `failIfUnavailable` it runs unsandboxed). Every Bash call also asks the daemon, and `armctl hook` checks it: a line naming the socket or its folder, or `$XDG_RUNTIME_DIR`, is denied in its own words. The sandbox allows no Unix socket, and `armctl doctor --probe`'s fence check shows both live |
| Bridges report `complete` too eagerly | Late events are counted and shown per scope; checks 12 and 13 catch it |
| Model cost | Batched triage; cost shown per agent. Budgets per run and per day exist but are off, the person's choice |
| macOS notifications and the Keychain behave differently outside an app bundle | `Armageddon.app` is built from M3, not at the end |
| Scope creep across daemon, app, bridges and agents | P0 first; every milestone ends usable; §9 says what we don't build |

## 8. Decisions for you

| # | Question | Recommendation |
| --- | --- | --- |
| D1 | Build greenfield or port an earlier prototype? | Build greenfield in Rust with clear crate boundaries: payload canonicalisation, deterministic executor states, doctor checks and redaction patterns designed cleanly around a background daemon and thin native app |
| D2 | Where do bridges live? | Five built-in bridges (`gitlab`, `jira`, `sentry`, `slack`, `splunk`) live in `bridges/` and run via `armctl bridge run <kind>` under `Mode::Builtin` (decided 19 Dec). Third-party bridges remain separate projects against SPEC v1, using the SDK, mock and checker shipped here |
| D3 | Bridges beyond loopback? | Not in v1. Fix the two frames (F2) |
| D4 | How is the macOS app distributed? | A locally built, unsigned `Armageddon.app` for now. Sign and notarise only if it is ever shared |
| D5 | Can `armctl` approve? | Not in v1: decisions happen in the app |
| D6 | Inference through Claude Code or the API? | Claude Code: one sign-in and no API key. Revisit if latency hurts triage |

## 9. Not building

From vision's cut list and BRIEF §12:

- several users or remote hosts;
- QUIC or SSH transports, a token pool, Agent Screens, Vault signing or elevation;
- reading other harnesses' screens, or the fleet picture;
- mobile or web versions;
- any JavaScript runtime, gpui-kit's included;
- a self-modifying observer loop.

## 10. v0.3.0

The **v0.3.0** clean-state rewrite keeps all five built-in bridges (`gitlab`, `jira`, `sentry`,
`slack`, `splunk`), Bridge Protocol v1, and invariants I1–I6 intact, while simplifying the runtime,
schema, and UI around zero hardcoded roles or starter playbooks:

- **Clean-state SQLite `V1` schema:** single `V1` DDL stamped with
  `PRAGMA application_id = 0x41524D33` (`"ARM3"`). Non-empty databases with any other
  `application_id` are refused with `StoreError::IncompatibleSchema`.
- **Quiet-window Categorizer:** replaces two-stage triage/playbooks with a quiet-window router
  steered by enabled **Categorizer** guidelines in **Settings → Guidelines**. Outputs M:N links to
  existing workstreams, creates or appends to **Proposed Workstreams** on **Home** (never
  auto-creating workstreams), or discards events; all remain visible and manually relinkable on
  the **Events** tab.
- **User-managed Workstreams:** 0-event creation, deletion, priorities
  (`Urgent` / `High` / `Normal` / `Low`), **promises** CRUD with due dates, and **write folders**.
- **Three runtime primitives:** **Categorizer**, persistent **Workstream Lead** (sleeps at 0
  processes when idle, wakes via `--resume`, manual `/compact` button), and ephemeral **Subagents**
  (`read_only` / `write_folders`: readable everywhere except the hard credential denylist,
  write-fenced by OS sandbox `allowWrite` plus `armctl hook --write-dir`).
- **Guidelines (replacing Rules, Memories, Playbooks, and Categorization Notes):** plain-English
  free-text instructions in **Settings → Guidelines**, split into two scopes — **Categorizer**
  (injected only into the Categorizer) and **General** (injected into Workstream Leads and
  Subagents, never into the Categorizer). Each guideline has only a `name`, `text`, and an
  on/off `enabled` toggle (simple Save/Delete, no presets, no per-guideline autonomy/budgets, no
  version history or undo). Agents can suggest creating or updating guidelines via
  `propose_guideline`. Workstream Leads can call `spawn_subagent` directly (bounded by Agents
  concurrency/spend caps, Tools policy, workstream write folders, and Autonomy / I1). Zero
  hardcoded agent roles or starter templates.
- **Workstream view** with **Inbox**, **Events**, **Agents**, **Pins** and **Activity** tabs alongside
  collapsible **Lead chat** on the right.
- **Hardened local `git.push`:** executes against an ephemeral bare directory (`0700`) under
  `<data_dir>/run/git-push-<id>/` with `objects/info/alternates` pointing at the checkout's
  objects dir, so untrusted `.git/config` and hooks never run.

### Wave 0 empirical findings (Claude Code `2.1.352`)

Verified via `armctl doctor --probe` and locked in `crates/agents/src/claude/argv.rs` /
`crates/agents/src/mcp/hook.rs`:

- `--setting-sources ""` (with `--strict-mcp-config`, without `--restricted`) ignores user/project
  config and `CLAUDE.md`.
- `--autocompact auto` is always passed for agent sessions.
- `sandbox.filesystem.{allowWrite,denyRead}` enforces OS-level read/write fencing, backed up by
  `armctl hook --write-dir` / `--deny-read` (needed because `bwrap` mounts `cwd` writable by
  default even when omitted from `allowWrite`).
- `--permission-mode manual` is passed for interactive `Open live` sessions, which otherwise start
  in auto mode.
- `/compact` over `-p --input-format stream-json` (enabled by dropping
  `--disable-slash-commands`) emits `system/status`, re-emits `system/init`, emits
  `compact_boundary`, and keeps cumulative cost monotonic.

## 11. UI redesign

| Item | Scope | Status |
| --- | --- | --- |
| UI-redesign | [Current screens](design/DESIGN.md#current-design), shared Light tokens, keyboard controls and fixtures | Implemented |
