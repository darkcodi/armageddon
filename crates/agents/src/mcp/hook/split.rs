//! Where a Bash line splits the worktree's path, in a worktree whose path holds a space, a tab
//! or a newline (on macOS, every worktree is under `Application Support`).
//!
//! Bash splits an unquoted expansion at IFS, so `touch $PWD/x` there makes `…/Application`.
//! A line splits the path when:
//! - `$PWD` or `${PWD}` is expanded unquoted (`$(pwd)` and its exact forms are read as it);
//! - a variable the hook follows is: one assigned, on the same line, a value holding `$PWD`,
//!   `$(pwd)` or the worktree's path written out (`P="$PWD"; touch $P/x`);
//! - a second parse does any of these, or holds the path written out and unquoted. The hook
//!   reads three: eval's text (its words, quotes removed, joined), trap's action and a shell's
//!   `-c` body, each as a line of its own. Where the path itself holds a quote, a backslash,
//!   `` ` `` or `$`, its own characters would change that parse, so any `$PWD` or followed
//!   name in a second parse's text is denied, quoted or not.
//!
//! The hook is the net, not the fence. What it doesn't read still passes, and the coder's
//! sandbox holds it: text a shell gets on stdin (here-strings, heredocs, a pipe into a shell),
//! `source` or `.`, a variable it can't follow (set by `read`, `printf -v`, `for P in "$PWD"`,
//! or on another line), and a command's output it can't know
//! (`$(git rev-parse --show-toplevel)`).

use std::collections::BTreeSet;
use std::path::Path;

use super::{Nest, Tok, names_pwd, resolve, toks};

/// What a line splits, which picks the deny's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Split {
    /// `$PWD`, or a variable that carries it.
    Pwd,
    /// The worktree's path written out, or a line nested deeper than the hook reads.
    Path,
}

/// The deepest a `-c` body or eval's text is read inside another; deeper is denied.
const MAX_DEPTH: usize = 8;
/// The shells whose `-c` body is read as a line. zsh splits an unquoted expansion only under
/// `sh_word_split`, so it is here on the safe side.
const SHELLS: [&str; 8] = ["sh", "bash", "dash", "ash", "ksh", "mksh", "yash", "zsh"];
/// Builtins whose arguments are assignments.
const DECLARES: [&str; 5] = ["export", "declare", "local", "readonly", "typeset"];
/// Words, at a command's start, after which a command starts again: the reserved words a
/// command follows, `time`, `coproc`, and the builtins that run the command they're given.
const LEADS: [&str; 14] = [
    "if", "then", "elif", "else", "while", "until", "do", "{", "!", "time", "coproc", "function",
    "builtin", "command",
];
/// The words that open a compound command: in `coproc NAME {…}` and `function NAME {…}`, what
/// makes NAME a name.
const COMPOUNDS: [&str; 8] = ["{", "[[", "if", "for", "select", "while", "until", "case"];
/// Characters of the worktree's path that a second parse would read as quoting.
const QUOTING: [char; 5] = ['\'', '"', '\\', '`', '$'];

/// What `cmd` splits, if anything. Only called where the worktree's path holds a space, a tab
/// or a newline.
pub(super) fn splits(cmd: &str, worktree: &Path) -> Option<Split> {
    let given = worktree.to_string_lossy().into_owned();
    let resolved = resolve(worktree).map(|r| r.to_string_lossy().into_owned());
    let paths: Vec<String> = std::iter::once(given).chain(resolved).collect();
    line(cmd, &paths, &BTreeSet::new(), 0)
}

