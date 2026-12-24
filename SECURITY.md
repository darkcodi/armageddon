# Security

**Report vulnerabilities privately to the maintainers.** Include the affected
version, impact and steps to reproduce. Remove tokens and private data.
Keep details out of public issues.

- **Storage.** The OS credential store holds bridge tokens. Local SQLite history is unencrypted. Keep your profile private.
- **Slack.** The bridge uses your Claude Code Slack MCP connection. Its bundled command runs without a model turn.
- **Claude Code.** While the app is open, agents automatically process pending events and queued tasks. Claude can receive workstream names, recent messages, event details and links, private messages, logs, guidelines, permitted file contents and tool results. Review the sources you connect. Importing history starts no agent. **Discover my work** and **Find related events** send the matching events, once you start them. Claude Code stores the transcripts of these searches, of Leads and of subagents. Revoking access does not erase previously shared content.
- **Local files.** Native Read, Grep and Glob can read outside granted folders by default. The hook blocks known credential paths and app data. Other files may contain secrets. Turn off these tools or use **Ask** to review reads. Granting a folder allows eligible agents to change real files, including uncommitted changes. Check the path and contents before granting access.
- **Commands and web access.** Sessions with Bash require Claude Code’s OS sandbox. Review commands carefully. Tool settings apply separately to Bash, WebSearch, WebFetch and each user MCP server. These tools can disclose data. **Allow** skips per-call review.
- **Approvals.** Bridge requests and actions default to **Ask**. A request set to **Always allow** lets agents read everything that the bridge's account can see. **Countdown** and **Always allow** can send changes automatically, but only to items linked to the workstream. Anything else waits for your approval. Git pushes always require review. Verify **Unconfirmed** actions at the destination before retrying.
- **Notifications.** They only say what kind of decision waits. Names and text from your tools never appear in them.
- **Local programs.** Enabled MCP servers can start before a tool call is approved. Local servers can run with your user permissions and access files independently of Claude Code’s native tool grants. Enable only servers you trust.

## Protocol v1 bridges

Register only trusted programs and endpoints. A command runs with your user permissions. A registered bridge receives its bearer token, settings and approved requests, and can submit data that reaches Claude. Keep secrets out of arguments, event content, status messages and logs. Clear the clipboard after setting up a URL bridge.

The desktop stores bearer tokens and bundled provider secrets in the OS credential store. A third-party bridge manages its own provider credentials. Its local state, queued deliveries, settings and journal may contain sensitive data. Disconnecting a bridge leaves its state directory and previously received history on disk.
