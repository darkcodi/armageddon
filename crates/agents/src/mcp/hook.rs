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
//!   (its own namespaces, no Unix sockets, writes held to the worktree). A word is judged
//!   whole and in the pieces a program may read as paths ([`pieces`]): `UNIX-CONNECT:x`,
//!   `--out=x`, an interpreter's `open('x')`.
//! - `$(pwd)`, `$(pwd -L)`, `$(pwd -P)`, `` `pwd` `` and the same with `builtin pwd`, exactly so
//!   written, are read as `$PWD`, past the cd checks (`cd "$(pwd)"` is a folder a command
//!   gives).
//! - Where the worktree's path holds a space, a line that splits it is denied ([`split`]): an
//!   unquoted `$PWD`, a variable assigned it on the same line, and the same in a second parse.
//!   The hook reads three second parses: eval's text, trap's action and a shell's `-c` body.
//!   It doesn't read text a shell gets on stdin (here-strings, heredocs, a pipe into a shell),
//!   `source` or `.`, a variable it can't follow (set by `read`, `printf -v`,
//!   `for P in "$PWD"`, or on another line), or a command's output it can't know
//!   (`$(git rev-parse --show-toplevel)`): those pass, and the sandbox holds them.
//! - The worktree's `.git` is refused to Write and Bash alike, by name in any case and, for a
//!   path, by file identity. That is a net too: Bash can rewrite `.git` by means no word
//!   shows (a glob, printf, a hard link), and the sandbox allows it, since the file is inside
//!   the worktree. The guard that holds is the daemon's: git it runs in a coder's worktree
//!   names the gitdir it made (`--git-dir`, `--work-tree`), turns off `core.fsmonitor` and
//!   `core.hooksPath`, and checks `<worktree>/.git` still names that gitdir.

mod split;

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
    /// Dynamic bridge read tool (`mcp__armageddon__bridge_read__*`).
    DynamicRead,
    /// Dynamic bridge proposal tool (`mcp__armageddon__bridge_propose__*`).
    DynamicPropose,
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
            None => Class::Unknown,
        },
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
        Class::DynamicRead => {
            spec.mcp_tools().any(|m| m == McpTool::BridgeRequest) || role == Role::Assistant
        }
        Class::DynamicPropose => spec.mcp_tools().any(|m| m == McpTool::ProposeAction),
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
        Class::ReadOnly | Class::Mcp(_) | Class::DynamicRead | Class::DynamicPropose => {
            Verdict::Pass
        }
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

/// Whether the text after a `$` names `PWD`: `PWD` with no name going on, or `{PWD}`.
fn names_pwd(rest: &str) -> bool {
    rest.starts_with("{PWD}")
        || rest
            .strip_prefix("PWD")
            .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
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

/// Where a word splits into the pieces a program may read as paths, besides whitespace.
const PIECE_SPLIT: [char; 14] = [
    '=', ':', ',', ';', '\'', '"', '(', ')', '[', ']', '{', '}', '<', '>',
];

/// A part of a Bash word a program may take as a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) text: String,
    /// A URL's authority (`//host:port/…` after `https:`), which names no file.
    pub(crate) authority: bool,
    /// What split it off the word: `None` for the word itself.
    pub(crate) after: Option<char>,
}

impl Piece {
    /// Whether the general check may let this piece go unjudged: split off at something
    /// other than `=` (text inside a sed script or an interpreter's code, more than an
    /// argument), and absolute with no `..` under a top folder that doesn't exist (`s/a(/b(/`
    /// gives `/b`). Nothing can be read there, and only root makes a folder at `/`.
    /// Bare `/` and `..` are never skipped: `python3 -c "os.chdir('../..')"` must be denied.
    fn loose(&self) -> bool {
        if matches!(self.after, None | Some('=')) {
            return false;
        }
        let t = self.text.as_str();
        let path = Path::new(t);
        match path.components().nth(1) {
            // With no `..`: a program that normalizes by the letters (`os.path.normpath`,
            // `realpath -m`) would take `/nope/../x` to `/x`.
            Some(Component::Normal(top))
                if t.starts_with('/') && !path.components().any(|c| c == Component::ParentDir) =>
            {
                std::fs::symlink_metadata(Path::new("/").join(top)).is_err()
            }
            _ => false,
        }
    }
}

