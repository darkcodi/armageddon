# Schemas of the bridge protocol, v1

JSON Schemas (draft 2020-12) for every message of [SPEC.md](../SPEC.md) that crosses the wire.
They are generated from the types in `crates/proto` by `cargo xtask schemas`: don't edit them by
hand. CI fails when they are out of date. A disagreement between a schema and SPEC.md is a bug
in one of them.

Each file stands alone, with its own `$defs` and no reference outside itself, so any validator
can use it without a resolver.

| File | SPEC | What it is |
| --- | --- | --- |
| [`hello.json`](hello.json) | §8.1 | `POST /v1/hello`: the request |
| [`hello-response.json`](hello-response.json) | §8.1 | `POST /v1/hello`: the response |
| [`events-push.json`](events-push.json) | §8.2 | `POST /v1/events`: the request |
| [`events-response.json`](events-response.json) | §8.2 | `POST /v1/events`: the response |
| [`scans-push.json`](scans-push.json) | §8.3 | `POST /v1/scans`: the request |
| [`scans-response.json`](scans-response.json) | §8.3 | `POST /v1/scans`: the response |
| [`outcomes-push.json`](outcomes-push.json) | §8.4 | `POST /v1/outcomes`: the request |
| [`outcomes-response.json`](outcomes-response.json) | §8.4 | `POST /v1/outcomes`: the response |
| [`status.json`](status.json) | §8.5 | `POST /v1/status`: the request |
| [`coverage-response.json`](coverage-response.json) | §8.6 | `GET /v1/coverage`: the response |
| [`health-response.json`](health-response.json) | §9.1 | `GET /v1/health`: the response |
| [`settings-response.json`](settings-response.json) | §9.2 | `GET /v1/settings`: the response |
| [`settings-put.json`](settings-put.json) | §9.3 | `PUT /v1/settings`: the request |
| [`settings-put-response.json`](settings-put-response.json) | §9.3 | `PUT /v1/settings`: the response |
| [`action.json`](action.json) | §9.4, §12 | `POST /v1/actions`: the request |
| [`action-reply.json`](action-reply.json) | §9.4, §9.5 | `POST /v1/actions` and `GET /v1/actions/{idempotency_key}`: the response |
| [`request.json`](request.json) | §9.6, §13 | `POST /v1/requests`: the request |
| [`request-reply.json`](request-reply.json) | §9.6 | `POST /v1/requests`: the response |
| [`check-request.json`](check-request.json) | §9.7, §12.4 | `POST /v1/check`: the request |
| [`check-response.json`](check-response.json) | §9.7, §12.4 | `POST /v1/check`: the response |
| [`event.json`](event.json) | §10.1 | An event |
| [`scan-report.json`](scan-report.json) | §11.1 | A scan report |
| [`outcome.json`](outcome.json) | §12.5, §13.3 | The outcome of an action or a request |
| [`error.json`](error.json) | §16.1 | The body of every `4xx` and `5xx` response |
| [`action-payload/message.reply.json`](action-payload/message.reply.json) | §15.2 | The payload of a `message.reply` action |
| [`action-payload/message.send.json`](action-payload/message.send.json) | §15.2 | The payload of a `message.send` action |
| [`action-payload/message.react.json`](action-payload/message.react.json) | §15.2 | The payload of a `message.react` action |
| [`action-payload/ticket.comment.json`](action-payload/ticket.comment.json) | §15.2 | The payload of a `ticket.comment` action |
| [`action-payload/ticket.transition.json`](action-payload/ticket.transition.json) | §15.2 | The payload of a `ticket.transition` action |
| [`action-payload/ticket.assign.json`](action-payload/ticket.assign.json) | §15.2 | The payload of a `ticket.assign` action |
| [`action-payload/change.comment.json`](action-payload/change.comment.json) | §15.2 | The payload of a `change.comment` action |
| [`action-payload/change.approve.json`](action-payload/change.approve.json) | §15.2 | The payload of a `change.approve` action |
| [`action-payload/change.open.json`](action-payload/change.open.json) | §15.2 | The payload of a `change.open` action |
| [`action-payload/test.echo.json`](action-payload/test.echo.json) | §15.2 | The payload of a `test.echo` action |
| [`request-params/scan.json`](request-params/scan.json) | §13.4 | The params of a `scan` request |
| [`request-params/history.json`](request-params/history.json) | §13.4 | The params of a `history` request |
| [`request-params/thread.json`](request-params/thread.json) | §13.4 | The params of a `thread` request |
| [`request-params/object.json`](request-params/object.json) | §13.4 | The params of an `object` request |
| [`request-params/change.diff.json`](request-params/change.diff.json) | §13.4 | The params of a `change.diff` request |
| [`request-params/search.json`](request-params/search.json) | §13.4 | The params of a `search` request |
| [`request-params/test.ping.json`](request-params/test.ping.json) | §13.4 | The params of a `test.ping` request |
| [`request-result/object.json`](request-result/object.json) | §13.4 | The result of an `object` request |
| [`request-result/change.diff.json`](request-result/change.diff.json) | §13.4 | The result of a `change.diff` request |
| [`request-result/test.ping.json`](request-result/test.ping.json) | §13.4 | The result of a `test.ping` request |
| [`local-action/git.push.json`](local-action/git.push.json) | §15.2 | The payload of the daemon's own git.push action: run by its executor, never sent to a bridge |

## What the schemas don't say

- **Lengths in bytes.** SPEC's limits on text are in bytes of UTF-8 (§18), but JSON Schema's
  `maxLength` counts characters. So a schema accepts some texts the daemon refuses as
  `too_large`. Each such field states its limit in bytes in its description.
- **Rules across fields or items**, which SPEC states and the daemon checks: §8.1's checks of a
  hello (scope ids unique, `test.echo` and `test.ping` declared, a vendor action kind with a
  `payload_schema`, …), §10.1's scope rule, a scan report's `error` unless it is `complete`, and
  others.
- **`settings_schema`** is any object here. The daemon checks it against §14's subset, and
  `armctl bridge check` shows the problems.
- **Unknown fields** are allowed everywhere: no schema forbids them, and a reader ignores them
  (§3). A newer minor version only adds. A proposal's payload of a standard kind, or of the
  daemon's own (`local-action/`), is the exception: the daemon refuses a field its schema
  doesn't name.
- **Body sizes** are limited too: 8 MiB for a push, 1 MiB for a call (§18).
