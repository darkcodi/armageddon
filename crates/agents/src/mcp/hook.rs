//! The `PreToolUse` hook's judge (`armctl hook`): a call its role lacks is denied, and the
//! coder's writes outside its worktree are denied.
//!
//! - It fails closed: input it can't read is denied.
//! - The worktree comes from its own arguments, which the daemon writes into `--settings`,
//!   never from stdin's `cwd`, which a `cd` changes.
//! - Paths are resolved, `..` and symlinks included, before they are judged.
//! - It never answers `allow`: a call it lets through gets no output, so Claude Code's own
//!   permission flow still runs.
//! - Bash is judged word by word, as a net for the obvious. The coder's sandbox is the fence
//!   (its own namespaces, no Unix sockets, writes held to the worktree).
//! - The worktree's `.git` is refused to Write and Bash alike, by name in any case and, for a
//!   path, by file identity. That is a net too: Bash can rewrite `.git` by means no word
//!   shows (a glob, printf, a hard link), and the sandbox allows it, since the file is inside
//!   the worktree. The guard that holds is the daemon's: git it runs in a coder's worktree
//!   names the gitdir it made (`--git-dir`, `--work-tree`), turns off `core.fsmonitor` and
//!   `core.hooksPath`, and checks `<worktree>/.git` still names that gitdir.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use super::catalogue::by_name;
use crate::model::{BuiltinTool, MCP_SERVER, McpTool, Role};
use crate::roles::RoleSpec;
use crate::spec::HookCommand;

/// The most of stdin read.
pub const MAX_INPUT: usize = armageddon_proto::limits::MAX_CALL_BODY_BYTES;
/// Symlinks followed in one path.
const MAX_LINKS: usize = 40;
/// The longest path or word shown in a reason.
const SHOWN: usize = 200;

/// Read-only paths Bash may name outside the worktree.
const DEV_FILES: [&str; 4] = ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr"];
// Not /proc/self: /proc/self/root is a way back to /.
const SYSTEM_TREES: [&str; 6] = ["/usr", "/bin", "/lib", "/lib64", "/etc", "/opt"];

