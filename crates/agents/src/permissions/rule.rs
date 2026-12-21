//! The person's rules ("Always allow in this workstream") and what each one covers.
//!
//! - A rule is made only from the person's choice ([`Rule::for_request`]), or read back
//!   from the daemon's storage, which checks it again. Never from a model, a tool's result
//!   or an event's text (I4).
//! - Its [`Matcher`] names its tool, so a rule for any other tool can't be written, and a
//!   rule for a tool outside its role is refused.
//! - It applies to runs of one workstream, of one role.
//! - It only ever allows. The hook still judges every call it allows.

use std::path::Path;

use armageddon_proto::Timestamp;
use armageddon_proto::ids::BridgeId;
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::vocab::RequestKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::RunFacts;
use crate::mcp::catalogue::BridgeRequest;
use crate::mcp::hook;
use crate::model::{
    AgentKind, BuiltinTool, McpTool, PermissionAnswer, PermissionRequest, SubagentCapability,
};
use crate::roles::RoleSpec;

/// Commands that run another command or code given in their arguments (or, for the shell's
/// own words, evaluate a name or arithmetic, as `printf -v 'a[$(id)]' x` does): a prefix
/// starting with one would cover any command, so none is made or read. Compared without
/// case (macOS runs `BASH` as bash), and without a version (`python3.12`).
#[rustfmt::skip]
const RUNNERS: &[&str] = &[
    // Shells and interpreters.
    "ash", "awk", "bash", "bun", "busybox", "csh", "dash", "deno", "ed", "emacs", "ex",
    "expect", "fish", "gawk", "gsed", "julia", "ksh", "lua", "luajit", "mawk", "mksh", "nawk",
    "node", "nvim", "osascript", "perl", "php", "pwsh", "python", "rscript", "ruby", "sed",
    "sh", "tclsh", "tcsh", "vi", "vim", "wish", "yash", "zsh",
    // Commands that run the command in their arguments.
    "arch", "at", "batch", "bwrap", "caffeinate", "catchsegv", "chpst", "chroot", "chrt",
    "cpulimit", "dbus-run-session", "distrobox", "doas", "docker", "entr", "env", "fakeroot",
    "faketime", "find", "firejail", "flatpak", "flatpak-spawn", "flock", "gdb", "hyperfine",
    "ionice", "lldb", "ltrace", "nice", "nix-shell", "nohup", "npx", "nsenter", "numactl",
    "parallel", "perf", "pipx", "pkexec", "podman", "prlimit", "proxychains", "rr", "rsync",
    "run0", "runcon", "runuser", "sandbox-exec", "scp", "screen", "script", "setarch",
    "setpriv", "setsid", "sg", "socat", "ssh", "ssh-agent", "stdbuf", "strace", "su", "sudo",
    "systemd-run", "tar", "taskset", "time", "timeout", "tmux", "toolbox", "torsocks",
    "unbuffer", "unshare", "uvx", "valgrind", "watch", "xargs", "xcrun", "xvfb-run", "zip",
    // The shell's own words that run code, or evaluate a name or arithmetic.
    ".", "alias", "autoload", "bind", "builtin", "caller", "command", "compgen", "complete",
    "coproc", "declare", "emulate", "enable", "eval", "exec", "export", "fc", "float",
    "function", "functions", "getopts", "hash", "integer", "let", "local", "mapfile", "noglob",
    "printf", "read", "readarray", "readonly", "sched", "select", "source", "test", "trap",
    "typeset", "unset", "vared", "wait", "zle", "zmodload", "zpty",
];

/// git's subcommands that run a command given to them, or write the configuration that
/// names one (an alias starting with `!`, a hook path): no rule names them.
const GIT_RUNNERS: &[&str] = &[
    "bisect",
    "clone",
    "config",
    "daemon",
    "difftool",
    "filter-branch",
    // `-O<command>` (`--open-files-in-pager`) runs it.
    "grep",
    "hook",
    "instaweb",
    // `-u <command>` is its `--upload-pack`.
    "ls-remote",
    "mergetool",
    "rebase",
    "send-email",
    "submodule",
];

