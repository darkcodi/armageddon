//! The `PreToolUse` hook's judge (`armctl hook`).
//!
//! Wave 0 empirical findings on `claude 2.1.352`:
//! - Built-in `Read`/`Grep`/`Glob`/`Edit`/`Write` **bypass `sandbox.filesystem`**!
//!   So this hook MUST enforce `--deny-read` on EVERY tool class (including `Class::ReadOnly`)
//!   and `--write-dir` on `Class::Writes` and `Class::Shell` writes.
//! - `bwrap` mounts `cwd` writable by default even when omitted from `allowWrite`!
//!   Keep every Lead/Subagent `cwd` as a constant daemon-owned empty dir, and deny writes
//!   outside `--write-dir` (including `cwd` if not in `--write-dir`).
//!
//! - Fails closed: unreadable input is denied.
//! - Never answers `allow`: a call it lets through gets no output, so Claude Code's own
//!   permission flow still runs.
//! - Paths are resolved (`..` and symlinks up to 40 hops) before judging.
//! - Bash allows **reading** outside `write_dirs` (so `rg`, `cat`, `git log` across repos work)
//!   while blocking `api_socket`, `$XDG_RUNTIME_DIR/armageddon`, all `deny_read` paths,
//!   ANSI-C quoting (`$'...'`), and obvious write targets (`>`, `>>`, `tee`, `mv`, `rm`, `cp`,
//!   `ln`, `touch`, `mkdir`, `rmdir`, `truncate`) outside `write_dirs` (or into `.git/hooks`
//!   or `.git/config`). Kernel `bwrap`/`seatbelt` `allowWrite` backs up Shell writes.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use super::catalogue::by_name;
use crate::claude::user_mcp::mcp_server_matches;
use crate::model::{AgentKind, BuiltinTool, MCP_SERVER, McpTool, SubagentCapability};
use crate::roles::RoleSpec;
use crate::spec::HookCommand;

/// The most of stdin read.
pub const MAX_INPUT: usize = armageddon_proto::limits::MAX_CALL_BODY_BYTES;
/// Symlinks followed in one path.
const MAX_LINKS: usize = 40;
/// The longest path or word shown in a reason.
const SHOWN: usize = 200;

/// Safe redirect targets for Bash outside `write_dirs`.
const DEV_SINKS: [&str; 4] = ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr"];

/// The deny for a Bash line that names the daemon's API socket or its folder.
pub const API_SOCKET: &str = "Bash may not reach Armageddon's API socket.";
/// The deny for ANSI-C quoting (`$'...'`), whose hex/octal escapes can hide arbitrary paths.
pub const ANSI_C_QUOTE: &str =
    "ANSI-C quoting ($'...') can't be checked against Armageddon's sandbox policy.";

/// The hook as a session's `--settings` runs it:
/// `armctl hook --kind <hat|discovery|lead|subagent> --capability <read_only|write_folders> [--write-dir <dir>]... [--deny-read <dir>]... [--api-socket <sock>] [--allow-tool <tool>]... [--allow-mcp <server>]...`
pub fn command(
    armctl: &str,
    kind: AgentKind,
    capability: SubagentCapability,
    write_dirs: &[PathBuf],
    deny_read: &[PathBuf],
    api_socket: Option<&Path>,
) -> HookCommand {
    command_with_extras(
        armctl,
        kind,
        capability,
        write_dirs,
        deny_read,
        api_socket,
        &[],
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub fn command_with_extras(
    armctl: &str,
    kind: AgentKind,
    capability: SubagentCapability,
    write_dirs: &[PathBuf],
    deny_read: &[PathBuf],
    api_socket: Option<&Path>,
    extra_tools: &[BuiltinTool],
    allowed_mcps: &[String],
) -> HookCommand {
    let mut argv = vec![
        armctl.to_owned(),
        "hook".into(),
        "--kind".into(),
        kind.as_str().into(),
        "--capability".into(),
        capability.as_str().into(),
    ];
    for dir in write_dirs {
        argv.extend(["--write-dir".into(), dir.display().to_string()]);
    }
    for dir in deny_read {
        argv.extend(["--deny-read".into(), dir.display().to_string()]);
    }
    if let Some(a) = api_socket {
        argv.extend(["--api-socket".into(), a.display().to_string()]);
    }
    for tool in extra_tools {
        argv.extend(["--allow-tool".into(), tool.name().to_owned()]);
    }
    for server in allowed_mcps {
        argv.extend(["--allow-mcp".into(), server.clone()]);
    }
    HookCommand { argv }
}

/// The hook's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No output: Claude Code's own permission flow decides.
    Pass,
    Deny(String),
}

impl Verdict {
    /// What the hook prints: the deny, or nothing.
    pub fn output(&self) -> Option<Value> {
        match self {
            Self::Pass => None,
            Self::Deny(reason) => Some(json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            }})),
        }
    }
}

/// Why the input couldn't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    TooLarge,
    NotJson,
    NoToolName,
    /// Nothing came on stdin in time.
    NotSent,
}

impl Unreadable {
    pub fn verdict(self) -> Verdict {
        let why = match self {
            Self::TooLarge => "larger than 1 MiB",
            Self::NotJson => "not JSON",
            Self::NoToolName => "no tool_name",
            Self::NotSent => "nothing sent in time",
        };
        Verdict::Deny(format!(
            "Armageddon's hook couldn't read this call ({why}), so it is refused."
        ))
    }
}

/// How the hook judges a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Reads only: Read, Grep, Glob.
    ReadOnly,
    /// Writes the file at this field of its input.
    Writes(&'static str),
    Shell,
    /// WebSearch and WebFetch (optional built-in tools).
    Web,
    Mcp(McpTool),
    /// Dynamic bridge read tool (`mcp__armageddon__bridge_read__*`).
    DynamicRead,
    /// Dynamic bridge proposal tool (`mcp__armageddon__bridge_propose__*`).
    DynamicPropose,
    /// External user-configured MCP tool (`mcp__<server>__<tool>` where `<server> != "armageddon"`).
    ExternalMcp,
    /// Not one the hook knows: denied.
    Unknown,
}

