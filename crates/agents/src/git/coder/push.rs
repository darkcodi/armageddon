//! Publishing a reviewed Coder commit (SPEC §15.2): `git push` under a lease at the merge
//! request's head the commit is built on, and the read of the remote's branch that settles a
//! lost answer. Nothing here decides whether to push: the caller runs an approved call.
//!
//! Git never finds a repository, config, hook or attribute file the Coder could have written.
//! It runs against `push/`, a git dir of ours made for each push under the checkout's lock and
//! named with `--git-dir`, never discovered. It holds our config, no hooks and no `info/`, and
//! as alternates only our commit store (the commit) and the sealed administration's objects
//! (its parent and history). The tree is never its cwd and never named. Its environment is the
//! daemon's, minus every `GIT_*` but the transport ones SPEC names, so the person's global
//! config, credentials, ssh and global hooks apply as when they push by hand.
//!
//! git's exit ends a run, never its pipes or its group. The person's own helpers, such as a
//! credential cache or a hook's background child, may stay in the group and hold its stderr;
//! they are left alone. The group is killed only at the deadline, or when the call is dropped
//! before git exits.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write as _},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use armageddon_proto::{
    BranchName, CommitSha,
    local_action::{GitPush, RemoteUrl, Signature},
    local_api::bounds::MAX_LABEL_CHARS,
    text::cleaned,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    task::JoinHandle,
};

use super::{
    ADMIN, Error, Parked, Receipt, Result, Source, path,
    review::{Seal, TIME, mkdir, private},
};
use crate::{
    claude::group::{self, KillOnDrop},
    git::{
        mirror::{self, Setup},
        review::checkout::Git,
    },
};

/// The `GIT_*` variables of the daemon's environment that git keeps (SPEC §15.2).
const TRANSPORT: [&str; 7] = [
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_ASKPASS",
    "GIT_PROXY_COMMAND",
    "GIT_SSL_CAINFO",
    "GIT_SSL_CAPATH",
];
/// Bytes kept of each of git's outputs. The rest is read and dropped.
const KEEP: usize = 64 << 10;
/// After git exits: how long its outputs may still bring words and its group may take to leave.
const SETTLE: Duration = Duration::from_millis(250);
/// After a kill: how long the group has to be gone before the lock is let go.
const AFTER_KILL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
/// A fork elsewhere in the daemon may hold the lock's descriptor for a moment.
const BUSY: (usize, Duration) = (20, Duration::from_millis(10));
/// A commit object: a 4,000-character message and its headers.
const BODY: u64 = 32 << 10;
const UNSAID: &str = "git's answer didn't say whether the branch moved";
const UNREAD: &str = "the remote's branch couldn't be read";
const MOVED: &str = "Your connected repository isn't the one this fix was made from.";

/// How git reaches a remote: the program, the daemon's own environment and how long one git
/// may run, long enough for the person to answer an askpass dialog.
#[derive(Clone)]
pub struct Transport {
    git: PathBuf,
    env: Vec<(OsString, OsString)>,
    deadline: Duration,
}

impl Transport {
    /// `git` by its full path. `env` is the daemon's own (`std::env::vars_os()`): git gets it
    /// minus every `GIT_*` but the transport variables, plus `GIT_TERMINAL_PROMPT=0`.
    pub fn new(
        git: PathBuf,
        env: impl IntoIterator<Item = (OsString, OsString)>,
        deadline: Duration,
    ) -> Self {
        let env = env.into_iter().filter(|(name, _)| kept(name)).collect();
        Self { git, env, deadline }
    }

    /// The Git executable this transport runs.
    pub fn git(&self) -> &Path {
        &self.git
    }

    /// The same, for a git that only reads config: it may take `deadline` at most.
    pub(in crate::git) fn within(&self, deadline: Duration) -> Self {
        Self {
            deadline: self.deadline.min(deadline),
            ..self.clone()
        }
    }
}

/// The kept variables by name only: their values are the person's tokens and keys, and must
/// never reach a log line or an error.
impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.env.iter().map(|(name, _)| name).collect::<Vec<_>>();
        f.debug_struct("Transport")
            .field("git", &self.git)
            .field("env", &names)
            .field("deadline", &self.deadline)
            .finish()
    }
}

fn kept(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    let starts_ci = |p: &[u8]| {
        bytes
            .get(..p.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(p))
    };
    if starts_ci(b"ARMAGEDDON_") || starts_ci(b"OLO_ARMADA_") {
        return false;
    }
    !bytes.starts_with(b"GIT_") || TRANSPORT.iter().any(|t| t.as_bytes() == bytes)
}

