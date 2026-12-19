//! The daemon's own actions (SPEC §15.2): approved like any other, run by its executor, never
//! sent to a bridge and never declared by one. Their schemas are in
//! `protocol/v1/schemas/local-action/`, apart from the bridges' `action-payload/`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::ids::{BranchName, CommitSha, Ref};
use crate::limits::InvalidValue;
use crate::local_api::bounds::MAX_LABEL_CHARS;
use crate::macros::checked_string;
use crate::text::is_escaped;

/// A commit message, in characters.
pub const MAX_COMMIT_MESSAGE_CHARS: usize = 4_000;
/// An email address, in bytes.
pub const MAX_EMAIL_BYTES: usize = 254;
/// A remote's URL, in bytes.
pub const MAX_REMOTE_URL_BYTES: usize = 2_048;

/// `git.push`: adds one reviewed commit to an MR's own source branch, moving it from `base` to
/// `new`.
///
/// The executor runs `git push --porcelain --atomic
/// --force-with-lease=refs/heads/<branch>:<base> <remote> <new>:refs/heads/<branch>`. The lease
/// makes "the branch is still at `base`" atomic at the remote, and the refspec has no `+`, so
/// nothing is ever overwritten. Just before it pushes, the executor checks that `new`'s only
/// parent is `base` and that its author, committer and message are these. A lost answer is
/// settled by reading the remote's ref, never by a second push.
///
/// **The branch.** `branch` is the MR's own source branch, as its bridge reports the MR, checked
/// when the push is proposed and again at dispatch. An MR from a fork gets no push.
///
/// **The person's own git.** It is the person's `git push`: their global config, credential
/// helper, ssh config and agent, and their global hooks, which run (no `--no-verify`). It runs
/// with the daemon's environment, minus every `GIT_*` variable but the transport ones
/// (`GIT_SSH`, `GIT_SSH_COMMAND`, `GIT_SSH_VARIANT`, `GIT_ASKPASS`, `GIT_PROXY_COMMAND`,
/// `GIT_SSL_CAINFO`, `GIT_SSL_CAPATH`), plus `GIT_TERMINAL_PROMPT=0`, with stdin null and no tty.
/// The daemon runs as a user service, so that environment is the session's (the systemd user
/// manager's or launchd's), not a terminal's: with no ssh agent reachable there, the push fails
/// with git's own words. A hook's refusal, or the executor's deadline, fails it too, never with a
/// retry. This is `git.push`'s alone: every other git the product runs has a cleared
/// environment with `PATH` only.
///
/// Its approval binds this payload: `new` is the commit, so its tree, parent, identities, dates
/// and message are bound with it. An unknown field is refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitPush {
    /// Where it goes, as the person entered it for the project.
    pub remote: RemoteUrl,
    /// The MR's own source branch, at `base` until this push.
    pub branch: BranchName,
    /// The commit published: a full id, 40 or 64 lowercase hex digits.
    pub new: CommitSha,
    /// The project, e.g. `gitlab:project:pay/api`.
    pub project: Ref,
    /// The project's MR the commit fixes, e.g. `gitlab:mr:pay/api!120`.
    pub change: Ref,
    /// The MR's verified head, which the commit is built on: `new`'s only parent, and where the
    /// branch must still be.
    pub base: CommitSha,
    pub author: Signature,
    pub committer: Signature,
    /// The commit's message, byte for byte: 1 to 4000 characters, with no control character
    /// but a line feed.
    pub message: String,
}

/// A commit's author or committer, without the date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Signature {
    /// 1 to 200 characters, no `<`, `>` or control character, nothing to trim.
    pub name: String,
    /// 1 to 254 bytes, no `<`, `>`, whitespace or control character.
    pub email: String,
}

