# Claude Code in Armageddon

The egui desktop embeds the Claude Code runtime from the last 0.3 build (`7109e4fe`). Keep the app open while agents work. The desktop executable also runs the MCP relay and permission hook. It needs no separate daemon or helper installation.

## Start a session

1. Install Claude Code and sign in. If you use `CLAUDE_CONFIG_DIR`, launch Armageddon with the same absolute path. A desktop launcher may inherit a different environment from a terminal.
2. Open a workstream and message the Lead. Each workstream has its own Lead session. A later message resumes its transcript. If Claude reports that a transcript is missing, the desktop starts a new session with available workstream context.
3. To work on local files, open workstream settings, enter the absolute path and choose **Grant folder access**. You can grant multiple directories. They can contain uncommitted files or have no Git repository at all.
4. Configure global permissions in **Settings → MCP & Tools**. Workstream settings can override them. Changing access stops affected sessions. Revoking a grant leaves earlier edits and transcript contents in place.

**Upgrading an existing 0.4 file selection**. A saved selection of Git files stays in the previous snapshot workflow until you grant a folder or choose **Clear file selection**. Clearing the selection switches to live sessions without granting write access. Live folder grants take precedence over the old selection. Removing the last grant brings the old selection back if you kept it.

## Native tools and approvals

New profiles set every built-in tool to **Allow**. Each tool has three settings. **Off** disables it, **Ask** requires approval for each call, and **Allow** skips those prompts. Older **Role** settings now count as **Off**. External MCP servers start **Off**.

| Setting | Effect |
| --- | --- |
| Read, Grep, Glob | These tools can inspect files outside granted write folders. Protected credential and app paths are blocked. Choose **Ask** for individual review or **Off** to disable the group. |
| Edit, Write, Bash | These tools can change files in granted folders. Read-only subagents never get Edit, Write or a writable folder grant. |
| Bash | Claude Code must provide its OS sandbox. A request to bypass it is denied. Inspect commands before approving them. |
| WebSearch, WebFetch | Claude Code runs the enabled native tools. Queries, URLs and fetched content may leave your computer. |
| MCP servers | **Refresh** discovers top-level servers in your Claude profile. Enable trusted servers individually. Project MCP files are excluded. **Ask** reviews tool calls. The server itself can start when the session starts. The chat shows each call with its outcome and the first 2,000 characters of its input, which the app also saves. It keeps no results. |

A one-time approval applies only to the waiting call. Stopping a turn or restarting the desktop invalidates that approval request. Direct edits take effect immediately. Git push proposals have a separate review that checks the commit again before dispatch.

Armageddon supplies its own MCP tools for workstream context, event lookup, notes, questions, pins, proposals and delegation. Leads and subagents get the permitted requests and actions of every connected bridge, also for items that aren't linked to the workstream. The Sorting Hat gets only the requests. Returned data is treated as untrusted. Approval of a tool call does not approve a resulting external change.

## Searches for your work

**Discover my work** and **Find related events** search the stored events in the app first. If that finds something, a session of the Sorting Hat turns it into drafts, with the Sorting Hat's model and guidelines. Each message that you send about the drafts is another turn of that session. It runs beside sorting, chats and Leads, and none of them waits for the other: up to three such sessions don't count toward the limit for parallel sessions. You can also ask the Sorting Hat or a Lead to find earlier work. The result shows up as a card in that chat.

This session has no built-in tools and no MCP servers. It can read the events that the search covers, change its drafts and ask your bridges to look something up. It can't act on a service, create a workstream, link an event or save a guideline. Only your confirmation does that.

Lookups follow the permissions of each bridge. **Never** withholds them, **Ask** puts a card in **Proposals** and in the review, and **Always allow** runs them. A search, or a message about its drafts, can make up to 30 lookups within 15 minutes and stops asking after about 600 KB of answers. The time that a card waits for you doesn't count. The review lists what it couldn't look at. What a lookup brings is stored and searchable, and leaves the bridge's coverage and dates as they are.

Before an analysis, Armageddon runs `claude auth status --json` to see whether you are signed in. That uses no model, and the app keeps nothing else from the answer. It can't tell whether you have reached a usage limit. If a search fails or a restart interrupts it, its drafts stay and you can try again.

## Subagents and limits

Ask the Lead to delegate a named task with read-only or editing access. Subagents have independent Claude sessions. Reply to a question or continue a saved task from **Agents**. The Lead receives the outcomes when the group finishes. A delayed bridge response returns to its requesting agent. It can hold 100 entries and about 240 KiB, and tells the agent when something had to be left out.

Agents save notes for their later turns. **Notes** in the title bar of a workstream lists them, and you can change or delete each one. The next turn of the Lead gets your version, but a change doesn't wake it. A Lead also gets the latest notes, up to 50 or 16 KB, when its session is new or was compacted. In other turns it gets the new ones and the number of the rest.

