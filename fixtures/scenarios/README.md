# Scenarios

What the mock bridge plays (`crates/mock`, `armctl bridge mock --scenario NAME|PATH`). Each
file is one bridge's story at the goldens' moment, 11:24 on 2026-12-15, and agrees with that
bridge in `fixtures/local_api/`: the same name, version, account, scopes, kinds and labels,
the same settings, the same events where the goldens show them, and the same objects and diffs
in their contexts. Tests check each (`crates/mock/tests/scenarios.rs`, `fixtures_tie.rs`). What
stays different is listed in `fixtures/local_api/README.md`.

`slack`, `jira`, `gitlab` and `splunk` start with their settings set, as the fixtures show
them. `confluence` starts in `needs_settings`, as bridge-add-3 does.

The built-in ones are compiled into the mock: `slack`, `jira`, `gitlab`, `splunk` and
`confluence`. A file of your own runs with `--scenario path/to/it.toml`. It reads
`ARMAGEDDON_URL`, `ARMAGEDDON_BRIDGE_ID`, `ARMAGEDDON_TOKEN`, `ARMAGEDDON_PROTOCOL` and
`ARMAGEDDON_STATE_DIR` as any bridge does; `--port PORT` serves on that port, as a URL-mode
bridge.

A state folder keeps the story it began with: another scenario there is refused, as a file
whose text has changed is, each told by its name or its file. Use a fresh folder for each.

## Time

Every time is the story's: `10:00` is on the story's day, `-1d 17:20` the day before, or a
whole RFC 3339 time. At the first start in a state folder the story's `now` becomes the
clock's, and every time moves by as much; ids never move. `--now 11:24` (on a fresh state
folder only) plays the story at its own times, so a live run with it looks stale by design.

## The file

```toml
now = "2026-12-15T11:24:00Z"   # the story's now
history = "24h"                # how far back the first start's history goes (default 24h)

[bridge]                       # hello: who it is and what it can do
name = "slack-bridge"
version = "1.4.2"
system = "slack"
account = { id = "U0ZZZ", name = "zzz", display_name = "Zed Ward" }
event_kinds = ["message.mention", "message.thread_reply"]
requests = [{ kind = "thread", label = "Read a thread" }]

[settings]
schema = { type = "object", properties = { … } }   # values are checked against it
needs = ["base_url", "api_token"]                    # needs_settings until each has a value
needs_message = "Needs a base URL and a token"
restart_required = ["base_url"]                      # a change to these restarts the bridge
out_of_range = { budget = "At most 300 per minute" } # the words for a minimum or maximum missed
revision = 9                                         # it starts at r9, with these, on a fresh
values = { base_url = "https://gitlab.acme.dev" }    # folder; checked as a PUT's would be (a
secrets = { token = "mock-token-not-real" }          # refused start exits 78). Test values only

[health]                       # degraded with this message, until this time
message = "Rate-limited"
until = "11:40"

[[action]]                     # each action kind it performs
kind = "message.reply"
label = "Reply in a thread"
preconditions = ["exists", "not_replied_since"]
outcome = "succeeded"          # the default; see Outcomes

[[scope]]
id = "channel:C0123"
label = "#team-payments"
kind = "channel"
every = "1m"                   # its interval; none: scanned only when asked
history = [                    # spans, in order, from now − history
    { until = "02:10" },                                    # complete
    { gap_until = "02:50" },                                # nothing reported
    { until = "07:55", status = "failed", error = "upstream_error: GitLab answered 502" },
    { until = "11:23" },
]
live = { from = "10:35", until = "11:40", status = "partial", error = "rate_limited: Rate-limited" }

[people]                       # who `by` names; `me` is the account
dana = { id = "U0DANA", name = "dana", display_name = "Dana Kim" }

[locations]                    # what `location` names
team-payments = { ref = "slack:channel:C0123", label = "#team-payments", url = "https://…" }

[[event]]                      # what happened, in which scopes
id = "slack:msg:C0123:1734259200.000100"
kind = "message.mention"
in = ["channel:C0123", "mentions"]
at = "09:21"
by = "dana"
subject = "slack:msg:C0123:1734259000.000050"   # the conversation's root; itself if none
subject_title = "#team-payments: release planning"
text = "@zzz can you look at PAY-42 before the release?"
text_format = "plain"
mentions_me = true
location = "team-payments"
url = "https://…"
refs = ["jira:issue:PAY-42"]
fields = { }

[[object]]                     # what `object` and `change.diff` answer
ref = "confluence:page:4411"
scope = "comments"             # where comments made on it show
title = "Refunds: rounding rules"
url = "https://…"
text = "…"
text_format = "plain"
fields = { space = "PAY" }
diff = { head_sha = "…", base_sha = "…", files = [] }
```

