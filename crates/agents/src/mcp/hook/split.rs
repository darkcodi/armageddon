//! Where a Bash line splits the worktree's path, in a worktree whose path holds a space, a tab
//! or a newline (on macOS, every worktree is under `Application Support`).
//!
//! Bash splits an unquoted expansion at IFS, so `touch $PWD/x` there makes `…/Application`.
//! A line splits the path when:
//! - `$PWD` or `${PWD}` is expanded unquoted;
//! - a variable the hook follows is: one assigned, on the same line, a value holding `$PWD`,
//!   `$(pwd)` or the worktree's path written out (`P="$PWD"; touch $P/x`);
//! - eval's arguments hold `$PWD`, a followed variable, or the path written out, quoted or
//!   not: eval joins its words and parses them again;
//! - a shell's `-c` body does any of these, read as a line of its own, or holds the path
//!   written out and unquoted.
//!
//! The hook is the net, not the fence. What it doesn't follow still passes, and the coder's
//! sandbox holds it: a variable set by other means (`read`, `printf -v`, `for P in "$PWD"`) or
//! on another line, and text piped or here-stringed into a shell (`echo '…' | bash`,
//! `bash <<<…`).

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
/// command follows, `time`, and the builtins that run the command they're given.
const LEADS: [&str; 12] = [
    "if", "then", "elif", "else", "while", "until", "do", "{", "!", "time", "builtin", "command",
];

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
    for args in evals(&all) {
        if args.iter().any(|w| holds(w, &names)) {
            return Some(Split::Pwd);
        }
        if args
            .iter()
            .any(|w| paths.iter().any(|p| w.contains(p.as_str())))
        {
            return Some(Split::Path);
        }
        if let Some(s) = line(&args.join(" "), paths, &names, depth + 1) {
            return Some(s);
        }
    }
    for body in bodies(&all) {
        if let Some(s) = line(body, paths, &names, depth + 1) {
            return Some(s);
        }
    }
    None
}

/// Whether each of `all`'s tokens is a word at a command's start: the first, or one after an
/// operator, a command substitution's edge, a prefix assignment (`A=1 eval …`), or a word of
/// [`LEADS`] (or `time -p`) that is itself at a command's start. So `echo then eval x`'s eval
/// is an argument. A `case` arm's command follows its `)`, an operator.
fn starts(all: &[Tok]) -> Vec<bool> {
    let mut out = Vec::with_capacity(all.len());
    let mut at = true;
    let mut timed = false;
    for t in all {
        let Tok::Word(w) = t else {
            out.push(false);
            at = true;
            timed = false;
            continue;
        };
        out.push(at);
        let lead = LEADS.contains(&w.as_str()) || assignment(w).is_some() || (timed && w == "-p");
        timed = at && w == "time";
        at = at && lead;
    }
    out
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
    let mut cs = name.chars();
    let first = cs.next()?;
    let ok = (first.is_ascii_alphabetic() || first == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some((name, value))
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

/// Each eval's arguments: the words after an `eval` at a command's start ([`starts`]), to the
/// operator or command substitution's end that ends it.
fn evals(all: &[Tok]) -> Vec<Vec<String>> {
    let starts = starts(all);
    let mut out = Vec::new();
    for (i, t) in all.iter().enumerate() {
        if *t != Tok::Word("eval".into()) || !starts.get(i).copied().unwrap_or(false) {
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
