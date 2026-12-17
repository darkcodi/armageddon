# The local API's examples

These are the lines the daemon and the app build against, one example of everything in
`armageddon_proto::local_api` (plan §3.3). They tell the frames' story: Slack, Jira, GitLab
(degraded, rate-limited until 11:40, restart required), Splunk (stale, its 02:10–02:50 gap) and
Confluence (needs settings, and in `bridges.get` the add flow's "exited with status 2 after
0.4 s"), at 11:24 on 2026-12-15.

From M4 they tell the decision loop's too, with BRIEF §10's people, workstreams and Inbox cards:
the reply to Dana, the comment on pay/api!118, PAY-42 to In Review, the post in
#checkout-oncall with its Splunk chart, PAY-57's suggestion, the suggested rule and the
countdown on Priya's deploy message; `inbox-many`'s 54 decisions; and each proposal state.

From M6 they tell the agents' (`agents`, `agent-session`, `agent-question`, `agent-live`): the
investigator on Checkout latency waiting for you to allow a Splunk search, the coder on Billing
running `cargo test -p billing`, the idle assistant, and earlier today the reviewer and the
drafter that prepared the comment on pay/api!118 and the reply to Dana, the coder that failed
and the OPS-7 investigator you stopped. Their asks are in the Inbox beside the proposals.

| Folder | Each file |
| --- | --- |
| `methods/` | One per method, named after it: `{"request": <line>, "response": <line>}` |
| `errors/` | One per error code, named after it, and more of a code as `code.case.json` (a proposal's `conflict`, a group's, a session already live, an ask already answered, a packet's `invalid_params`, an `unavailable` for each `keyring` value): `{"request": <line>, "response": <line>}` |
| `topics/` | One per topic: the `subscribe` request and response, then `"pushes"` in order; `lagged.json` holds a lagged line |
| `objects/bridge-states.json` | Every `BridgeStatus`, each exit kind and each blocked reason, and `unreachable` by a refused token |
| `objects/log-lines.json` | Both bridge streams, and every daemon event and stop reason |
| `objects/payload-hashes.json` | The hash the app sends with an approval, for each card's action and JCS's escapes: kind, payload, preconditions, the canonical body and its SHA-256 |
| `objects/proposal-states.json` | Every `ProposalState`, each with whether it needs you (a suggestion withdrawn last) |
| `objects/previews.json` | The Inbox's cards as `proposals.get` answers them: each action with its packet, context, revisions and hash, and the three suggestions |
| `objects/inbox-many.json` | `inbox-many`'s Inbox: 54 decisions in eleven workstreams, two of them agents' asks |
| `objects/agent-states.json` | Every session state, each way the governor holds one and each way one fails |
| `objects/transcript.json` | Every transcript entry and every tool call, each with the glyph its row draws (`null` for an entry that isn't a call) |
| `objects/asks.json` | Every permission request's call and rule, every question, every ask state and every answer; `agent-question`'s question |
| `objects/source-lapses.json` | Activity's `source` items: a lapse still behind, one recovered, and one that ended when its source stopped being watched |

Every file is in canonical form: read as its type and written back, it gives the same JSON. The
tests in `crates/proto/tests/local_api.rs` check that, and that unknown fields added anywhere
are ignored. Times are written without trailing zeros in a fraction of a second.

Every proposal's `payload_hash` is the hash of its kind, payload and preconditions, every
row's `gist` is the payload cut as `gist()` cuts it, every payload is its kind's, every row
needs you exactly when its state does, every ask exactly while it waits, the needs-you count is
the rows and asks that need you, and every answer is within its bounds (`fit` changes nothing);
the tests check each.

The scenarios (`fixtures/scenarios/`) tell the same story: every scenario event a fixture shows
is the scenario's own, but for when it was observed and by which scan, every object in a
context is what the scenario's `object` answers, and every diff in one is what its
`change.diff` answers. `crates/mock/tests/fixtures_tie.rs` checks
each.

## The differences that stay

| The frame shows | The fixtures have | Why |
| --- | --- | --- |
| Drafter idle (workstream), "Coder finished the rounding fix" (workstream-full), "Reviewer finished pay/api!118" (activity) | Nothing | A workstream's page and Activity don't show sessions yet |
| The Billing coder working at 11:24 (agents), asking "Round once…" for 2 min (agent-question), and asking "keep the old column?" for 14 min (inbox-many) | `agents` has it working, the column question answered at 11:19 (`agents.transcript`); the rounding question is in `objects/asks.json`, asked at 11:24:30; inbox-many's moment has the column question waiting (`inbox-many.json`, `objects/asks.json`) | The frames are three moments; the topics keep `agents`' |
| "Ran cargo test -p billing · 1 failed" (agent-question) | The run's exit status, 101 | Counting failed tests would mean reading their output; the app shows the run as failed |
| "Compared v2.30.4 and v2.31.0 · 3 files" (agent-session) | `change.diff` of pay/api!121, 3 files | `change.diff` takes a change, not two tags (SPEC §13.4) |
| "Drafter prepared a reply to Dana · 09:15", before she asked at 09:21 (workstream-full) | 11:18, as inbox-full's "6 min ago" | The frames disagree |
| "Mon 14 Dec" below "Yesterday" (workstream-full) | Dana assigned PAY-42 at 15:30 on Mon 14 Dec, yesterday | The frames disagree |
| "Fix in pay/api!123" (inbox-move, sheet-previews) and "Fix in pay/api!123." (inbox-many, notifications) | With the period | The frames disagree |
| Move a ticket at Auto (settings-autonomy), while Move PAY-42 waits for you | Auto | At Auto it would have gone: the settings frame is a later moment |
| The naming rule hides findings (activity, sheet-card-states) while the Inbox suggests it | Both | The frames disagree |
| PAY-57 on the board and in the sidebar, while the Inbox suggests starting it | The list without it; `suggestions.accept` pushes it | The board is a later moment |
| Four Slack scopes (bridge-overview) | Five in Slack's hello: #infra-deploys too, where Priya posted | The app's M3 frames render from its own fixtures (`fixtures/app`), which keep four |
| Four Slack scopes (bridge-coverage) | Four in `topics/coverage.json` | It draws the coverage as that frame does |
| Slack's last scan "214 events / 58 / 31 / 9" (bridge-overview) | The story's own counts, a few per scope | The frame counts a day's traffic; the story holds what the cards need |
| The reviewer's card 38 min old, its packet "4 min ago", "Comment on src/client.rs:102" dismissed at 09:40 | Created 10:46, prepared 11:20, the nit made at 09:36 | Each as its own frame tells it |

Slack ids carry their message's time. Those new in M4 (Priya's, Marco's in #billing-dev) follow
2026-12-15. Older ones, such as Dana's `1734259200.000100`, are the scenarios' and the M1–M3
tests', and keep their ids with the frames' times.

## Whose words

No sentence here is the daemon's or the app's. The free text is someone else's, and the app
shows it as theirs, never in its own voice:

| Whose | Where |
| --- | --- |
| The sources', through their bridges | Events and objects, a diff, a link's label, a workstream's title taken from a ticket, a suggestion's `title`, what a failed precondition `found`, an outcome's error, a bridge's labels, problems, messages and log lines, a change's diff and its label in a transcript |
| The person's | Notes and revisions `by: you`, commitments, a reject's `reason`, feedback, an edited payload or draft, a workstream's title they gave, a rule's name once accepted, a message to a session, the words of "Deny and explain" and of a question's answer |
| Agent text, from an agent, a playbook or `dev.propose` | The `packet` (`why_now`, `summary`, sources' labels and notes, claims, `risk`, `alternatives`), the payload and gist it proposes, notes and revisions `by: agent`, a suggestion's `goal`, a suggested rule's `name`, a chart's title, unit and marks; a session's words, its `summary`, why it failed in its own `text`, its tool calls' input, the diffs it made, the call it asks to make with its `why` and `reason`, a question and its choices |

Tokens and secret values here are made up and marked so: `armb_TESTONLY…`,
`test-secret-value`.
