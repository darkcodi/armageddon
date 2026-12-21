# Offline design preview

Run `cargo run --locked -- --demo` to explore the original fictional session. This mode keeps all changes in memory and contacts no bridges, credentials, agents or network services. Closing the window resets the session. The following walkthrough applies to demo mode only.

1. Open **Checkout timeouts**. Select **1 event from Sentry, 1 event from Slack, 1 event from Splunk woke Lead** to see why the alert, question and scheduled scan belong together. Click a row to expand it. Hover over a row and click the broken chain at the right to unlink it from this workstream. Other links stay intact, and you can reassign the event in the sidebar’s **Events** list. Return to the conversation and expand **Investigator** or **Coder**.
2. Edit the Slack reply and save the draft. It still needs a decision. Open **Proposals** and review the same draft there. Approve or reject it, then check the conversation. Nothing is sent.
3. Open **Events** in the sidebar for individual deliveries, newest first. Choose a workstream in the right column to move an event or select **Unlink**. Select **Unlinked** to assign one. Click the event text to read the full message and use **Add workstream** to keep more than one link. Assigning a suggested event to an existing workstream makes its creation proposal outdated.
4. Use the **+** next to Workstreams to start your own. The **+** inside the composer references a linked event. Sending a message adds it to that stream. The sample doesn't generate replies.
5. Open **Settings**. Its sections take the place of the workstream list until you choose **Back to workspace**. Under **Bridges**, open **Splunk** and try **Scan now**. The simulated scan updates the latest window for each watched scope and leaves earlier gaps visible. In **GitLab → Settings**, use **Add project** to enter a path such as `acme/web`. Save it to see the project in **Coverage**. Your merge requests and reviews are always included. In **Slack → Settings**, enter channel IDs from Slack’s channel details. The preview displays new channels by ID. Mentions and direct messages have separate switches. You can also pause a bridge or add a custom one. Custom executables never start, so they have no declared scopes, actions or requests.
6. Open **Slack → Actions**. Set a countdown for thread replies or confirm **Always allow** for reactions. **Requests** controls what agents can read. Each change stays with that bridge for the session. Existing proposals keep their review state.
7. In **MCP & Tools**, set Edit to **Ask** and change a server permission. **Refresh** simulates discovering another server without reading `~/.claude.json`. An orange dot marks unsaved edits. Choose **Discard** to undo edits or **Save changes** (Ctrl+S or ⌘S) to keep the new defaults for this session.
8. Under **Guidelines**, edit the billing instruction. The pending update in **Billing exports** becomes outdated and cannot overwrite your change.
9. Choose **Back to workspace**. Open **SDK release 2.4** and scroll up through the morning’s release checks. Select a wake to see the events in that batch. The back arrow returns to your place in the conversation. **Events** in the header shows all 16 linked deliveries.
10. Open **The Sorting Hat** directly below **Events** in the sidebar. Expand a batch, then an event to see the delivery and the original decision. Select a destination to open the workstream or review a proposal. Use **+** to reference any event in a message. The Hat keeps its own draft and messages for the session.
11. Watch **Next batch** count down or choose **Sort now**. The sample opens at 09:46, two minutes after the last run. At 09:49 the Hat links the GitLab comment to **Webhook retries** and the Slack report to **Checkout timeouts**, even if you’re on another page. Assign an event in **Events** before then to handle it yourself.

Use the moon or sun beside Settings to switch appearance. Collapse the sidebar to keep just the workstream characters. The window opens at 1220 × 850 and supports resizing down to 960 × 650.

## Interaction design

**A workstream is the unit of attention.** Each one has a persistent Lead, a conversation, linked events and delegated tasks. Its character stays the same across the sidebar, thread and review queue. Orange dots mark decisions awaiting review. The count includes suggestions that have no workstream yet.

**The Sorting Hat** groups incoming events into links, proposals and skipped deliveries. The first event starts a 20-second wait. Later arrivals leave that deadline in place. Automatic runs are at least five minutes apart, shortened to 30 seconds for a batch with a direct message, mention or assignment. A batch that fills to 25 events after the cooldown can run immediately. The countdown uses the same deadline as the automatic sort. The preview simulates routing locally.

**A single event can belong to multiple workstreams.** Each affected Lead wakes once for its group. The thread keeps a compact entry that opens the source evidence. The Events list retains every delivery, including duplicates. Updating a link also changes the workstream’s event count, linked events and available message references.

**The Lead is the point of contact.** It can investigate without guidelines. Subagents return bounded results in expandable rows. The Agents view collects the task details. The composer remains available while a task runs.

**Proposals** groups pending decisions under Workstreams, Guidelines and Actions. Empty sections disappear. Approving the archive proposal removes Search relevance from the sidebar. You can still open its conversation and linked events from Reviewed.

**Each approval covers one specific change.** A reply identifies its thread and exact text. A push identifies the repository, merge request and destination branch. The Lead summarizes the changes above the card. A guideline edit shows both versions. Saving a draft changes what is up for review. A decision made in either view updates the same proposal. In production, a changed target or draft should require fresh approval, and execution success or failure should be recorded separately.

## Preview index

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

## Implementation

Rust and egui with native window decorations, Wayland and X11 support on Linux, and the native macOS backend. The same UI code produces the 2× previews via a small headless renderer. Pass `--previews` to the binary to regenerate the images in the working directory. Font files are static instances of Adwaita Sans, included under the [SIL Open Font License](../fonts/LICENSE).