/// The hook as a session's `--settings` runs it: `armctl hook --role ROLE`, the coder's
/// worktree, and the daemon's API socket, which Bash may not name.
pub fn command(
    armctl: &str,
    role: Role,
    worktree: Option<&Path>,
    api_socket: Option<&Path>,
) -> HookCommand {
    let mut argv = vec![
        armctl.to_owned(),
        "hook".into(),
        "--role".into(),
        role.as_str().into(),
    ];
    if let Some(w) = worktree {
        argv.extend(["--worktree".into(), w.display().to_string()]);
    }
    if let Some(a) = api_socket {
        argv.extend(["--api-socket".into(), a.display().to_string()]);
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
    Mcp(McpTool),
    /// Not one the hook knows: denied.
    Unknown,
}

/// How a built-in a role may be given is judged: every one is, by this match.
pub fn builtin_class(b: BuiltinTool) -> Class {
    match b {
        BuiltinTool::Read | BuiltinTool::Grep | BuiltinTool::Glob => Class::ReadOnly,
        BuiltinTool::Edit | BuiltinTool::Write => Class::Writes("file_path"),
        BuiltinTool::Bash => Class::Shell,
    }
}

/// The closed list: a built-in not on it is denied.
pub fn class(tool: &str) -> Class {
    match tool {
        "Read" | "Grep" | "Glob" => Class::ReadOnly,
        "Edit" | "Write" | "MultiEdit" => Class::Writes("file_path"),
        "NotebookEdit" => Class::Writes("notebook_path"),
        "Bash" => Class::Shell,
        _ => tool
            .strip_prefix("mcp__")
            .and_then(|r| r.strip_prefix(MCP_SERVER))
            .and_then(|r| r.strip_prefix("__"))
            .and_then(by_name)
            .map_or(Class::Unknown, Class::Mcp),
    }
}

/// What the daemon gives the hook: the run's role, the coder's worktree, canonical, and the
/// daemon's API socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fence {
    pub role: Role,
    pub worktree: Option<PathBuf>,
    pub api_socket: Option<PathBuf>,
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

pub(crate) fn in_role(role: Role, tool: &str, class: Class) -> bool {
    let spec = RoleSpec::of(role);
    match class {
        Class::Mcp(t) => spec.mcp_tools().any(|m| m == t),
        _ => spec.tools.iter().any(|b| b.name() == tool),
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
    if !in_role(fence.role, tool, class) {
        return Verdict::Deny(format!("This role has no tool {}.", shown(tool)));
    }
    let input = call.get("tool_input").unwrap_or(&Value::Null);
    match class {
        Class::ReadOnly | Class::Mcp(_) => Verdict::Pass,
        Class::Unknown => Verdict::Deny(format!(
            "Armageddon's hook doesn't know {}, so it is refused.",
            shown(tool)
        )),
        Class::Writes(field) => {
            let Some(w) = &fence.worktree else {
                return Verdict::Deny(format!("This run has no worktree, so {tool} is refused."));
            };
            let Some(path) = input.get(field).and_then(Value::as_str) else {
                return Verdict::Deny(format!("{tool} needs {field}, a path inside the worktree."));
            };
            write_path(tool, path, w)
        }
        Class::Shell => {
            let Some(w) = &fence.worktree else {
                return Verdict::Deny("This run has no worktree, so Bash is refused.".into());
            };
            let Some(cmd) = input.get("command").and_then(Value::as_str) else {
                return Verdict::Deny("Bash needs a command.".into());
            };
            if let Some(a) = &fence.api_socket
                && names_socket(cmd, a, w)
            {
                return Verdict::Deny(API_SOCKET.to_owned());
            }
            bash(cmd, w)
        }
    }
}

fn write_path(tool: &str, path: &str, worktree: &Path) -> Verdict {
    let p = Path::new(path);
    if !p.is_absolute() {
        return Verdict::Deny(format!(
            "{tool} needs an absolute path inside the worktree, not {}.",
            shown(path)
        ));
    }
    match resolve(p) {
        Some(r) if in_git_dir(&r, worktree) => Verdict::Deny(format!(
            "{tool} may not write in the worktree's .git: {} is there.",
            shown(path)
        )),
        Some(r) if r.starts_with(worktree) => Verdict::Pass,
        _ => Verdict::Deny(format!(
            "{tool} may write only inside the worktree: {} is outside it.",
            shown(path)
        )),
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

/// The words of a shell command, with quotes removed. Operators (`; | & ( ) < >`,
/// backticks and newlines) split words, and so do `$(` and backticks inside double quotes,
/// where the shell runs them too.
pub fn words(cmd: &str) -> Vec<String> {
    tokens(cmd).into_iter().flatten().collect()
}

/// Where the tokenizer is, innermost last: inside double quotes, or inside a command
/// substitution opened within them (`$(…)`, with its open parentheses, or backticks).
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
            Tok::Op | Tok::Open | Tok::Close => None,
        })
        .collect()
}

/// A shell token.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    /// An operator.
    Op,
    /// The start of a command substitution: `$(` or a backtick, quoted or not.
    Open,
    /// Its end.
    Close,
}

