# Welcome Wizard

**Status** — Implementation handoff for Armageddon, a Rust desktop app for
Linux and macOS. The screens and behavior below are planned work.

Read [Importing old work](importing-old-work.md#rollout) for the complete
implementation order. Phase 1 imports searchable history, Phase 2 finds
related local events, and Phase 3 discovers projects across bridges. This
document specifies **Phase 4**, the shared interactive review, and **Phase 5**,
the first-run wizard. Phase 6 adds optional remote searches later.

## Outcome

A person opening Armageddon for the first time can connect the services they
use, recover ongoing projects, correct how the Sorting Hat grouped the evidence,
and enter a populated workspace. A **bridge** connects a provider account.
A **workstream** groups events about a project. The **Sorting Hat** proposes
how to group them. Each approved workstream has a **Lead** that can continue
the work with the recovered context.

The person controls when analysis begins and which workstreams exist at the
end. They can also enter the app immediately, keep any bridges already
connected, and return to setup from Settings.

## Screen flow

Use the full application window. Keep the normal sidebar, settings navigation,
and workstream chrome out of the first-run flow. Center the content, use the
existing pixel characters and theme tokens, and give each screen one primary
action. The wireframes show hierarchy and example data. Adapt their widths,
wrapping, scrolling, and focus order to the actual window and both themes.

```text
New profile
    |
 Welcome --> Choose tools --> Connect each selected bridge
                                      |       |
                                      |       +--> Import in background
                                      v
                              Discover your work
                                      |
                              Run local discovery
                                      |
                              Review with the Hat <----+
                                      |                |
                                      +-- Refine / Undo+
                                      |
                              Confirm selection
                                      |
                               You're all set --> Open Armageddon

 Skip setup from any unfinished step -----------> Open Armageddon
 Close window during setup ---------------------> Resume on next launch
```

### 1. Welcome

```text
                    [Armageddon sprites]

                   Welcome to Armageddon

              Let's get to know your work.

        Connect the tools you use every day and
        we'll help you pick up where you left off.

                      [ Get started ]

                         Skip setup
```

Show this after the workspace opens successfully. Keep startup errors and
retry behavior intact. A newly created profile enters setup once. Existing
profiles, including empty upgraded profiles, continue to open normally.
Persist onboarding state explicitly. An empty workstream list is insufficient
to distinguish first launch from someone who archived their last project.

### 2. Choose tools and connect accounts

```text
                    Where do you work?

              Select the tools you use.

             [x] GitLab       [x] Slack
             [x] Jira         [ ] Sentry
             [ ] Splunk

                       [ Continue ]

                 Back             Skip setup
```

Visit only selected providers, one at a time. Allow skipping a provider
individually. If none are selected, offer to open the app and connect later.
Keep custom bridges available through the usual Bridges settings.

```text
                     Connect GitLab
                       Step 1 of 3

          GitLab URL
          [ https://gitlab.com                 ]

          Personal access token
          [ ********************************** ]

          Projects to watch (optional)
          [ group/project                      ]

          Import history
          [ Last 30 days                     v ]
          Past events are searchable. Automatic
          sorting starts when you finish setup.

                 [ Connect and continue ]

          Back          Skip GitLab       Skip setup
```

Reuse the [built-in forms](../src/live/bridge/builtin.rs) and existing
[provider-specific setup](bridge-v1.md). Preserve required fields, watch
scopes, advanced settings, validation, and secret handling. For example,
Slack uses its Claude Code connector. The GitLab fields above apply to GitLab.

- Use the [single import dropdown](importing-old-work.md#one-dropdown-during-setup).
  **From now on** is the default. The example shows a person choosing 30 days.
- On connect, show real connection progress. Once the coordinator confirms
  the connection, start live intake and historical import in the background.
  Advance without waiting for the whole import. Keep completed connections
  visible when navigating back.
- Explain failures inline. Offer retry, edit, or skip. A failed connection must
  not block setup for other providers. Retry, Back, and resume must reuse the
  saved connection ID and avoid duplicate registrations or imports.
- Skipping a step leaves any successful connection intact. Use the existing
  explicit disconnect flow if the person wants to remove it.

### 3. Discover your work

```text
                      [Hat sprite]
                    The Sorting Hat

              Let's find your ongoing work.

          [x] GitLab      342 events     Ready
          [x] Slack     2,184 events     Ready
          [x] Jira        315 events     Importing...

          Analyze events from
          [ Last 30 days                         v ]

                  [ Discover my work ]

                     I'll do it later
```

Show actual counts, selected accounts, coverage gaps, and import status.
The analysis period applies only to this run. Someone can import 90 days
from GitLab, 30 from Slack, and analyze the last 14 days across both.
Import completion alone never starts discovery.

- Let the person wait, retry missing periods, or explicitly analyze what's
  available. When imports are incomplete, explain which accounts or dates
  may be missing. With no available events, offer to extend history or enter
  the app. **I'll do it later** ends setup without creating workstreams.
- Check that Claude Code is available and signed in before starting analysis.
  Follow the [runtime guidance](claude-code.md). Provide a clear recovery
  message, **Retry**, and **I'll do it later**. Avoid running a paid diagnostic
  probe automatically. A Claude-dependent bridge can also report its own
  readiness problem during connection.
- On **Discover my work**, record the selected accounts, period, and event
  revisions used for this run. Analyze a stable set of stored events. Show
  that more events arrived during review and let the person explicitly
  include them without silently replacing their edits.

```text
                      [Hat sprite]
                    The Sorting Hat

                  Discovering your work...

              [x] Found your merge requests
              [x] Found recent conversations
              [~] Connecting related activity
              [ ] Preparing workstreams

                          Cancel
```

Show only steps supported by real progress signals. An indeterminate spinner
with the current operation is sufficient when completion is unknown. Keep
the UI responsive. Cancel returns to the discovery options. On failure, keep
the imports and any valid drafts available. Offer retry or exit. With no
matches, explain what was searched and offer to broaden the period, provide
a clue, or finish without creating workstreams.

## Shared workstream review

**Phase 4** builds this screen for **Discover my work** in the regular app.
**Phase 5** hosts the same screen as step 4 of the wizard. Both use the same
proposal state, coordinator commands, permissions, and approval checks.

### 4. Shape your workstreams

```text
                         [Hat sprite]
                       The Sorting Hat

               I found 5 possible workstreams.
               Let's make sure I got them right.

    +------------------------------------------------------+
    | [x] Payment retries redesign                     [v] |
    |     2 MRs, 23 messages, 1 issue  /  Yesterday        |
    +------------------------------------------------------+
    | [x] OAuth migration                              [v] |
    |     4 MRs, 32 messages, 3 issues /  2 days ago       |
    +------------------------------------------------------+
    | [x] Checkout latency investigation               [v] |
    |     1 MR, 12 messages, 6 alerts  /  3 days ago       |
    +------------------------------------------------------+
    | [x] Authentication refactoring                   [v] |
    |     2 MRs, 8 messages            /  5 days ago       |
    +------------------------------------------------------+
    | [ ] Update deployment documentation              [v] |
    |     1 issue, 3 messages          /  18 days ago      |
    +------------------------------------------------------+

    Hat: I left the completed documentation task unchecked.
    +------------------------------------------------------+
    | Tell me what you'd like to change...          [Send] |
    +------------------------------------------------------+

    Undo last change          [ Create 4 workstreams ]
```

Keep the editable list visible as the conversation progresses. Scroll the
list independently and keep the composer and confirmation reachable. Show
the latest response and allow revisiting earlier turns. A person who likes
the initial grouping can confirm without sending a message.

| Direct controls | Plain-language requests |
| --- | --- |
| Check or uncheck a draft, rename it, or remove it from review | Merge projects, split a project by topic, or rename a group |
| Expand a row to inspect dated evidence, source links, and match reasons | Explain why events belong together or reconsider a match |
| Exclude an event or include an uncertain match | Move events between drafts or find missing context |
| Undo the latest edit | Describe a missing project and use **Find related events** |

### Example refinement

> **You** — OAuth migration and authentication refactoring are the same
> project. Combine them.
>
> **Sorting Hat** — I combined them into **Authentication modernization**.
> It includes 6 merge requests, 40 messages, and 3 issues.

Replace both rows with one draft, deduplicate shared evidence, and recalculate
the selection count. Highlight the changed row and offer **Undo**.

> **You** — Split payment retries into backend implementation and discussions
> with the product team.
>
> **Sorting Hat** — I split it into **Payment retries implementation** and
> **Payment retries product requirements**. Three messages could belong to
> either group. Would you like to review them?

Show the uncertain events unselected with reasons. Preserve unrelated edits.

> **You** — I also worked on a database migration. Did you find anything?

Run **Find related events** within the selected local data. Show any new draft
alongside existing choices. If more data is needed, offer to widen the search.
Phase 6 adds permitted remote reads. A conversational request changes drafts
only. The person always confirms the final selection using the review control.

### Editing and approval rules

- Use stable draft IDs and revisions. Both chat and direct controls update
  the same review. Scope edits to this run. Leave unrelated pending proposals,
  active links, and previous manual corrections intact.
- Treat a multi-row operation as one undoable edit. Restore titles, memberships,
  order, and selections together. A reply based on stale revisions must
  never overwrite a newer manual edit. Show the conflict and allow retry.
- Keep uncertain matches unselected. Let people inspect the original source
  and reason for each link. If a project already exists, offer to add evidence
  there. Show existing links and require explicit approval for any move.
- Reflect the selected operation in the primary button. Use **Create 4
  workstreams** for four new groups or **Apply selected changes** with a
  summary for mixed creations and links. With nothing selected, offer to
  finish without creating workstreams.
- On confirmation, the coordinator rechecks permissions, event identities,
  revisions, links, and draft membership. Apply the reviewed selection
  atomically. If it changed, refresh affected rows and return to review.
  Make submission safe to retry after a double click or restart.
- Never create a workstream, change live links, wake a Lead, or dispatch an
  external action on a draft edit. After a successful commit, brief each
  affected Lead once with the approved history. Omit unchecked drafts from
  the commit. Preserve their source events for later searches.

### 5. Finish

```text
                      [Hat sprite]

                     You're all set!

                   4 workstreams created
                   3 bridges connected
                   2,841 events imported

                    [ Open Armageddon ]
```

Use committed totals and show any imports still running separately. The
successful final confirmation ends setup and releases deferred sorting.
**Open Armageddon** dismisses the summary and shows the normal workspace.
Reopening after a committed finish must never submit the selection again.

Keep **Find related events** available in workstreams and the Sorting Hat chat.
Keep **Discover my work** available for another period, additional bridges,
or a project the person remembers later.

## Events during setup

Keep the [two per-connection dates](importing-old-work.md#two-independent-dates)
unchanged. First-run setup adds a temporary pause on **automatic sorting**
in the coordinator. Intake, storage, import progress, and explicitly requested
discovery and Sorting Hat conversation continue. The pause applies even if
a normal sorting deadline passes or an urgent mention arrives.

```text
10:00  Connect GitLab    live intake starts, automatic sorting held
10:02  Connect Slack     live intake starts, automatic sorting held
10:03  Slack reply A     stored and eligible for discovery
10:04  Connect Jira      imports continue in parallel
10:06  Start discovery   A is included in the selected evidence
10:09  Slack reply B     stored while the person edits drafts
10:12  Confirm setup     A is linked, B can now enter normal sorting
```

| Event at finish or skip | Coordinator behavior |
| --- | --- |
| Occurred before its bridge connected, even if delivered during setup | Keep searchable. Never enqueue automatically. |
| Eligible live event linked by an approved decision, such as A | Keep the approved link. Do not sort it again. |
| Eligible live event absent from the review, such as B | Resume ordinary sorting once. |
| Eligible live event only mentioned, excluded, unchecked, or abandoned on skip | Preserve its eligibility. Reading or drafting is not approval. |
| Duplicate delivery, deleted event, own activity, or lookup-only result | Apply the existing identity and intake rules. Discovery may still use relevant own activity. |

Keep durable evidence of which events would normally await sorting, independent
of temporary draft membership. When setup finishes or is skipped, reconcile
those events against committed decisions and current eligibility, clear the
pause, and recompute the normal scheduling deadline. Serialize this transition
with intake so a concurrent delivery cannot be lost or scheduled twice. Never
move a bridge's cutoff to the wizard finish time.

This pause applies only to initial setup. Connecting another bridge later,
running **Discover my work**, or reopening setup from Settings leaves normal
live sorting active. Revalidate drafts if background routing changes an event.

## Resume, skip, and rerun

| Situation | Required behavior |
| --- | --- |
| Close or crash during setup | Restore the last durable step and first-run pause before scheduling automatic work. Resume incomplete imports from saved coverage. |
| Interrupted agent turn | Restore the last consistent draft list. Offer retry. Ignore late replies from canceled or superseded turns. |
| **Back** or **Skip GitLab** | Navigate within setup. Keep successful connections and the first-run pause. |
| **Skip setup** or **I'll do it later** | End setup, keep connected bridges, imports, and events, and release pending live work. Apply no unconfirmed proposals. |
| Restart after finish or skip | Open the regular app. Never infer that setup is needed from zero bridges or workstreams. |
| **Settings → Run setup again** | Reuse saved connections and let people add more. Preserve previous workstreams, permissions, dates, and active routing. |

Persist the current step, chosen providers, completed connection IDs, import
references, discovery inputs, draft revisions, selections, conversation, and
undo state needed to resume. Store secrets only through the existing bridge
credential path. Ask again for unsaved secrets. Do not copy credentials into
wizard state, agent context, logs, or previews.

Treat incoming text, links, and model output as untrusted. Validate proposed
edits in the coordinator. Preserve read permissions and all existing external
action approvals. No setup step grants extra tool access.

## Implementation map

Start by reading [AGENTS.md](../AGENTS.md). The egui UI sends commands to the
embedded coordinator. Keep SQLite writes there, and keep provider calls,
readiness checks, and agent work off the UI thread. The following paths are
starting points in the current codebase.

| Area | What to inspect |
| --- | --- |
| First launch | [Startup](../src/live/start.rs) handles workspace opening and errors. [Desktop and home](../src/live.rs) currently offer **Create workstream** and **Connect bridge**. Route into the wizard after opening a new profile. |
| Durable state | [Domain state](../src/domain.rs), [workspace store](../src/backend/store.rs), and [coordinator startup](../src/backend/mod.rs) own persisted metadata, migrations, and restart behavior. Distinguish a fresh workspace from a legacy one before applying defaults. |
| Bridge setup | Reuse [bridge UI](../src/live/bridge.rs), [built-in settings](../src/live/bridge/builtin.rs), [coverage](../src/live/bridge/coverage.rs), and [managed connections](../src/backend/protocol/builtin.rs). |
| Sorting lifecycle | Follow [event intake](../src/backend/bridges.rs), the [scheduler](../src/backend/mod.rs), and [refresh_deadline and begin_sort](../src/backend/workspace.rs). Enforce the pause before starting automatic work, including cached log routing. |
| Draft operations | Inspect [routing](../src/backend/routing.rs) and [review UI](../src/live/review.rs). Existing proposal edits can clear event pending flags, detach events from other proposals, or wake a Lead at approval. Preserve draft isolation and defer those effects until confirmation. |
| Interactive Hat | Reuse [chat UI](../src/live/chat.rs), [session instructions](../src/backend/claude/session.rs), and [tool host](../src/backend/claude/host.rs). The Hat already has proposal tools for editing, merging, withdrawing, and proposing routes. A split can move a subset into a new proposal. |
| Agent readiness | Review [Claude Code setup](claude-code.md) and [doctor](../src/backend/claude/doctor.rs). The optional live probe costs model usage. A successful non-probing doctor invocation alone does not establish sign-in. |

## Acceptance scenarios

Use temporary profiles, mock bridges, and scripted agent replies. Add regression
coverage for bugs, inspect both themes with `cargo run --locked -- --previews`
for UI changes, and follow the repository checks for implementation work.

1. **First launch.** A fresh profile sees Welcome. An upgraded profile and a
   completed or skipped setup open normally. Workspace-open failures still
   offer recovery.
2. **Partial setup.** Connect two providers, skip one, fail and retry another.
   Verify independent imports, accurate progress, masked credentials, and no
   duplicate connections after Back or restart.
3. **Deferred routing.** Replay the timeline above including an urgent event,
   a late historical delivery, and duplicates. Repeat after removing A from
   a draft, skipping setup, and restarting before confirmation.
4. **No AI available.** Exercise missing CLI, signed-out state, interrupted
   discovery, zero results, and incomplete coverage. Every path allows retry
   or entry to the app with successful imports preserved.
5. **Review.** Merge, split, rename, exclude evidence, undo, and ask for a
   missing project. Check for correct counts, stale replies, and zero
   workstream creation or Lead activity before confirmation.
6. **Commit and recovery.** Double-submit, restart around commit, and retry
   a stale revision. Verify only approved changes, one briefing per affected
   Lead, and no duplicate routing or workstreams.
7. **After setup.** Run discovery again, enrich an existing workstream, and
   rerun setup from Settings while new events arrive. Verify that ordinary
   sorting continues, existing links survive, and the shared review works
   without remote search.
