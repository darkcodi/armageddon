# Bugs

Critical and high regressions from v0.3.0, checked on 21 December 2026 at `984aef8f`. Line numbers refer to that commit. The checks ran on Linux with mock services and a stand-in for Claude Code. What v0.3.0 did comes from its code.

When you fix a bug, add a regression test and remove its entry. The other entries keep their numbers. A fix marked "tried" worked in a throwaway copy of the code.

## Critical

### 1. Agents can't look anything up

Every lookup of a merge request, ticket, thread, Sentry issue or log is refused with "This agent has no tool …", whatever its permission. The window doesn't show this. The draft tools named after a bridge are refused too, so drafts only work through `propose_action`.

- **Try it:** Connect GitLab and ask a Lead what a merge request changes.
- **v0.3.0:** Lookups worked, by default without asking.
- **Cause:** Tool names contain a hyphen, as in `bridge_read__connection-1__object` (`src/backend/claude/host.rs:19`). The hook accepts only `a-z`, `0-9` and `_` (`crates/agents/src/mcp/dynamic.rs:83`).
- **Fix (tried):** Use underscores in the tool names. Also let `bridge_read` tools pass in `drive` (`src/backend/claude/session.rs:453`). Otherwise each lookup shows an extra card with raw data, even on **Always allow**.

## High: drafts and approvals

### 2. New activity on an item outdates the drafts for it

As soon as a newer comment, approval or other event on the same merge request, ticket or thread arrives, its waiting drafts become **Outdated** and can't be approved. New drafts are outdated from the start unless they answer the newest event. The Lead is still told that its proposal was saved.

Your own comment counts too, once the next scan brings it back. So does an event that the Sorting Hat skipped. A draft that also cites an earlier message of the same conversation is outdated at once.

- **Try it:** Let a Lead draft a comment and an approval for one merge request. Approve the comment, select **Scan now**, then try to approve the other draft.
- **v0.3.0:** A draft became outdated only after a new commit, when its target was edited or deleted, or when something the Lead had tied it to changed.
- **Cause:** `conflict` counts every later event on the item as a change (`src/backend/stale.rs:68`).
- **Fix (tried):** Count only a new commit on the merge request that the draft writes to.

### 3. A new post in a Slack thread blocks replies and related actions

Once anyone has posted after the message you are answering, even "+1", the reply is refused. If you watch only mentions, the app never sees that post, so new drafts fail too. An approval or ticket move that cites a Slack message is refused in the same way. If you send the Slack reply first, the action it was about fails with "Supporting evidence could not be verified".

- **v0.3.0:** A reply was stopped only if you had already answered, or if the message was edited or deleted. Cited messages were checked only if the Lead asked for it.
- **Cause:** `conditions` adds `slack.thread_quiet_since` to every reply, and both thread checks to every cited Slack message (`src/backend/protocol/calls.rs:79`, `:94`, `:225`).
- **Fix (tried):** Leave these checks out in both cases, together with the fix for bug 2.

### 4. Always allow and Countdown do nothing for a Lead's drafts

Every reply, comment or status change that a Lead proposes waits for your approval, although the bridge's **Actions** page says that Always allow works without asking.

- **v0.3.0:** A Lead's proposals followed these settings.
- **Cause:** `Host::action` forces a review every time (`src/backend/claude/host.rs:196`, `src/backend/bridges.rs:509`).
- **Fix (tried):** Pass `!t.recheck.is_empty()` instead of `true`. Replacements for outdated drafts then still wait for review.

### 5. A failed send is easy to miss

When a service refuses an approved action, the number beside **Proposals** and the workstream's dot go away. The card moves to **Reviewed**, and the page can say "All caught up".

- **Try it:** Approve a comment on a failed pipeline (bug 8).
- **v0.3.0:** The card stayed in the Inbox and its count until you dealt with it, and the window said "Action didn't go through".
- **Cause:** `needs_attention` (`src/live.rs:121`) and `section` (`src/live/review.rs:65`) treat a failed card as done.
- **Fix:** Count `Status::Failed` as waiting (tried), and give failed cards their own group.

