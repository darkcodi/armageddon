# Armageddon

**A Slack ping. A Sentry spike. One investigation.**

Group related activity from Slack, Sentry, GitLab, Jira, and Splunk into workstreams on your desktop. Optional Claude Code agents investigate and draft replies or patches for your review.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/workstream-dark.png">
  <img src="docs/workstream.png" alt="Armageddon tracing checkout timeouts to a retry change and proposing a Slack reply for approval">
</picture>

## Try it offline

With stable Rust on Linux or macOS, run the demo. No accounts needed.

```sh
cargo run --locked -- --demo
```

For your own workspace, run `cargo run --locked` and connect a source in **Settings → Bridges**. Slack uses your existing Claude Code MCP connection.

## Install

- **Linux** — `cargo xtask install` installs to `~/.local`. Use `--prefix DIR` to change it.
- **macOS** — `cargo xtask bundle --release` builds `target/release/Armageddon.app`.
