# Armageddon

**Agents prepare. You decide.**

Armageddon is an engineering assistant that monitors your tools and acts on your behalf. While you work on a feature, it can investigate a production alert, prepare a fix, update a ticket, and reply to your team.

**You stay in control.** By default, agents ask before posting replies or changing tickets. Review proposals in one inbox or let agents handle routine actions automatically. Git pushes always need your approval.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/proposals-dark.png">
  <img src="docs/proposals.png" alt="Proposals from multiple workstreams awaiting review, including a new investigation, a Git push, and a reply.">
</picture>

## How it works

1. **Bridges collect events automatically** while the app is open. Use the built-in bridges for GitLab, Jira, Sentry, Slack, and Splunk, or [connect your own](docs/bridge-v1.md).

2. **Armageddon links related events to workstreams.** A timeout alert, a log entry, and a teammate’s message can all land in the same checkout investigation. Armageddon can also propose a new workstream for your approval.

3. **Each workstream has a Lead.** When new events arrive, this Claude Code agent picks up where it left off. It follows your guidelines, delegates tasks to subagents, and proposes what to do next. When it needs you while the window is in the background, you get a notification.

<details>
<summary>Inside a workstream</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/workstream-dark.png">
  <img src="docs/workstream.png" alt="Two subagents traced and fixed a checkout timeout. The Lead proposes a reply you can edit, approve, or reject.">
</picture>

</details>

## Try the demo

Run it offline with Rust. No sign-in required.

```sh
cargo run --locked -- --demo
```

To use your own tools, sign in to [Claude Code](docs/claude-code.md), run `cargo run --locked`, and open **Settings → Bridges**. On macOS, notifications only work in the app that `cargo xtask bundle --release` builds. See [data sharing and approvals](SECURITY.md).

### macOS Keychain prompts across rebuilds

Ad-hoc signed builds change code hash on every compile, which makes macOS Keychain re-prompt for access. To keep **Always Allow** across rebuilds:

1. Open **Keychain Access** → **Certificate Assistant** → **Create a Certificate…**
2. Name it e.g. `Armageddon Dev`, choose **Identity Type: Self Signed Root**, and **Certificate Type: Code Signing**.
3. Set `export ARMAGEDDON_CODESIGN_IDENTITY="Armageddon Dev"` in your shell profile (or pass `--sign "Armageddon Dev"`).
4. Run `cargo xtask run` or `cargo xtask bundle` (with `--release` if desired). After clicking **Always Allow** once, subsequent rebuilds will not prompt again.