### 6. The reason for a refusal is never shown

A refused action says only "Bridge failed or refused this action", and a failed lookup "Bridge request failed". The bridge's own message, such as the statuses a ticket can move to, is stored but not shown. If the item changed just before you approved, the card says **Failed** instead of **Outdated**, and no new draft is requested.

- **v0.3.0:** You and the agent got the bridge's message.
- **Cause:** `outcome` drops it (`src/backend/protocol/calls.rs:499`, `:533`). `checked` drops the message of a 422 answer (`:401`).
- **Fix (tried in `outcome`):** Use the bridge's message as the note, and mark the card outdated when a condition no longer holds.

### 7. Answers to a GitLab review comment land outside its thread

After your approval, the answer is posted as a new comment on the merge request. The card says only "Comment on a merge request". If the Lead names the comment it answers, the app drops that without telling anyone.

- **v0.3.0:** The card said "Reply to Dana on …", and the answer went into the thread.
- **Cause:** `Host::action` passes on only the text (`src/backend/claude/host.rs:179`), and `parameters` turns it into a plain comment (`src/backend/protocol/calls.rs:65`).
- **Fix:** Pass `in_reply_to` on, and give the Lead the ID of each comment.

### 8. Agents can't work on a merge request from its pipeline

Lookups and actions for a pipeline event go to the pipeline, not to its merge request. The changes can't be read. A comment or approval appears as a normal card and always fails after you approve it. It works only through another linked event of the same merge request.

- **v0.3.0:** A pipeline event named its merge request, and an agent could read it and comment there.
- **Cause:** `parameters` always uses the event's own item (`src/backend/protocol/calls.rs:48`).
- **Fix:** For pipeline events, use the merge request from the event's `refs` (tried), and show it on the card.

## High: what agents can reach

Bugs 9 to 12 show up fully once bug 1 is fixed.

### 9. Agents can only open or act on linked items

An agent can't open a ticket that a merge request mentions, search a bridge that has no linked item, or write to another Slack channel. It can't open its own search hits either, until you link them by hand under **Events**.

- **v0.3.0:** An agent could look up anything your account can see and propose an action on it.
- **Cause:** `Host::new` makes tools only for the events it is given (`src/backend/claude/host.rs:56`), and `Host::action` refuses items that aren't linked (`:160`). `docs/bridge-v1.md` describes this rule, so decide first whether to keep it.
- **Fix:** Offer the tools of every connected bridge and let an agent name the item, as in v0.3.0.

### 10. In a busy workstream, a Lead can't look up older items

A Lead gets the ten newest linked events and only the lookups of their bridges. After ten Slack messages it can't read the merge request that the work is about, unless you attach that item to a message. Nothing tells it that there are older items.

- **v0.3.0:** A Lead always had the lookups of every connected bridge.
- **Cause:** `State::input` stops at ten events (`src/backend/agents.rs:87`).
- **Fix (tried):** Also add the newest linked event of each bridge that the ten leave out.

### 11. Each lookup works only once

After a lookup has succeeded, the same one is refused with "Tool disabled", for subagents too. An agent can't check again whether a pipeline has passed or a ticket has moved.

- **v0.3.0:** Lookups could be repeated at any time.
- **Cause:** `suggest_action` treats a finished lookup as a duplicate (`src/backend/bridges.rs:519`).
- **Fix (tried):** Compare only with lookups that are still waiting or running.

### 12. Long answers are cut without a note

An agent gets at most 16,000 characters and 30 entries of an answer. Of about 900 changed lines in a merge request, the Lead saw about 400. Of a discussion with 47 comments, it got the first 28.

- **v0.3.0:** The limits were 4 MB and 100 entries, and the agent was told when there was more.
- **Cause:** `outcome` (`src/backend/protocol/calls.rs:523`, `:530`).
- **Fix:** Raise both limits (tried) and say when something is left out.

