# Security Policy

## Architecture & Security Invariants

Armageddon is a local, single-user engineering assistant built in Rust (no JavaScript or TypeScript in the application, CLI, daemon, or build tooling; the sole exception is the built-in Slack bridge's embedded 100-line Claude Code plugin hook `bridges/slack/mod/hooks/register.js`, which is restricted to six allowlisted Slack MCP tools and refuses any model turn). Its design is enforced by six core invariants verified in automated tests:

1. **Explicit Approval Binding (I1):** Agents can only read and propose. Nothing leaves the machine without an approval bound to the exact revision, canonical RFC 8785 (JCS) payload hash, bridge registration, sender account, and preconditions — or an explicit autonomy policy set by the user. `git.push` proposals are strictly Ask/Never, never auto-approved or counted down, and run against an isolated Git directory with `--atomic --force-with-lease`.
2. **At-Most-Once Execution (I2):** Every outgoing action is durably recorded under an idempotency key before dispatch. Uncertain outcomes become `unknown` and are never blindly retried.
3. **Honest Coverage (I3):** Disconnected, degraded, or lagging bridges are always surfaced as behind — never as "nothing happened".
4. **Prompt & Data Separation (I4):** Untrusted event data is serialized as compact, control/BiDi-escaped JSON inside fresh 128-bit CSPRNG nonce-delimited blocks (`<<<DATA n>>>`), strictly separated from static instructions and user guidance (`<<<GUIDANCE n>>>`). Bridge tokens (`armb_*`) are masked before reaching model prompts or MCP tool results.
5. **Thin Client & Privilege Separation (I5):** `armageddond` owns SQLite (`0600`), the OS keyring, bridge supervision, agents, and execution. The GPUI desktop app (`armageddon`) never links `core`. Local API connections over the `0600` Unix socket (inside a `0700` owner-verified directory) undergo OS peer credential verification (`SO_PEERCRED` + `SO_PEERPIDFD` + `/proc/<pid>/exe` on Linux; `getpeereid` + `LOCAL_PEERPID` + `proc_pidpath` on macOS). Only the canonical app binary beside the daemon receives the `decide` capability required for approvals, autonomy/rule changes, bridge credentials, and agent steering.
6. **Sandboxed Agents & Isolated Git:** Unattended Coder runs execute under Claude Code's OS sandbox (`failIfUnavailable: true`, `allowUnsandboxedCommands: false`, strict empty network allowlist), role-scoped MCP tool allowlists over single-use `0600` sockets with 256-bit secrets, read-only `PreToolUse` hook/settings enforcement, scrubbed child environments, and a Git ≥ 2.32.0 floor (ensuring `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_COUNT` isolation with `GIT_ALLOW_PROTOCOL=ssh:https`).

## Hardening & Supply-Chain Controls

- **Memory safety & lints:** Workspace lints deny `unsafe_code`, `undocumented_unsafe_blocks`, `unwrap_used`, `expect_used`, `panic`, `string_slice`, `mem_forget`, and `exit` outside tests. `crates/app` contains zero `unsafe` blocks; every FFI `unsafe` block in the daemon/agents/terminal/desktop crates is locally scoped with a `SAFETY` comment.
- **Secrets:** Bridge tokens and secret settings live solely in the OS keyring (Secret Service over D-Bus on Linux, Keychain on macOS), are zeroized on drop, never enter SQLite, and are redacted from daemon logs and bridge log rings.
- **Dependency & CI hygiene:** Exact dependency versions are pinned in `Cargo.toml` with a committed `Cargo.lock` (`--locked`). `cargo deny` enforces advisories, permissive licenses, crates.io-only sources, and no wildcard versions. GitHub Actions pins `actions/checkout` by full commit SHA with `permissions: {}` by default and `persist-credentials: false`.
- **Untrusted input bounds:** Bridge HTTP ingest binds strictly to loopback, authenticates before reading request bodies, enforces streaming gzip-bomb caps, and bounds JSON Schema compilation/evaluation (DFA-only regexes, no external `$ref`, static cycle/work caps).

## Trust Boundaries & Scope

Armageddon is designed for a **single-user workstation** where the OS user account is trusted. Same-UID process identification on the local Unix socket is defense-in-depth against accidental or unprivileged CLI/subprocess calls rather than an isolation boundary against a malicious process running as the same OS user with debugger/preload rights.

## Reporting a Vulnerability

Please do **not** open a public issue for security vulnerabilities. Report security concerns privately to the repository maintainers with:

- A clear description of the vulnerability and affected component/commit.
- Reproduction steps or a minimal proof of concept.
- Assessment of impact and any suggested remediation.
