# Armageddon

**A Slack ping. A Sentry spike. One investigation.**

Group related activity from Slack, Sentry, GitLab, Jira, and Splunk into workstreams on your desktop. Claude Code agents investigate and draft replies or patches for your review.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/workstream-dark.png">
  <img src="docs/workstream.png" alt="Armageddon tracing checkout timeouts to a retry change and proposing a Slack reply for approval">
</picture>

## Try it offline

With stable Rust on Linux or macOS, run the demo. No accounts needed.

```sh
cargo run --locked -- --demo
```

For your own workspace, install Claude Code and sign in. If you use `CLAUDE_CONFIG_DIR`, launch Armageddon with the same absolute path. Run `cargo run --locked` and connect a source in **Settings → Bridges**. Slack uses your existing Claude Code MCP connection.

While the app is open, Claude automatically sorts incoming events and responds in workstreams. This includes pending events and queued tasks in existing workspaces, even if analysis was previously off. New workspaces use a $1 limit per turn. Existing workspaces keep their saved limit. See [Security](SECURITY.md) for data sharing and approvals.

The Lead can delegate named tasks to generic subagents and follow up in their saved sessions. Use **Workstream settings → Grant folder access** for live folders, including non-Git directories. Configure Claude Code’s native tools and trusted MCP servers in **Settings → MCP & Tools**. Read, Grep and Glob can inspect files outside write grants. Edit, Write and sandboxed Bash can change your working files directly. See [Claude Code sessions, access and approvals](docs/claude-code.md).

## Bridge Protocol v1

Open **Settings → Bridges → Bridge Protocol v1** in the live desktop to run the v0.3 GitLab, Jira, Sentry, Slack or Splunk bridge, start a custom command, or connect an independently running bridge over loopback HTTP. Existing direct connections stay in place. See [using v1 bridges](docs/bridge-v1.md), the [wire protocol](protocol/v1/SPEC.md) and the [Rust SDK example](crates/bridge/examples/echoes.rs).

## Install

- **Linux** — `cargo xtask install` installs to `~/.local`. Use `--prefix DIR` to change it.
- **macOS** — `cargo xtask bundle --release` builds `target/release/Armageddon.app`.