impl GitPush {
    /// The values the daemon refuses, each at its path in the payload.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        for (path, sha) in [("new", &self.new), ("base", &self.base)] {
            if !full(sha) {
                problems.push(Problem::new(path, "a full commit id in lowercase"));
            }
        }
        if self.new == self.base {
            problems.push(Problem::new("new", "differs from base"));
        }
        if !is_project_ref(&self.project) {
            problems.push(Problem::new("project", "a project"));
        } else if !contains_merge_request(&self.project, &self.change) {
            problems.push(Problem::new("change", "an MR of the project"));
        }
        for (path, who) in [("author", &self.author), ("committer", &self.committer)] {
            who.check(path, &mut problems);
        }
        let chars = self.message.chars().count();
        if chars == 0 || chars > MAX_COMMIT_MESSAGE_CHARS || self.message.trim().is_empty() {
            problems.push(Problem::new(
                "message",
                format!("1 to {MAX_COMMIT_MESSAGE_CHARS} characters"),
            ));
        }
        if self.message.chars().any(|c| c.is_control() && c != '\n') {
            problems.push(Problem::new(
                "message",
                "no control character but a line feed",
            ));
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

fn full(sha: &CommitSha) -> bool {
    matches!(sha.as_str().len(), 40 | 64)
        && sha
            .as_str()
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Signature {
    fn check(&self, path: &str, problems: &mut Vec<Problem>) {
        let name = &self.name;
        let count = name.chars().count();
        if count == 0
            || count > MAX_LABEL_CHARS
            || name.trim() != name
            || name
                .chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>'))
        {
            problems.push(Problem::new(
                format!("{path}.name"),
                format!("1 to {MAX_LABEL_CHARS} characters, no < > or control character"),
            ));
        }
        let email = &self.email;
        if email.is_empty()
            || email.len() > MAX_EMAIL_BYTES
            || email
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>'))
        {
            problems.push(Problem::new(
                format!("{path}.email"),
                format!("1 to {MAX_EMAIL_BYTES} bytes, no < > whitespace or control character"),
            ));
        }
    }
}

checked_string! {
    /// A remote to push to: `ssh://` or `https://`, a host with an optional port and a path.
    /// No password and no user name with `:`, no `%` before the path, no query or fragment,
    /// no whitespace or control character: at most 2048 bytes. No user or host starts with `-`,
    /// which ssh would read as an option.
    pub struct RemoteUrl;
    check = check_remote;
    schema = {
        "type": "string",
        "pattern": r"^(ssh|https)://([^-/@:%\s][^/@:%\s]*@)?[^-/@%\s][^/@%\s]*/[^\s#?]+$",
        "maxLength": MAX_REMOTE_URL_BYTES,
        "description": "ssh:// or https://: no password, query or fragment, and no user or host starting with -"
    };
}

fn check_remote(value: &str) -> Result<(), InvalidValue> {
    let bad = |why| Err(InvalidValue::invalid("remote", why));
    if value.len() > MAX_REMOTE_URL_BYTES {
        return bad("it is longer than 2048 bytes");
    }
    if !value.bytes().all(|b| b.is_ascii_graphic()) {
        return bad("it has whitespace, a control or a non-ASCII character");
    }
    let Some(rest) = value
        .strip_prefix("ssh://")
        .or_else(|| value.strip_prefix("https://"))
    else {
        return bad("it isn't ssh:// or https://");
    };
    if rest.contains(['#', '?', '\\']) {
        return bad("it has a query, a fragment or a backslash");
    }
    let Some((authority, path)) = rest.split_once('/') else {
        return bad("it has no path");
    };
    if path.is_empty() {
        return bad("it has no path");
    }
    if authority.contains('%') {
        return bad("its host or user is percent-encoded");
    }
    let host = match authority.split_once('@') {
        Some((user, host)) => {
            if user.is_empty() || user.contains(':') || host.contains('@') {
                return bad("its user has a password or isn't a plain name");
            }
            if user.starts_with('-') {
                return bad("its user starts with -, which ssh would read as an option");
            }
            host
        }
        None => authority,
    };
    let (name, port) = if let Some(v6) = host.strip_prefix('[') {
        let Some((inside, after)) = v6.split_once(']') else {
            return bad("its host is malformed");
        };
        if inside.is_empty() || !inside.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return bad("its host is malformed");
        }
        match after {
            "" => (inside, None),
            _ => match after.strip_prefix(':') {
                Some(port) => (inside, Some(port)),
                None => return bad("its host is malformed"),
            },
        }
    } else {
        match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, None),
        }
    };
    if name.starts_with('-') {
        return bad("its host starts with -, which ssh would read as an option");
    }
    if name.is_empty()
        || (!host.starts_with('[')
            && !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')))
    {
        return bad("its host is malformed");
    }
    if let Some(port) = port
        && !(port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p != 0)
            && !port.starts_with('0'))
    {
        return bad("its port isn't 1 to 65535");
    }
    Ok(())
}

fn component(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
}

fn is_project_ref(project: &Ref) -> bool {
    project.ref_type() == "project"
        && project.key().split('/').all(component)
        && !project.key().contains(['!', ':', '\\'])
        && !project.key().chars().any(is_escaped)
}

fn contains_merge_request(project: &Ref, subject: &Ref) -> bool {
    is_project_ref(project)
        && subject.ref_type() == "mr"
        && project.system() == subject.system()
        && subject.key().split_once('!').is_some_and(|(name, iid)| {
            name == project.key()
                && !iid.is_empty()
                && !iid.starts_with('0')
                && iid.bytes().all(|b| b.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests;