/// Extracts `<server>` from an external MCP tool name `mcp__<server>__<tool>`, returning `None`
/// for Armageddon's own server or malformed names.
pub fn external_mcp_server(tool: &str) -> Option<&str> {
    let rest = tool.strip_prefix("mcp__")?;
    let (server, tool_name) = rest.split_once("__")?;
    if server.is_empty() || tool_name.is_empty() || server.eq_ignore_ascii_case(MCP_SERVER) {
        return None;
    }
    Some(server)
}

/// How a built-in tool is judged.
pub fn builtin_class(b: BuiltinTool) -> Class {
    match b {
        BuiltinTool::Read | BuiltinTool::Grep | BuiltinTool::Glob => Class::ReadOnly,
        BuiltinTool::Edit | BuiltinTool::Write => Class::Writes("file_path"),
        BuiltinTool::Bash => Class::Shell,
        BuiltinTool::WebSearch | BuiltinTool::WebFetch => Class::Web,
    }
}

/// The closed list: a built-in not on it is denied.
pub fn class(tool: &str) -> Class {
    match tool {
        "Read" | "Grep" | "Glob" => Class::ReadOnly,
        "Edit" | "Write" | "MultiEdit" => Class::Writes("file_path"),
        "NotebookEdit" => Class::Writes("notebook_path"),
        "Bash" => Class::Shell,
        "WebSearch" | "WebFetch" => Class::Web,
        _ => match tool
            .strip_prefix("mcp__")
            .and_then(|r| r.strip_prefix(MCP_SERVER))
            .and_then(|r| r.strip_prefix("__"))
        {
            Some(name) => {
                if let Some(m) = by_name(name) {
                    Class::Mcp(m)
                } else if super::dynamic::is_dynamic_read(name) {
                    Class::DynamicRead
                } else if super::dynamic::is_dynamic_propose(name) {
                    Class::DynamicPropose
                } else {
                    Class::Unknown
                }
            }
            None => {
                if external_mcp_server(tool).is_some() {
                    Class::ExternalMcp
                } else {
                    Class::Unknown
                }
            }
        },
    }
}

/// What the daemon gives the hook: the agent's kind, capability, granted write folders,
/// hard credential denylist, the daemon's API socket, and any configured extra built-in tools
/// or external MCP servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fence {
    pub kind: AgentKind,
    pub capability: SubagentCapability,
    pub write_dirs: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub api_socket: Option<PathBuf>,
    pub extra_tools: Vec<BuiltinTool>,
    pub allowed_mcps: Vec<String>,
}

impl Fence {
    fn resolved_write_dirs(&self) -> Vec<PathBuf> {
        self.write_dirs
            .iter()
            .filter_map(|p| if p.is_absolute() { resolve(p) } else { None })
            .collect()
    }

    fn resolved_deny_read(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for p in &self.deny_read {
            if !p.is_absolute() {
                continue;
            }
            if !out.contains(p) {
                out.push(p.clone());
            }
            if let Some(r) = resolve(p)
                && !out.contains(&r)
            {
                out.push(r);
            }
        }
        out
    }
}

fn shown(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() > SHOWN {
        let cut: String = clean.chars().take(SHOWN).collect();
        format!("{cut}…")
    } else {
        clean
    }
}

pub(crate) fn in_fence(fence: &Fence, tool: &str, class: Class) -> bool {
    let spec = RoleSpec::of(fence.kind, fence.capability);
    match class {
        Class::Mcp(t) => spec.mcp_tools().any(|m| m == t),
        Class::DynamicRead => spec.reads_bridges(),
        Class::DynamicPropose => spec.proposes_actions(),
        Class::ExternalMcp => external_mcp_server(tool).is_some_and(|srv| {
            fence
                .allowed_mcps
                .iter()
                .any(|allowed| mcp_server_matches(allowed, srv))
        }),
        _ => {
            spec.tools.iter().any(|b| b.name() == tool)
                || fence.extra_tools.iter().any(|b| b.name() == tool)
        }
    }
}

/// Judges one call, as stdin carried it.
pub fn judge(fence: &Fence, input: &[u8]) -> Verdict {
    if input.len() > MAX_INPUT {
        return Unreadable::TooLarge.verdict();
    }
    let Ok(call) = serde_json::from_slice::<Value>(input) else {
        return Unreadable::NotJson.verdict();
    };
    let Some(tool) = call.get("tool_name").and_then(Value::as_str) else {
        return Unreadable::NoToolName.verdict();
    };
    let class = class(tool);
    if !in_fence(fence, tool, class) {
        return Verdict::Deny(format!("This agent has no tool {}.", shown(tool)));
    }
    let input = call.get("tool_input").unwrap_or(&Value::Null);
    let deny_read = fence.resolved_deny_read();
    match class {
        Class::Mcp(_) | Class::DynamicRead | Class::DynamicPropose | Class::ExternalMcp => {
            Verdict::Pass
        }
        Class::Web => judge_web(tool, input),
        Class::ReadOnly => judge_read_only(tool, input, &deny_read, fence.api_socket.as_deref()),
        Class::Unknown => Verdict::Deny(format!(
            "Armageddon's hook doesn't know {}, so it is refused.",
            shown(tool)
        )),
        Class::Writes(field) => {
            let write_dirs = fence.resolved_write_dirs();
            if write_dirs.is_empty() {
                return Verdict::Deny(format!(
                    "This agent has no granted write folders, so {tool} is refused."
                ));
            }
            let Some(path) = input.get(field).and_then(Value::as_str) else {
                return Verdict::Deny(format!(
                    "{tool} needs {field}, a path inside a granted write folder."
                ));
            };
            write_path(tool, path, &write_dirs, &deny_read)
        }
        Class::Shell => {
            if input
                .get("dangerouslyDisableSandbox")
                .is_some_and(|v| v != false)
            {
                return Verdict::Deny("Armageddon requires sandboxed Bash.".into());
            }
            let write_dirs = fence.resolved_write_dirs();
            let Some(cmd) = input.get("command").and_then(Value::as_str) else {
                return Verdict::Deny("Bash needs a command.".into());
            };
            bash(cmd, &write_dirs, &deny_read, fence.api_socket.as_deref())
        }
    }
}

