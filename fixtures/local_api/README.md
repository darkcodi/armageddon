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

From M5 they tell attention's: the palette's "pay-42", Settings → Attention, focus from 13:56
to 15:56 with the post in #checkout-oncall breaking through on Splunk's high alert and six held,
each notice shown as its kind's setting says, GitLab's recovery at 11:40, the 08:45 and 17:30
briefings of Tuesday 15 December, and first run done.

| Folder | Each file |
| --- | --- |
| `methods/` | One per method, named after it: `{"request": <line>, "response": <line>}` |
| `errors/` | One per error code, named after it, and more of a code as `code.case.json` (a proposal's `conflict`, a group's, a session already live, an ask already answered, Attention's at a stale revision, a workstream moved from a board that changed, a pin pressed at a version gone, a rule turned on at a version gone, a packet's `invalid_params`, a `git.push` level other than ask or never, a rule hiding correctness findings, an `unavailable` for each `keyring` value): `{"request": <line>, "response": <line>}` |
| `topics/` | One per topic: the `subscribe` request and response, then `"pushes"` in order; `lagged.json` holds a lagged line |
| `objects/bridge-states.json` | Every `BridgeStatus`, each exit kind and each blocked reason, and `unreachable` by a refused token |
| `objects/log-lines.json` | Both bridge streams, and every daemon event and stop reason |
| `objects/payload-hashes.json` | The hash the app sends with an approval, for each card's action, the push card's and JCS's escapes: kind, payload, preconditions, the canonical body and its SHA-256 |
| `objects/proposal-states.json` | Every `ProposalState`, each with whether it needs you (a suggestion withdrawn last) |
| `objects/previews.json` | The Inbox's cards as `proposals.get` answers them: each action with its packet, context, revisions and hash, and the three suggestions |
| `objects/push-preview.json` | The daemon's own `git.push` as `proposals.get` answers it: the Billing coder's fix to pay/api!120, one more commit on its own branch `billing-minor-units`, with the whole commit it publishes in `context.push` |
| `objects/inbox-many.json` | `inbox-many`'s Inbox: 54 decisions in eleven workstreams, two of them agents' asks |
| `objects/agent-states.json` | Every session state, each way the governor holds one and each way one fails |
| `objects/transcript.json` | Every transcript entry and every tool call, each with the glyph its row draws (`null` for an entry that isn't a call) |
| `objects/asks.json` | Every permission request's call and rule, every question, every ask state and every answer; `agent-question`'s question |
| `objects/briefings.json` | The morning's briefing and the end of day's |
| `objects/pins.json` | `pins`' six pins at 11:24, in its order: On-call by the Investigator, Minor units: tests by the Coder, the Coder's two questions, My MRs by GitLab, Today by you and the Coder's plan; the same in `pins.list` and the `pins` topic |
| `objects/pin-blocks.json` | `pins-blocks`' library, one block of each kind in its order (two sections, and the choice before and after) |
| `objects/pin-set.json` | The Coder's `pin_set` for its plan: the plan pin's own blocks |
| `objects/rules.json` | `settings-rules`' four rules and four memories, in its order; the same in `rules.list`. Each write's fixture starts from them: the three-sentences rule edited, OPS turned on, #random removed and undone, the Dana memory edited, British spelling removed and undone |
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
| The Coder's "Round half-even or half-up?" on the Billing pin since 11:12 (pins), and as its question at 11:24:30 (agent-question) | Both: the pin's choice in `objects/pins.json`, the ask in `objects/asks.json` | A pin's choice never blocks its agent; `ask_user` is the road that does |
| The learned rule in `settings-rules` hides formatting; BRIEF §10's card, still pending, suggests hiding naming | Both: the formatting rule in `objects/rules.json`, the naming card in `objects/previews.json` with the rule it would add | Two rules, one accepted earlier and one still a card |
| A naming nit hidden at 10:12 by "Naming-only review findings" (`rule_…0001`, in `activity.list`, the `activity` topic and `proposal-states`), while the card suggesting that rule is still pending at 10:24 | As they were | Older fixtures, before rules had a page; the frame's rules have ids of their own |
| On-call's last line, a bell, "Alert firing since 11:02 · /payments/authorize leads" (pins) | A list of one item, the `alert` glyph and its note | The block library has no such line; where the note sits is the app's |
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
| "Splunk severity 1 and 2" (settings-attention) | `["critical", "high"]` | SPEC §15.1's levels; the app words them "Critical and high" |
| "pay/api!123 Fix refund rounding (PAY-42) · pipeline passed · 08:47", above PAY-42's move on Monday (palette) | !123's opening on Monday at 17:40, whose text names PAY-42, below the move at 18:02 | #5531's event doesn't name PAY-42, and events come newest first |
| "1 h 32 min" left until 15:56 (focus), beside cards as old as at 11:24 | Focus from 13:56 to 15:56; the Inbox's rows as at 11:24 | The pill's moment is 14:24, the cards' 11:24 |
| "Reply to Dana about PAY-42 · she asked at 18:20" in the 08:45 briefing | The story's reply: Dana asked at 09:21, the reply made at 11:18 | The frames disagree |
| "Pipeline failed on pay/api!120 · 02:14", then "Pipeline passed on pay/api!123 · 08:58" (briefing) | #5531 passed at 08:58, then #5520 failed at 11:18, oldest first | The scenario's times; a briefing is built when it is asked for |
| Six done at 08:51, 08:56, 11:31 and 14:02 and "2 more" (briefing-eod) | Five, sent from 11:24:19 to 14:02:02 | The story's first approvals are at 11:24 |
| First run done, in every frame but first-run's | `status` without `first_run_done_at`; `first_run.done` | `status` is the shape the daemon answers, which keeps first run once it serves `first_run.done` |

Slack ids carry their message's time. Those new in M4 (Priya's, Marco's in #billing-dev) follow
2026-12-15. Older ones, such as Dana's `1734259200.000100`, are the scenarios' and the M1–M3
tests', and keep their ids with the frames' times.

## Whose words

No sentence here is the daemon's or the app's. The free text is someone else's, and the app
shows it as theirs, never in its own voice:

| Whose | Where |
| --- | --- |
| The sources', through their bridges | Events and objects, a search hit's `matched`, the names of a person chosen in Attention, a diff, a link's label, a workstream's title taken from a ticket, a suggestion's `title`, what a failed precondition `found`, an outcome's error, a bridge's labels, problems, messages and log lines, a change's diff and its label in a transcript |
| The person's | Notes and revisions `by: you`, commitments, a reject's `reason`, feedback, an edited payload or draft, a workstream's title they gave, a rule's name once accepted, a message to a session, the words of "Deny and explain" and of a question's answer |
| Agent text, from an agent, a playbook or `dev.propose` | The `packet` (`why_now`, `summary`, sources' labels and notes, claims, `risk`, `alternatives`), the payload and gist it proposes, notes and revisions `by: agent`, a suggestion's `goal`, a suggested rule's `name`, a chart's title, unit and marks; a session's words, its `summary`, why it failed in its own `text`, its tool calls' input, the diffs it made, the call it asks to make with its `why` and `reason`, a question and its choices |

Tokens and secret values here are made up and marked so: `armb_TESTONLY…`,
`test-secret-value`.
