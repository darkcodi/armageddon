# Cards

BRIEF §10's cards, ready for `dev.propose` (plan §4 M4): each file is one call's `params`, its
bridge, kind, payload, packet and context, with a `key` of its own, so sending one again gives
the same proposal. A daemon started with `--dev` takes them as they are; a test approves,
edits, defers or rejects what they make.

| Card | Kind | What it does |
| --- | --- | --- |
| `reply-dana` | `message.reply` | Answers Dana's mention in #team-payments |
| `post-oncall` | `message.send` | Tells #checkout-oncall what the p95 alert points to |
| `react-priya` | `message.react` | 👀 on Priya's deploy message in #infra-deploys |
| `comment-pay42` | `ticket.comment` | Says on PAY-42 where the fix is, in Markdown |
| `move-pay42` | `ticket.transition` | Moves PAY-42 to In Review |
| `assign-pay57` | `ticket.assign` | Takes PAY-57 |
| `comment-118` | `change.comment` | A comment on line 118 of pay/api!118's `src/client.rs` |
| `reply-118` | `change.comment` | Answers Sam's note on pay/api!118 |
| `approve-123` | `change.approve` | Approves pay/api!123 at its head |

They are sheet-previews' kinds, every one a scenario has the source for. Its tenth, PagerDuty's
`acknowledge_incident`, has no card: no scenario plays PagerDuty. The first five are the
Inbox's cards as `fixtures/local_api/objects/previews.json` has them, with the same payloads
and packets.

Each names its events by the scenarios' ids, and its context holds the objects as the
scenarios' `object` answers them. `crates/mock/tests/cards.rs` checks each card: it is
`dev.propose`'s params and passes its checks, its payload passes its kind's schema
(`protocol/v1/schemas/action-payload/`), its bridge declares its kind, and every ref it names
is held by the scenario of its source. `crates/mock/tests/fixtures_tie.rs` checks the context
objects.

A card for a new workstream names it by title and links, so cards of one workstream (PAY-42's
four) say so alike. sheet-previews draws PAY-57 unassigned, while in the story Dana assigned it
to you at 11:04: `assign-pay57` assigns it to you again.
