# Armageddon backend implementation and verification plan

The default executable now opens a persistent workspace. The same UI uses an [in-memory backend](../src/backend/demo/mod.rs) for the [demo and previews](DEMO.md). It applies workspace commands locally and simulates worker results. See the [setup guide](../README.md) for connecting accounts, data handling and limits.

## Architecture

One desktop process owns the workspace. Closing the window stops scheduling and cancels managed jobs. There is no background service, login item or HTTP listener.

```text
egui  ──── commands ───▶  coordinator  ──── jobs ────▶  worker threads
      ◀── snapshots ───        │       ◀── results ──  HTTPS, CLI, Git, tools
                            SQLite
```

| Component | Responsibility |
| --- | --- |
| [Entry point](../src/main.rs) and [shared screens](../src/live.rs) | Separate the live profile from fixtures. Render committed state, keep transient UI selections and send commands. |
| [Domain](../src/domain.rs) and [coordinator](../src/backend/mod.rs) | Serialize changes on one thread. Use bounded channels, share unchanged records across snapshots and limit active jobs to six, including at most two agent turns in separate conversations. |
| [Store](../src/backend/store.rs) | Lock the profile, check the schema version and atomically persist metadata and changed records keyed by kind and stable ID. Each user profile has its own SQLite database. |
| [Bridge manager](../src/backend/bridges.rs) and [providers](../src/providers.rs) | Manage OS credential references, connection versions, watches, scans, coverage, reads and actions. The [scan scheduler](../src/scans.rs) adapts the old bridge SDK’s window selection and coverage algorithms. GitLab, Jira, Sentry and Splunk use adapted endpoints and field mappings. Slack uses its Web API directly. The rest of the backend is new in this repository. |
| [Workspace](../src/backend/workspace.rs) | Apply event links, batches, conversations, agent queues, proposals and guideline revisions. Protect manual decisions from stale results. |
| [Agent integration](../src/backend/agents.rs) and [Claude Code runtime](../src/runtime.rs) | Build bounded context and role-specific schemas. Launch isolated CLI turns, validate responses locally and convert accepted output into commands or proposals. |
| [Tools](../src/backend/tools.rs) and [Git](../src/backend/code.rs) | Check access to selected files, reviewed MCP calls, Linux commands, public HTTPS requests and reviewed commits. |

## Workflows and failure handling

1. **Ingestion.** A scan identifies the account and polls due watches. Commit deliveries, complete intervals and retry state together. Backfill the oldest gap first. Live built-in scans overlap by up to one minute for late indexing. A result limit halves the window down to one second. Two successes allow a wider probe. Repeated failed probes require up to 32 successes before trying again. Hard failures preserve the window for the next scheduled poll. Deduplicate by connection and provider key. Preserve distinct deliveries with matching text. The lookback and volume limits in the README apply.
2. **Routing.** The [scheduler](../src/schedule.rs) takes up to 25 pending events. The first starts a 20-second window. Automatic batches normally run at least five minutes apart, or 30 seconds apart for urgent input. A full batch can run once the cooldown permits. Manual sorting uses the same queue. Validate one decision per pending input and commit the batch, links, proposals and one wake per affected stream together. The [routing coordinator](../src/backend/routing.rs) groups events by temporary keys or revision-specific pending proposal keys. Manual reassignment takes precedence. Creating or merging links the entire group and queues one Lead turn with the last 25 events at most. The full list remains available in the workstream.
3. **Investigation.** Each workstream serializes its turns. Claude Code gets recent history, selected evidence and guidelines. The coordinator enforces which events and operations the Lead can use. The Lead can request context, propose actions and delegate up to three focused tasks. A final Lead synthesis cannot request new reads or delegates. Bridge results can trigger up to three follow-ups between user messages or wakes.
4. **Review.** The conversation and Proposals show the same versioned record. Internal approvals apply in one transaction. External approvals record dispatch intent before starting a worker. The worker checks the current grant, identity and relevant source state. Provider success requires a receipt. A changed draft, account, link or target can invalidate an operation. Git checks the reviewed commit, branch and expected head.
5. **Recovery.** Closing during a countdown returns it to manual review. Interrupted agent runs remain visible. Queued work can start on reopening if enabled. A possibly submitted operation becomes Unconfirmed. The app holds further matching writes until the user checks the destination and records the outcome. An interrupted request may already have reached the service.

## Verification

The offline tests cover the original interactions, live screens, provider request and response shapes, routing, task ordering, stale approvals, cancellation, local Git pushes, restored state and a full workflow with an executable bridge and scripted Claude Code. The two optional Linux tests exercise bubblewrap and a private Secret Service session with synthetic tokens.

### Live integration checks still needed

Use designated test accounts and projects for the following checks. The normal test suite never needs real credentials or a remote write.

1. Start with a test GitLab account. Scan a project, inspect a merge request, link it to a workstream and reopen the app. Verify that replay leaves the Lead queue unchanged.
2. Enable a signed-in Claude Code CLI with a small per-turn budget. Verify an actual sort, a delegated task, a context request and an edited comment proposal. Confirm the CLI rejects unexpected tools and reports login or budget failures.
3. In a project approved for writes, verify the exact comment and remote count. Repeat with a changed target and a lost response. Resolve any unconfirmed result against remote evidence before continuing.
4. Repeat read and separately authorized write checks for Slack, Jira and Sentry. Verify Slack thread targeting and search access, Jira transitions, Sentry organization access, Splunk query limits and provider-specific rate limits. Exercise a disposable SSH destination for Git.
5. On macOS verify the build, Keychain, process cleanup and UI. On both platforms exercise suspend, long outages, prolonged event volume and forced exits. Bash is Linux-only.

### Follow-up engineering

- Add retention and deletion controls, backup and restore guidance for upgrades and a migration fixture before changing the storage schema.
- Measure large profiles. Current startup loads the full history into memory. Add indexed paging where measurements show it is needed.
- Add provider-specific reconciliation where a reliable remote identifier is available.
- Package and sign platform releases after the live checks. Current builds produce a native executable.