/// What became of an approved push: core's `PushAnswer` case for case, and `NotStarted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// The branch is at the commit.
    Pushed { at: CommitSha },
    /// The branch wasn't at `base`: it was at `found`, or gone. Nothing changed.
    StaleLease { found: Option<CommitSha> },
    /// The remote or git refused it, in their words. Nothing changed.
    Refused(String),
    /// git started, and whether the branch moved is unknown. Settled by [`remote_ref`], never
    /// by pushing again.
    Lost(String),
    /// Refused here before git started.
    NotRun(NotRun),
    /// git couldn't start, so nothing left the machine.
    NotStarted(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRun {
    /// The commit isn't `base`'s only child with the payload's author, committer and message,
    /// or git won't take the branch's name.
    Commit,
    /// The checkout is gone, in use or not as it was made.
    Checkout,
}

/// Where a remote's branch is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefOutcome {
    At(CommitSha),
    /// The remote has no such branch.
    Absent,
    NoAnswer(String),
}

impl Receipt {
    /// Runs an approved `git.push` from this checkout. The checkout's lock is taken before the
    /// commit store is read and held until git has exited. `source` is the person's connected
    /// mirror: its transport config is the push's (see [`mirror::setup`]).
    pub async fn push(
        &self,
        root: &Path,
        source: &Source,
        payload: &GitPush,
        transport: &Transport,
    ) -> PushOutcome {
        if !transport.git.is_absolute() {
            return PushOutcome::NotStarted(words("git isn't named by its full path"));
        }
        if let Err(err) = crate::git::version::check(&transport.git).await {
            return PushOutcome::NotStarted(words(&err.to_string()));
        }
        let (receipt, at, base) = (self.clone(), root.to_owned(), payload.base.clone());
        let (parked, dir) =
            match tokio::task::spawn_blocking(move || receipt.ready(&at, &base)).await {
                Ok(Ok(held)) => held,
                Ok(Err(not)) => return PushOutcome::NotRun(not),
                Err(_) => return PushOutcome::NotRun(NotRun::Checkout),
            };
        let outcome = match setup(root, source, transport).await {
            Ok(setup) => publish(&dir, payload, transport, &setup).await,
            Err(words) => PushOutcome::NotStarted(words),
        };
        // Ours alone, under the same lock. A leftover is removed by the next push.
        let (receipt, root) = (self.clone(), root.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            let _ = receipt.discard(&root, "push");
            drop(parked);
        })
        .await;
        outcome
    }

    /// Blocking: the lock, the folders as made, the sealed administration, our commit store
    /// and a fresh `push/`.
    fn ready(
        &self,
        root: &Path,
        base: &CommitSha,
    ) -> std::result::Result<(Parked, PathBuf), NotRun> {
        let deadline = Instant::now() + TIME;
        let checkout = |_| NotRun::Checkout;
        let parked = self.held(root).map_err(checkout)?;
        let dir = path(root, &self.owner.session);
        self.check_dirs(&dir, &parked.lock).map_err(checkout)?;
        if Seal::digest(&dir.join("meta"), &self.owner.binding, ADMIN, deadline)
            .map_err(|_| NotRun::Checkout)?
            != self.admin
        {
            return Err(NotRun::Checkout);
        }
        store(&dir).map_err(|_| NotRun::Commit)?;
        self.discard(root, "push").map_err(checkout)?;
        let objects = [dir.join("commit/objects"), dir.join("meta/objects")];
        git_dir(&dir.join("push"), &objects, Some(base)).map_err(|_| NotRun::Checkout)?;
        self.check_dirs(&dir, &parked.lock).map_err(checkout)?;
        Ok((parked, dir))
    }

    fn held(&self, root: &Path) -> Result<Parked> {
        for _ in 0..BUSY.0 {
            match self.take(root) {
                Err(Error::Busy) => std::thread::sleep(BUSY.1),
                taken => return taken,
            }
        }
        self.take(root)
    }
}

/// Our commit store: private, with no alternates of its own.
fn store(dir: &Path) -> Result<()> {
    let objects = dir.join("commit/objects");
    private(&dir.join("commit"))?;
    private(&objects)?;
    match fs::symlink_metadata(objects.join("info/alternates")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Error::Directory),
    }
}