/// Blocks `WebFetch` against `file://` or loopback hosts so an agent can't probe local files or
/// Armageddon's loopback bridge ingest server (`127.0.0.1`).
fn judge_web(tool: &str, input: &Value) -> Verdict {
    if tool != "WebFetch" {
        return Verdict::Pass;
    }
    let Some(raw) = input.get("url").and_then(Value::as_str) else {
        return Verdict::Pass;
    };
    let trimmed = raw.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower_scheme = scheme.to_ascii_lowercase();
        if lower_scheme != "http" && lower_scheme != "https" {
            return Verdict::Deny(format!(
                "WebFetch may only access http or https URLs, not {}.",
                shown(trimmed)
            ));
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let host = if let Some(bracketed) = host_port.strip_prefix('[') {
            bracketed.split(']').next().unwrap_or_default()
        } else {
            host_port.split(':').next().unwrap_or_default()
        }
        .trim_end_matches('.')
        .to_ascii_lowercase();
        let is_loopback = host == "localhost"
            || host.ends_with(".localhost")
            || host == "localhost.localdomain"
            || host == "::1"
            || host == "0:0:0:0:0:0:0:1"
            || host == "0.0.0.0"
            || host.starts_with("127.")
            || host == "127";
        if is_loopback {
            return Verdict::Deny(format!(
                "WebFetch may not target loopback addresses: {}.",
                shown(trimmed)
            ));
        }
    }
    Verdict::Pass
}

fn is_denied(resolved: &Path, deny_read: &[PathBuf]) -> bool {
    deny_read.iter().any(|d| resolved.starts_with(d))
}

fn is_in_write_dirs(resolved: &Path, write_dirs: &[PathBuf]) -> bool {
    write_dirs.iter().any(|w| resolved.starts_with(w))
}

/// Checks `Read`, `Grep`, `Glob` against `deny_read` and `api_socket` (GOTCHA 2: built-in file
/// tools bypass `sandbox.filesystem`). Reading paths outside `write_dirs` is allowed.
fn judge_read_only(
    tool: &str,
    input: &Value,
    deny_read: &[PathBuf],
    api_socket: Option<&Path>,
) -> Verdict {
    let mut candidates = Vec::new();
    for field in ["file_path", "path"] {
        if let Some(s) = input.get(field).and_then(Value::as_str)
            && !s.is_empty()
        {
            candidates.push(s);
        }
    }
    if tool == "Glob"
        && let Some(pat) = input.get("pattern").and_then(Value::as_str)
        && pat.starts_with('/')
    {
        // Check the static prefix of an absolute glob pattern.
        let prefix = pat
            .split(['*', '?', '[', '{'])
            .next()
            .unwrap_or(pat)
            .trim_end_matches('/');
        if !prefix.is_empty() {
            candidates.push(prefix);
        }
    }
    let sock_resolved = api_socket.map(socket_resolved);
    for raw in candidates {
        let p = Path::new(raw);
        let Some(r) = (if p.is_absolute() {
            resolve(p)
        } else {
            // Relative path without known safe base: refuse if it contains traversal into
            // hidden/credential names, otherwise let Claude Code resolve relative to cwd.
            if p.components().any(|c| c == Component::ParentDir) {
                return Verdict::Deny(format!(
                    "{tool} needs an absolute path or a path without '..': {}.",
                    shown(raw)
                ));
            }
            continue;
        }) else {
            return Verdict::Deny(format!(
                "{tool} couldn't resolve {}, so it is refused.",
                shown(raw)
            ));
        };
        if is_denied(&r, deny_read) {
            return Verdict::Deny(format!(
                "{tool} may not read a protected path: {}.",
                shown(raw)
            ));
        }
        if let Some(sr) = &sock_resolved
            && (r == *sr || sr.parent().is_some_and(|par| r.starts_with(par)))
        {
            return Verdict::Deny(format!(
                "{tool} may not read Armageddon's API socket folder: {}.",
                shown(raw)
            ));
        }
    }
    Verdict::Pass
}

/// Blocks writes to `.git/hooks` and `.git/config` inside a write folder (case-insensitive),
/// while allowing normal `git commit` operations inside granted write folders.
pub(crate) fn in_protected_git(p: &Path, write_dirs: &[PathBuf]) -> bool {
    for w in write_dirs {
        let Ok(rest) = p.strip_prefix(w) else {
            continue;
        };
        let mut comps = rest.components();
        let Some(Component::Normal(first)) = comps.next() else {
            continue;
        };
        if !first.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
            continue;
        }
        if let Some(Component::Normal(second)) = comps.next() {
            let s = second.as_encoded_bytes();
            if s.eq_ignore_ascii_case(b"hooks") || s.eq_ignore_ascii_case(b"config") {
                return true;
            }
        }
    }
    // Also catch bare `.git/hooks` or `.git/config` anywhere under a repo subdirectory.
    let parts: Vec<&[u8]> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.as_encoded_bytes()),
            _ => None,
        })
        .collect();
    parts.windows(2).any(|pair| {
        pair[0].eq_ignore_ascii_case(b".git")
            && (pair[1].eq_ignore_ascii_case(b"hooks") || pair[1].eq_ignore_ascii_case(b"config"))
    })
}

