# Security

**Report vulnerabilities privately to the maintainers.** Include the affected
version, impact and steps to reproduce. Remove tokens and private data.
Keep details out of public issues.

- **Storage.** The OS credential store holds bridge tokens. Local SQLite history is unencrypted. Keep your profile private.
- **Slack.** The bridge uses your Claude Code Slack MCP connection. Its bundled command runs without a model turn.
- **Claude Code.** While the app is open, agents automatically process pending events and queued tasks. Claude can receive workstream names, recent messages, event details and links, private messages, logs, guidelines, permitted file contents and tool results. Review the sources you connect. Claude Code stores a separate Lead transcript for each workstream.
- **Approvals.** Bridge actions default to **Ask**. **Countdown** and **Always allow** can send changes automatically. Git pushes always require review. Verify **Unconfirmed** actions at the destination before retrying.
- **Local programs.** Local MCP servers run with your user permissions. Enable only programs you trust.
