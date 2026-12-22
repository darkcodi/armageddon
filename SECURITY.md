# Security

**Report vulnerabilities privately to the maintainers.** Include the affected
version, impact and steps to reproduce. Remove tokens and private data.
Keep details out of public issues.

- **Storage.** The OS credential store holds bridge tokens. Local SQLite history is unencrypted. Keep your profile private.
- **Slack.** The bridge uses your Claude Code Slack MCP connection even when analysis is off. Its bundled command runs without a model turn.
- **Claude Code.** Analysis is off by default. Enabling it can send private messages, logs, permitted file contents and tool results to Claude. Claude Code stores session transcripts separately.
- **Approvals.** Bridge actions default to **Ask**. **Countdown** and **Always allow** can send changes automatically. Git pushes always require review. Verify **Unconfirmed** actions at the destination before retrying.
- **Local programs.** Custom bridges and local MCP servers run with your user permissions. Enable only programs you trust.