/// A bare git dir of ours: our config, no hooks, and `alternates` as its only objects. The
/// checkout holds `base` without its parents, as the administration's own `shallow` says, so
/// ours says it too, and git's walk stops there. Its object format is `base`'s.
fn git_dir(at: &Path, alternates: &[PathBuf], base: Option<&CommitSha>) -> io::Result<()> {
    let mut listed = Vec::new();
    for a in alternates {
        let bytes = a.as_os_str().as_bytes();
        if !a.is_absolute() || bytes.contains(&b'\n') {
            return Err(io::Error::other("an alternate git can't read"));
        }
        listed.extend_from_slice(bytes);
        listed.push(b'\n');
    }
    for d in ["", "objects", "objects/info", "refs"] {
        mkdir(&at.join(d))?;
    }
    let config: &[u8] = if base.is_some_and(|b| b.as_str().len() == 64) {
        b"[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tobjectformat = sha256\n"
    } else {
        b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n"
    };
    write(&at.join("HEAD"), b"ref: refs/heads/none\n")?;
    write(&at.join("config"), config)?;
    if !listed.is_empty() {
        write(&at.join("objects/info/alternates"), &listed)?;
    }
    if let Some(base) = base {
        write(&at.join("shallow"), format!("{base}\n").as_bytes())?;
    }
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

/// The mirror's transport config, once the mirror is still the repository the fix's job was
/// connected to (`source`, as its record keeps it).
async fn setup(root: &Path, source: &Source, t: &Transport) -> std::result::Result<Setup, String> {
    let (s, at) = (source.clone(), root.to_owned());
    let same = tokio::task::spawn_blocking(move || s.check(&at).is_ok())
        .await
        .unwrap_or(false);
    if !same {
        return Err(MOVED.into());
    }
    mirror::setup(t, Path::new(source.directory.as_str())).await
}

async fn publish(dir: &Path, p: &GitPush, t: &Transport, setup: &Setup) -> PushOutcome {
    match is_payloads(&t.git, dir, p).await {
        Ok(()) => {}
        Err(Check::Commit) => return PushOutcome::NotRun(NotRun::Commit),
        Err(Check::NotStarted(w)) => return PushOutcome::NotStarted(w),
    }
    let push = dir.join("push");
    let branch = format!("refs/heads/{}", p.branch.as_str());
    let lease = format!("--force-with-lease={branch}:{}", p.base.as_str());
    let refspec = format!("{}:{branch}", p.new.as_str());
    let args = [
        "push",
        "--porcelain",
        "--atomic",
        &lease,
        "--",
        p.remote.as_str(),
        &refspec,
    ];
    let (code, stdout, stderr) = match run(t, &push, &args, Some(setup)).await {
        Ran::Exited {
            code,
            stdout,
            stderr,
            ..
        } => (code, stdout, stderr),
        Ran::Cut(why, stderr) => return PushOutcome::Lost(lost(why, &stderr)),
        Ran::NotStarted(w) => return PushOutcome::NotStarted(w),
    };
    match answer(code == Some(0), &stdout, &branch, &p.new) {
        Answer::Pushed => PushOutcome::Pushed { at: p.new.clone() },
        // The lease failed: where the branch is says which.
        Answer::Stale => match read(t, &push, &p.remote, &p.branch, setup).await {
            RefOutcome::At(found) if found == p.new => PushOutcome::Pushed { at: found },
            RefOutcome::At(found) => PushOutcome::StaleLease { found: Some(found) },
            RefOutcome::Absent => PushOutcome::StaleLease { found: None },
            RefOutcome::NoAnswer(w) => PushOutcome::Lost(w),
        },
        Answer::Refused(reason) => PushOutcome::Refused(refused(&reason, &stderr)),
        Answer::Lost => PushOutcome::Lost(lost(UNSAID, &stderr)),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Pushed,
    Stale,
    Refused(String),
    Lost,
}

/// git's porcelain status for `dst`, the one line that counts. Anything unexpected is Lost:
/// git started, and nothing proves the branch didn't move.
fn answer(ok: bool, stdout: &[u8], dst: &str, new: &CommitSha) -> Answer {
    let text = String::from_utf8_lossy(stdout);
    let line = text.lines().find_map(|line| {
        let mut fields = line.splitn(3, '\t');
        let (flag, refs, summary) = (fields.next()?, fields.next()?, fields.next()?);
        let (src, to) = refs.split_once(':')?;
        (to == dst).then_some((flag, src, summary))
    });
    match (ok, line) {
        // Up to date: the branch already held the commit, which git checks before the lease.
        (true, Some((" " | "+" | "=", src, _))) if src == new.as_str() => Answer::Pushed,
        (false, Some(("!", _, "[rejected] (stale info)"))) => Answer::Stale,
        (false, Some(("!", _, s))) if s.starts_with("[remote failure]") => Answer::Lost,
        (false, Some(("!", _, s)))
            if s.starts_with("[rejected]") || s.starts_with("[remote rejected]") =>
        {
            Answer::Refused(s.to_owned())
        }
        _ => Answer::Lost,
    }
}

/// A refusal's words: git's reason, then what the remote said.
fn refused(reason: &str, stderr: &[u8]) -> String {
    let mut text = reason.replace(['[', ']'], "");
    for line in String::from_utf8_lossy(stderr).lines() {
        if let Some(said) = line.strip_prefix("remote: ") {
            text.push('\n');
            text.push_str(said);
        }
    }
    words(&text)
}

/// A lost answer's words: why, then git's last lines first.
fn lost(why: &str, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let mut text = why.to_owned();
    for line in stderr.lines().rev() {
        text.push('\n');
        text.push_str(line);
    }
    words(&text)
}

/// What is kept of git's text: cleaned, every URL's user information dropped, and cut to what
/// core keeps.
fn words(text: &str) -> String {
    cleaned(&redacted(&cleaned(text, usize::MAX)), MAX_LABEL_CHARS)
}

/// Redacts URL userinfo (`scheme://user:secret@host/…` -> `scheme://host/…`), secret
/// query-string parameters (`access_token=`, `private_token=`, `token=`, `auth=`),
/// `Authorization:` headers, and `armb_*` bridge tokens.
fn redacted(text: &str) -> String {
    let no_userinfo = strip_url_userinfo(text);
    let no_query = strip_query_secrets(&no_userinfo);
    let no_auth = strip_auth_headers(&no_query);
    crate::prompt::mask_tokens(&no_auth).into_owned()
}

fn strip_url_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        let end = after
            .find(|c: char| c == '/' || c.is_whitespace() || "'\"<>`".contains(c))
            .unwrap_or(after.len());
        let authority = after.get(..end).unwrap_or(after);
        rest = match authority.rfind('@') {
            Some(at) => after.get(at + 1..).unwrap_or_default(),
            None => after,
        };
    }
    out.push_str(rest);
    out
}

