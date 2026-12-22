#### Flags (S3)

Tested with Claude Code 2.1.348 on Linux, 2026-12-15. The evidence and the checks are in
[`spikes/s3-claude/`](../spikes/s3-claude/), the starting point for `armctl doctor --probe`.

Every session:

```
claude -p --verbose --input-format stream-json --output-format stream-json
  --session-id <uuid>              # the first run; --resume <uuid> after it
  --restricted --disable-slash-commands --tools "<the role's>"
  --strict-mcp-config --mcp-config <a 0600 file: armctl mcp, serving the role's tools>
  --permission-prompt-tool stdio
  --settings '{"autoMemoryEnabled": false, "includeGitInstructions": false,
               "permissions": {"allow": [<the role's pre-allowed MCP tools>]},
               "hooks": {"PreToolUse": [<armctl hook>]}}'
  --model <the role's> --append-system-prompt <the role's prompt>
  [--max-budget-usd <the run's budget>, only when one is set] --include-partial-messages
env: CLAUDE_CODE_DISABLE_AUTO_MEMORY=1, CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS=1,
     CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1; CLAUDE_CONFIG_DIR kept if set (it says where
     the sign-in lives); every other CLAUDE*, every ANTHROPIC_* and ARMAGEDDON_*,
     SSH_AUTH_SOCK, and every credential-like variable, removed
```

Triage, summarize and the drafter's reply recheck use the same invocation.

```
claude -p --output-format json --json-schema <schema> --system-prompt <the role's prompt>
  --tools "" --restricted --disable-slash-commands --strict-mcp-config
  --no-session-persistence --settings '{"autoMemoryEnabled": false}'
  --model <the role's> [--max-budget-usd <n>, only when one is set]
the prompt goes on stdin; the answer is the result's structured_output
```