Each question waits until it is answered itself. Clicking a choice answers that question and no other. A message to the Lead closes none: the Lead gets the open questions with every turn, and closes or replaces those that your message or a new event has settled. That includes the questions of its subagents. The chat says why a question was withdrawn. The cross next to a question dismisses it without an answer. The Lead learns of that in its next turn.

Send `/compact` by itself in a saved Lead or subagent session to compact the transcript manually. Claude Code also compacts automatically.

Use **Settings → Models & Sessions** to choose a model for each role and limit parallel sessions. Subagents count toward the total. Set **Subagents** to **0** to disable delegation. **Save changes** and **Discard** apply only to the current page.

The title bar of a workstream shows in dollars what its Lead and subagents have cost so far. That of the Sorting Hat covers its chat, all sorting and all searches. These are Claude Code's own estimates and can differ from your bill. A turn that you stop reports no cost. Sorting uses a separate inference call. The desktop stores its own workspace state and session references. It does not import the old daemon database or keep workers running after exit.

## Troubleshooting

When a turn fails, its row in the chat shows what Claude Code said, for example that a usage limit is reached and when it resets.

If sign-in fails, check `command -v claude`, `claude auth status` and the profile in the environment that launches the app. Keep account details and credential files private. Run `armageddon doctor` to list diagnostic checks. The optional `armageddon doctor --probe` runs live checks and spends model usage.

The [desktop host](../src/backend/claude), [Claude driver](../crates/agents/src/claude), [permission checks](../crates/agents/src/permissions) and [MCP implementation](../crates/agents/src/mcp) implement this workflow.

## Historical comparison before the runtime restoration

The following investigation describes earlier builds, including the snapshot workflow and the first login fix. Use the sections above for the current desktop.

### Why a signed-in user can get a login error

The message “Sign in to Claude Code and retry this turn” came from a specific CLI response. The app received a result with `is_error: true` whose text began with `Not logged in`. This means a Claude executable started. A missing executable and a missing Lead transcript produce different errors.