/// A word as the hook judges it: with `$PWD` and `${PWD}` read as the worktree, the word
/// whole, then its pieces, split at whitespace and [`PIECE_SPLIT`] (`UNIX-CONNECT:in/x,retry=3`
/// gives `in/x`; `Peer=>"in/x"` gives `in/x`).
///
/// A piece split off that starts with exactly two slashes is a URL's authority, and names no
/// file, except after `file`: there `//host/x` is the path `/x`. Three slashes start a path
/// (`file:///x`), and so does the word itself (`//etc/x`).
///
/// The worktree's own path, as given and as resolved, is never cut: on macOS every worktree
/// is under `Application Support`.
pub(crate) fn pieces(word: &str, worktree: &Path) -> Vec<Piece> {
    let word = with_pwd(word, worktree);
    let splits = |c: char| c.is_whitespace() || PIECE_SPLIT.contains(&c);
    let given = worktree.to_string_lossy().into_owned();
    let resolved = resolve(worktree).map(|r| r.to_string_lossy().into_owned());
    // Which of the word's bytes are the worktree's path.
    let mut kept = vec![false; word.len()];
    for w in std::iter::once(given.as_str()).chain(resolved.as_deref()) {
        for (i, m) in word.match_indices(w) {
            kept.iter_mut()
                .skip(i)
                .take(m.len())
                .for_each(|b| *b = true);
        }
    }
    // Each part, with the character that split it off (`None` for the first).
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
        // Exactly two slashes and then a host: `//` alone, or `///x`, is a path.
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

/// The command substitutions that print the working folder, exactly so written: `$(pwd)`,
/// `` `pwd` ``, with `-L` or `-P`, and with `builtin`.
fn pwd_commands() -> impl Iterator<Item = String> {
    [
        "pwd",
        "pwd -L",
        "pwd -P",
        "builtin pwd",
        "builtin pwd -L",
        "builtin pwd -P",
    ]
    .into_iter()
    .flat_map(|c| [format!("$({c})"), format!("`{c}`")])
}

/// `cmd` with each of [`pwd_commands`] read as `${PWD}`: what it prints is the shell's working
/// folder, `$PWD`, and it is quoted (or not) where it stands, as `$PWD` would be. Inside single
/// quotes or after a backslash both are text alike.
fn pwd_as_variable(cmd: &str) -> std::borrow::Cow<'_, str> {
    if !pwd_commands().any(|c| cmd.contains(c.as_str())) {
        return std::borrow::Cow::Borrowed(cmd);
    }
    let mut out = cmd.to_owned();
    for c in pwd_commands() {
        out = out.replace(c.as_str(), "${PWD}");
    }
    std::borrow::Cow::Owned(out)
}