fn strip_query_secrets(text: &str) -> String {
    const PARAMS: [&str; 4] = ["access_token=", "private_token=", "token=", "auth="];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(['?', '&']) {
        out.push_str(rest.get(..=pos).unwrap_or_default());
        rest = rest.get(pos + 1..).unwrap_or_default();
        let matched = PARAMS.iter().find(|&&p| {
            rest.get(..p.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(p))
        });
        if let Some(&param) = matched {
            out.push_str(rest.get(..param.len()).unwrap_or_default());
            rest = rest.get(param.len()..).unwrap_or_default();
            let end = rest
                .find(|c: char| {
                    c == '&' || c == '#' || c.is_whitespace() || "'\"<>`)]},;".contains(c)
                })
                .unwrap_or(rest.len());
            out.push_str("[redacted]");
            rest = rest.get(end..).unwrap_or_default();
        }
    }
    out.push_str(rest);
    out
}

fn strip_auth_headers(text: &str) -> String {
    const HEADER: &str = "authorization:";
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut copied = 0;
    while i + HEADER.len() <= bytes.len() {
        let boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'-';
        if boundary
            && bytes
                .get(i..i + HEADER.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(HEADER.as_bytes()))
        {
            let after_colon = i + HEADER.len();
            let mut val_start = after_colon;
            while bytes
                .get(val_start)
                .is_some_and(|b| matches!(b, b' ' | b'\t'))
            {
                val_start += 1;
            }
            let rest = text.get(val_start..).unwrap_or_default();
            let val_len = rest.find(['\n', '\r', '\'', '"']).unwrap_or(rest.len());
            out.push_str(text.get(copied..val_start).unwrap_or_default());
            out.push_str("[redacted]");
            i = val_start + val_len;
            copied = i;
        } else {
            i += 1;
        }
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    out
}

enum Check {
    Commit,
    NotStarted(String),
}

/// Just before git starts: `new` is `base`'s only child with the payload's author, committer
/// and message, in our stores, and git takes the branch's name. Plumbing with the cleared
/// environment, as every other git of ours.
async fn is_payloads(program: &Path, dir: &Path, p: &GitPush) -> std::result::Result<(), Check> {
    if p.check().is_err() || p.new.as_str().len() != p.base.as_str().len() {
        return Err(Check::Commit);
    }
    let objects = dir.join("commit/objects");
    let alternate = dir.join("meta/objects");
    let git = Git {
        program,
        root: dir,
        objects: Some(&objects),
        alternate: Some(&alternate),
    };
    let name = format!("refs/heads/{}", p.branch.as_str());
    let work = async {
        plumb(&git, &["check-ref-format", &name], 0).await?;
        let body = plumb(&git, &["cat-file", "commit", p.new.as_str()], BODY).await?;
        if made(&body, p) {
            Ok(())
        } else {
            Err(Check::Commit)
        }
    };
    tokio::time::timeout(TIME, work)
        .await
        .unwrap_or(Err(Check::Commit))
}

async fn plumb(git: &Git<'_>, args: &[&str], limit: u64) -> std::result::Result<Vec<u8>, Check> {
    let mut child = git
        .command()
        .args(args)
        .spawn()
        .map_err(|e| Check::NotStarted(words(&format!("git could not start: {e}"))))?;
    let mut out = Vec::new();
    let stdout = child.stdout.take().ok_or(Check::Commit)?;
    stdout
        .take(limit + 1)
        .read_to_end(&mut out)
        .await
        .map_err(|_| Check::Commit)?;
    let code = child.wait().await.ok().and_then(|s| s.code());
    if out.len() as u64 > limit || code != Some(0) {
        return Err(Check::Commit);
    }
    Ok(out)
}

/// Exactly a tree, `base` as the only parent, the payload's author and committer, no other
/// header, and the payload's message byte for byte.
fn made(body: &[u8], p: &GitPush) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let Some((head, message)) = text.split_once("\n\n") else {
        return false;
    };
    let mut lines = head.split('\n');
    let (Some(tree), Some(parent), Some(author), Some(committer), None) = (
        lines.next(),
        lines.next(),
        lines.next(),
        lines.next(),
        lines.next(),
    ) else {
        return false;
    };
    let len = p.new.as_str().len();
    message == p.message
        && tree.strip_prefix("tree ").is_some_and(|t| {
            t.len() == len && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
        && parent.strip_prefix("parent ") == Some(p.base.as_str())
        && signed(author, "author ", &p.author)
        && signed(committer, "committer ", &p.committer)
}

fn signed(line: &str, key: &str, who: &Signature) -> bool {
    let Some(rest) = line
        .strip_prefix(key)
        .and_then(|r| r.strip_prefix(who.name.as_str()))
        .and_then(|r| r.strip_prefix(" <"))
        .and_then(|r| r.strip_prefix(who.email.as_str()))
        .and_then(|r| r.strip_prefix("> "))
    else {
        return false;
    };
    let Some((time, zone)) = rest.split_once(' ') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(time)
        && zone.len() == 5
        && (zone.starts_with('+') || zone.starts_with('-'))
        && digits(zone.get(1..).unwrap_or_default())
}

/// Reads where `branch` is on `remote` (SPEC §15.2), with the environment of a push, from a
/// git dir of ours beside the checkouts, never from a tree.
/// `source` is the connected mirror whose transport config the push had.
pub async fn remote_ref(
    root: &Path,
    source: &Source,
    remote: &RemoteUrl,
    branch: &BranchName,
    transport: &Transport,
) -> RefOutcome {
    if !transport.git.is_absolute() {
        return RefOutcome::NoAnswer(words("git isn't named by its full path"));
    }
    if let Err(err) = crate::git::version::check(&transport.git).await {
        return RefOutcome::NoAnswer(words(&err.to_string()));
    }
    let at = root.to_owned();
    let dir = match tokio::task::spawn_blocking(move || reader(&at)).await {
        Ok(Ok(dir)) => dir,
        _ => return RefOutcome::NoAnswer(words("the folder to read from is unavailable")),
    };
    let ref_name = format!("refs/heads/{}", branch.as_str());
    match check_ref_format(&transport.git, &dir, &ref_name).await {
        Ok(()) => {}
        Err(Check::NotStarted(w)) => return RefOutcome::NoAnswer(w),
        Err(Check::Commit) => {
            return RefOutcome::NoAnswer(words("the branch name isn't valid for git"));
        }
    }
    match setup(root, source, transport).await {
        Ok(setup) => read(transport, &dir, remote, branch, &setup).await,
        Err(w) => RefOutcome::NoAnswer(words(&w)),
    }
}

async fn check_ref_format(
    program: &Path,
    dir: &Path,
    ref_name: &str,
) -> std::result::Result<(), Check> {
    let mut command = Command::new(program);
    command
        .current_dir(dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        .args(["--no-pager", "check-ref-format", ref_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| Check::NotStarted(words(&format!("git could not start: {e}"))))?;
    match tokio::time::timeout(TIME, child.wait()).await {
        Ok(Ok(status)) if status.code() == Some(0) => Ok(()),
        _ => Err(Check::Commit),
    }
}

/// `read/` beside the checkouts: made whole under a name of its own, then renamed into place,
/// so a reader never finds it half made.
fn reader(root: &Path) -> Result<PathBuf> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    private(root)?;
    let dir = root.join("read");
    if matches!(fs::symlink_metadata(&dir), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        let temp = root.join(format!("read-{}-{n}", std::process::id()));
        git_dir(&temp, &[], None)?;
        if fs::rename(&temp, &dir).is_err() {
            // Another reader's came first.
            let _ = fs::remove_dir_all(&temp);
        }
    }
    private(&dir)?;
    Ok(dir)
}

async fn read(
    t: &Transport,
    git_dir: &Path,
    remote: &RemoteUrl,
    branch: &BranchName,
    setup: &Setup,
) -> RefOutcome {
    let name = format!("refs/heads/{}", branch.as_str());
    let args = ["ls-remote", "--exit-code", "--", remote.as_str(), &name];
    match run(t, git_dir, &args, Some(setup)).await {
        // Part of the list is no answer: the branch's line may be in the part dropped.
        Ran::Exited {
            code: Some(0),
            cut: true,
            stderr,
            ..
        } => RefOutcome::NoAnswer(lost(UNREAD, &stderr)),
        Ran::Exited {
            code: Some(0),
            stdout,
            ..
        } => listed(&stdout, &name),
        Ran::Exited { code: Some(2), .. } => RefOutcome::Absent,
        Ran::Exited { stderr, .. } => RefOutcome::NoAnswer(lost(UNREAD, &stderr)),
        Ran::Cut(why, stderr) => RefOutcome::NoAnswer(lost(why, &stderr)),
        Ran::NotStarted(w) => RefOutcome::NoAnswer(w),
    }
}

/// The line for exactly `name`: ls-remote also lists refs that only end with it.
fn listed(stdout: &[u8], name: &str) -> RefOutcome {
    let text = String::from_utf8_lossy(stdout);
    let Some(sha) = text.lines().find_map(|line| {
        line.split_once('\t')
            .filter(|(_, r)| *r == name)
            .map(|(s, _)| s)
    }) else {
        return RefOutcome::Absent;
    };
    let full =
        matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    match sha.parse() {
        Ok(sha) if full => RefOutcome::At(sha),
        _ => RefOutcome::NoAnswer(words("the remote named the branch's commit unreadably")),
    }
}

pub(in crate::git) enum Ran {
    Exited {
        code: Option<i32>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        /// stdout went past [`KEEP`]: what is kept isn't all of it.
        cut: bool,
    },
    /// Killed at the deadline, or its exit unreadable.
    Cut(&'static str, Vec<u8>),
    NotStarted(String),
}

/// One git that reaches a remote, against `git_dir` alone, in a group of its own. With a
/// `setup`, git reads no config file but `git_dir`'s own: the mirror's config is its command
/// scope.
pub(in crate::git) async fn run(
    t: &Transport,
    git_dir: &Path,
    args: &[&str],
    setup: Option<&Setup>,
) -> Ran {
    let mut named = OsString::from("--git-dir=");
    named.push(git_dir);
    let mut command = Command::new(&t.git);
    command
        .current_dir(git_dir)
        .env_clear()
        .envs(t.env.iter().map(|(k, v)| (k, v)))
        .envs(setup.map(Setup::env).unwrap_or_default())
        .env("GIT_ALLOW_PROTOCOL", "ssh:https")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg(named)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let deadline = Instant::now() + t.deadline;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return Ran::NotStarted(words(&format!("git could not start: {e}"))),
    };
    let pgid = child.id();
    // Until git exits, a dropped call kills its group.
    let mut group = KillOnDrop(pgid);
    let mut stdout = Output::read(child.stdout.take());
    let mut stderr = Output::read(child.stderr.take());
    match tokio::time::timeout_at(deadline.into(), child.wait()).await {
        Ok(Ok(status)) => {
            // Whatever stays in the group is the person's own, and left alone.
            group.0 = None;
            let until = Instant::now() + SETTLE;
            stdout.settle(until).await;
            stderr.settle(until).await;
            gone(pgid, until).await;
            let (stdout, cut) = stdout.take_all();
            Ran::Exited {
                code: status.code(),
                stdout,
                stderr: stderr.take(),
                cut,
            }
        }
        cut => {
            if let Some(p) = group.0.take() {
                group::kill(p);
            }
            let _ = child.kill().await;
            gone(pgid, Instant::now() + AFTER_KILL).await;
            let why = match cut {
                Err(_) => "git didn't finish in time",
                Ok(_) => "git's exit couldn't be read",
            };
            Ran::Cut(why, stderr.take())
        }
    }
}

/// Waits until `pgid`'s group is gone, or `until`.
async fn gone(pgid: Option<u32>, until: Instant) {
    let Some(pgid) = pgid else { return };
    while group::alive(pgid) && Instant::now() < until {
        tokio::time::sleep(POLL).await;
    }
}

/// One of git's outputs, read to its end by a task of its own, which outlives the run when a
/// process left behind holds the pipe.
struct Output {
    kept: Arc<Mutex<(Vec<u8>, bool)>>,
    task: Option<JoinHandle<()>>,
}

impl Output {
    fn read(pipe: Option<impl AsyncRead + Unpin + Send + 'static>) -> Self {
        let kept = Arc::new(Mutex::new((Vec::new(), false)));
        let task = pipe.map(|mut pipe| {
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut buf = [0; 8192];
                while let Ok(n @ 1..) = pipe.read(&mut buf).await {
                    let mut k = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    let room = KEEP.saturating_sub(k.0.len());
                    k.0.extend_from_slice(buf.get(..n.min(room)).unwrap_or_default());
                    k.1 |= n > room;
                }
            })
        });
        Self { kept, task }
    }

    async fn settle(&mut self, until: Instant) {
        if let Some(task) = &mut self.task {
            let _ = tokio::time::timeout_at(until.into(), task).await;
        }
    }

    fn take(&self) -> Vec<u8> {
        self.take_all().0
    }

    /// What was kept, and whether any was dropped.
    fn take_all(&self) -> (Vec<u8>, bool) {
        std::mem::take(&mut *self.kept.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transport_never_prints_a_variables_value() {
        let t = Transport::new(
            "/usr/bin/git".into(),
            [
                ("CLOUD_TOKEN".into(), "canary-7f3a9c".into()),
                ("GIT_ASKPASS".into(), "/canary/askpass-9d2e".into()),
            ],
            Duration::from_secs(30),
        );
        let printed = format!("{t:?} {t:#?}");
        assert!(
            printed.contains("CLOUD_TOKEN") && printed.contains("GIT_ASKPASS"),
            "{printed}"
        );
        assert!(
            printed.contains("/usr/bin/git") && printed.contains("30s"),
            "{printed}"
        );
        assert!(!printed.contains("canary"), "{printed}");
    }

    #[test]
    fn only_the_transport_variables_of_git_are_kept() {
        for name in TRANSPORT {
            assert!(kept(OsStr::new(name)));
        }
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_CONFIG_PARAMETERS",
            "GIT_SSH_X",
            "GIT_",
            "ARMAGEDDON_TOKEN",
            "ARMAGEDDON_SOCKET",
            "armageddon_secret",
            "OLO_ARMADA_TREE",
            "olo_armada_agent",
        ] {
            assert!(!kept(OsStr::new(name)), "{name}");
        }
        for name in ["HOME", "SSH_AUTH_SOCK", "PATH", "XGIT_DIR"] {
            assert!(kept(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn porcelain_lines_answer_for_the_branch_alone() {
        let new: CommitSha = "3c52b970f24ac6686d26db517aa45240423ca260".parse().unwrap();
        let dst = "refs/heads/fix";
        let line = |flag: &str, summary: &str| {
            format!("To https://h/x.git\n{flag}\t{new}:{dst}\t{summary}\nDone\n").into_bytes()
        };
        let cases = [
            (true, line(" ", "fff2e5a..3c52b97"), Answer::Pushed),
            (
                true,
                line("+", "fff2e5a...3c52b97 (forced update)"),
                Answer::Pushed,
            ),
            (true, line("=", "[up to date]"), Answer::Pushed),
            (false, line("=", "[up to date]"), Answer::Lost),
            (true, line("*", "[new branch]"), Answer::Lost),
            (false, line("!", "[rejected] (stale info)"), Answer::Stale),
            (
                false,
                line("!", "[remote rejected] (pre-receive hook declined)"),
                Answer::Refused("[remote rejected] (pre-receive hook declined)".into()),
            ),
            (
                false,
                line("!", "[rejected] (non-fast-forward)"),
                Answer::Refused("[rejected] (non-fast-forward)".into()),
            ),
            (
                false,
                line("!", "[remote failure] (remote failed to report status)"),
                Answer::Lost,
            ),
            (false, line(" ", "fff2e5a..3c52b97"), Answer::Lost),
            (false, Vec::new(), Answer::Lost),
            (true, Vec::new(), Answer::Lost),
        ];
        for (ok, out, expected) in cases {
            assert_eq!(
                answer(ok, &out, dst, &new),
                expected,
                "{}",
                String::from_utf8_lossy(&out)
            );
        }
        // Another ref's line never answers.
        let other = format!(" \t{new}:refs/heads/fix2\tfff2e5a..3c52b97\n");
        assert_eq!(answer(true, other.as_bytes(), dst, &new), Answer::Lost);
        // A different commit on the branch isn't ours.
        let moved = " \t0000000000000000000000000000000000000001:refs/heads/fix\ta..b\n";
        assert_eq!(answer(true, moved.as_bytes(), dst, &new), Answer::Lost);
    }

    #[test]
    fn no_text_keeps_a_urls_user_information() {
        assert_eq!(
            redacted("fatal: https://dana:s3cret@host/x.git and ssh://git@h:22/y"),
            "fatal: https://host/x.git and ssh://h:22/y"
        );
        assert_eq!(redacted("a://b@c@d/e f://"), "a://d/e f://");
        let hidden = words("remote: see https://user:pa\u{1b}ss@host/x\nnext");
        assert!(
            !hidden.contains("pass") && !hidden.contains("user"),
            "{hidden}"
        );
        assert_eq!(words(&"x".repeat(1000)).chars().count(), MAX_LABEL_CHARS);
    }

    #[test]
    fn redacted_strips_tokens_query_secrets_and_auth_headers() {
        let raw = "fatal: https://host/repo?access_token=s1&private_token=s2&TOKEN=s3&auth=s4&ok=1 \
                   with armb_bridge99 and a\u{200b}rmb_split77.\n\
                   Authorization: Bearer topsecret123\n\
                   authorization: Basic dXNlcjpwYXNz\n\
                   armb_adjacent\nAuthorization: Bearer adjacentsecret";
        let clean = redacted(raw);
        for leaked in [
            "s1",
            "s2",
            "s3",
            "s4",
            "bridge99",
            "split77",
            "topsecret123",
            "dXNlcjpwYXNz",
            "adjacent",
            "adjacentsecret",
        ] {
            assert!(!clean.contains(leaked), "{leaked} leaked in {clean}");
        }
        assert!(clean.contains("access_token=[redacted]"), "{clean}");
        assert!(clean.contains("private_token=[redacted]"), "{clean}");
        assert!(clean.contains("TOKEN=[redacted]"), "{clean}");
        assert!(clean.contains("auth=[redacted]"), "{clean}");
        assert!(clean.contains("&ok=1"), "{clean}");
        assert!(clean.contains("armb_[redacted]"), "{clean}");
        assert!(clean.contains("Authorization: [redacted]"), "{clean}");
        assert!(clean.contains("authorization: [redacted]"), "{clean}");
    }

    #[test]
    fn only_the_exact_branch_is_read() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let out = format!("{a}\trefs/heads/old/refs/heads/fix\n{b}\trefs/heads/fix\n");
        assert_eq!(
            listed(out.as_bytes(), "refs/heads/fix"),
            RefOutcome::At(b.parse().unwrap())
        );
        let tail = format!("{a}\trefs/heads/old/refs/heads/fix\n");
        assert_eq!(
            listed(tail.as_bytes(), "refs/heads/fix"),
            RefOutcome::Absent
        );
        let short = "abc1234\trefs/heads/fix\n";
        assert!(matches!(
            listed(short.as_bytes(), "refs/heads/fix"),
            RefOutcome::NoAnswer(_)
        ));
    }
}