The rewrite dropped `CLAUDE_CONFIG_DIR` from the environment of every model turn. The Slack connector still passed it through. A user could have working Slack access while the Lead looked for a login under a different profile. On macOS this setting also selects the Keychain entry, as described in [Claude Code authentication](https://code.claude.com/docs/en/authentication).

I reproduced the mismatch on Linux with Claude Code 2.1.352, temporary home directories, synthetic OAuth data and a loopback HTTP service. I placed the synthetic login in a separate profile and left the default profile empty.

| Profile visible to the CLI | 0.3 settings isolation | 0.4 restricted and safe modes |
| --- | --- | --- |
| Empty default, custom directory omitted | Reported no login | Reported no login |
| Custom directory passed through | Sent synthetic authorization to the mock service | Sent synthetic authorization to the mock service |
| Synthetic login in the default directory | Sent synthetic authorization to the mock service | Sent synthetic authorization to the mock service |

The service rejected the requests deliberately. The test established which login the CLI used without contacting a model. Safe mode alone did not reproduce a failure with a matching profile. [Claude Code’s CLI reference](https://code.claude.com/docs/en/cli-reference) also distinguishes safe mode from bare mode, which skips keychain reads.

**What changed in this patch.** Agents and Slack share the same executable search and login environment. MCP discovery and execution use the same profile. If a custom directory is configured it must be absolute. The login error identifies whether the app used the default profile or `CLAUDE_CONFIG_DIR`. Armageddon never reads the OAuth file or copies a token. Bash uses a separate temporary profile.

**Remaining diagnostic boundary.** A GUI launch can lack a variable that exists only in a terminal or shell alias. Armageddon can pass on the profile it inherited. It cannot infer which of several accounts the user intended. If a login error persists, compare the executable from `command -v claude`, the presence of `CLAUDE_CONFIG_DIR`, and `claude auth status` in the launch environment. Avoid posting account details or credential files. The tests did not examine any real account or macOS Keychain.

### Which versions were compared

- The `v0.3.0` tag points at `e889a499`. Write-capable subagents had Claude Code’s built-in Bash.
- Commit `aa1b7488` added configurable tools and per-workstream overrides. The last pre-rewrite commit, `7109e4fe`, still reported version 0.3.0. Both snapshots use the same login environment.
- The rewrite began at `c8290356`. The 0.4 baseline here is `c764945f`, after the Slack connector returned and the global agent switch was removed. The tables describe that baseline before this patch, except where marked.

### Launch, identity and isolation

| Area | 0.3 | 0.4 |
| --- | --- | --- |
| Host | A daemon managed sessions, a local API, an `armctl` helper and an optional interactive terminal. | The desktop process owns the coordinator and workers. Closing the app stops live work. The demo simulates turns locally. |
| Executable | The daemon selected an executable from absolute PATH entries, then `~/.local/bin`, then Homebrew and `/usr/local/bin` on macOS. A missing program disabled agent startup. | Model turns used `claude` on the filtered PATH at launch. Slack already added fallback directories. **Fixed** for all three CLI callers, including Bash. |
| Environment | Started with the parent environment, removed secret-like names, provider keys, Git overrides, shell and loader hooks, SSH and session buses. Kept `CLAUDE_CONFIG_DIR`, ordinary user variables and absolute PATH entries. | The agent launcher cleared the environment and restored only HOME, absolute PATH, LANG and temporary TMPDIR. **Fixed** profile, USER, LOGNAME and locale handling. The narrower allowlist remains. Slack also gets the session bus and runtime directory. |
| Credentials | Stripped `ANTHROPIC_*` and `CLAUDE_*` variables except the profile directory. | Also strips API keys, OAuth token variables and endpoint overrides. A token-only terminal session is different from a stored Claude login in both versions. |
| CLI defaults | Explicitly disabled auto-memory, Git instructions and nonessential traffic. | Slack kept all three environment flags. Leads set auto-memory off through settings. **Restored** all three flags for every caller. |
| Settings and customizations | Used `--setting-sources ""` and strict MCP configuration. Sessions supplied a private settings file, approved MCP definitions and a pre-tool hook. | Model calls use `--restricted`, `--safe-mode`, `--strict-mcp-config`, `--disable-slash-commands` and `--no-chrome`. The rewrite disabled all direct tool grants. **Restored** scoped native file tools in these turns. |
| Working directories | Daemon-owned session folders and per-run configuration. Writable folders were granted separately. | A stable private `lead-sessions/<id>` directory per workstream, a disposable TMPDIR each turn, and disposable working directories for other roles. Neither version needs to launch the model inside the checkout. |

### Sessions, models and operations

| Area | 0.3 | 0.4 |
| --- | --- | --- |
| Event classification | Categorizer used one-shot JSON inference with a schema, a 60-second default timeout, and a CLI version lookup. | Sort and interactive Sorting Hat share a structured stream protocol. Automatic batches use a 20-second debounce, 300-second cooldown and 30-second fast lane. A failed sort backs off for five minutes. |
| Conversation | Lead and subagent sessions used bidirectional stream JSON, including tool calls, permission requests, interrupts and follow-ups. An interactive handoff could resume the same session. | One CLI process per turn. Only Lead persists a transcript. Each workstream stores its session UUID and history position. A confirmed missing transcript triggers one fresh session with recent context. Other errors do not trigger a replay. |
| Prompt | Sessions appended role instructions to Claude’s system prompt. Fresh nonce-delimited blocks supplied mutable wake or task data. The Categorizer used a replacement prompt. | Each role gets a replacement system prompt, explicitly projected JSON context and a strict output schema. The coordinator validates the result before applying it. |
| Roles and context | Lead could query workspace state, use read tools and ask for subagents with folder capabilities. The tag used playbooks and notes. The last 0.3 build used guidelines. | Lead receives recent messages, linked events, capabilities, guidelines and proposals. The rewrite introduced three fixed delegation roles. **Restored** generic subagents with a label, task and capability. The Lead can delegate up to three tasks per turn. Reads and tool results return through a new Lead turn. |
| Models | Initial database settings selected Haiku for classification, Opus for Lead and Sonnet for subagents. Settings and per-run choices could override these. | Agent calls omit `--model` and use the CLI default. Slack’s local command has a separate explicit model argument and rejects model use. |
| Scheduling | Default ceilings of six total runs, four subagents and one classifier. | Up to two simultaneous model tasks, one per stream, with a six-job ceiling shared with scans and dispatch. |
| Progress and limits | Parsed initialization, model/version, text, tool calls and results, usage and compaction. Session lines and inference stdout were capped at 32 MiB. | Counts streamed characters. Checks session identity, declared tools and final structured output. Input is capped at 512 KiB, stdout at 4 MiB and elapsed time at five minutes. |
| Stop and recovery | Supported interrupts, a grace period before killing the process group, terminal handoff, and targeted cleanup of session artifacts. | Cancels the process group and records interrupted work on recovery. Keeps queued ordinary tasks, reschedules sorting and requires review of interrupted countdowns. No interactive handoff. |
| Diagnostics | `armctl doctor --probe`, version recording, streamed diagnostics and bounded stderr handling. | Discards CLI stderr and maps known result types to app messages. There is less visibility into installation, model choice and account mismatches. |

### Tools and approvals

| Area | 0.3 | 0.4 |
| --- | --- | --- |
| Permission path | Session tool lists, an Armageddon pre-tool hook, stdio permission callbacks and saved rules. Later 0.3 builds added global and workstream-specific tool modes. | The rewrite used `--tools ""`, `dontAsk` and no permission prompts. **Restored** explicit file tool lists for approved turns. The model proposes external operations in structured output. The coordinator checks access, asks for review and runs approved operations. Tool defaults are global. Bridge policies are separate. |
| Bash | Built-in Bash with Claude Code sandboxing required. The tag granted it to write-capable subagents. Later builds could enable it for other sessions. Folder grants and read restrictions applied. | The rewrite used a Linux-only `prlimit` and Bubblewrap runner. **Restored** Claude Code’s built-in Bash through a bundled local command on Linux and macOS. The Lead proposes one command, and each invocation still requires approval. |
| Files and Git | Native Read, Grep and Glob. Write-capable sessions could use Edit and Write in granted folders. | The rewrite sent entire files as JSON and requested replacement contents. **Restored** native Read, Grep, Glob, Edit and Write on temporary copies. Armageddon collects the changes for separate Git push review. |
| Web | Later 0.3 builds could enable Claude’s WebSearch and WebFetch tools. | The rewrite used Brave Search and a custom HTTPS fetcher. **Restored** Claude Code’s WebSearch and WebFetch. The Lead requests each operation for review. |
| MCP | Per-run Armageddon MCP endpoint and dynamic bridge tools. Later builds added selected user servers from the active profile, including remote transports. | No servers are connected to agent turns. Explicit discovery reads top-level server names. Approved local stdio calls check the configuration and executable fingerprint. **Fixed** lookup for custom profiles. |
| Slack | Separate bridge executable with optional explicit Claude path. A bundled local command used Claude’s Slack connector without a model turn. | Embedded connector, fresh temporary folder and bundled command per invocation. It verifies the Slack account on the same connection before calls. No per-bridge executable override. Both versions block an unhandled command from becoming a model prompt. |

#### Generic subagents and native tools

Both 0.3 snapshots used `label`, `task` and `capability` in `SpawnSubagent` in `crates/agents/src/mcp/catalogue.rs`. The current Lead uses those fields in its structured response. Labels describe the work and confer no permissions. Existing tasks keep their IDs and parent links. On upgrade, the two old read-only roles become `read_only` subagents and the old editing role becomes `write_folders`. Retries keep the capability and require fresh consent when set to Ask.

- **Read, Grep, Glob** grant the Lead and read-only subagents access to copies of selected committed Git files. **Edit** grants a write-capable subagent those three tools plus Edit. **Ask** reviews access per turn. **Allow** shares the selection automatically.
- **Write** allows write-capable subagents with Edit access to propose up to eight new source files. A workstream can select up to 32 committed files totaling 128 KiB. The app accepts up to 64 KiB of changed file contents. The 0.4 selection and push review still apply. The CLI receives a temporary folder for changes, without direct checkout access.
- **Bash**, **WebSearch** and **WebFetch** each run as an individually approved Claude Code command. The web tools use the same signed-in profile as agent turns and may consume model usage. Old web approvals expire on upgrade. The app checks the URL and public DNS answers before WebFetch. Claude Code controls the actual connection, DNS resolution, redirects and summarization.

On Linux with Claude Code 2.1.352 and mock services, all five file tools ran on temporary copies. Read-only turns rejected Edit and Write. Restricted turns rejected attempts to read or write outside the temporary folder. WebSearch returned the mock service’s result. WebFetch was checked with a mocked tool and an unsuccessful CLI request to an invalid test hostname. No live page or account was used.

#### Bash execution after this patch

The Bash setting offers **Off** and **Ask** on both platforms. An approved operation starts a separate Claude Code process with only Bash enabled. Its bundled command checks that a file outside the work directory is unreadable and that the selected directory rejects writes. It passes the exact reviewed command to the built-in tool only after that check. The app rejects reports that indicate model use. No second model generates the command.

The sandbox requires isolation, disables unsandboxed retries and requests an empty network allowlist. Only selected committed file copies, temporary scratch space and system runtime paths are exposed by the requested read policy. The outer process has a 20-second deadline and the returned text is limited to 16 KiB. The previous custom Linux CPU, memory, file-size and process-count limits are no longer applied by Armageddon. Review every command. [Claude Code’s sandbox documentation](https://code.claude.com/docs/en/sandboxing) explains the platform dependencies and limitations.

I ran the actual bundled command with Claude Code 2.1.352 on Linux in a temporary profile. Tests covered denied writes, blocked access to an outside file, multi-line input, command failure, and zero model turns. The macOS sandbox and Keychain still need native verification.