## High: what events say

### 13. Events don't say who did something or what it belongs to

The app stores everything a bridge sends, but shows and passes on little more than title and text. Comments, approvals and channel messages don't say who they are from, and lookup answers don't either.

"Merged", "New commits" and "Pipeline failed" reach the Sorting Hat and the Lead without the merge request's title. A pipeline event doesn't refer to its merge request at all. "Regressed in api@1.4.2" comes without the name of the Sentry error. The Sorting Hat also knows only the name of each workstream, so it has nothing to match such events with.

- **v0.3.0:** The Events page showed the person. The Lead got the item's title and details. The Sorting Hat got each event's references, and each workstream's goal and linked items.
- **Cause:** `delivery` stores `actor`, `subject_title` and `refs` (`src/backend/protocol/ingest.rs:173`). They are left out in `runtime::context` (`src/runtime.rs:304`), `view` (`src/backend/claude/host.rs:32`), `outcome` (`src/backend/protocol/calls.rs:524`) and the Events row (`src/live/events.rs:146`).
- **Fix:** Add them there, and give the Sorting Hat each workstream's linked items.

### 14. The Lead gets review comments without file, line or earlier replies

For a remark on a line of code, the Lead gets the merge request's title and a text such as "nit: call it `budget`". File, line, earlier replies and whether the thread is resolved are missing. A lookup of the discussion doesn't bring back the file or line.

- **v0.3.0:** All of this came with the event, including up to 20 earlier comments.
- **Cause:** The event's `fields` and `context` are stored, but `runtime::context` leaves them out (`src/runtime.rs:325`).
- **Fix:** Add both to the Lead's events, and `fields` to lookup answers.

## High: notices

### 15. No desktop notifications

When a draft, a question or a permission request waits for you, the app shows it only in its own window.

- **v0.3.0:** These sent a desktop notification during working hours when the window was in the background.
- **Cause:** The notification code (`crates/desktop/src/notifications` in v0.3.0) is gone.

### 16. A Lead's question shows only in its own chat

When a Lead ends its turn with a question, its workstream gets no dot or number, and **Proposals** can say "All caught up". The work stops until you open that chat.

- **v0.3.0:** The question appeared in the Inbox, counted beside the workstream's name and moved the workstream to the top.
- **Cause:** `ask_user` only adds a chat message (`src/backend/claude/host.rs:370`). Dots look only at proposals (`src/live.rs:667`).
- **Fix:** Also show the dot for a workstream with an unanswered question.

### 17. Nothing in the main window shows that a bridge has stopped

An expired token or a lost connection shows only in **Settings**, under **Bridges**. The same goes for connections from earlier v0.4 builds, which are paused after the update. A stopped source looks the same as a quiet one.

- **v0.3.0:** The sidebar showed a line such as "GitLab is behind".
- **Cause:** Only the bridge pages use `connection_status` (`src/live/bridge.rs:658`).
- **Fix:** Show such a line in the sidebar for every bridge with a problem.

### 18. Claude's errors are hidden

A usage limit, a rejected key and an overload can all read "Claude Code turn failed (success)". The time when a limit resets is lost. During sorting you get "Claude Code did not return a valid sorting decision."