/// Options that name a command or configuration to run (`cargo --config`, git's
/// `--config-env`, `--exec`, `--upload-pack`): a call with one, anywhere, isn't covered.
/// Matched as git reads a long option ([`runs_a_command`]).
const RUNNING_OPTIONS: &[&str] = &["--config", "--exec", "--receive-pack", "--upload-pack"];

/// The command's name for [`RUNNERS`]: its file name, without case.
fn command_name(word: &str) -> String {
    Path::new(word)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(word)
        .to_lowercase()
}

/// Whether a command's name is one of the [`RUNNERS`], as written or without a version
/// (`python3.12`, `perl5`), or the dynamic loader (`ld-linux-x86-64.so.2`).
fn runs_others(name: &str) -> bool {
    let bare = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    RUNNERS.contains(&name)
        || RUNNERS.contains(&bare)
        || ["ld-linux", "ld.so", "ld-musl"]
            .iter()
            .any(|l| name.starts_with(l))
}

/// The leading words of a Bash command, as `Bash(cargo test *)` has them: at least one,
/// each plain (no quote, `$`, glob or operator), the first naming a command of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct Prefix(Vec<String>);

fn plain(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || "-_./:+@,%=^".contains(c))
}

/// A word that reads as a subcommand: `test` in `cargo test`, never an option or a path.
fn subcommand(word: &str) -> bool {
    let mut cs = word.chars();
    cs.next().is_some_and(|c| c.is_ascii_lowercase())
        && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// What bash rewrites a word with: an expansion (`$`, so `$(`, `${`, `$'…'` and `$"…"`
/// too), a glob, a brace, a backtick. A word with one isn't the word that runs.
const REWRITES: &[char] = &['$', '`', '*', '?', '[', '{'];

/// The command's words, when it is one simple command whose words are the ones that run: no
/// operator (`; | & ( ) < >`, backticks, newlines), and none of [`REWRITES`] anywhere in its
/// text, even quoted. `None` for anything else.
fn simple_words(cmd: &str) -> Option<Vec<String>> {
    if cmd.contains(REWRITES) {
        return None;
    }
    hook::tokens(cmd).into_iter().collect()
}

/// Whether a word is one of the [`RUNNING_OPTIONS`] as git reads a long option: written out
/// or with more after it (`--config-env`, `--exec=x`), or a beginning of one up to any `=`
/// (`--upload`, `--rec=x`), which git takes when it is unique.
fn runs_a_command(word: &str) -> bool {
    let name = word.split('=').next().unwrap_or(word);
    RUNNING_OPTIONS
        .iter()
        .any(|o| word.starts_with(o) || (name.len() > 2 && o.starts_with(name)))
}

impl Prefix {
    pub fn new(words: Vec<String>) -> Result<Self, NoRule> {
        let Some(first) = words.first() else {
            return Err(NoRule::BadPrefix(String::new()));
        };
        if let Some(w) = words.iter().find(|w| !plain(w)) {
            return Err(NoRule::BadPrefix(w.clone()));
        }
        let name = command_name(first);
        if first.contains('=') || runs_others(&name) {
            return Err(NoRule::BadPrefix(first.clone()));
        }
        // git, only with its subcommand: an option before it (`-c alias.x=!id`) can make
        // any command.
        if name == "git" {
            match words.get(1) {
                Some(sub) if subcommand(sub) && !GIT_RUNNERS.contains(&sub.as_str()) => {}
                other => {
                    return Err(NoRule::BadPrefix(
                        other.cloned().unwrap_or_else(|| first.clone()),
                    ));
                }
            }
        }
        Ok(Self(words))
    }

    /// What "Always allow" offers for a command: its first word, and the second when it is a
    /// subcommand. `None` when no prefix rule could ever cover it.
    pub fn propose(cmd: &str) -> Option<Self> {
        let words = simple_words(cmd)?;
        let mut v: Vec<String> = words.first().cloned().into_iter().collect();
        if let Some(s) = words.get(1).filter(|s| subcommand(s)) {
            v.push(s.clone());
        }
        Self::new(v).ok()
    }

    pub fn words(&self) -> &[String] {
        &self.0
    }

    /// Whether `cmd` is one simple command that starts with these words, with none of the
    /// [`RUNNING_OPTIONS`].
    pub fn covers(&self, cmd: &str) -> bool {
        simple_words(cmd).is_some_and(|words| {
            words.len() >= self.0.len()
                && words.iter().zip(&self.0).all(|(w, p)| w == p)
                && !words.iter().any(|w| runs_a_command(w))
        })
    }
}

impl TryFrom<Vec<String>> for Prefix {
    type Error = NoRule;
    fn try_from(words: Vec<String>) -> Result<Self, NoRule> {
        Self::new(words)
    }
}

impl From<Prefix> for Vec<String> {
    fn from(p: Prefix) -> Self {
        p.0
    }
}

/// What a rule covers. Each names its tool: there is no matcher for any other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", deny_unknown_fields)]
pub enum Matcher {
    /// The coder's Bash: one simple command starting with these words, whose `blocked_path`,
    /// if Claude Code names one, is inside the worktree.
    #[serde(rename = "Bash")]
    BashPrefix { prefix: Prefix },
    /// The coder's Edit of any file inside the run's worktree, outside its `.git`. (Braced,
    /// so a stored rule with any other field is refused.)
    Edit {},
    /// The coder's Write, as Edit.
    Write {},
    /// The investigator's request of this kind to this bridge, whatever its params.
    #[serde(rename = "bridge_request")]
    BridgeRequest { bridge: BridgeId, kind: RequestKind },
    /// One configured optional built-in or external MCP tool (`WebSearch`, `WebFetch`,
    /// `mcp__<server>__<tool>`).
    #[serde(rename = "tool")]
    Tool { name: String },
}

/// `bridge_request`'s input, when it reads as the tool's arguments.
pub fn bridge_request(input: &Value) -> Option<BridgeRequest> {
    serde_json::from_value(input.clone()).ok()
}

/// Whether `path` is inside any granted write folder, not in `deny_read`, and not in
/// `.git/hooks` or `.git/config`, with `..` and symlinks followed.
fn inside(run: &RunFacts, path: &str) -> bool {
    if run.write_dirs.is_empty() {
        return false;
    }
    let p = Path::new(path);
    if !p.is_absolute() {
        return false;
    }
    let Some(r) = hook::resolve(p) else {
        return false;
    };
    let denied = run
        .deny_read
        .iter()
        .any(|d| r.starts_with(d) || hook::resolve(d).is_some_and(|rd| r.starts_with(rd)));
    if denied {
        return false;
    }
    let resolved_writes: Vec<std::path::PathBuf> = run
        .write_dirs
        .iter()
        .filter_map(|w| hook::resolve(w))
        .collect();
    if hook::in_protected_git(&r, &resolved_writes) {
        return false;
    }
    resolved_writes.iter().any(|w| r.starts_with(w))
}

/// Whether the call's `file_path` is [`inside`] the worktree.
fn file_inside(run: &RunFacts, input: &Value) -> bool {
    input
        .get("file_path")
        .and_then(Value::as_str)
        .is_some_and(|p| inside(run, p))
}

/// A Bash call's `blocked_path` is none, or [`inside`] the worktree. Claude Code names the
/// file a command writes, the cwd's own included (measured on 2.1.348: `touch made.txt`
/// came with `<cwd>/made.txt`), and a path it reads outside (`/etc/hostname`).
fn blocked_inside(run: &RunFacts, req: &PermissionRequest) -> bool {
    req.blocked_path.as_deref().is_none_or(|p| inside(run, p))
}

impl Matcher {
    /// The tool's name on the wire.
    pub fn tool(&self) -> String {
        match self {
            Self::BashPrefix { .. } => BuiltinTool::Bash.name().into(),
            Self::Edit {} => BuiltinTool::Edit.name().into(),
            Self::Write {} => BuiltinTool::Write.name().into(),
            Self::BridgeRequest { .. } => McpTool::BridgeRequest.rule(),
            Self::Tool { name } => name.clone(),
        }
    }

    /// Whether `role` may hold a rule for this matcher at all (actual availability is also
    /// checked against the run's live [`EffectiveTools`](crate::roles::EffectiveTools)).
    pub fn in_role(&self, role: AgentKind) -> bool {
        let spec = RoleSpec::of(role, SubagentCapability::ReadOnly);
        match self {
            Self::BashPrefix { .. } | Self::Edit {} | Self::Write {} => {
                matches!(role, AgentKind::Lead | AgentKind::Subagent)
            }
            Self::BridgeRequest { .. } => spec.allows_dynamic_tools(),
            Self::Tool { name } => {
                matches!(role, AgentKind::Lead | AgentKind::Subagent)
                    && (name == BuiltinTool::WebSearch.name()
                        || name == BuiltinTool::WebFetch.name()
                        || hook::external_mcp_server(name).is_some())
            }
        }
    }

    pub fn covers(&self, run: &RunFacts, req: &PermissionRequest) -> bool {
        if req.tool_name != self.tool() {
            return false;
        }
        let effective = run.effective_tools();
        match self {
            Self::BashPrefix { prefix } => {
                effective.has_tool(BuiltinTool::Bash.name())
                    && blocked_inside(run, req)
                    && req
                        .input
                        .get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| prefix.covers(c))
            }
            Self::Edit {} => {
                effective.has_tool(BuiltinTool::Edit.name()) && file_inside(run, &req.input)
            }
            Self::Write {} => {
                effective.has_tool(BuiltinTool::Write.name()) && file_inside(run, &req.input)
            }
            Self::BridgeRequest { bridge, kind } => {
                bridge_request(&req.input).is_some_and(|b| &b.bridge == bridge && &b.kind == kind)
            }
            Self::Tool { name } => effective.has_tool(name),
        }
    }
}

