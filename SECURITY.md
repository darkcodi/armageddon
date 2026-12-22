# Security

**Report vulnerabilities privately to the maintainers.** Include the affected
version, impact and steps to reproduce. Remove tokens and private data.
Keep details out of public issues.

- **Storage.** The OS credential store holds bridge tokens. Local SQLite history is unencrypted. Keep your profile private.
- **Slack.** The bridge uses your Claude Code Slack MCP connection. Its bundled command runs without a model turn.
- **Claude Code.** While the app is open, agents automatically process pending events and queued tasks. Claude can receive workstream names, recent messages, event details and links, private messages, logs, guidelines, permitted file contents and tool results. Review the sources you connect. Claude Code stores a separate Lead transcript for each workstream.
- **Native tools.** File tools use temporary copies of selected committed files. The Lead transcript can retain what the Lead read. Approved Bash commands run in Claude Code’s sandbox with read-only copies and network access disabled. Approved WebSearch and WebFetch requests use the signed-in Claude profile and can consume model usage. Armageddon checks public HTTPS destinations before WebFetch. Claude Code handles the connection and redirects and resolves the name independently.
- **Approvals.** Bridge actions default to **Ask**. **Countdown** and **Always allow** can send changes automatically. Git pushes always require review. Verify **Unconfirmed** actions at the destination before retrying.
- **Local programs.** Local MCP servers run with your user permissions. Enable only programs you trust.

## Protocol v1 bridges

Register only trusted programs and endpoints. A command runs with your user permissions. A registered bridge receives its bearer token, settings and approved requests, and can submit data that reaches Claude. Keep secrets out of arguments, event content, status messages and logs. Clear the clipboard after setting up a URL bridge.

The desktop stores bearer tokens and bundled provider secrets in the OS credential store. A third-party bridge manages its own provider credentials. Its local state, queued deliveries, settings and journal may contain sensitive data. Disconnecting a bridge leaves its state directory and previously received history on disk.