fn write_path(tool: &str, path: &str, write_dirs: &[PathBuf], deny_read: &[PathBuf]) -> Verdict {
    let p = Path::new(path);
    if !p.is_absolute() {
        return Verdict::Deny(format!(
            "{tool} needs an absolute path inside a granted write folder, not {}.",
            shown(path)
        ));
    }
    let Some(r) = resolve(p) else {
        return Verdict::Deny(format!(
            "{tool} couldn't resolve {}, so it is refused.",
            shown(path)
        ));
    };
    if is_denied(&r, deny_read) {
        return Verdict::Deny(format!(
            "{tool} may not touch a protected path: {}.",
            shown(path)
        ));
    }
    if in_protected_git(&r, write_dirs) {
        return Verdict::Deny(format!(
            "{tool} may not write in .git/hooks or .git/config: {}.",
            shown(path)
        ));
    }
    if is_in_write_dirs(&r, write_dirs) {
        Verdict::Pass
    } else {
        Verdict::Deny(format!(
            "{tool} may write only inside granted write folders: {} is outside them.",
            shown(path)
        ))
    }
}

/// `p` (absolute) with every symlink followed and every `..` applied, as the kernel would
/// reach it. The part below the first missing folder is taken as written; a `..` there is
/// refused, since what it would climb out of doesn't exist yet.
pub fn resolve(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::from("/");
    let mut rest: VecDeque<OsString> = VecDeque::new();
    let parts = |p: &Path, into: &mut VecDeque<OsString>, front: bool| {
        let mut v: Vec<OsString> = Vec::new();
        for c in p.components() {
            match c {
                Component::Normal(n) => v.push(n.to_owned()),
                Component::ParentDir => v.push("..".into()),
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            }
        }
        if front {
            for c in v.into_iter().rev() {
                into.push_front(c);
            }
        } else {
            into.extend(v);
        }
    };
    parts(p, &mut rest, false);
    let mut links = 0;
    let mut missing = false;
    while let Some(c) = rest.pop_front() {
        if c == ".." {
            if missing {
                return None;
            }
            out.pop();
            continue;
        }
        let next = out.join(&c);
        if missing {
            out = next;
            continue;
        }
        match std::fs::symlink_metadata(&next) {
            Err(_) => {
                missing = true;
                out = next;
            }
            Ok(m) if m.file_type().is_symlink() => {
                links += 1;
                if links > MAX_LINKS {
                    return None;
                }
                let target = std::fs::read_link(&next).ok()?;
                if target.is_absolute() {
                    out = PathBuf::from("/");
                }
                parts(&target, &mut rest, true);
            }
            Ok(_) => out = next,
        }
    }
    Some(out)
}

/// The words of a shell command, with quotes removed.
pub fn words(cmd: &str) -> Vec<String> {
    tokens(cmd).into_iter().flatten().collect()
}

enum Nest {
    Quoted,
    Dollar(usize),
    Tick,
}

