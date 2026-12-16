# The local API's examples

These are the lines the daemon and the app build against, one example of everything in
`armageddon_proto::local_api` (plan §3.3). They tell the frames' story: Slack, Jira, GitLab
(degraded, rate-limited until 11:40, restart required), Splunk (stale, its 02:10–02:50 gap) and
Confluence (needs settings, and in `bridges.get` the add flow's "exited with status 2 after
0.4 s"), at 11:24 on 2026-12-15.

| Folder | Each file |
| --- | --- |
| `methods/` | One per method, named after it: `{"request": <line>, "response": <line>}` |
| `errors/` | One per error code: `{"request": <line>, "response": <line>}` |
| `topics/` | One per topic: the `subscribe` request and response, then `"pushes"` in order; `lagged.json` holds a lagged line |
| `objects/bridge-states.json` | Every `BridgeStatus`, each exit kind and each blocked reason |
| `objects/log-lines.json` | Both bridge streams, and every daemon event and stop reason |

Every file is in canonical form: read as its type and written back, it gives the same JSON. The
tests in `crates/proto/tests/local_api.rs` check that, and that unknown fields added anywhere
are ignored. Times are written without trailing zeros in a fraction of a second.

Tokens and secret values here are made up and marked so: `armb_TESTONLY…`,
`test-secret-value`.
