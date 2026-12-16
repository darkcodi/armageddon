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

| Folder | Each file |
| --- | --- |
| `methods/` | One per method, named after it: `{"request": <line>, "response": <line>}` |
| `errors/` | One per error code, named after it, and more of a code as `code.case.json` (a proposal's `conflict`, a group's, a packet's `invalid_params`): `{"request": <line>, "response": <line>}` |
| `topics/` | One per topic: the `subscribe` request and response, then `"pushes"` in order; `lagged.json` holds a lagged line |
| `objects/bridge-states.json` | Every `BridgeStatus`, each exit kind and each blocked reason |
| `objects/log-lines.json` | Both bridge streams, and every daemon event and stop reason |
| `objects/payload-hashes.json` | The hash the app sends with an approval, for each card's action and JCS's escapes: kind, payload, preconditions, the canonical body and its SHA-256 |
| `objects/proposal-states.json` | Every `ProposalState`, each with whether it needs you |
| `objects/previews.json` | The Inbox's cards as `proposals.get` answers them: each action with its packet, context, revisions and hash, and the three suggestions |
| `objects/inbox-many.json` | `inbox-many`'s Inbox: 54 decisions in eleven workstreams |

Every file is in canonical form: read as its type and written back, it gives the same JSON. The
tests in `crates/proto/tests/local_api.rs` check that, and that unknown fields added anywhere
are ignored. Times are written without trailing zeros in a fraction of a second.

Every proposal's `payload_hash` is the hash of its kind, payload and preconditions, every
row's `gist` is the payload cut as `gist()` cuts it, every payload is its kind's, every row
needs you exactly when its state does, and every answer is within its bounds (`fit` changes
nothing); the tests check each.

## Whose words

No sentence here is the daemon's or the app's. The free text is someone else's, and the app
shows it as theirs, never in its own voice:

| Whose | Where |
| --- | --- |
| The sources', through their bridges | Events and objects, a diff, a link's label, a workstream's title taken from a ticket, a suggestion's `title`, what a failed precondition `found`, an outcome's error, a bridge's labels, problems, messages and log lines |
| The person's | Notes and revisions `by: you`, commitments, a reject's `reason`, feedback, an edited payload or draft, a workstream's title they gave, a rule's name once accepted |
| Agent text, from an agent, a playbook or `dev.propose` | The `packet` (`why_now`, `summary`, sources' labels and notes, claims, `risk`, `alternatives`), the payload and gist it proposes, notes and revisions `by: agent`, a suggestion's `goal`, a suggested rule's `name`, a chart's title, unit and marks |

Tokens and secret values here are made up and marked so: `armb_TESTONLY…`,
`test-secret-value`.