/// One line at `depth` (0 is the call's own), with the names its outer line followed.
fn line(cmd: &str, paths: &[String], outer: &BTreeSet<String>, depth: usize) -> Option<Split> {
    if depth > MAX_DEPTH {
        return Some(Split::Path);
    }
    let all = toks(cmd);
    let names = followed(&all, paths, outer);
    if unquoted(cmd, |rest| expands(rest, &names, false)) {
        return Some(Split::Pwd);
    }
    // In the call's own line, the path written out is split into words already, and the
    // general check judges each one.
    if depth > 0
        && unquoted(cmd, |rest| {
            paths.iter().any(|p| rest.starts_with(p.as_str()))
        })
    {
        return Some(Split::Path);
    }
    let quoting = paths.iter().any(|p| p.contains(QUOTING));
    // A second parse: the text is read as a line, a level deeper.
    let second = |text: &str| {
        if quoting && holds(text, &names) {
            return Some(Split::Pwd);
        }
        line(text, paths, &names, depth + 1)
    };
    let evals = run(&all, "eval").into_iter().map(|args| args.join(" "));
    let traps = run(&all, "trap").into_iter().filter_map(trap_action);
    let bodies = bodies(&all).into_iter().map(str::to_owned);
    evals
        .chain(traps)
        .chain(bodies)
        .find_map(|text| second(&text))
}

/// Whether each of `all`'s tokens is a word at a command's start: the first, or one after an
/// operator, a command substitution's edge, a prefix assignment (`A=1 eval …`), or a word of
/// [`LEADS`] that is itself at a command's start, with the options that still run the command
/// ([`Runs`]), and `coproc NAME` or `function NAME` before a compound command. So
/// `echo then eval x`'s eval is an argument, and so is `coproc foo eval x`'s: bash names only a
/// compound coproc. A function's body runs only when it is called, which the hook can't know:
/// it is read as a command line, on the safe side. A `case` arm's command follows its `)`, an
/// operator.
fn starts(all: &[Tok]) -> Vec<bool> {
    let mut out = Vec::with_capacity(all.len());
    let mut at = true;
    let mut runs = Runs::Not;
    let mut names = false;
    for (i, t) in all.iter().enumerate() {
        let Tok::Word(w) = t else {
            out.push(false);
            at = true;
            runs = Runs::Not;
            names = false;
            continue;
        };
        out.push(at);
        let named = names
            && is_name(w)
            && matches!(all.get(i + 1), Some(Tok::Word(n)) if COMPOUNDS.contains(&n.as_str()));
        let (option, next) = runs.option(w);
        let lead = LEADS.contains(&w.as_str()) || assignment(w).is_some() || option || named;
        runs = if option {
            next
        } else if at {
            Runs::after(w)
        } else {
            Runs::Not
        };
        names = at && matches!(w.as_str(), "coproc" | "function");
        at = at && lead;
    }
    out
}

/// What a word at a command's start, that runs the command after it, takes as options that
/// still run it: `time -p`, `command -p` (`-pp` too, never `-v` or `-V`, which run nothing),
/// and `--` after any of them, which ends their options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Runs {
    Not,
    Time,
    Command,
    Builtin,
    /// After `--`: options are over.
    Done,
}

impl Runs {
    fn after(w: &str) -> Self {
        match w {
            "time" => Self::Time,
            "command" => Self::Command,
            "builtin" => Self::Builtin,
            _ => Self::Not,
        }
    }

    /// Whether `w` is an option that still runs the command, and what may follow it.
    fn option(self, w: &str) -> (bool, Self) {
        let p_only = |w: &str| {
            w.strip_prefix('-')
                .is_some_and(|ps| !ps.is_empty() && ps.chars().all(|c| c == 'p'))
        };
        match self {
            Self::Not | Self::Done => (false, Self::Not),
            Self::Time | Self::Command | Self::Builtin if w == "--" => (true, Self::Done),
            Self::Time if w == "-p" => (true, Self::Time),
            Self::Command if p_only(w) => (true, Self::Command),
            Self::Time | Self::Command | Self::Builtin => (false, Self::Not),
        }
    }
}