/// Why no rule was made, or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoRule {
    #[error("no rule can be made for {0}")]
    NoMatcher(String),
    #[error("the {role} role has no {tool}", role = .role.as_str())]
    NotInRole { role: AgentKind, tool: String },
    #[error("no rule could cover this call")]
    Uncoverable,
    #[error("a run in no workstream has no rules")]
    Loose,
    #[error("a prefix is plain words, the first naming a command of its own: {0:?}")]
    BadPrefix(String),
}

/// "Always allow in this workstream": the person's, for one workstream's runs of one role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RuleRecord", into = "RuleRecord")]
pub struct Rule {
    workstream: WorkstreamId,
    role: AgentKind,
    matcher: Matcher,
    made_at: Timestamp,
}

/// A rule as the daemon stores it; read back through [`Rule`]'s checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleRecord {
    workstream: WorkstreamId,
    role: AgentKind,
    matcher: Matcher,
    made_at: Timestamp,
}

impl TryFrom<RuleRecord> for Rule {
    type Error = NoRule;
    fn try_from(r: RuleRecord) -> Result<Self, NoRule> {
        Rule::new(r.workstream, r.role, r.matcher, r.made_at)
    }
}

impl From<Rule> for RuleRecord {
    fn from(r: Rule) -> Self {
        Self {
            workstream: r.workstream,
            role: r.role,
            matcher: r.matcher,
            made_at: r.made_at,
        }
    }
}