/// A word with `$PWD` and `${PWD}` read as the worktree's path. `$PWDX` is another variable,
/// and stays as written.
fn with_pwd(word: &str, worktree: &Path) -> String {
    let w = worktree.to_string_lossy();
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

/// Whether a word holds `${PWD` followed by anything but `}`: `${PWD%/*}`, `${PWD/a/b}`.
fn pwd_operator(word: &str) -> bool {
    word.match_indices("${PWD")
        .any(|(i, m)| word.get(i + m.len()..).and_then(|r| r.chars().next()) != Some('}'))
}

/// A piece as a path: as written when absolute (`join` keeps an absolute path whole), else
/// from the worktree.
fn from_worktree(piece: &str, worktree: &Path) -> PathBuf {
    worktree.join(piece)
}

/// A read-only system path: [`DEV_FILES`], or an absolute path with no `..` whose
/// symlink-resolved target stays within [`SYSTEM_TREES`].
fn system(s: &str) -> bool {
    if DEV_FILES.contains(&s) {
        return true;
    }
    let trees = SYSTEM_TREES.map(Path::new);
    system_in(s, &trees)
}

fn system_in(s: &str, trees: &[&Path]) -> bool {
    let p = Path::new(s);
    if !p.is_absolute() || p.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    let Some(resolved) = resolve(p) else {
        return false;
    };
    trees
        .iter()
        .any(|&t| resolved.starts_with(t) || resolve(t).is_some_and(|rt| resolved.starts_with(&rt)))
}

/// Whether `cmd` contains ANSI-C quoting (`$'...'`) outside a literal single-quoted string.
/// Also catches `\$'` inside double quotes (e.g. `sh -c "cat \$'\x2fetc\x2fpasswd'"`), while
/// allowing a literal `$` at the end of a single-quoted word (`cd 'a$'`).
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

/// Whether `w` is a `pushd` directory-stack rotation argument (`+0`, `+1`, `-1`, …).
fn is_pushd_stack_arg(w: &str) -> bool {
    w.strip_prefix(['+', '-'])
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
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
/// The deny for a word that names a place by `${PWD` and an operator (`${PWD%/*}`, the
/// worktree's parent), which the hook can't read.
pub const PWD_VARIABLE: &str =
    "Bash may touch only the worktree: a folder given by a variable can't be checked.";
/// The deny for a `$PWD` the shell would split, in a worktree whose path holds a space, a tab
/// or a newline (on macOS, every worktree is under `Application Support`): outside quotes, in
/// a variable that carries it, in eval's arguments, or in a shell's `-c` body.
pub const PWD_UNQUOTED: &str = "Bash may touch only the worktree: an unquoted $PWD splits at \
     the space in its path. Quote it: \"$PWD/…\".";
/// The deny for the worktree's path written out where a line splits it again: in eval's
/// arguments, or unquoted in a shell's `-c` body.
pub const PATH_SPLIT: &str = "Bash may touch only the worktree: its path has a space, and \
     this line splits it there. Quote the path.";
/// The deny for a Bash line that names the daemon's API socket or its folder.
pub const API_SOCKET: &str = "Bash may not reach Armageddon's API socket.";
/// The deny for ANSI-C quoting (`$'...'`), whose hex/octal escapes can hide arbitrary paths.
pub const ANSI_C_QUOTE: &str =
    "Bash may touch only the worktree: ANSI-C quoting ($'...') can't be checked.";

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
/// or its folder as given or resolved; in any word or [piece](pieces) that resolves to
/// either, or into the folder, read from the worktree (`in/api.sock` through a link there,
/// `UNIX-CONNECT:in/api.sock`, `$PWD/in/api.sock`); or by `$XDG_RUNTIME_DIR`, where the
/// daemon keeps it. When the worktree is inside the socket's folder, only the socket itself
/// counts. A URL's authority counts too: `//run/x` is `/run/x` to the kernel.
fn names_socket(cmd: &str, socket: &Path, worktree: &Path) -> bool {
    if has_ansi_c_quote(cmd)
        || cmd.contains("$XDG_RUNTIME_DIR")
        || cmd.contains("${XDG_RUNTIME_DIR")
    {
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
        pieces(w, worktree).iter().any(|p| {
            resolve(&from_worktree(&p.text, worktree))
                .is_some_and(|r| r == resolved || folders.iter().any(|d| r.starts_with(d)))
        })
    })
}

fn bash(cmd: &str, worktree: &Path) -> Verdict {
    let deny = |w: &str| {
        Verdict::Deny(format!(
            "Bash may touch only the worktree: {} is outside it.",
            shown(w)
        ))
    };
    if has_ansi_c_quote(cmd) {
        return Verdict::Deny(ANSI_C_QUOTE.to_owned());
    }
    let all = toks(cmd);
    let word = |j: usize| match all.get(j) {
        Some(Tok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    for i in 0..all.len() {
        let Some(cmd_word @ ("cd" | "pushd")) = word(i) else {
            continue;
        };
        // `cd`/`pushd` read their options and `--` first. Then nothing goes home / swaps
        // stack, `-` goes back where the shell was, and any explicit folder must resolve
        // inside the worktree (never into SYSTEM_TREES). A folder a command gives
        // (`cd "$(…)"`) is a folder: the command's own words are judged below.
        let mut j = i + 1;
        loop {
            match word(j) {
                Some("--") => {
                    j += 1;
                    break;
                }
                Some(w) if cmd_word == "cd" && is_cd_option(w) => j += 1,
                Some("-n") if cmd_word == "pushd" => j += 1,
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
            (_, Some(dir)) if cmd_word == "pushd" && is_pushd_stack_arg(dir) => {
                return Verdict::Deny(CD_BACK.to_owned());
            }
            (_, Some(dir)) => {
                if dir.starts_with('~') {
                    return deny(dir);
                }
                match resolve(&from_worktree(&with_pwd(dir, worktree), worktree)) {
                    Some(r) if in_git_dir(&r, worktree) => {
                        return Verdict::Deny(format!(
                            "Bash may not touch the worktree's .git: {} is there.",
                            shown(dir)
                        ));
                    }
                    Some(r) if r.starts_with(worktree) => {}
                    _ => return deny(dir),
                }
            }
        }
    }
    // After the cd checks: `cd "$(pwd)"` is a folder a command gives, as before.
    let cmd = &pwd_as_variable(cmd);
    for var in ["HOME", "OLDPWD"] {
        if cmd.contains(&format!("${var}")) || cmd.contains(&format!("${{{var}")) {
            return deny(&format!("${var}"));
        }
    }
    // Bash splits an unquoted `$PWD` at IFS after expanding it, so in such a worktree it is
    // two words, and the first is outside (`touch $PWD/x` makes `…/Application`). So do a
    // variable that carries it, eval, and a shell's `-c` body: [`split`].
    if worktree.to_string_lossy().contains([' ', '\t', '\n'])
        && let Some(s) = split::splits(cmd, worktree)
    {
        return Verdict::Deny(
            match s {
                split::Split::Pwd => PWD_UNQUOTED,
                split::Split::Path => PATH_SPLIT,
            }
            .to_owned(),
        );
    }
    // Every piece, not only those that look like paths: a plain `out/x` reaches outside
    // through a link the worktree holds.
    for w in tokens(cmd).iter().flatten() {
        if pwd_operator(w) {
            return Verdict::Deny(PWD_VARIABLE.to_owned());
        }
        for p in pieces(w, worktree) {
            if p.authority || p.loose() {
                continue;
            }
            let c = p.text.as_str();
            if c.starts_with('~') {
                return deny(c);
            }
            if system(c) {
                continue;
            }
            match resolve(&from_worktree(c, worktree)) {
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    /// The daemon gives the worktree canonical, but the hook keeps both forms whole: a
    /// worktree given through a link, both with a space.
    #[test]
    fn the_worktree_is_kept_whole_as_given_and_as_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let real = root.join("Application Support").join("wt");
        std::fs::create_dir_all(&real).unwrap();
        let given = root.join("My Link");
        std::os::unix::fs::symlink(root.join("Application Support"), &given).unwrap();
        let given = given.join("wt");
        for w in [&given, &real] {
            let word = format!("x:{}/src/x", w.display());
            let texts: Vec<String> = pieces(&word, &given).into_iter().map(|p| p.text).collect();
            assert_eq!(
                texts,
                [
                    word.clone(),
                    "x".to_owned(),
                    format!("{}/src/x", w.display())
                ]
            );
        }
        // To its last character, when that is one a word splits at.
        let w = root.join("Application Support").join("wt (2)");
        std::fs::create_dir_all(&w).unwrap();
        let word = format!("{}:x", w.display());
        let texts: Vec<String> = pieces(&word, &w).into_iter().map(|p| p.text).collect();
        assert_eq!(
            texts,
            [word.clone(), w.display().to_string(), "x".to_owned()]
        );
    }

    #[test]
    fn system_in_rejects_symlink_escaping_a_system_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let sys = root.join("sys");
        let outside = root.join("outside");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let real = sys.join("real");
        let secret = outside.join("secret");
        std::fs::write(&real, "ok").unwrap();
        std::fs::write(&secret, "secret").unwrap();
        let escape = sys.join("escape");
        std::os::unix::fs::symlink(&secret, &escape).unwrap();
        let trees = [sys.as_path()];
        assert!(system_in(real.to_str().unwrap(), &trees));
        assert!(
            !system_in(escape.to_str().unwrap(), &trees),
            "symlink escaping system tree must be rejected"
        );
    }
}
