# Offline demo

Run `cargo run --locked -- --demo` or launch `armageddon --demo`. Look for **Demo** in the sidebar and **Offline demo** in the window title.

The demo uses the same screens and commands as a live workspace. Its in-memory backend starts with the original Acme session and discards changes when you close the window. It never opens your profile, accesses the credential store, starts Claude Code or runs external tools. Replies and scans are simulated. Approving a message or push records a simulated result without sending anything.

## Walkthrough

1. **Checkout timeouts** opens with a Slack reply ready for review. Edit it, save the draft, then open **Proposals → Reply in a thread**. Approve or reject the draft and return to the conversation to see the result. Scroll up to inspect the events that woke the Lead and expand the Investigator and Coder tasks.
2. Open **The Sorting Hat**. The session starts two minutes after the last batch. Choose **Sort now** or wait three minutes, even on another page. The GitLab comment goes to **Webhook retries** and the Slack report to **Checkout timeouts**. Assign either event manually before the batch to override that decision.
3. In **Proposals**, open **Create workstream** for the invoice PDF failures. Choose **Approve** to create a workstream or **Merge into…** to link the Sentry evidence to an existing one. You can also review the proposed GitLab push, archive Search relevance or compare the billing guidelines.
4. In **Events**, expand a delivery to inspect its contents. Use the workstream menu to move or unlink it. The **Unlinked** menu lets you **Send to Sorting Hat**. A manually removed link stays excluded from automatic sorting.
5. Open **SDK release 2.4**. Scroll through the morning’s checks and select a wake to inspect the original evidence. **Events** in the header shows all 16 linked deliveries. Use **+** in the composer to reference an event in a message. The Lead gives a scripted reply.
6. In **Settings → Bridges**, open **Splunk → Coverage** and try **Scan now** to see simulated scan recovery. Try adding a GitLab watch such as `acme/web` on a new line under **Settings**. Tokens are disabled and custom executables never run.
7. In **MCP & Tools**, try **Refresh** to discover a sample server. Switching off automatic analysis pauses simulated replies and sorting. The budget setting has no cost in the demo.
8. Under **Guidelines**, edit the billing instruction. The pending update in **Billing exports** becomes outdated and cannot overwrite the change.

## Preview index

Run `cargo run --locked -- --previews` from the repository root to generate the images below in `previews/`. The headless renderer uses the same desktop UI and demo data in both themes.

| View | Light | Dark |
| --- | --- | --- |
| The Sorting Hat | [View](../previews/sorting-hat.png) | [View](../previews/sorting-hat-dark.png) |
| Lead conversation | [View](../previews/workstream.png) | [View](../previews/workstream-dark.png) |
| Long conversation | [View](../previews/sdk-release.png) | [View](../previews/sdk-release-dark.png) |
| Linked events | [View](../previews/linked-events.png) | [View](../previews/linked-events-dark.png) |
| Subagents | [View](../previews/agents.png) | [View](../previews/agents-dark.png) |
| Message context | [View](../previews/reference.png) | [View](../previews/reference-dark.png) |
| Draft editor | [View](../previews/edit.png) | [View](../previews/edit-dark.png) |
| Review queue | [View](../previews/proposals.png) | [View](../previews/proposals-dark.png) |
| Repository push | [View](../previews/push.png) | [View](../previews/push-dark.png) |
| New guideline proposal | [View](../previews/guideline-proposal.png) | [View](../previews/guideline-proposal-dark.png) |
| Guideline comparison | [View](../previews/guideline-update.png) | [View](../previews/guideline-update-dark.png) |
| Events | [View](../previews/events.png) | [View](../previews/events-dark.png) |
| Reassign an event | [View](../previews/relink.png) | [View](../previews/relink-dark.png) |
| Suggested workstream | [View](../previews/suggestion.png) | [View](../previews/suggestion-dark.png) |
| Manual workstream | [View](../previews/new.png) | [View](../previews/new-dark.png) |
| Built-in bridges | [View](../previews/bridges.png) | [View](../previews/bridges-dark.png) |
| Bridge coverage | [View](../previews/bridge-coverage.png) | [View](../previews/bridge-coverage-dark.png) |
| GitLab projects | [View](../previews/bridge-projects.png) | [View](../previews/bridge-projects-dark.png) |
| Slack channels | [View](../previews/bridge-settings.png) | [View](../previews/bridge-settings-dark.png) |
| Bridge actions | [View](../previews/bridge-actions.png) | [View](../previews/bridge-actions-dark.png) |
| Bridge requests | [View](../previews/bridge-requests.png) | [View](../previews/bridge-requests-dark.png) |
| Custom bridge | [View](../previews/custom.png) | [View](../previews/custom-dark.png) |
| MCP & Tools | [View](../previews/mcp-tools.png) | [View](../previews/mcp-tools-dark.png) |
| Guidelines | [View](../previews/guidelines.png) | [View](../previews/guidelines-dark.png) |