impl Rule {
    fn new(
        workstream: WorkstreamId,
        role: AgentKind,
        matcher: Matcher,
        made_at: Timestamp,
    ) -> Result<Self, NoRule> {
        if !matcher.in_role(role) {
            return Err(NoRule::NotInRole {
                role,
                tool: matcher.tool(),
            });
        }
        Ok(Self {
            workstream,
            role,
            matcher,
            made_at,
        })
    }

    /// The rule "Always allow" makes for this request, in this run: the only way a new rule
    /// comes to be. It covers the request it was made for, or it isn't made.
    pub fn for_request(
        run: &RunFacts,
        req: &PermissionRequest,
        made_at: Timestamp,
    ) -> Result<Self, NoRule> {
        let workstream = run.workstream.clone().ok_or(NoRule::Loose)?;
        let tool = req.tool_name.as_str();
        let effective = run.effective_tools();
        let matcher = if tool == BuiltinTool::Bash.name() {
            if !effective.has_tool(tool) {
                return Err(NoRule::NotInRole {
                    role: run.kind,
                    tool: tool.to_owned(),
                });
            }
            let prefix = req
                .input
                .get("command")
                .and_then(Value::as_str)
                .filter(|_| blocked_inside(run, req))
                .and_then(Prefix::propose)
                .ok_or(NoRule::Uncoverable)?;
            Matcher::BashPrefix { prefix }
        } else if tool == BuiltinTool::Edit.name() {
            if !effective.has_tool(tool) {
                return Err(NoRule::NotInRole {
                    role: run.kind,
                    tool: tool.to_owned(),
                });
            }
            Matcher::Edit {}
        } else if tool == BuiltinTool::Write.name() {
            if !effective.has_tool(tool) {
                return Err(NoRule::NotInRole {
                    role: run.kind,
                    tool: tool.to_owned(),
                });
            }
            Matcher::Write {}
        } else if tool == McpTool::BridgeRequest.rule() {
            let b = bridge_request(&req.input).ok_or(NoRule::Uncoverable)?;
            Matcher::BridgeRequest {
                bridge: b.bridge,
                kind: b.kind,
            }
        } else if tool == BuiltinTool::WebSearch.name()
            || tool == BuiltinTool::WebFetch.name()
            || hook::external_mcp_server(tool).is_some()
        {
            if !effective.has_tool(tool) {
                return Err(NoRule::NotInRole {
                    role: run.kind,
                    tool: tool.to_owned(),
                });
            }
            Matcher::Tool {
                name: tool.to_owned(),
            }
        } else {
            return Err(NoRule::NoMatcher(tool.to_owned()));
        };
        let rule = Self::new(workstream, run.kind, matcher, made_at)?;
        if !rule.covers(run, req) {
            return Err(NoRule::Uncoverable);
        }
        Ok(rule)
    }

    pub fn workstream(&self) -> &WorkstreamId {
        &self.workstream
    }

    pub fn role(&self) -> AgentKind {
        self.role
    }

    pub fn matcher(&self) -> &Matcher {
        &self.matcher
    }

    pub fn made_at(&self) -> Timestamp {
        self.made_at
    }

    /// Whether this rule answers `req` in `run`: the same workstream, the same role, and a
    /// matcher that covers it.
    pub fn covers(&self, run: &RunFacts, req: &PermissionRequest) -> bool {
        run.workstream.as_ref() == Some(&self.workstream)
            && self.role == run.kind
            && self.matcher.covers(run, req)
    }
}

/// The rules a run sees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules(Vec<Rule>);

impl Rules {
    pub fn new(rules: Vec<Rule>) -> Self {
        Self(rules)
    }

    pub fn push(&mut self, rule: Rule) {
        self.0.push(rule);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Allow once when a rule covers the request in this run; `None` otherwise. It never
    /// denies.
    pub fn answer(&self, run: &RunFacts, req: &PermissionRequest) -> Option<PermissionAnswer> {
        self.0
            .iter()
            .any(|r| r.covers(run, req))
            .then_some(PermissionAnswer::AllowOnce)
    }
}
