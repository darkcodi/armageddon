# Armageddon

A Rust desktop workspace for triaging activity from GitLab, Slack, Jira, Sentry and Splunk. The app stores workstreams and decisions locally. It scans connected sources and runs agents only while the window is open.

## Start

Use a recent stable Rust toolchain on Linux or macOS. Linux supports Wayland and X11. The current build and desktop workflow were tested on Linux.

```sh
cargo run --locked
```

The first launch opens an empty workspace. You can create a workstream, write messages and save guidelines without connecting a service.

Run `cargo run --locked -- --demo` to explore the same UI with the original fictional session. Demo mode runs entirely in memory, simulates external actions and leaves your profile untouched. See the [demo walkthrough and preview renderer](docs/DEMO.md).

1. Open **Settings → Bridges**, add a source and inspect **Coverage** after the first scan. You can also try the [local example](#local-bridge-example) without any account.
2. Open **Events** to inspect deliveries. Use **+** beside Workstreams to create a destination, then link an event. A delivery can belong to several workstreams.
3. To enable automatic sorting and replies, install and sign in to Claude Code. Make sure the app can find `claude` on its PATH. Open **Settings → MCP & Tools**, review the data disclosure and budget, turn on **Automatic analysis and replies** and save. This starts queued work, including earlier messages and linked events.
4. Use **The Sorting Hat → Sort now** to route waiting events immediately. Review the decisions and open a workstream to talk to its Lead. The Lead can delegate to an Investigator, Reviewer or Coder.
5. Review the exact destination and draft in **Proposals**. Editing a draft leaves it awaiting review. Verify any **Unconfirmed** operation at the destination before recording its outcome. Recording a result does not resend the operation.

## Reviewing Sorting Hat decisions

The Hat can group related events from several sources into one proposed workstream. It sees the 64 newest pending workstream proposals with up to three event snippets each, so later batches can add evidence to an open proposal. Each event keeps its original routing reason in the batch.

Review a suggestion in **The Sorting Hat** or **Proposals**. **Approve** creates a workstream. **Merge into…** links the group to the active workstream you select. Both queue one Lead review. **Reject** leaves the events unlinked. Moving an individual event in **Events** removes it from the suggestion. A change to the evidence invalidates earlier review buttons.

To correct a link, move the event to a different workstream or unlink it. In **Events**, open the **Unlinked** menu and choose **Send to Sorting Hat** to put it back in the queue. Automatic sorting respects removed links. You can still restore them manually. The Hat receives up to 12 examples of corrected events from matching watches to guide similar decisions.

### Splunk log clustering

The Hat groups similar Splunk logs from the same connection, watch, index, source and source type. One routing decision covers the group. **Events** keeps every original log. Matching logs can reuse a decision, including a skip, for 24 hours after the last match. Moving or unlinking a log updates the saved route. Sending an event back to the Hat bypasses reuse.

A Lead gets the count, time range, up to five sample hosts and up to three examples per pattern. Repeats wait up to three minutes before waking the Lead again. A new pattern, a non-Splunk event or a spike of at least 50 logs and ten times the last count can wake it sooner.

## Connecting sources

Built-in bridges require HTTPS and an unlocked OS credential store (Secret Service on Linux or Keychain on macOS). Enter one watch per line. Grant your token only the permissions needed for the watches, reads and actions you intend to use. The available operations describe the adapter. Actual permissions depend on the account and server.

| Source | Address and credential | Watches and limits |
| --- | --- | --- |
| GitLab | `https://gitlab.com` or server root, personal access token | `group/project`. Includes your merge requests and review requests. Supports comments and approvals. |
| Slack | `https://slack.com`, user token | Channel IDs such as `C06NKSERR6V`. Mentions and direct messages use search. Channel history can miss thread replies, which can be read separately. Supports posts, replies and reactions. |
| Jira | `https://company.atlassian.net`, email and API token | Project keys such as `PAY`, plus assigned and watched issues. Supports comments, assignment and transitions. |
| Sentry | `https://sentry.io/organization-slug`, auth token | Project slugs such as `payments-api`, plus assigned issues. Supports comments, assignment and status changes. |
| Splunk | `https://logs.company.com:8089`, bearer token | Named searches such as `checkout=index=app service=checkout`. Restricted read-only SPL, up to 500 rows per search. |

New built-in watches start with the previous 24 hours. After that, each watch resumes from its own saved coverage, even after days away. Polling normally runs every 1–60 minutes. The app backfills missing time in consecutive windows of up to 24 hours, with up to 1,000 deliveries per scan. When a result limit is reached, it retries from the same start with a smaller window and widens it after successful scans. If even one second is too busy, it waits for the next scheduled poll. Recovery depends on the history the provider still exposes.

**Coverage** shows the time ranges each watch has completed and any outstanding gaps. A scan includes its start and excludes its end. A watch falls behind after three polling intervals without current coverage. Three consecutive failures also flag the bridge. Pausing a bridge stops scans. Disconnecting removes the local token from the credential store when available and keeps the workspace history.

### Local bridge example

Save this script as an executable file, for example `~/bin/release-feed`, and run `chmod +x ~/bin/release-feed`. Add its absolute path as a custom bridge. It starts paused. Enabling it runs the program with your user permissions. Only enable executables you trust.

```sh
#!/bin/sh
printf '%s\n' '[{"key":"build-42","title":"Build 42 passed","body":"Ready for review","urgent":true}]'
```

The app invokes the executable with no arguments in a temporary directory. It sets `PATH=/usr/bin:/bin`. Use `ARMAGEDDON_SINCE` (inclusive, initially `0`) and `ARMAGEDDON_UNTIL` (exclusive) as Unix seconds to support automatic retries of smaller windows. Return a UTF-8 JSON array on stdout and exit successfully within 30 seconds. The maximum is 2 MiB and 1,000 entries. Each delivery needs a stable `key` and a `title`. Optional fields are `body`, HTTPS `url`, Unix time `at` and boolean `urgent`. Reusing a key on the same connection suppresses replays. The app ignores `target` and exposes no outbound actions for custom bridges.

## Data, approvals and tools

- **Storage.** SQLite stores events, messages, drafts, settings, proposed changes and results in `workspace.sqlite3`. This data is unencrypted and history has no automatic expiry. Use a private profile directory. To back it up, close the window and copy the directory. Bridge tokens live in the OS credential store separately.
- **Profile.** Linux uses `$XDG_DATA_HOME/armageddon-new`, falling back to `~/.local/share/armageddon-new`. macOS uses `~/Library/Application Support/armageddon-new`. Set `ARMAGEDDON_PROFILE` to an absolute directory to isolate another workspace. Only one instance can open a profile.
- **Claude Code.** Analysis starts off. Enabling it sends workstream names, relevant events (potentially private messages or logs), recent history, instructions, approved tool results and permitted file contents to Claude. Each turn uses a fresh restricted CLI process with a five-minute timeout. The default budget passed to the CLI is **$1 per turn**. Sorting, delegated tasks and follow-ups count separately. There is no aggregate spending limit.
- **Lead sessions.** Each workstream resumes its own Claude Code conversation across messages, automatic wakes and app restarts. Claude Code stores the transcript separately from the workspace database and compacts it automatically. If the transcript is gone, the Lead starts a new session with up to 24 recent messages. Sorting Hat and delegated tasks remain stateless.
- **Bridge actions.** Ask is the default. Countdown and Always allow can perform remote writes without another prompt. Changing a policy leaves existing pending proposals subject to review. Closing the app puts interrupted countdowns on hold. A request already accepted remotely can succeed after local cancellation.
- **Outdated drafts.** A Lead can name supporting events from any linked source when drafting a bridge action. New observations of the target or those dependencies can stop a countdown and mark the draft **Outdated** before approval. The proposal shows what changed. Slack replies also check for later thread activity, including your own replies, before sending. Supporting evidence is checked against local scans. The destination is also checked remotely before sending. Leads can withdraw their own pending proposals and explain why. Replacement actions from a review require manual approval.
- **Coding.** Select a Git repository and tracked text files in workstream settings. Edit set to Ask prompts before sharing committed contents with the Coder. Allow shares the selection on each Coder turn. Write set to Ask permits up to eight new source files in a reviewed patch. Review the diff and destination before pushing. The app creates a commit as `Armageddon <armageddon@localhost.invalid>` using isolated Git storage, checks the expected remote head and leaves your local checkout unchanged. It does not run your project's tests. Push requires an SSH origin, a trusted host key, `SSH_AUTH_SOCK`, `/usr/bin/git` and `/usr/bin/ssh`.
- **Optional tools.** All start off and require approval per call. Refresh discovers server names in `~/.claude.json` without starting them. Supported local stdio MCP servers run with your user permissions and can have side effects. Bash needs Linux, bubblewrap, prlimit and user namespaces. It runs without network access against read-only copies of selected committed files. WebFetch accepts public HTTPS URLs without redirects. WebSearch sends queries to Brave and requires `BRAVE_SEARCH_API_KEY` in the app environment.

## Build and test

```sh
cargo build --release --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --all -- --check
```

The executable is `target/release/armageddon`. Tests use temporary profiles, scripted Claude Code and MCP processes, simulated provider responses and local Git repositories. Install Git and Python 3 for the fixtures. On a Linux host with the Bash prerequisites, dbus-run-session and gnome-keyring-daemon, run `cargo test --locked -- --include-ignored` to exercise the sandbox and an isolated Secret Service instance as well. See the [backend plan and verification checklist](docs/BACKEND_PLAN.md) for integration checks still requiring live accounts.

Adwaita Sans is included under the [SIL Open Font License](fonts/LICENSE).
