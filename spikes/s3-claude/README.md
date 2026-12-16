# Spike S3: the Claude Code driver

Throwaway code that answers spike S3 (plan §4, M0): does Claude Code's stream-json driver do
what plan §3.5 needs? The answers, and the flags for each role, are in plan §3.5. This folder
keeps the evidence that produced them.

It is a Cargo workspace of its own, outside the main workspace and its CI.

| Piece | What it is |
| --- | --- |
| `src/lib.rs` | The driver: a cleaned environment, a headless `claude -p` over stream-json that logs both directions and answers `can_use_tool`, and an interactive `claude` on a PTY read through a vt100 screen |
| `src/bin/s3-mcp.rs` | A stdio MCP server standing in for `armctl mcp` (`note`, `write_note`, `slow`), and `s3-mcp hook`, standing in for `armctl hook` |
| `src/bin/s3/` | The checks |

## Running it

```sh
cargo build                     # through `oa slot exec build --` on the shared host
./target/debug/s3 all           # or any of the check names below
./target/debug/s3 resume --run NAME
```

Each run goes to `$TMPDIR/s3/<run>/<check>/`. `work/` is claude's cwd. `stdin.jsonl` and
`stdout.jsonl` hold the wire in both directions, and the folder also keeps `argv.json`,
`debug.log`, the MCP server's logs, PTY screens and `report.txt`.

Every child gets the cleaned environment: every `CLAUDE*` (except `CLAUDE_CONFIG_DIR`),
`ANTHROPIC_*`, `OLO_ARMADA_*` and credential-like variable removed, plus
`CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` and `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`. It runs with
`--model haiku`. A full run costs about $0.03.

Claude Code writes each session's transcript to `~/.claude/projects/<slug of the cwd>/`, so a
run leaves folders there named `-home-…-s3-<run>-…`. Trusting a folder adds an entry to
`~/.claude.json`.

## The checks

| Check | Proves |
| --- | --- |
| `mcp` | 1. The model calls our MCP tool; `permissions.allow` in `--settings` pre-allows it |
| `permission` | 2. A tool that isn't pre-allowed reaches our host as `can_use_tool` (only with `--permission-prompt-tool stdio`); allow and deny both work |
| `schema` | 3. `--json-schema` inference, and `--system-prompt` against `--append-system-prompt` |
| `interrupt` | 4. An interrupt during a tool and during text; SIGTERM mid-tool, then `--resume` |
| `resume` | 5. Headless, interactive (PTY), headless, with one session id. A session keeps no flags. Trust |
| `budget` | 6. `--max-budget-usd` ends the run; cost and usage are reported |
| `tools` | 7. `--tools` is exact, and `--strict-mcp-config` leaves only our server |
| `memory` | 8. No auto-memory: what each of `--restricted`, the env var and the setting does |
| `sandbox` | 9. Claude Code's Bash sandbox for the coder: off, on, and `failIfUnavailable` |
| `instructions` | 10. A worktree's CLAUDE.md, AGENTS.md, `.claude/`, `.mcp.json` and git history, under `--restricted`, with controls, in trusted folders and interactively |
| `hooks` | 11. A `PreToolUse` hook from `--settings` runs under `--restricted` and can deny |
| `confine` | 12. The reviewer's Read, Grep and Glob can't reach outside the worktree (absolute path, `../`, a symlink an MR adds), even with the host allowing; without `--restricted` they can |

A check that can only pass proves nothing, so checks 8, 9, 10 and 12 each run a control that shows
the canary would be caught.