Unknown fields are refused, and so is a reference to a person, location, scope or kind that
isn't there, an event of a kind `event_kinds` doesn't list, a diff of a head the object's
`head_sha` isn't, and a setting the schema has no property for, each at its path. An action declares only preconditions the mock checks
(`exists`, `not_replied_since`, `ticket_status`, `change_head_sha`), and for a standard kind
only those SPEC §15.2 lists for it.

## Scans

The first start pushes each scope's history as scan reports, in windows of at most an hour,
with the events in each (none in a failed span). Then the SDK scans on its interval, from where
the history ended. A scan reports the world's events in its window, the same every time, and
ends as `live` says while it holds.

## Actions

An action's preconditions are checked against the world first; one whose value or target the
mock can't read is `precondition_failed`, never passed. Then it ends as, in order:

1. one queued for its next call: `armctl bridge mock-next --state-dir DIR KIND SPEC`;
2. one set for every call: `--outcome KIND=SPEC`, for a kind the scenario declares;
3. the scenario's `outcome`, or `succeeded`.

SPEC is `succeeded`, `failed:<code>[:<words>]`, `retryable:<code>[:<words>]`,
`unknown[:<words>]`, `hold:<seconds>[:<then>]` or `settle:<seconds>:<then>`. `failed` says
trying again won't help (`retryable: false`); `retryable` fails too, saying it might. A settle
ends `unknown` at once, then, `seconds` later on the SDK's clock, settles it once as `then`,
`succeeded`, `failed:…` or `retryable:…` (SPEC §12.5). The wait lives in the running mock: a settle still
waiting when it stops is lost, and the action stays `unknown`. A succeeded or unknown action,
and one that settles as succeeded, changes the world, and what it adds is the account's own
(`actor.is_me`), its id the receipt's `ref`: a reply is a message in the thread, a sent message
one in its channel, a comment one on the ticket or change, an approval one more approval, a
transition the ticket's new status, an assignment its new assignee (`me` is the account). A
change that would be an event of a kind `event_kinds` doesn't list changes the world without
one. `test.echo` is the SDK's own and can't
be steered. `mock-next` needs a folder a mock has run in, and says what it queued.

The state folder's `mock/executions.json` counts how many times each key was executed.

## Faults

`--fault NAME` (repeatable) breaks one rule of SPEC §20.1 on purpose, so that
`armctl bridge check` fails the check that rule belongs to, and only that one. The mock logs
each at its start.

| Fault | Breaks | Fails check |
| --- | --- | --- |
| `leak-secret` | `GET /v1/settings` shows the secrets among the values | 4 |
| `double-execute` | `test.echo` runs again for a key it has seen | 6 |
| `ignore-precondition` | an undeclared precondition is taken, not refused | 9 |
| `report-before-events` | a scan's report goes before its events | 12 |
| `unstable-ids` | each scan gives its events new ids | 13 |
| `no-retry` | a push answered `503` or `429` is dropped, not tried again | 14 |

```sh
armctl bridge check --command "armctl bridge mock --scenario slack --fault unstable-ids"
```

Each built-in scenario has an event in the minutes before its `now`, which both of the
checker's scans find, so checks 12 and 13 test something on each and the clean mock passes all
fourteen.
