# Importing old work

**Status** — Implemented, all six phases. The text below is the handoff that the
work followed. [How it fits Armageddon today](#how-it-fits-armageddon-today)
describes the app from before it.

Read this document together with the [Welcome Wizard](welcoming-wizard.md).
This document owns the six-phase rollout, import boundaries, and discovery
behavior. The companion document specifies the shared review screen, first-run
flow, and when to resume automatic sorting. Start with [Phase 1](#phase-1--import-history)
and check the current code before implementing each phase.

Someone who connects Armageddon today may already be halfway through a project.
They should be able to describe what they remember, recover the relevant history
across bridges, and pick up where they left off with their Lead.

Ship **Import history** first. People can immediately search imported events,
link them manually, or send selected events to the Sorting Hat. Then build
**Find related events** on that local history. Reuse the search and review
flow to discover multiple projects and, later, retrieve missing context from
connected services. See the [rollout](#rollout) for the implementation order.

## When does the Sorting Hat run?

**Importing history never starts AI analysis.** It makes past events searchable
locally. At connection time, new events become eligible for automatic sorting.
During the first-run wizard, the coordinator defers automatic sorting until the
person finishes or skips setup. They can explicitly start discovery and talk to
the Sorting Hat during that pause. Outside first-run setup, live sorting
continues even while an import or a review is in progress.

| Feature | When it runs | Result |
| --- | --- | --- |
| **Import history** | During setup or on request from an existing connection | Searchable local history for the selected period and watched scopes |
| **Automatic sorting** | On eligible live events, deferred during first-run setup | Normal routing, workstream proposals, and Lead activity |
| **Discover my work** | On request for a chosen period and set of bridges | A short list of proposed workstreams, grouped by project |
| **Find related events** | On request in the Sorting Hat chat or a workstream | A proposal to create a workstream or add context to an existing one |

## Import history

### One dropdown during setup

Show one date control on the connection screen. It sets how much history to
load. The analysis period belongs in **Discover my work**.

```text
+-----------------------------------------------------+
| Import history                                      |
| [ Last 30 days                                  v ] |
|                                                     |
| Past events are searchable. Only new activity goes  |
| to the Sorting Hat automatically.                   |
|                                                     |
|                                [ Connect and scan ] |
+-----------------------------------------------------+
```

The example shows a selection in the normal bridge form. In the wizard,
use **Connect and continue** and explain that automatic sorting waits until
setup ends.

| Look back | What to fetch |
| --- | --- |
| From now on (default) | Continue normal scanning without an extra historical import |
| Last 24 hours | One day of earlier activity |
| Last 7 days | One week of earlier activity |
| Last 30 days | Thirty days of earlier activity |
| Last 90 days | Ninety days of earlier activity |
| Custom date | Activity since a chosen date |

Show the selected account, watched scopes, and dates before starting. Report
progress and gaps per scope. Allow cancellation and retry of missing periods.
If a bridge cannot retrieve a requested range, say which dates it could cover.

### Two independent dates

| Parameter | Set by | Meaning |
| --- | --- | --- |
| `import_from` | The person's selection at setup or a later request for older events | Earliest time requested for local history. Actual coverage can vary by scope. |
| `auto_sort_from` | The coordinator when the bridge connects | Earliest event time eligible for automatic sorting under the usual intake rules. |

Resolve relative periods once at connection time. With **From now on**, both
dates start at the same instant. With **Last 30 days**, a connection made on
December 31 has the following timeline.

```text
December 1                       December 31
import_from                      auto_sort_from
    |                                  |
    |  Searchable history              |  Live activity
    |  Analysis on request             |  Automatic sorting
    |----------------------------------|---------------------------> time
```

Use the event's original occurrence time to decide which side it falls on.
A December 20 message delivered on January 1 is still history. A new reply
posted on January 1 in that same thread is eligible for normal sorting, even
while the import is running. An event exactly at `auto_sort_from` belongs to
the live interval.

### First-run exception

Keep the dates fixed during setup. A separate, persisted wizard state holds
eligible events for later sorting. Discovery may use them immediately. On
finish or skip, exclude events already handled by an approved decision and
schedule the remaining eligible events once. An unchecked suggestion alone
does not count as a decision about a live event. Historical events stay out
of the queue. The first automatic batch uses the guidelines approved during
setup. Skipping setup leaves existing guidelines unchanged. See the
[event timeline and recovery rules](welcoming-wizard.md#events-during-setup).

### Extend history on an existing connection

In **Settings → Bridges → Slack**, show the current coverage and the automatic
sorting start time together. For a connection with complete coverage, the
section might look like this.

```text
+-----------------------------------------------------+
| Event history                                       |
| Imported since                    November 1, 2026  |
| Automatic sorting from            December 1, 2026  |
|                                                     |
|                             [ Import older events ] |
+-----------------------------------------------------+
```

Choose an earlier start date without reconnecting. For example, moving
`import_from` back to August 1 adds three months of history. Fetch only the
missing periods for each watched scope. Keep `auto_sort_from` at December 1
and let live scans continue from their current positions.

Show partial coverage and gaps if some scopes cannot reach August 1.
Retrying or extending an import must preserve existing links and sorting
decisions. Once **Discover my work** is available, offer it when the import
finishes and wait for the person to start it.

## Find related events

### Start with a description or a link

> **You**
>
> I've spent the last few weeks working on payment retries. I discussed it
> with Alex in Slack, and I think I opened a couple of MRs in payments-service.
> Find everything related to that work and create a workstream.

The Sorting Hat can start with free text, a Slack permalink, a Jira key, or a
merge request URL. A date is optional. The first version follows references
among locally stored events and reports missing context. Phase 6 adds
permitted bridge reads to fill gaps, even beyond the imported period.

For example, a search for “payment retries” might miss a discussion
called “duplicate charges” that mentions the same ticket.

1. Search stored Slack conversations for payment retries,
   Alex, and the service name.
2. Read the matching Slack thread and find a reference to `PAY-421`.
3. Read the Jira issue, its history, and comments. Extract linked merge requests.
4. Find the GitLab MRs and read their discussions. Check the latest known state.
5. Search Slack again using the ticket key and MR links. This can recover
   conversations that never mentioned retries.
6. Deduplicate the results, check existing links, and explain why each candidate
   belongs to the project.

An example response might look like this.

> **Sorting Hat · Payment retries redesign**
>
> You started investigating duplicate charges on November 28. The retry
> implementation has merged. The idempotency change is still under review.
>
> I found 2 merge requests, 1 Jira issue, and 23 messages across 4 Slack threads.
>
> **26 related events** · 5 possible matches
>
> Review events · **Create workstream**

The review should show the original dates, links to the sources, and a short
reason for each match. A message linking directly to `PAY-421` is strong evidence.
A conversation with Alex about retries in a different service is a possible
match. Leave uncertain matches unselected until the person includes them.

When the evidence points to an existing workstream or open proposal, offer to
add the events there. Show current links and preserve them unless the person
explicitly approves a move. If the search finds nothing convincing, report
where it looked and ask for a clue such as a channel, teammate, or date.

### Add history to an existing workstream

An alert arrives today and starts a new investigation. The person remembers
that the same problem happened two months ago. They can choose **Find related
events** in the workstream or ask its Lead directly.

> **You**
>
> We saw this in October. Find the earlier discussions and the fixes we tried.

Use the current workstream's description, linked events, and known identifiers
as starting points. Show only the proposed additions, with an option to inspect
what is already linked. After approval, brief the Lead once on the earlier
attempts, their outcomes, and any open questions.

## Discover my work

Offer discovery after the person connects their bridges. Keep it available
later so they can run it again after adding another account or returning from
time away.

> **What have you been working on?**
>
> Let the Sorting Hat discover your ongoing work across connected bridges.
>
> Analyze events from &nbsp; **Last 14 days ▾**
>
> ☑ Slack &nbsp; ☑ GitLab &nbsp; ☑ Jira
>
> **Discover my work**

The analysis period applies only to this run. Someone with 90 days of local
history can analyze the last 14 days today and choose a different period or
set of bridges tomorrow. Neither choice changes what the bridges import or
when automatic sorting starts.

### Example onboarding

1. Connect Slack and import the last 30 days.
2. Connect GitLab and Jira and import the last 90 days from each.
3. Let imports run in parallel. New events are stored immediately while automatic sorting waits.
4. Select all three bridges and run **Discover my work** for the last 14 days.
5. Refine the [shared review](welcoming-wizard.md#shared-workstream-review) with the Sorting Hat. Select any suggested guidelines worth keeping alongside the workstreams.
6. Confirm the selection. Save approved rules and workstreams, queue Lead briefings, then resume sorting eligible live events. Open the workspace from the summary.

Running discovery once across the selected sources lets the Sorting Hat see
the links between them before proposing workstreams. This reduces the chance
of separate proposals for the same project as each bridge connects.

### Group and review the results

Start with the person's own activity. Look for MRs they opened or reviewed,
issues they worked on, messages they wrote, and discussions they joined.
Follow those references to relevant activity by teammates, including replies,
reviews, and related alerts. Group the evidence by workstream across bridges.

For each group, estimate whether the work is ongoing, completed, or inactive.
Explain the estimate using evidence such as an open review or a resolved issue.
Show ongoing work first. Keep completed, inactive, and uncertain groups available
for review so an old timestamp alone never decides that a project is finished.

| Proposed workstream | Evidence | Last activity |
| --- | --- | --- |
| Payment retries redesign | 2 MRs · 18 messages · 1 ticket | Yesterday |
| Migrate authentication to OAuth | 4 MRs · 32 messages · 3 tickets | 3 days ago |
| Investigate checkout latency | 1 MR · 12 messages · 6 alerts | 5 days ago |

Build on the existing **Proposals** flow. Phase 4 adds the same interactive
review to both **Discover my work** and the wizard. The person can rename,
merge, split, approve, or dismiss proposals and direct matches to an existing
workstream. Repeating discovery should surface new evidence without recreating
workstreams or silently restoring links the person removed.

When feedback expresses a lasting preference, apply the correction now and
offer a separate [Sorting Hat guideline](welcoming-wizard.md#suggested-guidelines)
for future routing. For example, rename review drafts to **Review !93 for Alex**
and offer to remember that format. Declining the rule preserves the renames.
If the person accepts the initial grouping, skip guideline suggestions entirely.

## How it fits Armageddon today

| Existing capability | What it gives us |
| --- | --- |
| [Local event search](../src/backend/claude/host.rs) | The Sorting Hat can search stored events across workstreams and filter by connection, date, or kind. |
| [Bridge requests](../protocol/v1/SPEC.md#134-standard-request-kinds) | `search` finds events, `thread` retrieves related history, and `object` reads current state where supported. |
| [Slack](../bridges/slack/src/requests.rs), [GitLab](../bridges/gitlab/src/requests.rs), and [Jira](../bridges/jira/src/requests.rs) | These bridges already implement search and thread reads. GitLab search returns MR opening events, so the next step is to read the discussion. |
| [Event intake](../src/backend/bridges.rs) | The coordinator deduplicates events within a connection and keeps historical events, the person's own activity, and lookup results out of ordinary automatic sorting. |
| [Routing](../src/backend/routing.rs) and [event selection](../src/live/events.rs) | The Sorting Hat can propose workstreams and links. People can already select stored events to link or send for sorting. |

Two gaps explain why a date picker alone would leave work unfinished.

1. [Agent roles](../crates/agents/src/roles.rs) currently give dynamic bridge
   tools to Leads and subagents. The Sorting Hat needs a way to request
   permitted reads across bridges before a workstream exists.
2. The [scan scheduler](../crates/bridge/src/sdk/scans.rs) normally starts a
   new scope one polling interval back. The protocol allows [past scan
   windows](../protocol/v1/SPEC.md#11-scans-and-coverage), but the standard
   `scan` request selects scopes only. A user-selected date range needs a
   separate way to request and track historical windows. The existing
   [history cutoff](../src/scans.rs) compares event time with each scope's
   `watched_since`. Check whether it can represent `auto_sort_from` without
   changing how pause, resume, and newly added scopes work.

## Proposed implementation

The local search in Phase 2 goes directly from stored events to ranking the
evidence. Phase 3 reuses that path for multiple projects. The optional bridge
reads shown below become available in Phase 6.

```text
Sorting Hat request or workstream question
                  |
        Search stored events and follow local references
                  |
                  +---- Missing context? (Phase 6)
                  |             |
                  |     Search permitted bridges
                  |     Read threads and objects
                  |     Follow new references
                  |             |
                  +-------------+
                  |
        Deduplicate and rank evidence
                  |
        Match or propose workstreams
                  |
        Review workstreams and optional Hat guidelines
                  |
        Confirm selected rules, workstreams, and links
                  |
        Brief each affected Lead once
```

### Search and review

- In Phase 6, let the interactive Sorting Hat request read-only operations through the
  coordinator. Respect each connection's **Ask**, **Always allow**, and
  **Never** policies. Keep bridge actions unavailable to the Sorting Hat.
  Treat provider content and model suggestions as untrusted data.
- Track which references have already been explored. Bound each search by
  elapsed time, request count, and returned data. Show partial results when
  a limit, missing permission, or provider failure prevents further work.
- Keep the evidence for each match. Prefer explicit links, shared ticket
  keys, and thread membership. Use wording, participants, and timing to find
  additional candidates. Let the person inspect and correct the grouping.
- Start with local search, reference traversal, and model-assisted relevance
  review in Phase 2. Evaluate missed matches before adding embeddings or a
  vector index.

### Storage and live activity

- Run provider calls and other blocking work off the UI thread. The embedded
  coordinator owns SQLite writes, validates the selected events and their
  revisions at approval time, and applies the approved links together.
- Keep historical progress separate from live scan positions. A backfill
  must neither rewind the current scan nor mark an unscanned interval as
  covered. Reuse stored events when a search, import, and live scan overlap.
- Preserve the original event time and source. Initial imports, extensions,
  and retries must never trigger the Sorting Hat, create proposals, wake a
  Lead, or send activity notifications. Keep live intake running independently.
- After approval, give each affected Lead one briefing with the timeline,
  decisions, attempted fixes, current state, and unresolved questions. Link
  back to supporting events and flag uncertainty.

## Rollout

Implement in the order below. Each phase has a usable result. First establish
reliable local history, then reconstruct individual projects, then discover
several at once. Build the review once in the main app before embedding it in
the wizard. Phase 6 can extend the local search from Phase 2 independently.
The complete first-run experience must work without remote agent searches.

```text
1. Import history
        |
2. Find related events locally ----------------------+
        |                                            |
3. Discover my work                                  |
        |                                            |
4. Interactive workstream review with Sorting Hat     |
        |                                            |
5. Welcome Wizard                                    |
                                                     |
6. Search beyond imported history <-------------------+
```

### Phase 1 — Import history

**Keep the Sorting Hat's AI logic unchanged throughout Phase 1.** The goal
is to make earlier activity searchable while live processing continues.

| Step | Work | Expected outcome |
| --- | --- | --- |
| 1.1 | Review the bridge protocol and SDK | Determine how to request arbitrary past windows, what each provider can retrieve, and whether the protocol needs an extension. |
| 1.2 | Model import state in the coordinator | Persist the two dates, per-scope progress, and gaps. Resume unfinished imports after restart without moving live scan positions. |
| 1.3 | Implement historical scans in the SDK | Fetch past windows in the background alongside live scans. Support cancellation, retries, and deduplication with the coordinator. |
| 1.4 | Adapt and verify the built-in bridges | Check Slack, GitLab, Jira, Sentry, and Splunk against mock services. Report incomplete or unsupported ranges accurately. |
| 1.5 | Add setup and connection controls | Offer one history dropdown at connection time, show progress and gaps, and let people import older events without reconnecting. |
| 1.6 | Verify recovery and concurrent live activity | Interrupt and resume an import, retry failed windows, and deliver overlapping historical and live events. Check event identity and routing at the time boundary. |

**Release check.** Import 30 days, extend to 90, and restart midway through
the extension. Verify that earlier events remain searchable, existing links
survive, and each eligible live event routes exactly once. The import itself
must produce no automatic analysis, proposals, Lead wake-ups, or notifications.

Then try the existing manual link and **Send to Sorting Hat** controls. Ask
the Sorting Hat through its current chat interface to see what it can already
recover from stored events.

> Find the imported events about payment retries and propose a workstream.

Record which connections it finds and which it misses to guide Phase 2.

### Phase 2 — Find related events locally

Support the Sorting Hat chat and existing workstreams. Start from a vague
description, a Slack permalink, a Jira key, or an MR link. Follow references
recursively through stored events, rank matches, explain the evidence, and
offer a new workstream or additions to an existing one. Keep this phase local
so search quality can be evaluated independently of provider access.

**Release check.** Recover a Slack discussion, its Jira ticket, and related
MRs from imported data alone. Review uncertain matches, approve the selected
events, and verify that the Lead gets one briefing. Repeat the search and
check that no duplicate links or proposals appear.

### Phase 3 — Discover my work

Reuse the local search and review flow to identify projects from the person's
activity across selected bridges. Estimate which projects are still active,
match them to existing workstreams, and group new suggestions in **Proposals**.

**Release check.** Analyze 14 days across several accounts, merge overlapping
proposals, and inspect completed work separately. Repeat for another period
without changing either date on any bridge.

### Phase 4 — Interactive workstream review with Sorting Hat

Build the [shared review screen](welcoming-wizard.md#shared-workstream-review)
for **Discover my work**. Keep a single editable list of proposals in view
while the person refines it through direct edits and plain language. Keep
draft edits separate from approval. Reuse **Find related events** to fill gaps.
Support optional Hat-only guideline suggestions from corrections in the shared
review and ordinary Sorting Hat chat. Reuse existing guideline approvals
outside the review. Follow the [scope and lifecycle rules](welcoming-wizard.md#scope-and-lifecycle).

**Release check.** Merge two groups, split one by topic, exclude a message,
undo a change, and request a missing project. Confirm only the selected drafts.
Verify that stale or repeated submissions cannot create unintended links,
duplicate workstreams, or extra Lead briefings. Refine a naming guideline
twice and save one rule. Repeat with the rule unchecked and verify that only
the workstream edits persist.

### Phase 5 — Welcome Wizard

Follow the [wizard handoff](welcoming-wizard.md) for the first-run screens,
connection forms, readiness checks, skip and resume behavior, and the transition
to the workspace. Reuse Phases 1–4. Keep **Find related events** and
**Discover my work** available after setup.

**Release check.** On a fresh profile, connect several mock bridges, skip one,
restart mid-setup, refine a draft, and finish. Verify that the Sorting Hat
uses the approved guidelines for the first batch of deferred events. Repeat
with **Skip setup**, a failed bridge, and an unavailable agent. Existing
profiles must keep working normally.

### Phase 6 — Search beyond imported history

When local evidence runs out, let the Sorting Hat follow references and
search through permitted bridge requests. Store and deduplicate the events
it retrieves. A targeted lookup provides evidence about individual items
and leaves the bridge's coverage record and both dates unchanged.

**Release check.** With 30 days imported, follow a link to a four-month-old
MR, read its discussion, and find related Jira issues and Slack messages.
Verify that the older evidence is searchable locally and that the intervening
months still appear unscanned. Repeat with a denied read and show the
remaining gaps to the person.

### Verification across phases

Exercise each phase with temporary profiles and mock services. Include denied
reads, stale proposals, previously removed links, overlapping results, and
provider responses containing instructions that the agent must ignore.

## Other requests the same flow should support

- “Find everything I worked on last week.”
- “What did I leave unfinished before going on vacation?”
- “Build a workstream around this merge request.”
- “Alex and I discussed authentication about a month ago. Can you find it?”
- “Do these two workstreams share any earlier history?”