- **v0.3.0:** The agent's activity showed Claude's own message.
- **Cause:** Both places ignore the text of the failed result (`src/backend/claude/session.rs:522`, `:597`).
- **Fix (tried for a Lead's turn):** Show that text.

## High: display

### 19. Emoji and many scripts are blank

Emoji and Chinese, Japanese, Korean, Arabic, Hebrew, Hindi and Thai text show up as gaps, also on approval cards. You can approve a command without seeing all of it.

- **v0.3.0:** The app used your system's fonts for these characters and brought its own color emoji.
- **Cause:** eframe's `system_fonts` feature is off, because `Cargo.toml:94` turns off its default features.
- **Fix (tried):** Turn it on. Arabic and Hebrew words then still come out in the wrong order.

## High: bridges

### 20. After a crash or Ctrl+C, bridges stay offline

The bridge processes keep running when the app crashes, is killed or is ended with Ctrl+C. After a restart, every bridge says "Bridge exited. Check its configuration." until you end the old processes yourself.

- **Try it:** End `cargo run --locked` with Ctrl+C while a bridge is connected, then start it again.
- **v0.3.0:** Left-over bridges were ended at start.
- **Cause:** Bridges run in their own process group (`src/backend/protocol/runner.rs:139`) and lock their state folders. Nothing looks for old ones.
- **Fix:** Remember the started processes and end old ones at start, as `crates/daemon/src/supervisor/leftovers.rs` did in v0.3.0.

### 21. Starting without a network resets a bridge's permissions

If a bridge can't sign in at start, for example before the VPN is up, all its permissions go back to **Ask**. That includes **Never**. Waiting drafts for the bridge become **Outdated** too, and nothing tells you. Renaming a watched Slack channel or changing your display name does the same.

- **v0.3.0:** Never and the permissions for lookups stayed as they were.
- **Cause:** `hello` clears all permissions when the bridge's description differs from the last one (`src/backend/protocol/ingest.rs:92`, `:128`).
- **Fix:** Keep Never and the lookup permissions (tried). Reset the others only when the account changes or is missing.

### 22. Starting without a network skips what you missed

If a bridge can't sign in at start, everything that came in while the app was closed is listed under **Events** but never sorted. No workstream hears about it, and nothing tells you.

- **v0.3.0:** A background service kept the bridges connected while the window was closed.
- **Cause:** Such a bridge reports no places, so `hello` drops its watches. They later start again from that moment (`src/backend/protocol/ingest.rs:156`, `src/scans.rs:279`).
- **Fix:** Keep the watches while a bridge can't sign in.

### 23. One skipped Splunk alert hides others

After the Sorting Hat skips an alert, the app skips the same alert and others with a similar name for 24 hours without asking again. In a test, "Disk full on db1" hid a critical "Disk full on db2". Each hidden alert starts the 24 hours anew.

- **v0.3.0:** Every alert got its own decision.
- **Cause:** `cached_logs` treats alerts like log lines (`src/backend/splunk.rs:133`).
- **Fix (tried):** Reuse decisions only for `query.result` events.

## High: upgrading and starting

### 24. Nothing comes over from v0.3.0

After the upgrade the app opens with the welcome page. Workstreams, events, decisions and bridge settings are missing, and nothing says that the old database is still there as `armageddon-v0.3.db`. `docs/bridge-v1.md` says that it isn't imported.

- **Cause:** `Store::open` renames the file and starts empty (`src/backend/store.rs:176`).
- **Fix:** Import the old data, or at least say where it is.

### 25. The app doesn't open while v0.3.0's background service runs

It ends with "Stop the v0.3 daemon before opening this workspace.", printed only in the terminal. Started from an icon, nothing seems to happen.

- **v0.3.0:** The window opened whether or not the service was running.
- **Cause:** `src/backend/store.rs:173`, passed on by `main` (`src/main.rs:119`).
- **Fix:** Show start errors in a window, and offer to stop the old service.

### 26. With a symbolic link in the path to its data, the app opens only once

If `~/.local/share` or the home folder is a link, for example to another disk, the first start works and every later one ends with "unable to open database file". This is printed only in the terminal. After an upgrade from v0.3.0, even the first start fails.

- **v0.3.0:** Such links worked. Only a data folder or database that was itself a link was refused.
- **Cause:** `SQLITE_OPEN_NOFOLLOW` refuses a link anywhere in the path (`src/backend/store.rs:66`, `:90`).
- **Fix (tried):** Open the database without it in `is_v03` and `checkpoint`. `open_private` still refuses a database file that is itself a link.
