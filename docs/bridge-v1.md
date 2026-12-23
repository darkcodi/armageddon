# Connecting bridges

Open **Settings → Bridges**. Armageddon runs each enabled built-in bridge in a separate process and manages its lifetime. The offline demo simulates connections without starting any bridges.

## Built-in bridges

Choose GitLab, Slack, Jira, Sentry or Splunk. Fill in the provider's settings, choose what to watch and select **Connect and scan**. You can change the connection name during setup under **Advanced settings**.

- **GitLab** watches your merge requests and reviews. Add project paths such as `group/project` for additional activity.
- **Slack** uses the Slack connector in Claude Code. Choose mentions, direct messages or channel IDs. Advanced settings let you specify the Claude Code executable.
- **Jira** needs your Jira Cloud site, Atlassian email and API token. Add project keys to follow activity beyond assigned and watched issues.
- **Sentry** takes the server address and organization slug separately. You can limit projects to specific environments under Advanced settings.
- **Splunk** can watch named searches and triggered alerts. Use **Add search** to enter a name and an SPL query, or enter alert owners. Advanced settings let you limit lines per scan or report counts outside a range.

Use **Coverage** to inspect scans and gaps. **Settings** edits the connection. Review **Actions** and **Requests** before changing permissions. Saving settings resets permissions and invalidates pending approvals. Pausing stops a managed process and blocks incoming deliveries.

A bridge that cannot sign in, for example without a network, keeps its places, permissions and pending approvals. You can approve a draft that it would send, or that cites one of its items, once it is back. Until then, **Countdown** and **Always allow** leave such drafts for your review. Once it signs in, it catches up on everything since its last complete scan. When an update changes what an action does, its pending approvals are invalidated, and it goes back to **Ask** unless you set it to **Never**.

## Existing connections

Previously registered bridges keep their settings. If you have several connections for one service, select **Manage** on its row to see them.

Direct connections from earlier v0.4 builds start paused. Select **Reconnect** to review the existing settings, then **Reconnect and scan** to run the bridge in a separate process. Pause any other active bridge for that provider first. A saved provider token can carry over for the same destination. Slack uses Claude Code in place of old Slack tokens.

The replacement starts with new scan coverage and **Ask** permissions. Previous events and their workstream links remain available as history. Pending approvals for the old connection are invalidated. The desktop does not import the old daemon database or reactivate archived commands.

## Custom bridges

Select **Custom bridge** and choose how to run it. Only connect trusted programs. See [Security](../SECURITY.md).

- **Start a program** — Enter an absolute executable path and optional arguments. Quote paths with spaces. Armageddon starts the program directly, supplies the [command environment variables](../protocol/v1/SPEC.md#72-command-mode) and gives the bridge its own state directory. For an example, build [Echoes](../crates/bridge/examples/echoes.rs) with `cargo build --locked -p armageddon-bridge --example echoes` and enter the absolute path to `target/debug/examples/echoes`. The program ends with the app. After a crash, the next start first ends the copy that still runs: `SIGTERM`, and `SIGKILL` after 10 seconds.
- **Connect to a running bridge** — You start and stop the program on this computer. Provide its local HTTP address, such as `http://127.0.0.1:49000`. Copy the token before connecting. Configure the program with the token, the bridge ID shown in **Settings**, coordinator address `http://127.0.0.1:47821` and protocol 1. Its hello must announce the same base URL. Disconnect and reconnect to replace the bridge token.

Custom settings support top-level secrets, strings, lists and switches, with JSON for more complex values. Keep secrets in dedicated secret fields. Bridges with nested secrets may require configuration outside the desktop.

## Protocol and approvals

The embedded coordinator handles the [v0.3 wire protocol](../protocol/v1/SPEC.md). Leave port 47821 free on 127.0.0.1. The app starts the listener when a registered bridge is enabled.

Reads and actions require a connected account. Agents name a stored event, or any item of the bridge by its [reference](../protocol/v1/SPEC.md#61-refs). An action on an item that isn't linked to the workstream always waits for your approval. So does one that replaces an outdated or withdrawn draft, or that repeats what was already sent. The desktop blocks actions when it cannot verify the required evidence. When a condition no longer holds, such as the commit a comment was written for, the draft becomes **Outdated** and the Lead is asked to review it. For any other refusal, the card shows the bridge's message. After a lost receipt, the coordinator looks up the original action key. Verify any unresolved action at the destination before starting another one.

A draft is for the commit or status that its agent was told last, by an event or by the answer to a lookup. If the app has read a newer one by then, the agent hears of it and has to propose again. An approval or a comment on a line also needs a lookup of that commit, with `object` or `change.diff`. If the bridge gives no `head_sha` there, such a draft waits for you at any permission.

An inline comment or reply shows the relevant lines from a matching diff. If those lines are missing, the card requests `change.diff` under the bridge’s **Requests** permission. **Always allow** loads it automatically, **Ask** shows **Load diff**, and **Never** skips the request. If the bridge returns a different commit from the one the draft targets, the card hides the code. This preview stays in memory and doesn't count as an agent lookup.