/// The tokens of a command, with quotes removed.
///
/// `$(` and a backtick, inside double quotes or not, open a command the shell runs: they
/// split as [`Tok::Open`], the command's own words are read as words (so the hook judges
/// them), and its end splits as [`Tok::Close`] before the text goes on. `\$(` and `` \` ``
/// stay text.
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
                split(&mut cur, &mut any, &mut out, Tok::Op);
            }
            ')' => {
                let t = match nest.last_mut() {
                    Some(Nest::Dollar(0)) => {
                        nest.pop();
                        Tok::Close
                    }
                    Some(Nest::Dollar(open)) => {
                        *open -= 1;
                        Tok::Op
                    }
                    _ => Tok::Op,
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
            ';' | '|' | '&' | '<' | '>' | '\n' => split(&mut cur, &mut any, &mut out, Tok::Op),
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

/// Whether a name is `.git` in any case: on a file system that folds case (macOS's, by
/// default), `.GIT` is the same file.
fn is_git_name(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().eq_ignore_ascii_case(b".git")
}

/// Whether a resolved path is in the worktree's git folder (or, in a linked worktree, is the
/// file that says where it is). Git reads its config there, and runs what the config names
/// when the daemon later runs git in the worktree, outside the sandbox.
///
/// The first component under the worktree is compared by name, ignoring case, and by file
/// identity with `<worktree>/.git`, which also catches a hard link to it.
pub(crate) fn in_git_dir(p: &Path, worktree: &Path) -> bool {
    let Some(Component::Normal(first)) = p
        .strip_prefix(worktree)
        .ok()
        .and_then(|rest| rest.components().next())
    else {
        return false;
    };
    if is_git_name(first) {
        return true;
    }
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| {
        std::fs::symlink_metadata(p)
            .ok()
            .map(|m| (m.dev(), m.ino()))
    };
    match (id(&worktree.join(first)), id(&worktree.join(".git"))) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// One of bash's `cd` options: `-L`, `-P`, `-e`, `-@`, alone or together (`-Pe`).
fn is_cd_option(w: &str) -> bool {
    w.strip_prefix('-')
        .is_some_and(|o| !o.is_empty() && o.chars().all(|c| matches!(c, 'L' | 'P' | 'e' | '@')))
}

fn is_pathlike(s: &str) -> bool {
    Path::new(s)
        .components()
        .any(|c| is_git_name(c.as_os_str()))
        || s.starts_with('/')
        || s.starts_with('~')
        || s == ".."
        || s.starts_with("../")
        || s.contains("/../")
        || s.ends_with("/..")
}

/// A read-only system path, by its letters alone (no `..`).
fn system(s: &str) -> bool {
    let p = Path::new(s);
    if p.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    DEV_FILES.contains(&s) || SYSTEM_TREES.iter().any(|t| p.starts_with(t))
}

/// The deny for a `cd` with no folder.
pub const CD_HOME: &str = "Bash may touch only the worktree: cd with no folder goes to the \
                           home folder, outside the worktree.";
/// The deny for `cd -`.
pub const CD_BACK: &str = "Bash may touch only the worktree: cd - goes back to the folder \
                           before, which may be outside the worktree.";
/// The deny for a `cd` whose folder holds a variable, inside a command that gives it too.
pub const CD_VARIABLE: &str =
    "Bash may touch only the worktree: cd to a folder given by a variable can't be checked.";
/// The deny for a Bash line that names the daemon's API socket or its folder.
pub const API_SOCKET: &str = "Bash may not reach Armageddon's API socket.";

/// Whether a word holds a shell parameter: `$NAME`, `${…}`, or a positional or special one
/// (`$1`, `$@`, `$?`). A `$` written in single quotes reads the same: the tokenizer has
/// removed them, and the hook asks rather than guess.
fn has_variable(w: &str) -> bool {
    let mut cs = w.chars().peekable();
    while let Some(c) = cs.next() {
        if c == '$'
            && cs
                .peek()
                .is_some_and(|n| n.is_ascii_alphanumeric() || "_{@*#?$!-".contains(*n))
        {
            return true;
        }
    }
    false
}

/// The daemon's API socket as the kernel reaches it: its folder resolved, its name kept (it
/// is a socket, not a link). The path as given when the folder can't be resolved.
pub fn socket_resolved(socket: &Path) -> PathBuf {
    match (socket.parent(), socket.file_name()) {
        (Some(dir), Some(name)) if socket.is_absolute() => {
            resolve(dir).map_or_else(|| socket.to_owned(), |d| d.join(name))
        }
        _ => socket.to_owned(),
    }
}

/// Whether a Bash line names the API socket or its folder: in its text, the socket resolved
/// or its folder as given or resolved; in any word that resolves to either, or into the folder, read from the worktree
/// (`in/api.sock` through a link there); or by `$XDG_RUNTIME_DIR`, where the daemon keeps
/// it. When the worktree is inside the socket's folder, only the socket itself counts.
fn names_socket(cmd: &str, socket: &Path, worktree: &Path) -> bool {
    if cmd.contains("$XDG_RUNTIME_DIR") || cmd.contains("${XDG_RUNTIME_DIR") {
        return true;
    }
    let resolved = socket_resolved(socket);
    let folders: Vec<&Path> = [socket.parent(), resolved.parent()]
        .into_iter()
        .flatten()
        .filter(|d| !worktree.starts_with(d))
        .collect();
    let text = |p: &Path| cmd.contains(&*p.to_string_lossy());
    if text(&resolved) || folders.iter().any(|d| text(d)) {
        return true;
    }
    tokens(cmd).iter().flatten().any(|w| {
        std::iter::once(w.as_str())
            .chain(w.split('=').skip(1))
            .filter_map(|c| {
                resolve(&if c.starts_with('/') {
                    PathBuf::from(c)
                } else {
                    worktree.join(c)
                })
            })
            .any(|r| r == resolved || folders.iter().any(|d| r.starts_with(d)))
    })
}

fn bash(cmd: &str, worktree: &Path) -> Verdict {
    let deny = |w: &str| {
        Verdict::Deny(format!(
            "Bash may touch only the worktree: {} is outside it.",
            shown(w)
        ))
    };
    let all = toks(cmd);
    let word = |j: usize| match all.get(j) {
        Some(Tok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    for i in 0..all.len() {
        if word(i) != Some("cd") {
            continue;
        }
        // `cd` reads its options and `--` first. Then nothing goes home, and `-` goes back
        // where the shell was. A folder a command gives (`cd "$(…)"`) is a folder: the
        // command's own words are judged below.
        let mut j = i + 1;
        loop {
            match word(j) {
                Some("--") => {
                    j += 1;
                    break;
                }
                Some(w) if is_cd_option(w) => j += 1,
                _ => break,
            }
        }
        // The folder runs to the first operator outside a command substitution: its
        // command's words are in it too, so `$(echo $X)` can't hide a variable.
        let mut depth = 0usize;
        let target = all.get(j..).unwrap_or_default().iter().take_while(|t| {
            match t {
                Tok::Open => depth += 1,
                // A backtick that closes the command `cd` is in (`` `cd` ``) ends it.
                Tok::Close if depth == 0 => return false,
                Tok::Close => depth -= 1,
                Tok::Op => return depth > 0,
                Tok::Word(_) => {}
            }
            true
        });
        if target
            .into_iter()
            .any(|t| matches!(t, Tok::Word(w) if has_variable(w)))
        {
            return Verdict::Deny(CD_VARIABLE.to_owned());
        }
        match (all.get(j), word(j)) {
            (Some(Tok::Open), _) => {}
            (_, None | Some("~" | "~/")) => return Verdict::Deny(CD_HOME.to_owned()),
            (_, Some("-")) => return Verdict::Deny(CD_BACK.to_owned()),
            (_, Some(_)) => {}
        }
    }
    for var in ["HOME", "OLDPWD"] {
        if cmd.contains(&format!("${var}")) || cmd.contains(&format!("${{{var}")) {
            return deny(&format!("${var}"));
        }
    }
    let ts = tokens(cmd);
    let ws: Vec<&String> = ts.iter().flatten().collect();
    for w in ws {
        let after_eq = w.split('=').skip(1);
        for c in std::iter::once(w.as_str()).chain(after_eq) {
            if !is_pathlike(c) {
                continue;
            }
            if c.starts_with('~') {
                return deny(c);
            }
            if system(c) {
                continue;
            }
            let full = if c.starts_with('/') {
                PathBuf::from(c)
            } else {
                worktree.join(c)
            };
            match resolve(&full) {
                Some(r) if in_git_dir(&r, worktree) => {
                    return Verdict::Deny(format!(
                        "Bash may not touch the worktree's .git: {} is there.",
                        shown(c)
                    ));
                }
                Some(r) if r.starts_with(worktree) => {}
                _ => return deny(c),
            }
        }
    }
    Verdict::Pass
}
