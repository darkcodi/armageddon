# Armageddon Bridge Protocol, version 1

Status: **draft 1.0**, 2026-12-15. Nothing implements it yet.

This document defines how the Armageddon daemon (`armageddond`) and a **bridge** talk to each
other. A bridge connects the daemon to one outside system: Slack, Jira, Splunk, GitLab, or
anything else. The protocol is the only thing the two sides share. How a bridge finds things,
whether it uses a language model, and how it performs writes are its own business, and nothing
here depends on them.

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in RFC 2119.

JSON Schemas (draft 2020-12) for every message are in [`schemas/`](schemas/README.md), generated
from the protocol crate's Rust types. Its README maps each file to its section here, and says
what the schemas can't express. A disagreement between a schema and this document is a bug in
one of them.

---

## Contents

1. [Overview](#1-overview)
2. [Endpoint summary](#2-endpoint-summary)
3. [Transport](#3-transport)
4. [Authentication](#4-authentication)
5. [Versioning and compatibility](#5-versioning-and-compatibility)
6. [Identifiers](#6-identifiers)
7. [Bridge lifecycle](#7-bridge-lifecycle)
8. [Bridge → daemon API](#8-bridge--daemon-api)
9. [Daemon → bridge API](#9-daemon--bridge-api)
10. [Events](#10-events)
11. [Scans and coverage](#11-scans-and-coverage)
12. [Actions](#12-actions)
13. [Requests](#13-requests)
14. [Settings schema](#14-settings-schema)
15. [Vocabulary](#15-vocabulary)
16. [Errors](#16-errors)
17. [Delivery, retries and timeouts](#17-delivery-retries-and-timeouts)
18. [Limits](#18-limits)
19. [Security considerations](#19-security-considerations)
20. [Conformance](#20-conformance)
21. [Walkthroughs](#21-walkthroughs)

---

## 1. Overview

### 1.1 Roles

- **Daemon**: `armageddond`, the user's local Armageddon service. It stores what bridges report,
  decides what matters, shows proposals to the user, and sends **approved** actions to bridges.
- **Bridge**: a separate program for one outside system. It reports what happens there
  (**events**), says what it looked at (**scan reports**), performs approved **actions**, and
  answers occasional **requests**.

Both run on the same machine as the user.

### 1.2 Design rules

1. **Push-first.** A bridge pushes what it finds. The daemon calls a bridge rarely and never
   waits on one: calling a bridge may cost a model run and take minutes.
2. **Events are fat.** An event carries what is needed to understand and show it (text, author,
   place, link, preceding messages, item fields), so the daemon rarely has to ask for more.
3. **Calls are asynchronous.** The daemon's calls that do work (actions, requests) are accepted
   at once with `202`. Their results come back later as pushes.
4. **Bridges extract; the daemon understands.** A bridge reports what happened, without judging
   what matters to the user. Relevance, correlation and proposals are the daemon's.
5. **Honest coverage.** A bridge says what it looked at and whether that worked. Silence is
   never evidence that nothing happened.
6. **Exactly what was approved.** An action is performed with the payload the user approved,
   unchanged, at most once.

### 1.3 Flows at a glance

```
bridge                                   daemon
  │  POST /v1/hello  (capabilities)  ───▶  │
  │  ◀───  GET /v1/settings / PUT          │   (when the user edits settings)
  │  POST /v1/events (batch)          ───▶  │
  │  POST /v1/scans  (what was covered) ──▶  │
  │  ◀───  POST /v1/actions  (202)         │   (after the user approved)
  │  POST /v1/outcomes (receipt)      ───▶  │
  │  ◀───  POST /v1/requests (202)         │   (rare: "fetch thread", "scan now")
  │  POST /v1/events (request_id=…)   ───▶  │
  │  POST /v1/outcomes                ───▶  │
  │  ◀───  GET /v1/health                  │   (every 60 s, cheap)
```

---

## 2. Endpoint summary

Served by the **daemon**, at `ARMAGEDDON_URL`:

| Method and path | Purpose | Success |
| --- | --- | --- |
| `POST /v1/hello` | Announce identity, capabilities and settings schema | `200` |
| `POST /v1/events` | Push a batch of events | `200` |
| `POST /v1/scans` | Push a batch of scan reports | `200` |
| `POST /v1/outcomes` | Push results of actions and requests | `200` |
| `POST /v1/status` | Push a one-line state change | `204` |
| `GET /v1/coverage` | Read what the daemon has recorded as covered, per scope | `200` |

Served by the **bridge**, at the `base_url` it announced:

| Method and path | Purpose | Success |
| --- | --- | --- |
| `GET /v1/health` | Liveness and state; must be cheap | `200` |
| `GET /v1/settings` | Current settings, secrets withheld | `200` |
| `PUT /v1/settings` | Replace settings | `200` |
| `POST /v1/actions` | Perform one approved action | `202` (or `200` if already known) |
| `GET /v1/actions/{idempotency_key}` | State of an action | `200` |
| `POST /v1/requests` | Start a request | `202` |
| `DELETE /v1/requests/{request_id}` | Cancel a request | `204` |
| `POST /v1/check` | Check preconditions, without acting | `200` |

---

## 3. Transport

- **HTTP/1.1**; HTTP/2 MAY be used where both sides support it.
- **Loopback only.** The daemon listens on `127.0.0.1` (default port `47821`, configurable).
  A bridge's `base_url` MUST be a loopback address (`127.0.0.1`, `[::1]` or `localhost`). Plain
  `http` is used; there is no TLS in v1. A bridge SHOULD bind to port `0` and announce the port
  it got.
- **Bodies** are JSON (RFC 8259), UTF-8, with `Content-Type: application/json`. `NaN` and
  infinities are not allowed. Integers MUST fit in ±2⁵³.
- **Compression.** The daemon MUST accept `Content-Encoding: gzip` on pushes. A bridge MAY send
  it. The daemon does not compress what it sends.
- **Timestamps** are RFC 3339 in UTC with `Z`, e.g. `2026-12-15T10:00:00Z` or
  `2026-12-15T10:00:00.123Z`.
- **Unknown fields MUST be ignored** by both sides, everywhere, unless a section says
  otherwise. This is how v1 grows without breaking anyone.
- Field names are `snake_case`. An optional field may be omitted or `null`; the two mean the
  same.

---

## 4. Authentication

- Each bridge has **one secret**, generated by the daemon when the bridge is registered: 32
  random bytes, base64url without padding, prefixed `armb_`. Example:
  `armb_q8Hk2v…` (48 characters in all).
- The daemon keeps it in the OS keyring. Command-mode bridges receive it in `ARMAGEDDON_TOKEN`
  (§7.2). For URL-mode bridges, the user copies it from the app.
- **Every request in either direction** carries `Authorization: Bearer <secret>`.
  - The daemon identifies the pushing bridge by its token. A missing or unknown token gets
    `401 unauthorized`.
  - A bridge MUST check the token on every call it serves, with a constant-time comparison,
    and answer `401` otherwise.
- **Regenerating** the secret (from the app) invalidates the old one at once. The daemon
  restarts a command-mode bridge with the new value. A URL-mode bridge gets `401` until it is
  reconfigured.
- Secrets MUST NOT be written to logs, events, scan reports, outcomes or status messages, by
  either side.

---

## 5. Versioning and compatibility

- Paths carry the major version (`/v1/`). A breaking change means `/v2/`.
- The full version is `MAJOR.MINOR` (`1.0`). It is sent in `hello.protocol`, and SHOULD also be
  sent as `Armageddon-Protocol: 1.0` on every request.
- Within v1, changes are **additive only**: new optional fields, new endpoints, new event, action
  and request kinds, and new error codes. Both sides MUST tolerate them: unknown fields are
  ignored, and unknown kinds are handled as §15.5 says.
- The daemon's hello response says which minor version it speaks. A bridge MUST NOT rely on a
  feature newer than that.

---

## 6. Identifiers

### 6.1 Refs

A **ref** names one thing in an outside system. Refs are how the daemon links events across
bridges, so the same thing MUST get the same ref from every bridge that mentions it.

```
ref    = system ":" type ":" key
system = [a-z][a-z0-9-]{0,31}        ; e.g. slack, jira, gitlab, splunk, or slack-acme
type   = [a-z][a-z0-9_.-]{0,31}      ; e.g. msg, issue, mr
key    = 1*( any char except whitespace and control characters ); may contain ':'
```

At most 512 bytes in all. Refs are compared byte for byte (case-sensitive).

Canonical forms for common systems (bridges MUST use these where they apply):

| Thing | Ref |
| --- | --- |
| Slack message | `slack:msg:<channel_id>:<ts>`, e.g. `slack:msg:C0123:1734259200.000100` |
| Slack channel or DM | `slack:channel:<channel_id>` |
| Slack user | `slack:user:<user_id>` |
| Jira issue | `jira:issue:<KEY-123>` |
| Jira comment | `jira:comment:<KEY-123>:<comment_id>` |
| GitLab merge request | `gitlab:mr:<project_path>!<iid>`, e.g. `gitlab:mr:pay/api!123` |
| GitLab MR discussion note | `gitlab:note:<project_path>!<iid>:<note_id>` |
| GitLab commit | `gitlab:commit:<project_path>@<sha40>` |
| GitLab pipeline | `gitlab:pipeline:<project_path>#<id>` |
| GitLab project | `gitlab:project:<project_path>` |
| GitHub pull request | `github:pr:<owner>/<repo>#<number>` |
| Splunk saved search or alert | `splunk:search:<app>/<name>` |
| Splunk triggered alert | `splunk:fired:<app>/<name>:<sid>` |
| Anything else | `url:<absolute https or http URL>` |

- The `system` is the bridge's `system` value from its hello (§8.1). It is `slack` by default. A
  user with two Slack workspaces gives the bridges different systems (`slack-acme`,
  `slack-oss`).
- A bridge that finds a reference to another system in text (a Jira key in a Slack message, an
  MR link in a Jira comment) SHOULD emit it in `refs` in that system's canonical form, so the
  daemon can link them.
- A system without a row here uses `<system>:<type>:<native id>` with the system's own stable
  identifier as `key`.

### 6.2 Event ids

An event `id` identifies **one happening**: a message, a comment, a status change, an alert
firing. It has the ref syntax (§6.1).

- It MUST be **stable**: the same happening gets the same id however many times and by
  whatever route it is reported.
- It MUST come from the source's own data. Where the source has an id for the happening (a
  message ts, a comment id, a changelog id), the event id is that thing's canonical ref.
- Where the source has no such id, the bridge MUST derive one **deterministically** from source
  data, e.g. `jira:transition:PAY-42:2026-12-15T10:00:00Z:In Review`. It MUST NOT use random
  values, the time of the scan, or text a model was free to choose.
- Ids are unique per bridge. The daemon's key is `(bridge_id, id)`.

### 6.3 Other identifiers

| Identifier | Made by | Form |
| --- | --- | --- |
| `bridge_id` | User, at registration | `[a-z0-9][a-z0-9-]{0,39}` |
| `scope` id | Bridge | `[A-Za-z0-9:._/@#-]{1,200}`, stable across restarts |
| `scan_id` | Bridge | `[A-Za-z0-9_-]{1,128}`, unique per bridge |
| `idempotency_key` | Daemon | `act_` + `[A-Za-z0-9]{26}` (ULID) |
| `request_id` | Daemon | `req_` + `[A-Za-z0-9]{26}` (ULID) |
| settings `revision` | Bridge | Opaque string ≤ 128 chars, changed on every change |

---

## 7. Bridge lifecycle

### 7.1 Registration

The user registers a bridge in the app's Bridges tab with:

- `bridge_id` and a display name
- **mode**: `command` or `url`
- for `command`: the program, its arguments, extra environment variables and a working directory
- for `url`: the bridge's base URL

The daemon then generates the secret (§4). A disabled bridge's pushes get `503 unavailable` with
`Retry-After: 60`, so it keeps its outbox and loses nothing.

### 7.2 Command mode

The daemon starts the program as the user, with:

| Variable | Value |
| --- | --- |
| `ARMAGEDDON_URL` | The daemon's base URL, e.g. `http://127.0.0.1:47821` |
| `ARMAGEDDON_BRIDGE_ID` | The `bridge_id` |
| `ARMAGEDDON_TOKEN` | The secret |
| `ARMAGEDDON_PROTOCOL` | `1` |
| `ARMAGEDDON_STATE_DIR` | A directory private to this bridge (mode `0700`), created by the daemon: `$XDG_DATA_HOME/armageddon/bridges/<id>/` on Linux, `~/Library/Application Support/Armageddon/bridges/<id>/` on macOS. The bridge MAY keep its state there |

- **stdin** is `/dev/null`. **stdout and stderr** are captured line by line into the bridge's
  log, shown in the app; the daemon keeps the last 10,000 lines or 5 MiB.
- **Stopping**: `SIGTERM`, then `SIGKILL` after 10 s. A bridge SHOULD finish in-flight pushes
  within that time.
- **Restarts**: after an exit the daemon didn't ask for, it waits 1 s, 2 s, 4 s, … up to 5 min.
  The delay resets after 10 min of running.
- **One copy**: the daemon runs at most one copy of a bridge at a time, its own restarts
  included, and before it starts a bridge it ends any copy an earlier run of the daemon left.
  `ARMAGEDDON_STATE_DIR` is that copy's alone. A bridge that keeps state there SHOULD hold an
  exclusive lock on it for its life (the SDK holds `flock` on `<dir>/lock`) and, finding it
  held, exit `75` without touching the folder.
- **Exit code `78`** (`EX_CONFIG`) means "cannot run in this environment". The daemon does not
  restart the bridge and shows its last log lines. A bridge MUST NOT use 78 for missing settings
  (see §7.4).
- **Exit code `75`** (`EX_TEMPFAIL`) means "another copy holds my state folder". The daemon
  says so in the bridge's log and restarts it after the backoff, as after any exit.

### 7.3 URL mode

The bridge runs on its own (its own service, a terminal, …) on the same machine. It is given
the daemon's URL, its `bridge_id` and the secret in whatever way it likes (environment, file).
The daemon never starts or stops it.

### 7.4 Startup and states

1. The bridge starts serving its endpoints (§9).
2. It sends `POST /v1/hello`. Until a hello is accepted, the daemon does not call it and
   rejects its other pushes with `409 hello_required`.
3. It then pushes events, scan reports and outcomes as it works.

A bridge MUST start, serve its endpoints and send hello **even when it is not configured yet**.
In that case it reports `state: "needs_settings"` and does no scanning. This is how the user
configures it from the app.

Bridge states (in hello, status and health):

| State | Meaning |
| --- | --- |
| `ok` | Working |
| `degraded` | Working partly (one scope failing, rate-limited); `message` says what |
| `needs_settings` | Cannot work until the user sets something; `message` says what |
| `error` | Cannot work; `message` says why |

The daemon adds its own states: `starting` (no hello yet), `stopped`, `unreachable` (health
failing), `exited`.

### 7.5 Re-announcing

A bridge MUST send hello again whenever anything in it changes: after a settings change, a
new version, or scopes added or removed. Each hello **replaces** the previous one entirely.

- Scopes that disappear: their coverage is archived and no longer counted as stale.
- Action kinds that disappear or are declared differently: pending proposals of those kinds are
  marked stale and cannot be approved, and performing them needs the user's approval again.

A hello in state `needs_settings` or `error`, or one that no longer names the account, only says
that the bridge can't work for now. The daemon keeps the scopes, kinds and preconditions missing
from it, with their coverage, permissions and pending proposals, and goes on from there once the
bridge works again. It also keeps the scopes when a working bridge suddenly names none, unless
the user has just changed the bridge's settings.

---

## 8. Bridge → daemon API

All of these require a bridge token (§4). Responses use `200` with a body, or `204` without.

### 8.1 `POST /v1/hello`

Request:

```json
{
  "protocol": "1.0",
  "bridge": { "name": "Slack (custom)", "version": "0.3.1" },
  "base_url": "http://127.0.0.1:47900",
  "system": "slack",
  "state": "ok",
  "message": null,
  "account": { "id": "U0ZZZ", "name": "zzz", "display_name": "Zed Zed" },
  "scopes": [
    { "id": "channel:C0123", "label": "#team-payments", "kind": "channel", "interval_seconds": 300 },
    { "id": "mentions", "label": "Mentions of @zzz", "kind": "search", "interval_seconds": 300 }
  ],
  "event_kinds": ["message.dm", "message.mention", "message.thread_reply", "message.channel"],
  "action_kinds": [
    {
      "kind": "message.reply",
      "label": "Reply in thread",
      "payload_schema": null,
      "preconditions": ["exists", "not_replied_since"]
    },
    { "kind": "test.echo", "label": "Test", "payload_schema": null, "preconditions": [] }
  ],
  "request_kinds": [
    { "kind": "scan" },
    { "kind": "history" },
    { "kind": "thread", "label": "Read a thread" },
    { "kind": "test.ping" }
  ],
  "settings_schema": { "type": "object", "properties": { "…": {} } },
  "limits": { "max_in_flight": 4, "history_seconds": 86400 }
}
```

| Field | Req. | Meaning |
| --- | --- | --- |
| `protocol` | yes | `"1.<minor>"` |
| `bridge.name`, `bridge.version` | yes | For display |
| `bridge.display_name` | no | Human-facing display name (1 to 64 characters, no control or invisible characters) |
| `bridge.icon` | no | Lucide icon slug (`^[a-z][a-z0-9-]*$`, 1 to 64 ASCII characters) |
| `base_url` | yes | Where the bridge serves §9, loopback only |
| `system` | yes | The ref system this bridge speaks for (§6.1) |
| `state`, `message` | yes, no | §7.4 |
| `account` | no | **Who actions are performed as**: the source's user id, handle and display name. The app shows it on every card ("Posts as @zzz"), and the daemon uses it to recognise the user's own activity |
| `scopes` | yes | What the bridge watches. Each has an `id` (§6.3), a `label`, a free-form `kind` (`channel`, `search`, `project`, `queue`, …) and `interval_seconds`, how often it is scanned. `null` means "on events only" (e.g. real webhooks), which is never counted as stale |
| `event_kinds` | yes | The kinds it may emit (§15.1) |
| `action_kinds` | yes | The actions it performs. `description` is optional (at most 300 characters, for agents and the UI). `payload_schema` is a JSON Schema (draft 2020-12) for the payload; it is `null` for a standard kind (§15.2), whose schema is `schemas/action-payload/<kind>.json`. `preconditions` lists the precondition names it checks (§12.4). `test.echo` MUST be present |
| `request_kinds` | yes | The requests it answers. `label` is optional: a few words the app shows for what the bridge answers ("Search pages"). `description` is optional (at most 300 characters, for agents and the UI). `sensitive` is optional (default `false`): when `true`, calling the request may warrant asking the person first. `params_schema` and `result_schema` are optional for non-standard kinds. `test.ping` MUST be present |
| `preconditions` | no | Open precondition declarations the bridge can evaluate via `POST /v1/check` and before acting (§12.4). Each has `name` (`<system>.<slug>`), optional `for` (action kinds it applies to; empty for cross-bridge checks), optional `params` (JSON Schema or parameter shape), `about` (human-readable sentence shown on approval cards, 1 to 300 characters), and optional `default` (boolean; when `true`, attached automatically) |
| `settings_schema` | no | §14. Absent means the bridge has no settings the app can edit |
| `limits.max_in_flight` | no | How many daemon calls it accepts at once (default 4) |
| `limits.history_seconds` | no | The longest window one `history` request takes, in seconds (default 86,400, a day). It means something only where `history` is declared (§11.5) |

Response `200`:

```json
{
  "protocol": "1.0",
  "daemon": { "version": "0.1.0" },
  "bridge_id": "slack",
  "warnings": [ { "code": "unknown_event_kind", "message": "x.slack.huddle is not a known kind; events of it are stored but not interpreted" } ]
}
```

Errors: `422 invalid_hello`, with `error.problems: [{ "path": "scopes[1].id", "message": "…" }]`
(§16.1), one for each of these it finds:
- a scope id declared twice, or an action or request kind declared twice;
- a missing `test.echo` or `test.ping`;
- a `bridge.name`, `bridge.version`, `account.name`, `account.display_name`, scope `label` or
  `kind`, or action or request `label` over 100 characters, a `bridge.display_name` empty or over
  64 characters, or a hello `message` or action/request `description` over 300; or one holding a
  character that hides or reorders what is shown (a control or format character, U+2028, U+2029,
  or a default-ignorable one): the app shows these texts as they are, and such a character lets
  one pass for another (`DMs ` with U+202E before `gnp.exe` shows as `DMs exe.png`);
- a `bridge.icon` not matching `^[a-z][a-z0-9-]*$` or longer than 64 ASCII characters;
- a `preconditions` entry whose `name` is duplicated or does not start with `<system>.` followed
  by `[a-z][a-z0-9_.-]*`, whose `about` is empty, over 300 characters, or holds a control or
  invisible character, or whose `for` names an action kind not declared in `action_kinds`;
- more than 100 event kinds, action kinds, request kinds or precondition declarations, or more
  than 20 preconditions for one action kind;
- schemas (`settings_schema`, `payload_schema`, `params_schema`, `result_schema` and
  `preconditions[].params`) of more than 256 KiB together, as compact JSON. Compiling a schema
  takes up to about 175 times its size in memory (a 46 MB peak at 256 KiB of string properties),
  so an over-size hello is refused before any schema is compiled, the problem at the schema that
  passes the bound;
- a vendor action kind without a `payload_schema` (§15.4);
- `git.push`, the daemon's own action, which no bridge declares (§15.2);
- an invalid schema, or a non-loopback `base_url`;
- a `format: secret` in the settings schema where §14's subset doesn't reach it;
- for a URL-mode bridge, a `base_url` other than the one registered for it (§7.1);
- a `pattern` that needs backtracking (a lookahead, a lookbehind, a backreference), whose
  automaton is larger than 1 MiB, or that brings the hello's patterns past 4 MiB together; or a
  `patternProperties`. The daemon matches each pattern with an automaton built in full, in time
  linear in the string whatever the pattern. A long count of a wide class (`.{1,1000}`) or a
  character a fixed distance from the end of a repeat builds a large one: check lengths with
  `minLength` and `maxLength`, and match member names with `propertyNames`. `\b` and `\B` are
  ASCII word boundaries, as in ECMA 262;
- a schema that has a `$ref` cycle that stays on one value, applies more than 64 subschemas to
  one value (counted once per way each is reached; an `enum` other than of more than ten
  strings, a `const` array or object, and `dependentRequired` count once more for each value
  they hold), puts more than four `uniqueItems` on one value and the arrays it is in (each
  reads every value under its array; counted the same way), has a `uniqueItems` in a `$ref` cycle
  that descends into the value, or uses `$id` below its root, `$dynamicRef`,
  `$dynamicAnchor`, `unevaluatedProperties`, `unevaluatedItems`, `dependencies` or
  `additionalItems`: the daemon bounds what checking a value against a bridge's schema costs.
  The problem names the schema's path and, for the count, an example place in the value.

A bridge cleans a text it takes from the remote (a scope's label, the account's names) before
declaring it, removing the characters refused above and cutting it to 100 characters; the SDK
does so.
The daemon still refuses one that isn't sent clean.

### 8.2 `POST /v1/events`

Request: `{ "events": [ <event>, … ] }`, with 1 to 500 events (§10 defines an event).

Response `200`:

```json
{
  "accepted": 41,
  "duplicates": 7,
  "updated": 1,
  "rejected": [
    { "index": 12, "id": "slack:msg:C0123:1734259200.000100",
      "error": { "code": "invalid_field", "field": "occurred_at", "message": "not RFC 3339" } }
  ]
}
```

- `accepted`: new events. `duplicates`: already known and unchanged. `updated`: known and
  changed (§10.3). `rejected`: invalid, by index in the batch.
- The batch is processed **per event**: one bad event doesn't reject the others.
- A rejected event MUST NOT be resent unchanged; it is a bridge bug, to be logged.
- An event is **delivered** once it is in `accepted`, `duplicates` or `updated`.

### 8.3 `POST /v1/scans`

Request: `{ "scans": [ <scan report>, … ] }`, with 1 to 100 reports (§11 defines them).

Response `200`: `{ "accepted": 3, "rejected": [ { "index": 1, "error": { … } } ] }`

### 8.4 `POST /v1/outcomes`

Request: `{ "outcomes": [ <outcome>, … ] }`, with 1 to 100 outcomes (§12.5, §13.3).

Response `200`: `{ "accepted": 1, "rejected": [] }`. An outcome for an unknown
`idempotency_key` or `request_id` is rejected with `not_found`.

### 8.5 `POST /v1/status`

Request: `{ "state": "degraded", "message": "Rate-limited by Slack until 10:40", "until": "2026-12-15T10:40:00Z" }`

`until` is optional: when the condition is expected to end. Response `204`.

A status push changes only the state and message shown in the app. Capabilities change only
through hello.

`message` is the outside system's report, so it is kept, never refused: the daemon makes each
run of line breaks and tabs one space, drops the other characters that hide or reorder text
(§8.1), trims the ends and cuts it to 300 characters, ending with `…`.

### 8.6 `GET /v1/coverage`

This lets a bridge that lost its own state find where to resume.

Response `200`:

```json
{
  "scopes": [
    { "scope": "channel:C0123", "complete_until": "2026-12-15T09:55:00Z",
      "last_report": { "scan_id": "s-8812", "status": "complete", "received_at": "2026-12-15T09:55:04Z" } }
  ]
}
```

`complete_until` is the largest `window.to` among the scope's `complete` reports, or `null`.
Neither it nor `last_report` counts a report that answers a `history` request (§11.5): the past
says nothing of where to resume.

---

## 9. Daemon → bridge API

All of these carry the bridge's token (§4). The daemon calls a bridge only after an accepted
hello. A bridge MUST answer every call within **10 s**. Work that takes longer is accepted with
`202` and reported later.

### 9.1 `GET /v1/health`

Response `200`: `{ "state": "ok", "message": null, "version": "0.3.1" }`

It MUST be cheap: no model calls, no calls to the outside system, an answer within 2 s. The
daemon calls it every 60 s and when the user presses Test. Three failures in a row make the
bridge `unreachable` in the app.

As a status push's (§8.5), `message` is cleaned and cut to 300 characters by the daemon, and
`version` to 100, never refused.

### 9.2 `GET /v1/settings`

Response `200`:

```json
{
  "revision": "r17",
  "values": { "channels": ["C0123", "C0456"], "my_handle": "zzz", "interval_minutes": 5 },
  "secrets_set": ["api_token"]
}
```

Fields the schema marks `"format": "secret"` are **never** included in `values`. `secrets_set`
lists those that have a value.

### 9.3 `PUT /v1/settings`

Request:

```json
{
  "base_revision": "r17",
  "values": { "channels": ["C0123"], "my_handle": "zzz", "interval_minutes": 5 },
  "secrets": { "api_token": "xoxp-…" }
}
```

- `values` is the **complete** set of non-secret values. A field left out goes back to its
  default.
- `secrets` changes only the secrets it names: a string sets one, `null` clears it. A secret
  not named is left as it is.
- If `base_revision` isn't the current revision: `409 conflict`, and nothing changes.
- On invalid values: `422 invalid_settings` with
  `error.problems: [{ "path": "channels[0]", "message": "…" }]` (§16.1), and nothing changes.

Response `200`: `{ "revision": "r18", "restart_required": false }`

- After answering, the bridge MUST send hello again (§7.5).
- `restart_required: true` means the new values take effect only after the bridge restarts.
  The app tells the user. For a command-mode bridge it offers Restart, which the daemon
  carries out. For a URL-mode bridge, the user restarts it. The daemon never restarts a
  bridge on its own for this.
- The daemon does not store secret values. It forwards them once and forgets them.

### 9.4 `POST /v1/actions`

Request:

```json
{
  "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E",
  "kind": "message.reply",
  "payload": { "in": "slack:msg:C0123:1734259000.000050", "text": "Looking at PAY-42 now, will reply by 3pm." },
  "preconditions": {},
  "deadline": "2026-12-15T10:20:00Z",
  "context": { "proposal_id": "prop_01JFAX…", "revision": 2, "approved_at": "2026-12-15T10:05:11Z" }
}
```

Responses:

| Status | Body | Meaning |
| --- | --- | --- |
| `202` | `{ "status": "accepted" }` | Taken. The outcome will be pushed |
| `200` | `{ "status": "pending" }` | This key was already taken and is still in progress |
| `200` | `{ "status": "final", "outcome": { … } }` | This key already has a final outcome, returned again. Nothing is done again |
| `409` | error `conflict` | This key was seen with a **different** kind, payload or preconditions. Nothing is done |
| `422` | error, one of `unknown_kind`, `invalid_payload`, `unsupported_precondition`, `expired` | Refused before doing anything. This response **is** the outcome (`rejected`); the bridge need not push one |

§12 has the full semantics.

### 9.5 `GET /v1/actions/{idempotency_key}`

| Status | Body | Meaning |
| --- | --- | --- |
| `200` | `{ "status": "pending" }` | Taken, not finished |
| `200` | `{ "status": "final", "outcome": { … } }` | Finished; the outcome |
| `404` | error `not_found` | **Never received.** The daemon MAY send the action again with the same key |

A bridge MUST remember every key it accepted, with its body hash and outcome, for at least
**7 days**.

### 9.6 `POST /v1/requests`

Request:

```json
{
  "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q",
  "kind": "thread",
  "params": { "ref": "slack:msg:C0123:1734259000.000050" },
  "deadline": "2026-12-15T10:15:00Z"
}
```

| Status | Meaning |
| --- | --- |
| `202` `{ "status": "accepted" }` | Taken; results and an outcome will be pushed |
| `200` `{ "status": "pending" }` or `{ "status": "final", "outcome": { … } }` | Same `request_id` seen before |
| `422` `unknown_kind`, `invalid_params`, `expired` | Refused |
| `429` `rate_limited` | Too many requests in flight, or a second `history` one (§11.5); retry after `Retry-After` |

A bridge SHOULD remember request ids, with their state, for at least 24 hours. §13 has the
semantics and the standard kinds.

### 9.7 `POST /v1/check`

Read-only precondition check. The daemon calls this to verify whether named preconditions still
hold before execution or when re-checking a stale proposal, without performing any outside write.

Request:

```json
{
  "preconditions": {
    "slack.thread_quiet_since": {
      "thread": "slack:msg:C0123:1734259000.000050",
      "since": "2026-12-15T10:00:00Z"
    }
  },
  "ignore_receipts": [
    "slack:msg:C0123:1734259300.000200"
  ]
}
```

Response `200`:

```json
{
  "status": "failed",
  "precondition": "slack.thread_quiet_since",
  "found": "2026-12-15T10:04:12Z",
  "message": "New reply posted in thread at 2026-12-15T10:04:12Z"
}
```

| Status / Body | Meaning |
| --- | --- |
| `200` `{ "status": "ok" }` | Every requested precondition holds (including when `preconditions` is `{}`) |
| `200` `{ "status": "failed", "precondition": "…", "found": "…", "message": "…" }` | One precondition no longer holds (`message` is optional) |
| `200` `{ "status": "unsupported", "precondition": "…", "message": "…" }` | The bridge does not evaluate that precondition |
| `401` `unauthorized` | Missing or invalid bridge token |
| `422` / `429` / `502` / `503` | Malformed request, rate-limited (`Retry-After`), or upstream unavailable |

- **Read-only guarantee:** `POST /v1/check` MUST NOT mutate the outside system.
- **`ignore_receipts`:** Refs of Armageddon's own prior action receipts. Checks such as
  `<system>.thread_quiet_since` exclude those refs so Armageddon does not trip over its own
  posts.

### 9.8 `DELETE /v1/requests/{request_id}`

Cancels a request: the person, or the daemon, no longer wants its answer. No body.

| Status | Meaning |
| --- | --- |
| `204` | The request is over: the bridge has stopped working on it, or it had finished before |
| `404` `not_found` | This `request_id` was never received |

- It works for every request kind, and for a request that waits to begin.
- The bridge stops working on it, drops what it hasn't pushed yet, and pushes the request's
  outcome: `failed` with the code `expired`, and a message that says it was cancelled. Its
  `events` counts those already pushed. No event or report of the request follows its outcome,
  and a cancelled `scan` or `history` request may have fewer reports than scopes, or none.
- A request that had finished keeps the outcome it had.
- What was pushed before stays valid, and the daemon keeps it.
- Cancelling again is safe, and answers the same.
- A bridge that declares `history` MUST serve this; others SHOULD. The daemon takes any answer
  but `204` as "not stopped", and waits for the outcome or the deadline.

---

## 10. Events

### 10.1 The envelope

```json
{
  "id": "slack:msg:C0123:1734259200.000100",
  "kind": "message.mention",
  "occurred_at": "2026-12-15T10:00:00Z",
  "observed_at": "2026-12-15T10:03:12Z",
  "scope": "mentions",
  "subject": "slack:msg:C0123:1734259000.000050",
  "subject_title": "#team-payments: release planning",
  "title": null,
  "text": "@zzz can you look at PAY-42 before the release?",
  "text_format": "plain",
  "actor": { "id": "U0DANA", "name": "dana", "display_name": "Dana Kim", "is_me": false, "is_bot": false },
  "mentions_me": true,
  "location": { "ref": "slack:channel:C0123", "label": "#team-payments", "url": "https://acme.slack.com/archives/C0123" },
  "url": "https://acme.slack.com/archives/C0123/p1734259200000100",
  "context": [
    { "id": "slack:msg:C0123:1734259000.000050", "actor": { "id": "U0SAM", "name": "sam" },
      "occurred_at": "2026-12-15T09:56:40Z", "text": "Release is Thursday, anything blocking?" }
  ],
  "refs": ["jira:issue:PAY-42"],
  "fields": {},
  "attachments": [],
  "scan_id": "s-8813",
  "request_id": null,
  "edited_at": null,
  "deleted": false,
  "truncated": false,
  "raw": {}
}
```

| Field | Req. | Meaning |
| --- | --- | --- |
| `id` | yes | §6.2 |
| `kind` | yes | §15.1, or a vendor kind `x.<system>.<name>` |
| `occurred_at` | yes | When it happened, by the source's clock |
| `observed_at` | no | When the bridge saw it; defaults to the time of receipt |
| `scope` | yes, unless `request_id` is set | The declared scope it was found through |
| `subject` | yes | The ref of the item this event belongs to: the thread root for messages, the issue for ticket events, the MR for change events, the alert for alert events. A top-level message is its own subject. Events with the same subject are one conversation or item |
| `subject_title` | no | A human title for the subject ("PAY-42 Refund rounding", "!123 Fix retries") |
| `title` | no | A one-line summary of this event, where the text alone doesn't say it ("Status: In Review → Done") |
| `text` | no | The main content as the source has it, not paraphrased. At most 64 KiB; set `truncated: true` if cut |
| `text_format` | no | `plain` (default) or `markdown` |
| `actor` | no | Who did it. `id` (the source's user id) and `name` are required if `actor` is present. `is_me` is true when the actor is the bridge's `account`. Absent for system happenings (a pipeline failing) |
| `mentions_me` | no | `true` when the text mentions the bridge's `account` (default `false`) |
| `location` | no | Where it happened: channel, project or queue, with an optional `ref` and `url` |
| `url` | no | A link to this happening itself |
| `context` | no | Up to 20 preceding items needed to understand this one (a thread's root and recent replies, the comment being answered), **oldest first**. Each has `text` and optionally `id`, `actor`, `occurred_at` and `url`; each text is at most 8 KiB |
| `refs` | no | Up to 50 refs to other things this mentions (§6.1) |
| `fields` | no | Structured attributes: up to 50 keys, each value a string, number, boolean or list of strings. Well-known keys per kind are in §15.1 |
| `attachments` | no | Up to 20 `{ name, url, mime, size }`. References only; no content in v1 |
| `scan_id` | no | The scan run that found it |
| `request_id` | no | The request it answers (§13) |
| `edited_at` | no | When the source says it was last edited |
| `deleted` | no | `true` makes this event a tombstone: the happening was deleted at the source |
| `truncated` | no | `true` if `text` was cut to fit |
| `raw` | no | The source's own record, at most 256 KiB. Stored and searchable, never interpreted |

**The user's own activity.** A bridge SHOULD also report the user's own messages and actions in
watched scopes, with `actor.is_me: true`. This lets the daemon tell that the user already
answered, and close loops. The app sorts it into workstreams like any other activity, except for
the results of its own actions (§12.5), which belong to the workstream that sent them.

### 10.2 Deduplication

The daemon keys events on `(bridge_id, id)`. Sending an event again is always safe.

- Same id, same `kind`, `text`, `title` and `deleted`: a **duplicate**. Other fields are
  refreshed silently (latest wins).
- Same id, but `text`, `title` or `deleted` differs: an **update** (§10.3).

Because of this, a bridge SHOULD give the same text for the same happening each time. A text
that varies between scans of an unchanged item is recorded as spurious edits.

### 10.3 Edits and deletions

- An **edit** is the same `id` sent again with new `text` or `title`, and `edited_at` set
  where known. The daemon keeps the previous revision, and the app marks the item "edited".
- A **deletion** is the same `id` sent with `deleted: true`. Only `id`, `kind`, `occurred_at`,
  `subject` and `deleted` are needed. The daemon keeps the record and shows it as deleted.

### 10.4 Ordering and lateness

There is no ordering guarantee, within or across batches. The daemon orders by `occurred_at`.
An event that arrives after a `complete` scan report covering its `occurred_at` is accepted and
counted as **late** in that scope's coverage statistics (§11.3).

---

## 11. Scans and coverage

### 11.1 The scan report

One report per **scope** per scan run:

```json
{
  "scan_id": "s-8813",
  "run_id": "run-2291",
  "scope": "mentions",
  "window": { "from": "2026-12-15T09:50:00Z", "to": "2026-12-15T10:00:00Z" },
  "status": "complete",
  "events": 3,
  "started_at": "2026-12-15T10:00:01Z",
  "finished_at": "2026-12-15T10:02:47Z",
  "error": null,
  "note": null,
  "request_id": null
}
```

| Field | Req. | Meaning |
| --- | --- | --- |
| `scan_id` | yes | Unique per report (§6.3) |
| `run_id` | no | Groups the reports of one run that covered several scopes |
| `scope` | yes | A scope id from the current hello |
| `window` | yes | The time range examined, half-open `[from, to)`, by `occurred_at` |
| `status` | yes | `complete`, `partial` or `failed` (§11.2) |
| `events` | yes | How many events this scan found in the window, including ones already sent |
| `started_at`, `finished_at` | yes | When the scan ran |
| `error` | if not `complete` | `{ code, message }` (§16.2), e.g. `rate_limited` |
| `note` | no | One line for the user |
| `request_id` | no | Set when the scan answered a `scan` or `history` request (§13.4) |

### 11.2 What a status asserts

- **`complete`**: every happening in the scope with `occurred_at` in the window has been
  **delivered** (§8.2). A bridge MUST NOT send a `complete` report until all of that window's
  events have been delivered.
- **`partial`**: some of the window was examined, not all (a page limit, a timeout, a rate
  limit). The events sent are real; the absence of others proves nothing.
- **`failed`**: nothing reliable was learned.

A bridge MUST NOT report `complete` unless it can stand behind it. When unsure, it MUST report
`partial`.

Windows MAY overlap; overlapping is the recommended way to absorb source indexing delay.
Windows MAY be in the past (backfills). A window whose `to` is more than 5 min ahead of the
daemon's clock is clamped to the daemon's clock, with a warning.

### 11.3 What the daemon computes (informative)

Per scope:

- **coverage**: the union of `complete` windows. While a scope is fresh, the stretch after
  its last `complete` report is not a gap. With no `complete` report yet, a fresh scope has
  no gaps. For stale, broken and archived scopes the whole requested range counts.
  The app's timeline shows `partial` and `failed` windows as segments. Only stretches
  covered by no segment are gaps on that timeline.
- **fresh / stale / broken**:
  - *stale*: 3 × `interval_seconds` have passed since the latest of: its last `complete`
    report's `to`, when its bridge first declared it, and when the person last turned its
    bridge on. So a scope is never stale before it is watched; a daemon restart is no turn-on.
  - *broken*: the last 3 reports were `failed`.
  - *fresh*: otherwise.
  - Scopes with `interval_seconds: null` are never stale.
- **late events**: events that arrived for a window already reported `complete`. A scope with
  many late events has a bridge whose `complete` can't be trusted, and the app says so.
- **while you were away**: a summary of what came in during gaps that later filled.

### 11.4 Sleep and restarts

When the machine sleeps, both sides stop. On wake, a bridge SHOULD scan from where its last
complete window ended to now. That is its own record, or `complete_until` from
`GET /v1/coverage` (§8.6). Nothing is lost as long as the source still has the data.

### 11.5 Importing the past

The person can ask for what happened before a bridge was connected. The daemon then asks for it
with `history` requests (§13.4), one past window of one scope at a time, newest first, and
decides itself what is missing and what to ask for next.

```json
{
  "request_id": "req_01JFAXB3C4D5E6F7G8H9J0K1M2",
  "kind": "history",
  "params": {
    "scope": "channel:C0123",
    "window": { "from": "2026-11-14T00:00:00Z", "to": "2026-11-15T00:00:00Z" }
  },
  "deadline": "2026-12-15T10:20:00Z"
}
```

A bridge MAY declare `history` when it has a scope with an `interval_seconds`. It refuses with
`422 invalid_params`, `field` naming the one at fault:

- `params.scope`: a scope it doesn't have, or one with no `interval_seconds`;
- `params.window`: an empty window, or one longer than `limits.history_seconds` (§8.1);
- `params.window.to`: a window that ends in the future.

It answers with the window's events, then **one** scan report, then the outcome, all with the
`request_id`:

- The report's `status` means what §11.2 says. The outcome is `completed` once the report is
  pushed, whatever its status. It is `failed` when the deadline passed or the request was
  cancelled.
- `partial` says that only part of the window was read. A `failed` report with the code `expired`
  says that the scan ran out of time. A shorter window may do better, and the daemon may ask for
  one.
- A source that keeps nothing older than some moment in the window answers with a report whose
  `window.from` is that moment, and a `note` that says why ("Slack's free plan keeps 90 days").
  When the whole window is older, `from` is `to`. The daemon then knows that nothing before it
  can be had, and doesn't ask again.
- A bridge that runs a request again after a restart SHOULD give its report the same `scan_id`.
  The daemon takes the first report of a request, and ignores a later one with the same
  `scan_id`.

The past and the present never move each other:

- The bridge goes on with its normal scans meanwhile, those of the same scope too. A `history`
  request neither waits for them nor holds them up, isn't counted in `limits.max_in_flight`, and
  never changes where they resume. A bridge runs one at a time, and answers `429` to another.
- The daemon keeps its reports apart from the scope's coverage (§11.3) and from `GET
  /v1/coverage` (§8.6), so a scope isn't fresh, stale or broken because of them.
- Its events follow the rules of §10. They are history: stored and searchable, never news.

---

## 12. Actions

### 12.1 What an action is

An action is one outside write that **the user approved**: a reply, a comment, a ticket
transition. The daemon sends it only after an approval, and only with the payload and
preconditions that approval covered. A bridge performs it **exactly as sent**:

- not reworded, shortened, reformatted or translated
- not sent to another target
- not split into several writes, and not combined with others

A bridge whose way of working cannot guarantee this for some kind MUST NOT declare that kind.

### 12.2 Idempotency

- Each action has an `idempotency_key`. A bridge MUST perform the action **at most once per
  key**, however many times it is received, including across its own restarts.
- A key seen again with an identical body returns the first answer (§9.4) and does nothing.
  The body is compared on `kind`, `payload` and `preconditions`, as the JSON Canonicalization
  Scheme (JCS, RFC 8785) of the object `{ "kind", "payload", "preconditions" }`, with
  `preconditions` as `{}` when it is omitted. A bridge that keeps the SHA-256 of that form needs
  only the hash.
- A key seen again with a different body: `409 conflict`, and nothing is done.
- Retrying a **failed** action is a new attempt with a **new** key, which the daemon makes only
  within the user's approval.

### 12.3 Deadline

`deadline` is the latest moment the action may **begin**.

- A bridge MUST NOT begin an action after its deadline.
- An action received after its deadline is refused with `422 expired`.
- An action that is queued inside the bridge and reaches its deadline before starting gets a
  `rejected` outcome with code `expired`.
- An action that started in time may finish after it.

This keeps an approval from firing hours later, e.g. after the bridge was down.

### 12.4 Preconditions

`preconditions` is an object of named conditions the outside world must still meet at the
moment of acting. If any fails, nothing is done.

| Name | Applies to | Condition |
| --- | --- | --- |
| `change_head_sha` | change actions | The MR's or PR's head commit is still this SHA |
| `ticket_status` | ticket actions | The ticket's status is still this value |
| `exists` | any | The target ref still exists (value `true`) |
| `not_replied_since` | message actions | The user (`account`) has posted nothing in the target thread since this timestamp |

- A bridge declares open precondition objects in `hello.preconditions` (§8.1) using its system
  prefix (`<system>.<slug>`, e.g. `gitlab.head_sha`, `slack.thread_quiet_since`), and may also
  list legacy or open precondition names on `action_kinds[].preconditions`. Preconditions with
  an empty `for` list may be evaluated across bridges via `POST /v1/check` (§9.7) before an
  action on another bridge.
- A precondition a bridge doesn't check MUST NOT be ignored: `422 unsupported_precondition` on
  `POST /v1/actions`, or `200 { "status": "unsupported", … }` on `POST /v1/check`.
  The daemon only sends preconditions the bridge declared.
- A failed precondition gives a `rejected` outcome with code `precondition_failed`, its
  `field` the precondition (`preconditions.ticket_status`), and a message saying which one and
  what was found. Its `found` MAY carry what was found, as data: the status, the head SHA, or
  for `not_replied_since` the reply's time (RFC 3339). It is the remote's text, cleaned and cut
  as a label is (§8.1). The message is words for people, and is never read for it.
- A target that is gone fails `exists` where the bridge declares it, before any other
  precondition.

```json
{
  "type": "action",
  "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E",
  "status": "rejected",
  "at": "2026-12-15T10:05:14Z",
  "receipt": null,
  "error": {
    "code": "precondition_failed",
    "message": "ticket_status: found In Progress",
    "field": "preconditions.ticket_status",
    "found": "In Progress"
  }
}
```

### 12.5 The outcome

```json
{
  "type": "action",
  "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E",
  "status": "succeeded",
  "at": "2026-12-15T10:05:14Z",
  "receipt": {
    "external_id": "1734260714.000300",
    "ref": "slack:msg:C0123:1734260714.000300",
    "url": "https://acme.slack.com/archives/C0123/p1734260714000300"
  },
  "error": null
}
```

| Status | Meaning | Did anything happen outside? |
| --- | --- | --- |
| `succeeded` | Performed, once. `receipt` SHOULD carry the created item's `ref` and `url` | Yes |
| `failed` | Attempted and definitely did not happen. `error.retryable` hints whether trying again might work | No |
| `rejected` | Refused before attempting: `invalid_payload`, `precondition_failed`, `expired`, `unsupported_precondition`, `unknown_kind` | No |
| `unknown` | The bridge itself cannot tell (the outside call timed out). The app shows it as unknown, and the user checks | Maybe |

- An outcome is final, except that `unknown` MAY later be replaced **once** by `succeeded` or
  `failed`, if the bridge finds out. Any other second outcome for a key is rejected by the
  daemon with `conflict`.
- The same outcome sent again for a key (§17.1's at-least-once) is a duplicate: accepted, and
  it changes nothing.
- When the action created something the bridge will later see as an event (the user's own
  reply), `receipt.ref` lets the daemon recognise that event as the result of this action.

### 12.6 States, as the daemon tracks them (informative)

```
approved ──send──▶ sent ──202──▶ accepted ──outcome──▶ succeeded | failed | rejected | unknown
              │                                                               │
              └─ no answer / 5xx / timeout ─▶ GET /v1/actions/{key}            └─▶ (once) succeeded | failed
                     ├─ 404 → send again, same key
                     ├─ pending → wait for the outcome
                     └─ final → record it
```

If the daemon has had no outcome 15 min after the deadline, it asks with
`GET /v1/actions/{key}`. If that still yields nothing, it records `unknown`.

---

## 13. Requests

### 13.1 What a request is

A request asks a bridge for something its events didn't carry. Requests are **read-only**: a
bridge MUST NOT change anything outside to answer one. They are rare; the daemon sends one only
when an agent or the user needs it.

### 13.2 Answering

1. Accept with `202` within 10 s (§9.6).
2. Push any result **events**, each with `request_id` set. They follow all the rules of §10:
   ids, deduplication, and the rest.
3. Push one **outcome** (§13.3).

A bridge SHOULD answer before `deadline`. After the deadline, the daemon stops waiting; late
results are still accepted and stored. The daemon may also cancel a request (§9.8), which ends
it with a `failed` outcome at once.

### 13.3 The outcome

```json
{
  "type": "request",
  "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q",
  "status": "completed",
  "at": "2026-12-15T10:07:30Z",
  "events": 14,
  "result": null,
  "error": null
}
```

- `status` is `completed` or `failed`.
- `events` is how many events were pushed for this request.
- `result` is set only for kinds whose answer isn't events (§13.4). It is at most 4 MiB.
- A request's outcome is final. The same outcome sent again (equal in JCS, RFC 8785) is a
  duplicate: accepted, and it changes nothing.
- A different second outcome for the same `request_id` is rejected with `conflict`.

### 13.4 Standard request kinds

| Kind | Params | Answer |
| --- | --- | --- |
| `scan` | `{ "scopes": ["…"] }`, or `{}` for all | Scan now, as a normal scan run: events and scan reports (reports carry `request_id`), then the outcome |
| `history` | `{ "scope": "…", "window": { "from": "…", "to": "…" } }` | Scan one past window of one scope, for an import (§11.5): its events and one scan report, then the outcome |
| `thread` | `{ "ref": "<message ref>" }` | Events for the whole conversation the ref belongs to |
| `object` | `{ "ref": "<ref>" }` | `result`: `{ "ref", "title", "url", "text", "text_format", "fields": { … } }`, the current state of a ticket, MR, alert, … |
| `change.diff` | `{ "ref": "<change ref>" }` | `result`: `{ "head_sha", "base_sha", "files": [ { "path", "old_path", "status": "added"\|"modified"\|"deleted"\|"renamed", "diff": "<unified diff>" } ] }` |
| `search` | `{ "query": "…", "scope": "…" or null, "limit": 50 }` | Events matching the query, in the source's own search semantics |
| `test.ping` | `{}` | No events; `result: { "pong": true }`. MUST be supported |

Vendor kinds are `x.<system>.<name>`, with `params_schema` and `result_schema` declared in
hello.

The schemas of the standard kinds are `schemas/request-params/<kind>.json` and, for `object`,
`change.diff` and `test.ping`, `schemas/request-result/<kind>.json`.

---

## 14. Settings schema

A bridge declares its settings as a JSON Schema (draft 2020-12) object, and the app renders a
form from it. Only this subset is rendered:

| Construct | Rendered as |
| --- | --- |
| `type: object` with `properties`, `required` | A form or group; nesting is rendered as sections |
| `type: string` | A text field. `enum` (with optional `x-enum-labels`) gives a dropdown, `format: "multiline"` a text area, `format: "uri"` a URL field, `format: "secret"` a write-only password field (§9.2, §9.3). `minLength`, `maxLength` and `pattern` are checked in the form |
| `type: integer` / `number` | A number field; `minimum`, `maximum`. `x-unit` (a short string such as `"per minute"`) is shown after the field |
| `type: boolean` | A switch |
| `type: array` with `items: { type: string }` | An editable list. With `items.enum`, a multi-select. `uniqueItems`, `minItems`, `maxItems` |
| Annotations | `title` (label), `description` (help text), `default`, `examples` (placeholder), `x-order` (integer, field order), `readOnly` (shown, not editable) |

Anything else (`oneOf`, `$ref`, conditionals, arrays of objects) is shown as a raw JSON editor
for that field. The bridge's own validation on `PUT` is always the authority.

`format: secret` appears only where this subset reaches it: a top-level field or a field of a
plain group. A hello with one anywhere else is refused, at its path.

Example:

```json
{
  "type": "object",
  "required": ["api_token", "my_handle"],
  "properties": {
    "api_token": { "type": "string", "format": "secret", "title": "API token", "x-order": 1 },
    "my_handle": { "type": "string", "title": "Your handle", "examples": ["zzz"], "x-order": 2 },
    "channels": {
      "type": "array", "items": { "type": "string" }, "uniqueItems": true,
      "title": "Channels to watch", "description": "Channel ids, e.g. C0123", "x-order": 3
    },
    "interval_minutes": { "type": "integer", "minimum": 1, "maximum": 120, "default": 5, "title": "Scan every", "x-unit": "minutes", "x-order": 4 }
  }
}
```

---

## 15. Vocabulary

Every kind, of an event, an action or a request, has this form, at most 128 bytes:

```
kind = [a-z][a-z0-9_]* *( "." [a-z0-9_-]+ )   ; e.g. scan, message.dm, x.slack.huddle_started
```

Vendor kinds (§15.4) are `x.<system>.<name>`, with `system` as in §6.1. An event whose kind
breaks this form is rejected alone with `invalid_field` (§8.2).

### 15.1 Event kinds

Bridges SHOULD use these kinds where they fit. The listed `fields` keys are well-known: when a
bridge sends them, they MUST mean this.

**Messages** (`subject`: the thread root). Fields: `reactions` (list), each `name:count`: the
name as `message.react`'s `emoji` takes it, the count a whole number, 1 or more, split at the
last colon (`["rocket:3", "eyes:1"]`).

| Kind | When |
| --- | --- |
| `message.dm` | A direct or group-direct message involving the user |
| `message.mention` | A message that mentions the user (`mentions_me: true`) |
| `message.thread_reply` | A reply in a thread the user started or took part in |
| `message.channel` | Any other message in a watched channel |

**Tickets** (`subject`: the issue). Fields: `status`, `priority`, `issue_type`, `assignee`,
`reporter`, `project`, `summary`, `labels` (list), `due` (date).

| Kind | When | Extra fields |
| --- | --- | --- |
| `ticket.created` | Created in a watched project or queue | |
| `ticket.assigned` | Assigned to the user (or reassigned away: `assignee` says to whom) | `previous_assignee` |
| `ticket.commented` | A comment | |
| `ticket.mentioned` | The user is mentioned in a description or comment | |
| `ticket.transitioned` | Its status changed | `from_status`, `to_status` |
| `ticket.updated` | Other fields changed | `changed` (list of field names) |

**Changes** (merge and pull requests; `subject`: the MR or PR). Fields: `state`
(`opened`/`merged`/`closed`), `draft`, `source_branch`, `target_branch`, `head_sha`, `author`,
`reviewers` (list), `approvals` (number), `approvals_required` (number), `pipeline_status`
(the head pipeline's status in the source's own word, as a pipeline's `status` gives it:
GitLab's `success`, `failed`, `running`…).

| Kind | When |
| --- | --- |
| `change.opened` | Opened (in a watched project, or by the user) |
| `change.review_requested` | The user was asked to review |
| `change.commented` | A comment or discussion note. Fields: `path`, `line` (for inline notes), `side` (`old` for a removed line, whose `path` and `line` are those of the old file; else `new` or absent), `resolved` |
| `change.updated` | New commits (`head_sha`) or a changed description |
| `change.approved` | An approval was given |
| `change.unapproved` | An approval was withdrawn |
| `change.merged` / `change.closed` | Merged or closed |

**Pipelines and deployments**. Fields: `status`, `ref`, `sha`, `failed_jobs` (list),
`environment`, `version`.

| Kind | When |
| --- | --- |
| `pipeline.failed` / `pipeline.succeeded` | A CI pipeline finished (`subject`: the pipeline; `refs` include the MR or commit) |
| `deploy.started` / `deploy.finished` / `deploy.failed` | A deployment, with `environment` and `version` or `sha` |

**Operations**. Fields: `severity` (`critical`/`high`/`medium`/`low`/`info`), `alert_name`,
`count`, `value`, `threshold`, `query`.

| Kind | When |
| --- | --- |
| `alert.fired` / `alert.resolved` | An alert changed state (`subject`: the alert or saved search) |
| `query.threshold_breached` | A watched query crossed its threshold (`value`, `threshold`, `query`) |
| `query.result` | A scheduled query produced a result worth reporting, with the numbers in `fields` |

### 15.2 Action kinds

Standard payloads. The daemon validates proposals against these before the user can approve.
Each has its schema in `schemas/action-payload/<kind>.json`.

| Kind | Payload | Preconditions a bridge may support |
| --- | --- | --- |
| `message.reply` | `{ "in": <message ref>, "text": "…", "text_format": "plain"\|"markdown", "broadcast": false }` | `exists`, `not_replied_since` |
| `message.send` | `{ "to": <channel or user ref>, "text": "…", "text_format": "…" }` | `exists` |
| `message.react` | `{ "on": <message ref>, "emoji": "eyes" }` | `exists` |
| `ticket.comment` | `{ "ticket": <issue ref>, "text": "…", "text_format": "…" }` | `exists`, `ticket_status` |
| `ticket.transition` | `{ "ticket": <issue ref>, "to_status": "In Review", "comment": "…" or null }` | `exists`, `ticket_status` |
| `ticket.assign` | `{ "ticket": <issue ref>, "assignee": <user ref> or "me" }` | `exists`, `ticket_status` |
| `change.comment` | `{ "change": <MR ref>, "text": "…", "in_reply_to": <note ref> or null, "position": null or { "path": "src/x.rs", "line": 118, "side": "new"\|"old" } }` | `change_head_sha`, `exists` |
| `change.approve` | `{ "change": <MR ref> }` | `change_head_sha`, `exists` |
| `change.open` | `{ "project": <project ref>, "source_branch": "fix/retries", "target_branch": "main", "title": "…", "description": "…" or null, "draft": false }`: opens an MR or PR from a branch that is already pushed. `receipt.ref` is the new MR or PR | `exists` |
| `test.echo` | `{ "text": "…" }`: does nothing outside. Its receipt is `{ "external_id": "echo-<n>" }`, where `n` is how many times this key was **executed** (always 1 in a conforming bridge). MUST be supported | none |

`text` is at most 40,000 characters. A bridge whose system allows less rejects the action with
`invalid_payload` and says the limit.

`git.push` is not a bridge action kind. Pushing a commit is a local `git push`, which the
daemon's executor runs itself, as an action of its own with its own approval; a bridge never
declares it, and the daemon refuses a hello that does (`422 invalid_hello`, at
`action_kinds[i].kind`). Its payload is in `schemas/local-action/git.push.json`, apart from the
bridges' payloads.

A push adds one commit to an MR's own source branch, `branch`, moving it from `base` to `new`.
`branch` is the source branch as the MR's bridge reports it, checked when the push is proposed
and again at dispatch; an MR from a fork gets no push. The executor runs
`git push --porcelain --atomic --force-with-lease=refs/heads/<branch>:<base> <remote> <new>:refs/heads/<branch>`.
The lease is a compare-and-swap that refuses a branch no longer at `base`, and the refspec has no
`+`. Just before it pushes, the executor checks that `new`'s only parent is `base` and that the
commit's author, committer and message are the payload's. A branch found elsewhere, or gone, is
the failed precondition `remote_ref_at`, with the sha found there or `null`. A lost answer is
settled by reading the remote's ref, never by pushing again. Its autonomy is *Ask* or *Never*:
never a countdown, never on its own.

It is the person's own `git push`: their global config, credential helper, ssh config and agent,
and their global hooks, which run. It runs with the daemon's environment, minus every `GIT_*`
variable but the transport ones (`GIT_SSH`, `GIT_SSH_COMMAND`, `GIT_SSH_VARIANT`,
`GIT_ASKPASS`, `GIT_PROXY_COMMAND`, `GIT_SSL_CAINFO`, `GIT_SSL_CAPATH`), plus
`GIT_TERMINAL_PROMPT=0`, with stdin null and no tty. The daemon runs as a user service, so that
environment is the session's (the systemd user manager's or launchd's), not a terminal's: with no
ssh agent reachable there, the push fails with git's own words. That environment is
`git.push`'s alone: every other `git` the daemon or its agents run has a cleared environment
with `PATH` only. A hook's refusal fails it too. At the executor's deadline (120 s) git's group
is killed and the push is lost: reading the remote's ref settles it. A push is never retried.

### 15.3 Request kinds

See §13.4.

### 15.4 Vendor extensions

Kinds a system needs beyond these are named `x.<system>.<name>`: `x.slack.huddle_started`,
`x.jira.sprint_started`, `x.splunk.notable`.

- Vendor action kinds MUST declare a `payload_schema` in hello. The app shows their payload as
  labelled fields.
- Vendor request kinds SHOULD declare `params_schema` and `result_schema`.

### 15.5 Unknown kinds

- An **event** of a kind the daemon doesn't know is stored and searchable, and shown
  generically. It is never dropped. The hello response warns once.
- An **action** or **request** of a kind the bridge doesn't know is refused with
  `422 unknown_kind`. The daemon only sends kinds the bridge declared.

---

## 16. Errors

### 16.1 The error body

Every `4xx` and `5xx` response, in both directions, has this body:

```json
{ "error": { "code": "invalid_field", "message": "occurred_at is not RFC 3339", "field": "occurred_at", "retryable": false } }
```

`code` and `message` are required. `field` points at the problem where there is one, and
`retryable` defaults by code (below). `found` is what a failed precondition found (§12.4),
ignored with any other code. A `422` may also carry `problems: [{ path, message }]`
inside `error`, one for each thing found wrong:

```json
{ "error": { "code": "invalid_hello", "message": "2 problems", "problems": [
  { "path": "scopes[1].id", "message": "channel:C0123 is declared twice" },
  { "path": "action_kinds", "message": "test.echo must be declared" } ] } }
```

The same `error` object, with or without `problems`, is what a batch response puts in each
`rejected` item (§8.2), and what scan reports and outcomes carry.

### 16.2 Codes

| Code | HTTP | Retryable | Meaning |
| --- | --- | --- | --- |
| `invalid_json` | 400 | no | The body isn't JSON, or isn't the expected shape |
| `unauthorized` | 401 | no | Missing or wrong token |
| `not_found` | 404 | no | No such endpoint, key or request |
| `conflict` | 409 | no | A revision or idempotency-key conflict |
| `hello_required` | 409 | yes, after hello | A push before an accepted hello |
| `too_large` | 413 | no | A body or item over the limits (§18) |
| `invalid_hello` | 422 | no | §8.1 |
| `invalid_field` | 422 | no | One field is wrong (per item, in batch responses) |
| `invalid_settings` | 422 | no | §9.3 |
| `invalid_payload`, `invalid_params` | 422 | no | Doesn't match the schema |
| `unknown_kind` | 422 | no | §15.5 |
| `unsupported_precondition` | 422 | no | §12.4 |
| `precondition_failed` | (outcome) | no | §12.4 |
| `expired` | 422 / outcome | no | §12.3 |
| `rate_limited` | 429 | yes | Slow down; `Retry-After` (seconds) SHOULD be sent |
| `unavailable` | 503 | yes | Temporarily can't serve (starting, migrating, the source is down) |
| `upstream_error` | outcome | per case | The outside system refused or failed |
| `internal` | 500 | yes | A bug on the answering side |

New codes may appear within v1. An unknown code is treated by its HTTP status: `5xx` and `429`
are retryable, other `4xx` are not.

---

## 17. Delivery, retries and timeouts

### 17.1 Bridge → daemon pushes

- **At least once.** A bridge MUST retry a push until it gets `200` or `204`, or a
  non-retryable `4xx`.
- Backoff: 1 s, 2 s, 4 s, … up to 60 s, with ±20 % jitter. `Retry-After` wins when present.
- On `401`: stop pushing, set its own state to `error`, and retry every 60 s, since the user may
  fix the token.
- A bridge SHOULD keep unsent events in a durable outbox (e.g. in `ARMAGEDDON_STATE_DIR`), so a
  restart loses nothing. If it doesn't, it MUST NOT report a window `complete` whose events it
  could have lost (§11.2).
- Order of pushes: events first, then the scan report that covers them, then any outcome that
  depends on them.

### 17.2 Daemon → bridge calls

| Call | On a network error, timeout or `5xx` |
| --- | --- |
| `POST /v1/actions` | Never assumed lost. The daemon asks `GET /v1/actions/{key}`: `404` → sends again with the **same key**; `pending` or `final` → follows that. Up to 5 attempts over 10 min, then `unknown`, unless no attempt ever connected: then nothing was sent, and it is tried again until its deadline |
| `POST /v1/requests` | Retried with the same `request_id`, up to 3 times (4 calls in all), then `failed` |
| `DELETE /v1/requests/{request_id}` | Safe to send again. A cancel that never arrives costs nothing but time: the request ends by its deadline |
| `GET /v1/health` | Counted toward `unreachable` (§9.1) |
| `GET` and `PUT /v1/settings` | Shown to the user as failed; never retried automatically |

### 17.3 Timeouts

| What | Limit |
| --- | --- |
| Connecting, either way | 2 s |
| A bridge answering any daemon call | 10 s |
| `GET /v1/health` | 2 s |
| The daemon answering a push | 30 s |

---

## 18. Limits

| Item | Limit |
| --- | --- |
| Push body (after decompression) | 8 MiB |
| Daemon → bridge body | 1 MiB |
| A bridge's answer to a daemon call | 1 MiB; 5 MiB for `POST /v1/requests` |
| Events per batch | 500 |
| Scan reports or outcomes per batch | 100 |
| `text` | 64 KiB |
| `context` | 20 entries, 8 KiB of text each |
| `refs` | 50 |
| `fields` | 50 keys; strings at most 4 KiB; lists at most 100 items |
| `attachments` | 20 |
| `raw` | 256 KiB |
| Ids and refs | 512 bytes |
| Scopes per bridge | 200 |
| Event, action and request kinds per bridge | 100 of each |
| Preconditions per action kind | 20 |
| A hello's names, labels, kinds and versions | 100 characters |
| A hello's, status's or health's `message` | 300 characters (status's and health's are cut) |
| A hello's schemas together | 256 KiB |
| Request `result` | 4 MiB |
| Window of one `history` request | The bridge's `limits.history_seconds`; a day when absent |
| Action `text` | 40,000 characters |
| Idempotency keys remembered by a bridge | 7 days at least |

An item over a per-item limit is rejected alone (`too_large`). A body over the body limit is
rejected whole (`413`).

---

## 19. Security considerations

- **Loopback and tokens.** Both sides listen only on loopback, and every call carries the
  bridge's secret. Other users' processes cannot talk to either side. The user's own processes
  could read a command-mode bridge's environment; that is accepted, because everything runs as
  the user.
- **Untrusted content.** Everything in an event (text, titles, fields, raw) comes from other
  people and is **data**. The daemon never treats it as instructions, for its agents or for
  itself. A bridge SHOULD treat it the same way.
- **URLs.** The daemon renders only `http` and `https` URLs as links, and shows the host.
- **No secrets in content.** A bridge MUST NOT put credentials in events, `raw`, scan reports,
  outcomes, status messages or logs. It SHOULD redact credential-looking strings it passes
  along from the source.
- **The approval boundary.** The daemon sends an action only after the user approved that exact
  kind, payload and preconditions. Nothing else a bridge receives can cause an outside write:
  requests are read-only (§13.1), settings are configuration, and health is health. A bridge
  MUST NOT write to the outside system on its own initiative. Its job is to report.
- **Secrets in settings.** Secret setting values travel once, from the app through the daemon
  to the bridge, in `PUT /v1/settings`. The daemon does not store them. A bridge stores them as
  it sees fit (preferably the OS keyring) and never returns them.

---

## 20. Conformance

### 20.1 What a conforming bridge does

1. Serves §9 on loopback, checks the token on every call, and answers within the timeouts.
2. Sends a valid hello at start (also when unconfigured) and after every change.
3. Uses stable, source-derived ids (§6.2) and canonical refs (§6.1).
4. Pushes events at least once, and their scan report only after they were delivered.
5. Sends a truthful scan report for every scope in every run.
6. Performs actions exactly as sent, at most once per key, never after the deadline. It checks
   declared preconditions, refuses undeclared ones, and remembers keys for 7 days.
7. Answers requests without changing anything outside, and stops one that is cancelled.
8. Never returns secrets, and never writes on its own initiative.
9. Implements `test.echo` and `test.ping`.

### 20.2 `armctl bridge check`

The checker plays the daemon: it serves the §8 endpoints on a port of its own and drives the
bridge through the protocol.

- `armctl bridge check --command "<program> <args…>"` starts the bridge with the checker's URL
  and a test token, in the environment the daemon gives a bridge (§7.2). The command is split as
  a shell splits words, so quotes and backslashes keep spaces in a path.
- `armctl bridge check --url <base_url>` checks a URL-mode bridge, started with the five
  variables the checker prints first (§7.2), its state in the checker's folder; the bridge is
  left running when the checker ends.
- `--settings <file>`, a JSON object `{"values": {…}, "secrets": {…}}`, is what check 4's
  successful `PUT` sets, so a bridge that needs settings is configured for checks 12 and 13.
  Without it, the `PUT` sends back the values `GET` gave, with a test secret.

| # | Check |
| --- | --- |
| 1 | Hello arrives within 30 s, is valid, and its `base_url` answers |
| 2 | Calls without a token, or with a wrong one, get `401` |
| 3 | Health answers within 2 s, with a valid state |
| 4 | Settings: `GET` withholds secrets; `PUT` sets a secret, which shows in `secrets_set` and not in `values`; a stale `base_revision` gets `409`; an invalid value gets `422` with a `path`; a new hello follows a successful `PUT` |
| 5 | `test.ping` request: `202`, then an outcome with `result.pong` |
| 6 | `test.echo`, sent **twice with the same key** (and once more after waiting for the outcome): one execution (`echo-1`); identical answers |
| 7 | The same key with a different payload gets `409` |
| 8 | An action whose deadline has passed gets `422 expired` |
| 9 | An action with an undeclared precondition gets `422 unsupported_precondition` |
| 10 | `GET /v1/actions/{key}` for a key never sent gets `404` |
| 11 | Unknown fields in every call are ignored |
| 12 | A `scan` request (if the bridge is configured): events and scan reports arrive, every declared scope is reported, each report comes after its events, and every event validates against §10 |
| 13 | **Stable ids**: a second `scan` of the same window gives the same ids for the same happenings, with no spurious edits |
| 14 | Retry behaviour: the checker answers some pushes with `503` and `429`, and the bridge retries with backoff and loses nothing |
| 15 | `POST /v1/check`: requires auth (`401` without/wrong token), answers `200 ok` for empty preconditions, answers `200 unsupported` for an unknown precondition, and any `hello.preconditions` objects are valid |

- **1**: "valid" is what the daemon accepts: the checker runs the daemon's own check of a
  hello (§8.1), schemas and patterns included.
- **4**: after a successful `PUT`, a scan report for a scope that only the new hello declares
  must not come before that hello.
- **7**: the same action sent again with its object keys in another order is the same action,
  and gets no `409`.
- **12, 13**: an event belongs to the report with its `scan_id`; one without a `scan_id` belongs
  to the next report of its scope. Check 13 compares every two `complete` reports of a scope
  whose windows overlap, across the run: the events in the overlap must have the same ids, with
  the same `text`, `title` and `deleted`.

Checks 12 and 13 read the real outside system but never write to it. The checker sends no
action except `test.echo`. It ends with a report: each check passed, failed (with what it
saw) or not run (with why).

---

## 21. Walkthroughs

### 21.1 First start of a new Slack bridge

1. The user adds a command-mode bridge `slack`. The daemon starts it with `ARMAGEDDON_*` set.
2. The bridge has no settings yet. It binds `127.0.0.1:0`, gets port 47900, and sends hello
   with `state: "needs_settings"`, `message: "Set an API token and your handle"`, its
   `settings_schema`, and `scopes: []`.
3. The app shows the form. The user fills it in. The daemon sends `PUT /v1/settings` with the
   token in `secrets`, and the bridge answers `{ "revision": "r1", "restart_required": false }`.
4. The bridge sends hello again with `state: "ok"` and two scopes, `channel:C0123` and
   `mentions`, each with `interval_seconds: 300`.

### 21.2 A scan run

1. At 10:00 the bridge examines `[09:50, 10:00)` for both scopes. The windows overlap the
   previous run's by 5 minutes.
2. It finds 3 messages. It sends `POST /v1/events` with all 3. The daemon answers
   `accepted: 1, duplicates: 2`: two came from the overlap.
3. It sends `POST /v1/scans` with two reports, both `complete`.
4. The daemon's triage sees `message.mention` from dana about `jira:issue:PAY-42`, links it to
   the workstream for PAY-42, and an agent drafts a reply. A proposal appears: "Reply in thread
   — Posts as @zzz in #team-payments".

### 21.3 The user approves the reply

1. The daemon sends `POST /v1/actions` with key `act_01JFAX3K…`, `kind: message.reply`, the
   approved text, `preconditions: { "not_replied_since": "2026-12-15T10:00:00Z" }` and a
   15-minute deadline.
2. The bridge answers `202`. It checks that the user hasn't replied in the thread since 10:00,
   and posts the text as given.
3. It pushes an outcome: `succeeded`, receipt `ref: slack:msg:C0123:1734260714.000300`.
4. At the next scan, the bridge reports that message as a `message.thread_reply` with
   `actor.is_me: true`. The daemon matches it to the receipt's ref and shows it as the result of
   the action, not as new input.

### 21.4 The connection drops mid-action

1. The daemon sends `POST /v1/actions` and the connection resets. It cannot know whether the
   bridge got the action.
2. It asks `GET /v1/actions/act_01JFAX3K…`.
   - `404`: the bridge never got it. The daemon sends it again with the same key.
   - `pending`: the daemon waits for the outcome push.
   - `final`: the daemon records the outcome it gets.
3. Nothing is posted twice: the key guarantees it.

### 21.5 An agent needs the whole thread

1. An agent working on the PAY-42 reply wants the full conversation. It asks the daemon, and
   the daemon sends `POST /v1/requests` with `kind: thread`, the thread's ref, and a 10-minute
   deadline.
2. The bridge answers `202`. It fetches the thread and pushes its messages as events with
   `request_id` set. Most are duplicates the daemon already has.
3. It pushes the outcome `completed, events: 23`. The daemon wakes the agent with the
   conversation.

### 21.6 The laptop slept overnight

1. Both sides stop at 19:00 and wake at 08:30.
2. The bridge resumes scanning from its last complete window (`18:55`), in steps, up to now. It
   pushes events, then a `complete` report per step.
3. Until those reports arrive, the Bridges tab shows `slack` as stale since 19:10. Then the gap
   closes, and the morning briefing says what arrived overnight.
