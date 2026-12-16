# The app's fixtures

Each file is a moment of the frames' story as the app reads it with no daemon:
`armageddon --fixture FILE`, at the file's `now`. With `TZ=UTC` the times are the frames'.

| File | Draws |
| --- | --- |
| `inbox.json` | The main window and Settings (`--settings [PAGE]`): bridges, and the local API's `inbox` and `workstreams` snapshots (`fixtures/local_api/topics/`) |
| `inbox-quiet.json` | An Inbox with nothing in it and every source fresh (inbox-quiet) |
| `inbox-behind.json` | An Inbox with nothing in it and two sources behind (inbox-empty-degraded) |
| `inbox-loading.json` | No `inbox` snapshot yet (inbox-loading) |
| `bridge-states.json` | A bridge in each state, for Bridges and each bridge's page |
| `slack-archived.json` | Slack with an archived channel in its coverage |
| `bridges-empty.json` | No bridges yet |
| `cards.json` | The Inbox's cards: `--card N` draws the Nth proposal as the card, with `--details`, `--edit`, `--raw` (⋯ › Show raw) or `--unfold`; `cargo run -p armageddon --example previews` draws the previews sheet |
| `card-states.json` | A card in each state: `cargo run -p armageddon --example card-states` |

`cards.json` holds the local API's proposals (`fixtures/local_api/objects/previews.json`, a test
checks they are the same) and the cards the previews sheet adds: a comment on PAY-42, PAY-57's
assignment, a reply on pay/api!118, the approval of pay/api!123, PagerDuty's acknowledgement
(a kind the app doesn't know), a 14-line message, and the MR comment's last sentence. Its
bridges are `inbox.json`'s, with PagerDuty added and #infra-deploys in Slack's scopes.

| Frame | `--card` |
| --- | --- |
| inbox, inbox-full (`--details`), inbox-edit (`--edit`) | 1 |
| inbox-post | 2 |
| inbox-countdown | 3 |
| inbox-mr, inbox-mr-full (`--details`) | 7 |
| inbox-suggestion | 12 |

## Where the app can't draw the frame

| The frame shows | The app draws | Why |
| --- | --- | --- |
| Code coloured by its syntax: keywords, strings, numbers (inbox-mr, inbox-mr-full, sheet-previews) | Mono and uncoloured, the commented line highlighted | A preview draws code as text: nothing reads its grammar |
| The checkout chart drawn by hand: v2.31.0 at 64 % of its width, the line to its right edge, times 09:30 and 10:15 (inbox-post) | The fixture's series to scale: 09:24 to 11:24, v2.31.0 at 10:58 (78 %), the last point at 11:20, times 09:45, 10:30 and 11:15 | The chart is the bridge's data, measured |
| A long message's fade darkening its fourth line (sheet-previews) | The same 48 px fade, its fourth line nearer full contrast | The browser blends a gradient in sRGB, GPUI doesn't |
| Buttons 1 px narrower (every card) | The app's buttons, as M3's Settings draws them | GPUI measures the label's text a little wider |
| ↗ after src/client.rs:113–121 and tests/retry.rs in Sources (inbox-mr-full) | No ↗ | The local API's sources have no `url`: nothing to open |
| Zed's avatar blue-grey on Jira's comment, move and assignment (sheet-previews), as "@zzz" | Brown | An avatar's colour comes from the account's name. Jira's account is `zed`, from the local API's fixtures, where Slack's is `zzz` |
| "Fix in pay/api!123" (sheet-previews) | With its period | The fixtures keep it (`fixtures/local_api/README.md`) |
| Re-check on a stale card's line (sheet-card-states) | No button: ⋯ with Defer, Reject and Dismiss | A stale card offers only those; `proposals.recheck` is M6's, and the daemon doesn't serve it yet |
| Try again and Prepare again on a failed and an expired card's line (sheet-card-states) | No button: X dismisses either | The local API has no method for either yet |
| "Stop showing naming-only findings?" in the Inbox's list (inbox and the frames with its list) | "Hide findings like these?", the card's title | A title is never a model's words; the rule's name is |

## Where the Inbox's fixtures differ from the frames

`inbox.json`, `cards.json` and `card-states.json` carry the local API's `inbox` and `workstreams`
snapshots as they are, and a test holds them so; each of `cards.json`'s rows is the brief of the
proposal with its id.

| The frames have | The fixtures have | Why |
| --- | --- | --- |
| *Allow a Splunk search* in the Inbox's list | No such row, though the fixtures hold the ask and the count of 8 has it | An agent's ask is M6's to draw |
| PAY-42, Review, Checkout at the sidebar's top | Checkout, PAY-42, Review | Checkout needs you twice with the Splunk ask, as PAY-42 does, and the tie goes to the one changed longest ago: Checkout at 11:15, PAY-42 at 11:18 |
| *PAY-57 Refund webhook retries* in the sidebar's workstreams | No such workstream | It isn't one yet: the Inbox suggests starting it (*Start a workstream for PAY-57?*) |
| Checkout's group above PAY-42's in the list (inbox and the frames with its list) | PAY-42's first | Groups go by their newest row: Checkout's was the agent's question at 11:21; with no asks drawn, PAY-42's 11:18 is newer than Checkout's 11:15 |
| "Jira · release is Thursday" | "Jira · Release is Thursday" | It is the agent's `why_now`, drawn as it came |
| The filter icon in the list's bar | No icon | Its menu is `inbox-filter`'s, an item of its own |
| inbox-quiet's sidebar: Checkout, Billing, PAY-42, Review, OPS-7, PAY-57 | Checkout, Billing, OPS-7, Review, PAY-42 | `inbox-quiet.json` is `inbox.json`'s workstreams with nothing needing you, in the sidebar's order: working, then waiting, longest waiting first |

## Where `cards.json` differs from the local API's

| `previews.json` has | `cards.json` has | Why |
| --- | --- | --- |
| React 👀 to Priya pending | Counting down, sends in 0:18 | The inbox frames' moment |
| PAY-57 assigned to you, in the assign card's context | PAY-57 fetched at 11:00 with no assignee | The frame's moment, before Dana assigned it at 11:04: Unassigned → Zed Ward |