/// The names `all` assigns a value holding the worktree, in order, besides `outer`'s.
///
/// An assignment is a `NAME=` word at a command's start ([`starts`]) or after `export`,
/// `declare`, `local`, `readonly` or `typeset` and their options. Its value holds the worktree when it
/// holds `$PWD`, `${PWD…}`, a followed name, the path written out, or is `$(pwd)` or
/// `` `pwd` `` (with `-L` or `-P`).
fn followed(all: &[Tok], paths: &[String], outer: &BTreeSet<String>) -> BTreeSet<String> {
    let mut names = outer.clone();
    let starts = starts(all);
    let mut declaring = false;
    for (i, t) in all.iter().enumerate() {
        let Tok::Word(w) = t else {
            declaring = false;
            continue;
        };
        let at_start = starts.get(i).copied().unwrap_or(false);
        if at_start && DECLARES.contains(&w.as_str()) {
            declaring = true;
            continue;
        }
        if declaring && w.starts_with('-') {
            continue;
        }
        let Some((name, value)) = assignment(w).filter(|_| at_start || declaring) else {
            declaring = false;
            continue;
        };
        let carries = holds(value, &names)
            || paths.iter().any(|p| value.contains(p.as_str()))
            || (value.is_empty() && pwd_command(all.get(i + 1..).unwrap_or_default()));
        if carries {
            names.insert(name.to_owned());
        }
    }
    names
}

/// A word's `NAME` and value, when it is `NAME=value`.
fn assignment(w: &str) -> Option<(&str, &str)> {
    let (name, value) = w.split_once('=')?;
    is_name(name).then_some((name, value))
}

/// Whether `w` is a shell name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_name(w: &str) -> bool {
    let mut cs = w.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether the tokens start with a command substitution of `pwd` alone: `$(pwd)`, `` `pwd` ``,