/// The words, with `None` where an operator separates them.
pub(crate) fn tokens(cmd: &str) -> Vec<Option<String>> {
    toks(cmd)
        .into_iter()
        .map(|t| match t {
            Tok::Word(w) => Some(w),
            Tok::Op(_) | Tok::Open | Tok::Close => None,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    /// An operator (with its text, e.g. `>`, `>>`, `;`, `|`).
    Op(String),
    /// The start of a command substitution: `$(` or a backtick.
    Open,
    /// Its end.
    Close,
}

fn toks(cmd: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut any = false;
    let mut nest: Vec<Nest> = Vec::new();
    let mut chars = cmd.chars().peekable();
    let push = |cur: &mut String, any: &mut bool, out: &mut Vec<Tok>| {
        if *any {
            out.push(Tok::Word(std::mem::take(cur)));
            *any = false;
        }
    };
    let split = |cur: &mut String, any: &mut bool, out: &mut Vec<Tok>, t: Tok| {
        push(cur, any, out);
        out.push(t);
    };
    while let Some(c) = chars.next() {
        if matches!(nest.last(), Some(Nest::Quoted)) {
            match c {
                '"' => {
                    nest.pop();
                }
                '\\' => {
                    any = true;
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                '$' if chars.peek() == Some(&'(') => {
                    chars.next();
                    any &= !cur.is_empty();
                    split(&mut cur, &mut any, &mut out, Tok::Open);
                    nest.push(Nest::Dollar(0));
                }
                '`' => {
                    any &= !cur.is_empty();
                    split(&mut cur, &mut any, &mut out, Tok::Open);
                    nest.push(Nest::Tick);
                }
                _ => {
                    any = true;
                    cur.push(c);
                }
            }
            continue;
        }
        match c {
            '\'' => {
                any = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    cur.push(q);
                }
            }
            '"' => {
                any = true;
                nest.push(Nest::Quoted);
            }
            '\\' => {
                any = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                split(&mut cur, &mut any, &mut out, Tok::Open);
                nest.push(Nest::Dollar(0));
            }
            '(' => {
                if let Some(Nest::Dollar(open)) = nest.last_mut() {
                    *open += 1;
                }
                split(&mut cur, &mut any, &mut out, Tok::Op("(".into()));
            }
            ')' => {
                let t = match nest.last_mut() {
                    Some(Nest::Dollar(0)) => {
                        nest.pop();
                        Tok::Close
                    }
                    Some(Nest::Dollar(open)) => {
                        *open -= 1;
                        Tok::Op(")".into())
                    }
                    _ => Tok::Op(")".into()),
                };
                split(&mut cur, &mut any, &mut out, t);
            }
            '`' => {
                if matches!(nest.last(), Some(Nest::Tick)) {
                    nest.pop();
                    split(&mut cur, &mut any, &mut out, Tok::Close);
                } else {
                    nest.push(Nest::Tick);
                    split(&mut cur, &mut any, &mut out, Tok::Open);
                }
            }
            '>' => {
                // Handle fd prefix like `2>` or `1>>` by keeping `cur` if purely digits?
                // Treat any `>` / `>>` / `>|` / `>&` as a write redirect operator.
                let mut op = String::from(">");
                if matches!(chars.peek(), Some('>' | '|' | '&'))
                    && let Some(n) = chars.next()
                {
                    op.push(n);
                }
                split(&mut cur, &mut any, &mut out, Tok::Op(op));
            }
            '<' => {
                let mut op = String::from("<");
                if matches!(chars.peek(), Some('<' | '>'))
                    && let Some(n) = chars.next()
                {
                    op.push(n);
                }
                split(&mut cur, &mut any, &mut out, Tok::Op(op));
            }
            ';' | '|' | '&' | '\n' => {
                let mut op = String::from(c);
                if c == '&' && chars.peek() == Some(&'>') {
                    chars.next();
                    op.push('>');
                    if chars.peek() == Some(&'>') {
                        chars.next();
                        op.push('>');
                    }
                }
                split(&mut cur, &mut any, &mut out, Tok::Op(op));
            }
            c if c.is_whitespace() => push(&mut cur, &mut any, &mut out),
            c => {
                any = true;
                cur.push(c);
            }
        }
    }
    push(&mut cur, &mut any, &mut out);
    out
}

/// Where a word splits into the pieces a program may read as paths, besides whitespace.
const PIECE_SPLIT: [char; 14] = [
    '=', ':', ',', ';', '\'', '"', '(', ')', '[', ']', '{', '}', '<', '>',
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) text: String,
    pub(crate) authority: bool,
    pub(crate) after: Option<char>,
}

pub(crate) fn pieces(word: &str, base: &Path) -> Vec<Piece> {
    let word = with_pwd(word, base);
    let splits = |c: char| c.is_whitespace() || PIECE_SPLIT.contains(&c);
    let given = base.to_string_lossy().into_owned();
    let resolved = resolve(base).map(|r| r.to_string_lossy().into_owned());
    let mut kept = vec![false; word.len()];
    for w in std::iter::once(given.as_str()).chain(resolved.as_deref()) {
        if w.is_empty() {
            continue;
        }
        for (i, m) in word.match_indices(w) {
            kept.iter_mut()
                .skip(i)
                .take(m.len())
                .for_each(|b| *b = true);
        }
    }
    let mut parts: Vec<(Option<char>, String)> = Vec::new();
    let mut part = String::new();
    let mut after = None;
    for (i, c) in word.char_indices() {
        if splits(c) && !kept.get(i).is_some_and(|k| *k) {
            parts.push((after, std::mem::take(&mut part)));
            after = Some(c);
        } else {
            part.push(c);
        }
    }
    parts.push((after, part));
    let mut after_file = false;
    let mut out = Vec::new();
    for (after, p) in &parts {
        let (after, p) = (*after, p.as_str());
        if p.is_empty() || p == word {
            continue;
        }
        let host = p
            .strip_prefix("//")
            .filter(|r| r.chars().next().is_some_and(|c| c != '/'));
        let (text, authority) = match host {
            Some(r) if after_file => (
                r.split_once('/')
                    .map_or_else(|| "/".to_owned(), |(_, path)| format!("/{path}")),
                false,
            ),
            Some(_) => (p.to_owned(), true),
            None => (p.to_owned(), false),
        };
        out.push(Piece {
            text,
            authority,
            after,
        });
        after_file = p.eq_ignore_ascii_case("file");
    }
    out.insert(
        0,
        Piece {
            text: word,
            authority: false,
            after: None,
        },
    );
    out
}

fn with_pwd(word: &str, base: &Path) -> String {
    let w = base.to_string_lossy();
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while let Some((before, after)) = rest.split_once('$') {
        out.push_str(before);
        let name_goes_on = |r: &str| r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        if let Some(r) = after.strip_prefix("{PWD}") {
            out.push_str(&w);
            rest = r;
        } else if let Some(r) = after.strip_prefix("PWD").filter(|r| !name_goes_on(r)) {
            out.push_str(&w);
            rest = r;
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Whether `cmd` contains ANSI-C quoting (`$'...'`) outside a literal single-quoted string.
fn has_ansi_c_quote(cmd: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            continue;
        }
        match c {
            '\\' => {
                if in_double && chars.peek() == Some(&'$') {
                    chars.next();
                    if chars.peek() == Some(&'\'') {
                        return true;
                    }
                } else {
                    let _ = chars.next();
                }
            }
            '"' => in_double = !in_double,
            '\'' if !in_double => in_single = true,
            '$' if chars.peek() == Some(&'\'') => return true,
            _ => {}
        }
    }
    false
}

/// The daemon's API socket as the kernel reaches it.
pub fn socket_resolved(socket: &Path) -> PathBuf {
    match (socket.parent(), socket.file_name()) {
        (Some(dir), Some(name)) if socket.is_absolute() => {
            resolve(dir).map_or_else(|| socket.to_owned(), |d| d.join(name))
        }
        _ => socket.to_owned(),
    }
}

fn names_socket(cmd: &str, socket: Option<&Path>, base: &Path) -> bool {
    if cmd.contains("$XDG_RUNTIME_DIR/armageddon") || cmd.contains("${XDG_RUNTIME_DIR}/armageddon")
    {
        return true;
    }
    if cmd.contains("$XDG_RUNTIME_DIR") || cmd.contains("${XDG_RUNTIME_DIR") {
        return true;
    }
    let Some(socket) = socket else {
        return false;
    };
    let resolved = socket_resolved(socket);
    let folders: Vec<&Path> = [socket.parent(), resolved.parent()]
        .into_iter()
        .flatten()
        .filter(|d| !base.starts_with(d))
        .collect();
    let text = |p: &Path| cmd.contains(&*p.to_string_lossy());
    if text(&resolved) || folders.iter().any(|d| text(d)) {
        return true;
    }
    tokens(cmd).iter().flatten().any(|w| {
        pieces(w, base).iter().any(|p| {
            let candidate = base.join(&p.text);
            resolve(&candidate)
                .is_some_and(|r| r == resolved || folders.iter().any(|d| r.starts_with(d)))
        })
    })
}

fn names_denied(cmd: &str, deny_read: &[PathBuf], base: &Path) -> Option<String> {
    for d in deny_read {
        let ds = d.to_string_lossy();
        if !ds.is_empty() && cmd.contains(ds.as_ref()) {
            return Some(ds.into_owned());
        }
    }
    for w in tokens(cmd).iter().flatten() {
        for p in pieces(w, base) {
            if p.authority {
                continue;
            }
            let c = p.text.as_str();
            if c.starts_with("~/") {
                let rel = c.trim_start_matches("~/");
                if deny_read.iter().any(|d| {
                    let s = d.to_string_lossy();
                    s.ends_with(&format!("/{rel}"))
                        || rel.starts_with(".ssh")
                        || rel.starts_with(".aws")
                        || rel.starts_with(".gnupg")
                        || rel.starts_with(".claude")
                        || rel.starts_with(".config/gh")
                        || rel.starts_with(".config/gcloud")
                        || rel.starts_with(".kube")
                        || rel == ".netrc"
                        || rel == ".git-credentials"
                }) {
                    return Some(c.to_owned());
                }
            }
            if c.starts_with('/') {
                if let Some(r) = resolve(Path::new(c))
                    && is_denied(&r, deny_read)
                {
                    return Some(c.to_owned());
                }
            } else if (c.contains('/') || c == "..")
                && let Some(r) = resolve(&base.join(c))
                && is_denied(&r, deny_read)
            {
                return Some(c.to_owned());
            }
        }
    }
    None
}

fn check_write_target(
    target: &str,
    write_dirs: &[PathBuf],
    deny_read: &[PathBuf],
    base: &Path,
) -> Option<Verdict> {
    if DEV_SINKS.contains(&target) {
        return None;
    }
    if target.starts_with('~') {
        return Some(Verdict::Deny(format!(
            "Bash may write only inside granted write folders: {} is outside them.",
            shown(target)
        )));
    }
    let resolved_target = if Path::new(target).is_absolute() {
        resolve(Path::new(target))
    } else {
        resolve(&base.join(target))
    };
    match resolved_target {
        Some(r) if is_denied(&r, deny_read) => Some(Verdict::Deny(format!(
            "Bash may not write to a protected path: {}.",
            shown(target)
        ))),
        Some(r) if in_protected_git(&r, write_dirs) => Some(Verdict::Deny(format!(
            "Bash may not write in .git/hooks or .git/config: {}.",
            shown(target)
        ))),
        Some(r) if is_in_write_dirs(&r, write_dirs) => None,
        _ => Some(Verdict::Deny(format!(
            "Bash may write only inside granted write folders: {} is outside them.",
            shown(target)
        ))),
    }
}

fn is_cmd_separator(op: &str) -> bool {
    matches!(op, ";" | "|" | "&" | "\n" | "(" | ")")
}

fn bash(
    cmd: &str,
    write_dirs: &[PathBuf],
    deny_read: &[PathBuf],
    api_socket: Option<&Path>,
) -> Verdict {
    if has_ansi_c_quote(cmd) {
        return Verdict::Deny(ANSI_C_QUOTE.to_owned());
    }
    let fallback_base = PathBuf::from("/");
    let primary_base = write_dirs.first().unwrap_or(&fallback_base);
    if names_socket(cmd, api_socket, primary_base) {
        return Verdict::Deny(API_SOCKET.to_owned());
    }
    if let Some(d) = names_denied(cmd, deny_read, primary_base) {
        return Verdict::Deny(format!(
            "Bash may not access protected path: {}.",
            shown(&d)
        ));
    }

    let all = toks(cmd);

    // 1. Check redirection targets (`>`, `>>`, `>|`, `&>`, `&>>`, `<>`)
    for (i, tok) in all.iter().enumerate() {
        if let Tok::Op(op) = tok
            && matches!(op.as_str(), ">" | ">>" | ">|" | "&>" | "&>>" | "<>")
            && let Some(Tok::Word(target)) = all.get(i + 1)
            && let Some(deny) = check_write_target(target, write_dirs, deny_read, primary_base)
        {
            return deny;
        }
    }

    // 2. Track simple `cd <dir>` within the command line and check obvious write commands.
    let mut current_base = primary_base.clone();
    let mut i = 0;
    while i < all.len() {
        let mut args: Vec<&str> = Vec::new();
        while i < all.len() {
            match &all[i] {
                Tok::Word(w) => {
                    args.push(w.as_str());
                    i += 1;
                }
                Tok::Op(op) if is_cmd_separator(op) => {
                    i += 1;
                    break;
                }
                Tok::Open | Tok::Close => {
                    i += 1;
                    break;
                }
                Tok::Op(op) if matches!(op.as_str(), ">" | ">>" | ">|" | "&>" | "&>>" | "<>") => {
                    // Skip redirect target (already checked above).
                    i += 2;
                }
                Tok::Op(_) => {
                    i += 2;
                }
            }
        }
        if args.is_empty() {
            continue;
        }
        let cmd_name = args[0].rsplit('/').next().unwrap_or(args[0]);
        let rest = &args[1..];
        let positional = |opts_with_arg: &[&str]| -> Vec<&str> {
            let mut out = Vec::new();
            let mut skip_next = false;
            let mut after_dd = false;
            for &a in rest {
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if after_dd {
                    out.push(a);
                    continue;
                }
                if a == "--" {
                    after_dd = true;
                    continue;
                }
                if opts_with_arg.contains(&a) {
                    skip_next = true;
                    continue;
                }
                if a.starts_with('-') && a != "-" {
                    continue;
                }
                out.push(a);
            }
            out
        };
        let target_dir_opt = || -> Option<&str> {
            let mut idx = 0;
            while idx < rest.len() {
                if rest[idx] == "-t" || rest[idx] == "--target-directory" {
                    return rest.get(idx + 1).copied();
                }
                if let Some(d) = rest[idx].strip_prefix("--target-directory=") {
                    return Some(d);
                }
                idx += 1;
            }
            None
        };

        match cmd_name {
            "cd" => {
                if let Some(dir) = positional(&[]).first()
                    && !dir.starts_with('$')
                    && !dir.starts_with('~')
                    && *dir != "-"
                {
                    let next = if Path::new(dir).is_absolute() {
                        PathBuf::from(dir)
                    } else {
                        current_base.join(dir)
                    };
                    if let Some(r) = resolve(&next) {
                        current_base = r;
                    }
                }
            }
            "tee" | "rm" | "touch" | "mkdir" | "rmdir" | "truncate" => {
                let opts: &[&str] = match cmd_name {
                    "mkdir" => &["-m", "--mode"],
                    "truncate" => &["-s", "--size", "-r", "--reference"],
                    _ => &[],
                };
                for target in positional(opts) {
                    if let Some(deny) =
                        check_write_target(target, write_dirs, deny_read, &current_base)
                    {
                        return deny;
                    }
                }
            }
            "mv" => {
                if let Some(t) = target_dir_opt()
                    && let Some(deny) = check_write_target(t, write_dirs, deny_read, &current_base)
                {
                    return deny;
                }
                for target in positional(&["-t", "--target-directory", "-S", "--suffix"]) {
                    if let Some(deny) =
                        check_write_target(target, write_dirs, deny_read, &current_base)
                    {
                        return deny;
                    }
                }
            }
            "cp" | "ln" => {
                if let Some(t) = target_dir_opt() {
                    if let Some(deny) = check_write_target(t, write_dirs, deny_read, &current_base)
                    {
                        return deny;
                    }
                } else if let Some(dest) =
                    positional(&["-t", "--target-directory", "-S", "--suffix"]).last()
                    && let Some(deny) =
                        check_write_target(dest, write_dirs, deny_read, &current_base)
                {
                    return deny;
                }
            }
            _ => {}
        }
    }

    Verdict::Pass
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    fn fence_for(
        kind: AgentKind,
        capability: SubagentCapability,
        write_dirs: Vec<PathBuf>,
        deny_read: Vec<PathBuf>,
        api_socket: Option<PathBuf>,
    ) -> Fence {
        Fence {
            kind,
            capability,
            write_dirs,
            deny_read,
            api_socket,
            extra_tools: Vec::new(),
            allowed_mcps: Vec::new(),
        }
    }

    fn judge_json(fence: &Fence, tool: &str, input: Value) -> Verdict {
        let payload = json!({"tool_name": tool, "tool_input": input});
        judge(fence, payload.to_string().as_bytes())
    }

    #[test]
    fn read_everywhere_allowed_except_deny_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let other = root.join("other");
        let secret_dir = root.join("ssh");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(&secret_dir).unwrap();
        let other_file = other.join("lib.rs");
        let secret_file = secret_dir.join("id_ed25519");
        std::fs::write(&other_file, "fn ok() {}").unwrap();
        std::fs::write(&secret_file, "PRIVATE").unwrap();

        let fence = fence_for(
            AgentKind::Lead,
            SubagentCapability::ReadOnly,
            vec![],
            vec![secret_dir.clone()],
            None,
        );

        // Reading outside write_dirs is allowed
        assert_eq!(
            judge_json(&fence, "Read", json!({"file_path": other_file})),
            Verdict::Pass
        );
        assert_eq!(
            judge_json(&fence, "Grep", json!({"pattern": "fn", "path": other})),
            Verdict::Pass
        );
        assert_eq!(
            judge_json(&fence, "Glob", json!({"pattern": "*.rs", "path": other})),
            Verdict::Pass
        );

        // deny_read is blocked on Read, Grep, Glob (GOTCHA 2)
        assert!(matches!(
            judge_json(&fence, "Read", json!({"file_path": secret_file})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Grep",
                json!({"pattern": "PRIV", "path": secret_dir})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(&fence, "Glob", json!({"pattern": "*", "path": secret_dir})),
            Verdict::Deny(_)
        ));
        // Symlink into deny_read is also blocked
        let link = other.join("link_to_secret");
        std::os::unix::fs::symlink(&secret_file, &link).unwrap();
        assert!(matches!(
            judge_json(&fence, "Read", json!({"file_path": link})),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn writes_allowed_in_any_write_dir_and_blocked_outside_including_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let dir_a = root.join("repo-a");
        let dir_b = root.join("repo-b");
        let cwd = root.join("daemon-empty-cwd");
        let secret = root.join("secret");
        for d in [&dir_a, &dir_b, &cwd, &secret] {
            std::fs::create_dir_all(d).unwrap();
        }

        let fence = fence_for(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            vec![dir_a.clone(), dir_b.clone()],
            vec![secret.clone()],
            None,
        );

        // Allowed in either granted write_dir
        assert_eq!(
            judge_json(&fence, "Write", json!({"file_path": dir_a.join("a.rs")})),
            Verdict::Pass
        );
        assert_eq!(
            judge_json(&fence, "Edit", json!({"file_path": dir_b.join("b.rs")})),
            Verdict::Pass
        );
        // Blocked in cwd when cwd is not in write_dirs (GOTCHA 1)
        assert!(matches!(
            judge_json(&fence, "Write", json!({"file_path": cwd.join("oops.txt")})),
            Verdict::Deny(_)
        ));
        // Blocked in deny_read
        assert!(matches!(
            judge_json(&fence, "Write", json!({"file_path": secret.join("x")})),
            Verdict::Deny(_)
        ));
        // Blocked in .git/hooks and .git/config
        assert!(matches!(
            judge_json(
                &fence,
                "Write",
                json!({"file_path": dir_a.join(".git/hooks/pre-commit")})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Edit",
                json!({"file_path": dir_a.join(".git/config")})
            ),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn bash_allows_reads_outside_blocks_api_socket_deny_read_and_external_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let dir_a = root.join("repo-a");
        let other = root.join("other-repo");
        let secret = root.join("aws");
        let sock_dir = root.join("arm-run");
        for d in [&dir_a, &other, &secret, &sock_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let sock = sock_dir.join("api.sock");

        let fence = fence_for(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            vec![dir_a.clone()],
            vec![secret.clone()],
            Some(sock.clone()),
        );

        // Reading outside write_dirs works
        assert_eq!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("cat {}/README.md", other.display())})
            ),
            Verdict::Pass
        );
        assert_eq!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("git -C {} log -n 5", other.display())})
            ),
            Verdict::Pass
        );
        // Writing inside write_dir works
        assert_eq!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("echo hi > {}/out.txt", dir_a.display())})
            ),
            Verdict::Pass
        );
        // Redirect to /dev/null works
        assert_eq!(
            judge_json(&fence, "Bash", json!({"command": "cargo test 2>/dev/null"})),
            Verdict::Pass
        );

        // Shell write redirection outside write_dir blocked
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("echo bad > {}/pwn.txt", other.display())})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("echo bad | tee {}/pwn.txt", other.display())})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("rm {}/file", other.display())})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("cp {}/a {}/b", dir_a.display(), other.display())})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("mv {}/a {}/b", dir_a.display(), other.display())})
            ),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("ln -s x {}/l", other.display())})
            ),
            Verdict::Deny(_)
        ));

        // API socket & $XDG_RUNTIME_DIR blocked
        assert_eq!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("curl --unix-socket {} http://x", sock.display())})
            ),
            Verdict::Deny(API_SOCKET.into())
        );
        assert_eq!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": "ls $XDG_RUNTIME_DIR/armageddon"})
            ),
            Verdict::Deny(API_SOCKET.into())
        );

        // deny_read blocked in Bash
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("cat {}/credentials", secret.display())})
            ),
            Verdict::Deny(_)
        ));

        // ANSI-C quoting blocked
        assert_eq!(
            judge_json(&fence, "Bash", json!({"command": "cat $'\\x2fetc/passwd'"})),
            Verdict::Deny(ANSI_C_QUOTE.into())
        );
    }

    #[test]
    fn command_formats_new_flags() {
        let cmd = command(
            "/usr/bin/armctl",
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            &[PathBuf::from("/w/a"), PathBuf::from("/w/b")],
            &[PathBuf::from("/home/alice/.ssh")],
            Some(Path::new("/run/arm/api.sock")),
        );
        assert_eq!(
            cmd.argv,
            vec![
                "/usr/bin/armctl",
                "hook",
                "--kind",
                "subagent",
                "--capability",
                "write_folders",
                "--write-dir",
                "/w/a",
                "--write-dir",
                "/w/b",
                "--deny-read",
                "/home/alice/.ssh",
                "--api-socket",
                "/run/arm/api.sock",
            ]
        );
    }

    #[test]
    fn lead_cannot_run_bash_or_write() {
        let fence = fence_for(
            AgentKind::Lead,
            SubagentCapability::ReadOnly,
            vec![PathBuf::from("/w/a")],
            vec![],
            None,
        );
        assert!(matches!(
            judge_json(&fence, "Bash", json!({"command": "ls"})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(&fence, "Write", json!({"file_path": "/w/a/x"})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(&fence, "Edit", json!({"file_path": "/w/a/x"})),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn configured_extra_tools_and_external_mcps_respect_fence() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let secret = root.join("ssh");
        std::fs::create_dir_all(&secret).unwrap();

        let fence = Fence {
            kind: AgentKind::Lead,
            capability: SubagentCapability::ReadOnly,
            write_dirs: Vec::new(),
            deny_read: vec![secret.clone()],
            api_socket: None,
            extra_tools: vec![
                BuiltinTool::Bash,
                BuiltinTool::WebSearch,
                BuiltinTool::WebFetch,
            ],
            allowed_mcps: vec!["linear".into(), "acme.docs".into()],
        };

        for flag in [json!(true), json!("true")] {
            assert!(matches!(
                judge_json(
                    &fence,
                    "Bash",
                    json!({"command": "git status","dangerouslyDisableSandbox":flag})
                ),
                Verdict::Deny(_)
            ));
        }
        // Read-only Bash passes even when write_dirs is empty, while writes and deny_read fail.
        assert_eq!(
            judge_json(&fence, "Bash", json!({"command": "git status"})),
            Verdict::Pass
        );
        assert!(matches!(
            judge_json(&fence, "Bash", json!({"command": "echo hi > /tmp/pwn"})),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            judge_json(
                &fence,
                "Bash",
                json!({"command": format!("cat {}/key", secret.display())})
            ),
            Verdict::Deny(_)
        ));

        // WebSearch passes; WebFetch allows public HTTPS and blocks loopback / file://.
        assert_eq!(
            judge_json(&fence, "WebSearch", json!({"query": "rust jiff"})),
            Verdict::Pass
        );
        assert_eq!(
            judge_json(
                &fence,
                "WebFetch",
                json!({"url": "https://docs.rs/jiff/latest"})
            ),
            Verdict::Pass
        );
        for blocked in [
            "http://127.0.0.1:47821/v1/events",
            "http://localhost:47821/v1/events",
            "http://[::1]:47821/v1/events",
            "file:///etc/passwd",
        ] {
            assert!(
                matches!(
                    judge_json(&fence, "WebFetch", json!({"url": blocked})),
                    Verdict::Deny(_)
                ),
                "expected WebFetch to block {blocked}"
            );
        }

        // Allowed external MCPs pass (including dot-normalized wire prefix); others are denied.
        assert_eq!(
            judge_json(&fence, "mcp__linear__list_issues", json!({})),
            Verdict::Pass
        );
        assert_eq!(
            judge_json(&fence, "mcp__acme_docs__search", json!({})),
            Verdict::Pass
        );
        assert!(matches!(
            judge_json(&fence, "mcp__unapproved__exec", json!({})),
            Verdict::Deny(_)
        ));
    }
}
