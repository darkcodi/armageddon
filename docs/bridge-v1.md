# Using v1 bridges in the desktop

Run `cargo run --locked` and open **Settings → Bridges → Bridge Protocol v1**. The embedded coordinator handles the [v0.3 wire protocol](../protocol/v1/SPEC.md). Leave port 47821 free on 127.0.0.1. The app starts the listener when a registered bridge is enabled. The demo stays offline.

## Connect a bridge

- **Bundled provider** — Choose GitLab, Jira, Sentry, Slack or Splunk. Give the connection a name and select **Register bridge**. The desktop launches the provider in a separate process. Once it announces its settings, fill in the form and save. Slack uses the local Claude Code Slack integration.
- **Local command** — Enter an absolute executable path and optional arguments. Quote paths with spaces. The desktop starts the program directly, supplies the five [command environment variables](../protocol/v1/SPEC.md#72-command-mode) and gives the bridge its own state directory. For a small example, build [Echoes](../crates/bridge/examples/echoes.rs) with `cargo build --locked -p armageddon-bridge --example echoes` and register the absolute path to `target/debug/examples/echoes`.
- **Loopback URL** — Enter the bridge's fixed HTTP address, for example `http://127.0.0.1:49000`. Copy the token before registering. Set up the external program with this token, the bridge ID shown in **Settings**, the coordinator URL `http://127.0.0.1:47821` and protocol 1. Have it send a hello with the registered base URL. The external process is yours to start and stop.

Use **Coverage** to inspect completed windows and gaps. Review the bridge's actions and requests before changing permissions. Pausing stops a managed child and blocks incoming deliveries. Disconnecting removes the registration. To replace a bearer token, disconnect and register again.

## Compatibility

Existing direct v0.4 connections continue to work. The desktop does not import the old daemon database or reactivate archived commands. Pause any duplicate connection before enabling the same source through v1.

The desktop uses the current Lead proposal and approval flow for capabilities announced in hello. The old daemon and CLI are unnecessary. Reads and actions require a connected account and an event in the workstream. Actions whose required evidence cannot be constructed are blocked. After a lost receipt, the coordinator looks up the original action key. Verify any unresolved action at the destination before starting another one.

The settings form supports top-level secrets, strings, lists and switches, with JSON for more complex values. Keep secrets in dedicated secret fields. Bridges with nested secrets may require configuration outside the desktop. See [Security](../SECURITY.md) before registering a third-party program.