/// `$(pwd -P)`.
fn pwd_command(rest: &[Tok]) -> bool {
    let word = |j: usize| match rest.get(j) {
        Some(Tok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    if !matches!(rest.first(), Some(Tok::Open)) || word(1) != Some("pwd") {
        return false;
    }
    let close = if matches!(word(2), Some("-L" | "-P")) {
        3
    } else {
        2
    };
    matches!(rest.get(close), Some(Tok::Close))
}

/// Whether a word, quotes removed, expands `$PWD` (`${PWD%/*}` too) or a followed name
/// anywhere.
fn holds(w: &str, names: &BTreeSet<String>) -> bool {
    w.match_indices('$')
        .any(|(i, _)| expands(w.get(i..).unwrap_or_default(), names, true))
}

/// Whether text that starts at a `$` expands `$PWD`, `${PWD}` or a followed name (`$P`, `${P}`,
/// `${P%/x}`). `$PWDX` and `$PX` are other names. `${PWD` with an operator counts only with
/// `pwd_ops`: unquoted, it has a deny of its own (`PWD_VARIABLE`).
fn expands(rest: &str, names: &BTreeSet<String>, pwd_ops: bool) -> bool {
    let Some(after) = rest.strip_prefix('$') else {
        return false;
    };
    if names_pwd(after) || (pwd_ops && after.strip_prefix("{PWD").is_some_and(|r| !goes_on(r))) {
        return true;
    }
    names.iter().any(|n| {
        let bare = after.strip_prefix(n.as_str()).is_some_and(|r| !goes_on(r));
        let braced = after
            .strip_prefix('{')
            .and_then(|r| r.strip_prefix(n.as_str()))
            .is_some_and(|r| !goes_on(r));
        bare || braced
    })
}

/// Whether a name goes on into `r`.
fn goes_on(r: &str) -> bool {
    r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `at` holds at a place in `cmd` the shell would split: outside quotes, or inside a
/// command substitution opened within double quotes, which is unquoted again. Read by
/// [`toks`]'s rules: single quotes, double quotes, backslashes, `$(…)` and backticks. Inside
/// double quotes, `(` and `)` are text: only a `$(…)` on top of the stack counts them.
///
/// Two over-denies, on the safe side, and the deny says how to fix the line: a heredoc's body
/// (not parsed here), and an assignment's `X=$PWD/src` (which bash doesn't split).
fn unquoted(cmd: &str, mut at: impl FnMut(&str) -> bool) -> bool {
    let mut nest: Vec<Nest> = Vec::new();
    let mut chars = cmd.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let quoted = matches!(nest.last(), Some(Nest::Quoted));
        match c {
            '\\' => {
                chars.next();
            }
            '"' if quoted => {
                nest.pop();
            }
            '"' => nest.push(Nest::Quoted),
            '\'' if !quoted => {
                for (_, q) in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                }
            }
            '$' if chars.peek().is_some_and(|(_, n)| *n == '(') => {
                chars.next();
                nest.push(Nest::Dollar(0));
            }
            '(' => {
                if let Some(Nest::Dollar(open)) = nest.last_mut() {
                    *open += 1;
                }
            }
            ')' => match nest.last_mut() {
                Some(Nest::Dollar(0)) => {
                    nest.pop();
                }
                Some(Nest::Dollar(open)) => *open -= 1,
                _ => {}
            },
            '`' if matches!(nest.last(), Some(Nest::Tick)) => {
                nest.pop();
            }
            '`' => nest.push(Nest::Tick),
            _ => {}
        }
        if !quoted && !matches!(c, '\\' | '\'' | '"') && at(cmd.get(i..).unwrap_or_default()) {
            return true;
        }
    }
    false
}

/// The arguments of each `name` at a command's start ([`starts`]): its words, quotes removed,
/// to the operator or command substitution's end that ends it.
fn run(all: &[Tok], name: &str) -> Vec<Vec<String>> {
    let starts = starts(all);
    let mut out = Vec::new();
    for (i, t) in all.iter().enumerate() {
        let named = matches!(t, Tok::Word(w) if w == name);
        if !named || !starts.get(i).copied().unwrap_or(false) {
            continue;
        }
        let mut depth = 0usize;
        let mut args = Vec::new();
        for t in all.iter().skip(i + 1) {
            match t {
                Tok::Open => depth += 1,
                Tok::Close if depth == 0 => break,
                Tok::Close => depth -= 1,
                Tok::Op if depth == 0 => break,
                Tok::Op => {}
                Tok::Word(w) => args.push(w.clone()),
            }
        }
        out.push(args);
    }
    out
}

/// trap's action, from its arguments: the first after a `--`, when a signal follows it. `trap
/// INT` is a signal alone, a reset, and an action with no signal is refused by bash. An option
/// (`-p`, `-l`) or `-` (a reset) is read as an action too: as a line it splits nothing.
fn trap_action(args: Vec<String>) -> Option<String> {
    let rest = match args.split_first() {
        Some((first, rest)) if first == "--" => rest,
        _ => args.as_slice(),
    };
    let (action, signals) = rest.split_first()?;
    (!signals.is_empty()).then(|| action.clone())
}

/// Each shell's `-c` body, quotes removed: the word after the first option cluster holding
/// `c` (`-c`, `-lc`), past other options (`-o pipefail`, `--login`).
fn bodies(all: &[Tok]) -> Vec<&str> {
    let word = |j: usize| match all.get(j) {
        Some(Tok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    let mut out = Vec::new();
    for i in 0..all.len() {
        let Some(name) = word(i).and_then(|w| Path::new(w).file_name()) else {
            continue;
        };
        if !SHELLS.iter().any(|s| name == *s) {
            continue;
        }
        let mut j = i + 1;
        while let Some(o) = word(j) {
            if o == "--" || !(o.starts_with('-') || o.starts_with('+')) {
                break;
            }
            if matches!(o, "-o" | "+o" | "-O" | "+O") {
                j += 2;
                continue;
            }
            if !o.starts_with("--") && o.chars().skip(1).any(|c| c == 'c') {
                if let Some(body) = word(j + 1) {
                    out.push(body);
                }
                break;
            }
            j += 1;
        }
    }
    out
}
