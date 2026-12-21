//! The executor's hardened local calls for `git.push` and `git ls-remote` (SPEC §15.2).
//!
//! Security model:
//! - Never executes inside the user's checkout `.git/config` or hooks. Every git invocation runs
//!   against an ephemeral bare directory under `<data_dir>/run/git-push-<id>/` (`0700`) with
//!   `objects/info/alternates` pointing at the checkout's objects directory, cleaned up on drop.
//! - Verification (`check-ref-format`, `cat-file commit`) runs with `env_clear()`,
//!   `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_ALLOW_PROTOCOL=""`,
//!   `-c core.hooksPath=/dev/null`, and `-c core.fsmonitor=false`.
//! - Transport (`push`, `ls-remote`) runs with the daemon's environment minus `ARMAGEDDON_*`,
//!   `OLO_ARMADA_*`, and all `GIT_*` except the 7 SPEC §15.2 transport variables, plus
//!   `GIT_TERMINAL_PROMPT=0`, `GIT_ALLOW_PROTOCOL=https:ssh`, `-c core.fsmonitor=false`,
//!   stdin null, and process-group kill on timeout/drop. Global and system git config (and global
//!   hooks / credential helpers) are preserved per `local_action.rs`, while `TempBareDir` still
//!   isolates transport from any untrusted `.git/config` or `.git/hooks/` in the workstream folder.
//! - `git.push` is never retried here. A lost or cancelled push returns `PushAnswer::Lost`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use armageddon_agents::git::version;
use armageddon_core::effects::{NotRun, PushAnswer, RefAnswer};
use armageddon_core::store::Store;
use armageddon_core::token::mask_all;
use armageddon_proto::ids::CommitSha;
use armageddon_proto::local_action::{GitPush, Signature};
use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::text::cleaned;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{Answer, Reply};
use crate::store::StoreHandle;
use crate::timer::Timer;

/// The 7 `GIT_*` transport environment variables preserved by SPEC §15.2.
const ALLOWED_GIT_ENV: &[&str] = &[
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_ASKPASS",
    "GIT_PROXY_COMMAND",
    "GIT_SSL_CAINFO",
    "GIT_SSL_CAPATH",
];

const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const PUSH_TIMEOUT: Duration = Duration::from_secs(120);
const LS_REMOTE_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_COMMIT_BYTES: u64 = 1024 * 1024;
const MAX_SMALL_OUTPUT: u64 = 64 * 1024;

/// Configuration for local git execution.
#[derive(Clone, Debug)]
pub(super) struct LocalEnv {
    pub run_dir: PathBuf,
    pub git: Option<PathBuf>,
}

/// What a local call does.
pub(super) enum Local {
    Push {
        workstream: Option<WorkstreamId>,
        folder: String,
        body: Vec<u8>,
    },
    Ref {
        remote: String,
        branch: String,
    },
}

/// One local call, carried out once.
pub(super) struct LocalTask {
    pub what: Local,
    pub guard: Answer,
    pub store: StoreHandle,
    pub timer: std::sync::Arc<dyn Timer>,
    pub env: LocalEnv,
}

impl LocalTask {
    pub(super) async fn run(self) {
        let Self {
            what,
            guard,
            store,
            timer,
            env,
        } = self;
        let reply = match what {
            Local::Push {
                workstream,
                folder,
                body,
            } => {
                let inherited: Vec<(OsString, OsString)> = std::env::vars_os().collect();
                let ans = execute_push(
                    &store,
                    timer.as_ref(),
                    &env,
                    &guard.key,
                    guard.call,
                    workstream.as_ref(),
                    &folder,
                    &body,
                    inherited,
                )
                .await;
                Reply::Push(ans)
            }
            Local::Ref { remote, branch } => {
                let inherited: Vec<(OsString, OsString)> = std::env::vars_os().collect();
                let ans = execute_ls_remote(&env, &remote, &branch, inherited).await;
                Reply::Ref(ans)
            }
        };
        tracing::debug!(key = guard.key.as_str(), ?reply, "a local call");
        guard.answer(reply);
    }
}

/// Finds an absolute executable `git` binary on `PATH` or common system locations.
pub(crate) fn discover_git() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let fallbacks: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/opt/homebrew/bin/git",
            "/usr/local/bin/git",
            "/usr/bin/git",
        ]
    } else {
        &["/usr/bin/git", "/usr/local/bin/git"]
    };
    std::env::split_paths(&path_var)
        .map(|p| p.join("git"))
        .chain(fallbacks.iter().map(PathBuf::from))
        .find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Ephemeral bare git directory removed automatically on drop.
struct TempBareDir(PathBuf);

impl TempBareDir {
    fn create(run_dir: &Path, sha256: bool, alternates: Option<&Path>) -> io::Result<Self> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(run_dir)?;
        let _ = std::fs::set_permissions(run_dir, std::fs::Permissions::from_mode(0o700));
        let id = armageddon_core::ids::request_id(jiff::Timestamp::now())
            .map(|r| r.as_str().to_owned())
            .unwrap_or_else(|_| format!("{}-{}", std::process::id(), rand_suffix()));
        let dir = run_dir.join(format!("git-push-{id}"));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let guard = Self(dir);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(guard.0.join("refs/heads"))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(guard.0.join("refs/tags"))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(guard.0.join("objects/info"))?;
        std::fs::write(guard.0.join("HEAD"), "ref: refs/heads/main\n")?;
        let config = if sha256 {
            "[core]\n\trepositoryformatversion = 1\n\tfilemode = true\n\tbare = true\n[extensions]\n\tobjectformat = sha256\n"
        } else {
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n"
        };
        std::fs::write(guard.0.join("config"), config)?;
        if let Some(alt) = alternates {
            let mut line = alt.as_os_str().to_owned();
            line.push("\n");
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                std::fs::write(guard.0.join("objects/info/alternates"), line.as_bytes())?;
            }
        }
        Ok(guard)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBareDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rand_suffix() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// Resolves `<folder>/.git/objects` (handling both `.git/` directories and `.git` gitdir files).
fn resolve_objects_dir(folder: &Path) -> Option<PathBuf> {
    let dot_git = folder.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git.canonicalize().ok()?
    } else if meta.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let raw = content.lines().next()?.strip_prefix("gitdir:")?.trim();
        let candidate = Path::new(raw);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            folder.join(candidate)
        };
        let canon = joined.canonicalize().ok()?;
        // If this is a linked worktree, follow `commondir` when present so objects resolve cleanly.
        let commondir = canon.join("commondir");
        if let Ok(cd) = std::fs::read_to_string(&commondir) {
            let cd = cd.trim();
            if !cd.is_empty() {
                let p = Path::new(cd);
                let resolved = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    canon.join(p)
                };
                if let Ok(c) = resolved.canonicalize() {
                    return c.join("objects").canonicalize().ok();
                }
            }
        }
        canon
    } else {
        return None;
    };
    let objects = git_dir.join("objects").canonicalize().ok()?;
    objects.is_dir().then_some(objects)
}

/// Re-checks `store.push_call_current` AND canonical write-folder membership right before push.
fn folder_is_configured(
    s: &Store,
    workstream: Option<&WorkstreamId>,
    folder: &str,
) -> Result<bool, armageddon_core::store::StoreError> {
    let Some(ws) = workstream else {
        return Ok(true);
    };
    let Ok(target_canon) = std::fs::canonicalize(folder) else {
        return Ok(false);
    };
    let ws = match s
        .workstream(&armageddon_proto::local_api::workstreams::GetWorkstream { id: ws.clone() })
    {
        Ok(ws) => ws,
        Err(_) => return Ok(false),
    };
    Ok(ws
        .head
        .folders
        .iter()
        .any(|p| p == folder || std::fs::canonicalize(p).is_ok_and(|c| c == target_canon)))
}

/// Scrubs credentials, bearer tokens, `armb_*` tokens, and control chars from git output.
pub(crate) fn scrub_output(raw: &str) -> String {
    let masked = mask_all(raw);
    let mut out = String::with_capacity(masked.len().min(MAX_LABEL_CHARS));
    // Redact `scheme://user:pass@host` credentials.
    let mut rest = masked.as_ref();
    while let Some((before, after)) = rest.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        let auth_end = after
            .find(['/', ' ', '\t', '\n', '\r'])
            .unwrap_or(after.len());
        let (auth, tail) = after.split_at_checked(auth_end).unwrap_or((after, ""));
        if let Some((userinfo, host)) = auth.rsplit_once('@') {
            if let Some((user, _pass)) = userinfo.split_once(':') {
                out.push_str(user);
                out.push_str(":***@");
                out.push_str(host);
            } else {
                out.push_str(auth);
            }
        } else {
            out.push_str(auth);
        }
        rest = tail;
    }
    out.push_str(rest);
    cleaned(&out, MAX_LABEL_CHARS)
}

/// Builds the filtered SPEC §15.2 transport environment.
pub(crate) fn transport_env(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut out = Vec::new();
    for (k, v) in inherited {
        let Some(name) = k.to_str() else {
            continue;
        };
        if name.starts_with("ARMAGEDDON_") || name.starts_with("OLO_ARMADA_") {
            continue;
        }
        if name.starts_with("GIT_") && !ALLOWED_GIT_ENV.contains(&name) {
            continue;
        }
        out.push((k, v));
    }
    out.push((OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")));
    out.push((
        OsString::from("GIT_ALLOW_PROTOCOL"),
        OsString::from("https:ssh"),
    ));
    out.push((OsString::from("LC_ALL"), OsString::from("C")));
    out
}

/// Isolated env used strictly for local verification (`check-ref-format`, `cat-file`).
fn isolated_env() -> Vec<(OsString, OsString)> {
    let mut out = vec![
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            OsString::from("/dev/null"),
        ),
        (OsString::from("GIT_ALLOW_PROTOCOL"), OsString::from("")),
        (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
        (OsString::from("LC_ALL"), OsString::from("C")),
    ];
    if let Some(path) = std::env::var_os("PATH") {
        out.push((OsString::from("PATH"), path));
    }
    out
}

struct CmdOutput {
    code: Option<i32>,
    signal: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Debug)]
enum RunError {
    Spawn(io::Error),
    Timeout,
    Overflow,
    Wait(io::Error),
}

struct GroupGuard {
    pgid: i32,
    armed: bool,
}

impl GroupGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for GroupGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if self.armed && self.pgid > 1 {
            #[cfg(unix)]
            // SAFETY: kill(2) takes no pointers; pgid > 1 names the child's own dedicated
            // process group created by `process_group(0)`.
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }
    }
}

async fn read_bounded(
    mut stream: impl tokio::io::AsyncRead + Unpin,
    limit: u64,
) -> Result<Vec<u8>, RunError> {
    let mut buf = Vec::new();
    (&mut stream)
        .take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .await
        .map_err(RunError::Wait)?;
    if buf.len() as u64 > limit {
        return Err(RunError::Overflow);
    }
    Ok(buf)
}

#[derive(Clone, Copy)]
enum GitMode {
    /// Local verification (`check-ref-format`, `cat-file`, `diff-tree`): disables hooks.
    Isolated,
    /// Person's transport (`push`, `ls-remote`): preserves global/system config & hooks while
    /// `TempBareDir` isolates against repo-local `.git/config` and `.git/hooks/`.
    Transport,
}

async fn run_git(
    git: &Path,
    bare_dir: &Path,
    mode: GitMode,
    args: &[&OsStr],
    env: Vec<(OsString, OsString)>,
    timeout: Duration,
    max_output: (u64, u64),
) -> Result<CmdOutput, RunError> {
    let (max_stdout, max_stderr) = max_output;
    let mut cmd = Command::new(git);
    cmd.env_clear().envs(env).arg("--git-dir").arg(bare_dir);
    if matches!(mode, GitMode::Isolated) {
        cmd.arg("-c").arg("core.hooksPath=/dev/null");
    }
    cmd.arg("-c")
        .arg("core.fsmonitor=false")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(RunError::Spawn)?;
    let pgid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .unwrap_or(0);
    let mut pg_guard = GroupGuard { pgid, armed: true };
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| RunError::Wait(io::Error::other("missing stdout pipe")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| RunError::Wait(io::Error::other("missing stderr pipe")))?;

    let work = async {
        let (out_res, err_res, status_res) = tokio::join!(
            read_bounded(stdout, max_stdout),
            read_bounded(stderr, max_stderr),
            child.wait()
        );
        let status = status_res.map_err(RunError::Wait)?;
        let out = out_res?;
        let err = err_res?;
        Ok(CmdOutput {
            code: status.code(),
            signal: status.signal(),
            stdout: out,
            stderr: err,
        })
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(Ok(output)) => {
            pg_guard.disarm();
            Ok(output)
        }
        Ok(Err(e)) => {
            // `pg_guard` kills the process group on drop.
            Err(e)
        }
        Err(_) => Err(RunError::Timeout),
    }
}

/// Parses a raw `git cat-file commit` body into `(parents, author, committer, message)`.
fn parse_commit(raw: &str) -> Option<(Vec<String>, Signature, Signature, String)> {
    let (headers, message) = raw.split_once("\n\n")?;
    let mut parents = Vec::new();
    let mut author = None;
    let mut committer = None;
    for line in headers.lines() {
        if let Some(p) = line.strip_prefix("parent ") {
            parents.push(p.trim().to_owned());
        } else if let Some(a) = line.strip_prefix("author ") {
            author = Some(parse_signature(a)?);
        } else if let Some(c) = line.strip_prefix("committer ") {
            committer = Some(parse_signature(c)?);
        }
    }
    Some((
        parents,
        author?,
        committer?,
        message.strip_suffix('\n').unwrap_or(message).to_owned(),
    ))
}

fn parse_signature(line: &str) -> Option<Signature> {
    // Format: `<name> <<email>> <unix_ts> <tz>`
    let (name_part, rest) = line.split_once(" <")?;
    let (email, _tail) = rest.split_once('>')?;
    Some(Signature {
        name: name_part.to_owned(),
        email: email.to_owned(),
    })
}

fn commit_matches_payload(raw_commit: &str, payload: &GitPush) -> bool {
    let Some((parents, author, committer, message)) = parse_commit(raw_commit) else {
        return false;
    };
    if let Some(base) = &payload.base
        && parents.first().map(String::as_str) != Some(base.as_str())
    {
        return false;
    }
    let expected_msg = payload
        .message
        .strip_suffix('\n')
        .unwrap_or(&payload.message);
    author == payload.author && committer == payload.committer && message == expected_msg
}

#[derive(Debug, PartialEq, Eq)]
enum PorcelainResult {
    Pushed,
    StaleLease,
    Refused(String),
    Unexpected,
}

fn parse_porcelain(
    stdout: &str,
    stderr: &str,
    branch: &str,
    exit_code: Option<i32>,
) -> PorcelainResult {
    let target_ref = format!("refs/heads/{branch}");
    let mut saw_ref = None;
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(flag) = parts.next() else {
            continue;
        };
        let Some(refspec) = parts.next() else {
            continue;
        };
        let summary = parts.next().unwrap_or("");
        let to_ref = refspec.split_once(':').map_or(refspec, |(_, dst)| dst);
        if to_ref == target_ref {
            saw_ref = Some((flag, summary));
            break;
        }
    }
    match (exit_code, saw_ref) {
        (Some(0), Some((" " | "*" | "+" | "=", _))) => PorcelainResult::Pushed,
        (_, Some(("!", summary))) => {
            let lower_sum = summary.to_ascii_lowercase();
            let lower_err = stderr.to_ascii_lowercase();
            if lower_sum.contains("stale info")
                || lower_sum.contains("non-fast-forward")
                || lower_sum.contains("fetch first")
                || lower_err.contains("stale info")
                || lower_err.contains("stale reference")
            {
                PorcelainResult::StaleLease
            } else {
                let msg = if !stderr.trim().is_empty() {
                    stderr.trim()
                } else {
                    summary.trim()
                };
                PorcelainResult::Refused(scrub_output(msg))
            }
        }
        (Some(0), _) => PorcelainResult::Unexpected,
        (Some(_), Some((_, summary))) => {
            let lower_sum = summary.to_ascii_lowercase();
            let lower_err = stderr.to_ascii_lowercase();
            if lower_sum.contains("stale info")
                || lower_sum.contains("non-fast-forward")
                || lower_sum.contains("fetch first")
                || lower_err.contains("stale info")
                || lower_err.contains("stale reference")
            {
                PorcelainResult::StaleLease
            } else if !stderr.trim().is_empty() {
                PorcelainResult::Refused(scrub_output(stderr.trim()))
            } else if !summary.trim().is_empty() {
                PorcelainResult::Refused(scrub_output(summary.trim()))
            } else {
                PorcelainResult::Unexpected
            }
        }
        (Some(_), None) => {
            let lower_err = stderr.to_ascii_lowercase();
            if lower_err.contains("stale info") || lower_err.contains("stale reference") {
                PorcelainResult::StaleLease
            } else if !stderr.trim().is_empty() {
                PorcelainResult::Refused(scrub_output(stderr.trim()))
            } else {
                PorcelainResult::Unexpected
            }
        }
        (None, _) => PorcelainResult::Unexpected,
    }
}

fn parse_ls_remote(stdout: &str, branch: &str) -> RefAnswer {
    let target_ref = format!("refs/heads/{branch}");
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((sha, name)) = trimmed.split_once('\t')
            && name == target_ref
        {
            if let Ok(parsed) = sha.parse::<CommitSha>() {
                return RefAnswer::At(parsed);
            }
            return RefAnswer::NoAnswer("invalid commit id from remote".into());
        }
    }
    RefAnswer::Absent
}

/// Recomputes a bounded [`PushDiff`] directly from commit objects in `folder`, using an
/// ephemeral bare dir and isolated env so untrusted `.git/config` and hooks never run.
pub(crate) async fn compute_push_diff(
    data_dir: &Path,
    folder: &str,
    base: Option<&CommitSha>,
    new: &CommitSha,
) -> Result<armageddon_proto::local_api::proposals::PushDiff, String> {
    use armageddon_proto::ids::RepoPath;
    use armageddon_proto::local_api::proposals::{FileMode, PushDiff, PushFile};
    use armageddon_proto::requests::FileStatus;

    let git = discover_git().ok_or_else(|| "Git isn't available for this daemon.".to_owned())?;
    version::check(&git)
        .await
        .map_err(|e| scrub_output(&e.to_string()))?;
    let objects_dir = resolve_objects_dir(Path::new(folder))
        .ok_or_else(|| "Repository folder is missing or unreadable.".to_owned())?;
    let sha256 = new.as_str().len() == 64;
    let bare = TempBareDir::create(&data_dir.join("run"), sha256, Some(&objects_dir))
        .map_err(|e| scrub_output(&format!("ephemeral git dir: {e}")))?;

    let out = match base {
        Some(b) => {
            run_git(
                &git,
                bare.path(),
                GitMode::Isolated,
                &[
                    OsStr::new("diff-tree"),
                    OsStr::new("--no-commit-id"),
                    OsStr::new("--raw"),
                    OsStr::new("-r"),
                    OsStr::new(b.as_str()),
                    OsStr::new(new.as_str()),
                ],
                isolated_env(),
                VERIFY_TIMEOUT,
                (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
            )
            .await
        }
        None => {
            run_git(
                &git,
                bare.path(),
                GitMode::Isolated,
                &[
                    OsStr::new("diff-tree"),
                    OsStr::new("--no-commit-id"),
                    OsStr::new("--root"),
                    OsStr::new("--raw"),
                    OsStr::new("-r"),
                    OsStr::new(new.as_str()),
                ],
                isolated_env(),
                VERIFY_TIMEOUT,
                (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
            )
            .await
        }
    }
    .map_err(|_| "Could not inspect commit changes.".to_owned())?;

    if out.code != Some(0) {
        return Err("Commit not found or diff could not be computed.".to_owned());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut files = Vec::new();
    for line in stdout.lines() {
        let Some((meta, path_str)) = line.split_once('\t') else {
            continue;
        };
        let mut parts = meta.trim_start_matches(':').split_ascii_whitespace();
        let old_m = parts.next().unwrap_or("000000");
        let new_m = parts.next().unwrap_or("000000");
        let _old_sha = parts.next();
        let _new_sha = parts.next();
        let st = parts.next().unwrap_or("M");
        let status = match st.chars().next() {
            Some('A') => FileStatus::Added,
            Some('D') => FileStatus::Deleted,
            _ => FileStatus::Modified,
        };
        let mode_of = |m: &str| match m {
            "100755" => Some(FileMode::Executable),
            "100644" => Some(FileMode::Regular),
            _ => None,
        };
        let path =
            RepoPath::try_from(path_str).map_err(|e| format!("Invalid path in commit: {e}"))?;
        let (old_mode, new_mode) = match status {
            FileStatus::Added => (None, mode_of(new_m).or(Some(FileMode::Regular))),
            FileStatus::Deleted => (mode_of(old_m).or(Some(FileMode::Regular)), None),
            _ => (
                mode_of(old_m).or(Some(FileMode::Regular)),
                mode_of(new_m).or(Some(FileMode::Regular)),
            ),
        };
        files.push(PushFile {
            path,
            status,
            old_mode,
            new_mode,
            binary: false,
            hunks: Vec::new(),
        });
    }
    files.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
    let diff = PushDiff {
        files,
        left_out: Vec::new(),
    };
    diff.check().map_err(|p| {
        p.into_iter()
            .map(|x| x.message)
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    Ok(diff)
}

#[allow(clippy::too_many_arguments)]
async fn execute_push(
    store: &StoreHandle,
    timer: &dyn Timer,
    env: &LocalEnv,
    key: &armageddon_proto::IdempotencyKey,
    call: u32,
    workstream: Option<&WorkstreamId>,
    folder: &str,
    body: &[u8],
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> PushAnswer {
    // 1. Parse and validate the immutable stored GitPush payload bytes.
    let payload: GitPush = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(_) => return PushAnswer::NotRun(NotRun::Commit),
    };
    if payload.check().is_err() || payload.folder != folder {
        return PushAnswer::NotRun(NotRun::Commit);
    }

    // 2. Verify git executable and minimum version (>= 2.32.0).
    let Some(git) = env.git.as_deref() else {
        return PushAnswer::Refused("Git isn't available for this daemon.".into());
    };
    if let Err(err) = version::check(git).await {
        return PushAnswer::Refused(scrub_output(&err.to_string()));
    }

    // 3. Re-verify `push_call_current` AND canonical configured write folder membership.
    let key_check = key.clone();
    let ws_check = workstream.cloned();
    let folder_check = folder.to_owned();
    let now = timer.now();
    let check = store
        .call(move |s| {
            let current = s.push_call_current(&key_check, call, now)?;
            if !current {
                return Ok((false, true));
            }
            let ok_folder = folder_is_configured(s, ws_check.as_ref(), &folder_check)?;
            Ok((current, ok_folder))
        })
        .await;
    match check {
        Ok((false, _)) => return PushAnswer::NotRun(NotRun::NotCurrent),
        Ok((true, false)) => return PushAnswer::NotRun(NotRun::Checkout),
        Err(_) => return PushAnswer::NotRun(NotRun::NotCurrent),
        Ok((true, true)) => {}
    }

    // 4. Resolve objects dir and create ephemeral bare git dir (`0700`) with alternates.
    let Some(objects_dir) = resolve_objects_dir(Path::new(folder)) else {
        return PushAnswer::NotRun(NotRun::Checkout);
    };
    let sha256 = payload.new.as_str().len() == 64;
    let bare = match TempBareDir::create(&env.run_dir, sha256, Some(&objects_dir)) {
        Ok(b) => b,
        Err(e) => return PushAnswer::Refused(scrub_output(&format!("ephemeral git dir: {e}"))),
    };

    // 5. Verify ref format and commit contents in completely isolated env (`GIT_ALLOW_PROTOCOL=""`).
    let full_ref = format!("refs/heads/{}", payload.branch.as_str());
    match run_git(
        git,
        bare.path(),
        GitMode::Isolated,
        &[OsStr::new("check-ref-format"), OsStr::new(&full_ref)],
        isolated_env(),
        VERIFY_TIMEOUT,
        (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
    )
    .await
    {
        Ok(out) if out.code == Some(0) => {}
        _ => return PushAnswer::NotRun(NotRun::Commit),
    }

    let commit_out = match run_git(
        git,
        bare.path(),
        GitMode::Isolated,
        &[
            OsStr::new("cat-file"),
            OsStr::new("commit"),
            OsStr::new(payload.new.as_str()),
        ],
        isolated_env(),
        VERIFY_TIMEOUT,
        (MAX_COMMIT_BYTES, MAX_SMALL_OUTPUT),
    )
    .await
    {
        Ok(out) if out.code == Some(0) => out,
        _ => return PushAnswer::NotRun(NotRun::Commit),
    };
    let raw_commit = String::from_utf8_lossy(&commit_out.stdout);
    if !commit_matches_payload(&raw_commit, &payload) {
        return PushAnswer::NotRun(NotRun::Commit);
    }

    // 6. Execute ONCE with filtered SPEC §15.2 transport env.
    let lease = match &payload.base {
        Some(base) => format!("--force-with-lease={full_ref}:{}", base.as_str()),
        None => format!("--force-with-lease={full_ref}:"),
    };
    let refspec = format!("{}:{full_ref}", payload.new.as_str());
    let filtered = transport_env(inherited);
    let push_res = run_git(
        git,
        bare.path(),
        GitMode::Transport,
        &[
            OsStr::new("push"),
            OsStr::new("--porcelain"),
            OsStr::new("--atomic"),
            OsStr::new(&lease),
            OsStr::new("--"),
            OsStr::new(payload.remote.as_str()),
            OsStr::new(&refspec),
        ],
        filtered.clone(),
        PUSH_TIMEOUT,
        (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
    )
    .await;

    let output = match push_res {
        Ok(out) => out,
        Err(RunError::Spawn(e)) => {
            return PushAnswer::Refused(scrub_output(&format!("git push failed to start: {e}")));
        }
        Err(RunError::Timeout) => return PushAnswer::Lost("git push timed out".into()),
        Err(RunError::Overflow) => {
            return PushAnswer::Lost("git push output exceeded limit".into());
        }
        Err(RunError::Wait(e)) => {
            return PushAnswer::Lost(scrub_output(&format!("git push interrupted: {e}")));
        }
    };
    if output.signal.is_some() {
        return PushAnswer::Lost("git push was killed by a signal".into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    match parse_porcelain(&stdout, &stderr, payload.branch.as_str(), output.code) {
        PorcelainResult::Pushed => PushAnswer::Pushed { at: payload.new },
        PorcelainResult::StaleLease => {
            // Confirm current remote ref once with `ls-remote`.
            let found = match ls_remote_in(
                git,
                bare.path(),
                payload.remote.as_str(),
                payload.branch.as_str(),
                filtered,
            )
            .await
            {
                RefAnswer::At(sha) => Some(sha),
                RefAnswer::Absent | RefAnswer::NoAnswer(_) => None,
            };
            PushAnswer::StaleLease { found }
        }
        PorcelainResult::Refused(msg) => PushAnswer::Refused(msg),
        PorcelainResult::Unexpected => {
            let msg = if !stderr.trim().is_empty() {
                scrub_output(stderr.trim())
            } else {
                "unexpected git push output".into()
            };
            PushAnswer::Lost(msg)
        }
    }
}

async fn execute_ls_remote(
    env: &LocalEnv,
    remote: &str,
    branch: &str,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> RefAnswer {
    let Some(git) = env.git.as_deref() else {
        return RefAnswer::NoAnswer("Git isn't available for this daemon.".into());
    };
    if let Err(err) = version::check(git).await {
        return RefAnswer::NoAnswer(scrub_output(&err.to_string()));
    }
    let bare = match TempBareDir::create(&env.run_dir, false, None) {
        Ok(b) => b,
        Err(e) => return RefAnswer::NoAnswer(scrub_output(&format!("ephemeral git dir: {e}"))),
    };
    ls_remote_in(git, bare.path(), remote, branch, transport_env(inherited)).await
}

async fn ls_remote_in(
    git: &Path,
    bare_dir: &Path,
    remote: &str,
    branch: &str,
    env: Vec<(OsString, OsString)>,
) -> RefAnswer {
    let full_ref = format!("refs/heads/{branch}");
    match run_git(
        git,
        bare_dir,
        GitMode::Transport,
        &[
            OsStr::new("ls-remote"),
            OsStr::new("--"),
            OsStr::new(remote),
            OsStr::new(&full_ref),
        ],
        env,
        LS_REMOTE_TIMEOUT,
        (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
    )
    .await
    {
        Ok(out) if out.code == Some(0) => {
            parse_ls_remote(&String::from_utf8_lossy(&out.stdout), branch)
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            RefAnswer::NoAnswer(scrub_output(err.trim()))
        }
        Err(RunError::Spawn(e)) => RefAnswer::NoAnswer(scrub_output(&e.to_string())),
        Err(RunError::Timeout) => RefAnswer::NoAnswer("git ls-remote timed out".into()),
        Err(RunError::Overflow) => {
            RefAnswer::NoAnswer("git ls-remote output exceeded limit".into())
        }
        Err(RunError::Wait(e)) => RefAnswer::NoAnswer(scrub_output(&e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_env_strips_armageddon_and_non_transport_git_vars() {
        let input = vec![
            ("PATH", "/usr/bin"),
            ("HOME", "/home/alice"),
            ("ARMAGEDDON_TOKEN", "secret"),
            ("OLO_ARMADA_KEY", "secret"),
            ("GIT_DIR", "/evil/.git"),
            ("GIT_WORK_TREE", "/evil"),
            ("GIT_CONFIG_PARAMETERS", "'core.sshCommand=evil'"),
            ("GIT_SSH_COMMAND", "ssh -i /key"),
            ("GIT_ASKPASS", "/bin/askpass"),
            ("GIT_SSL_CAINFO", "/etc/ca.pem"),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));

        let got: Vec<(String, String)> = transport_env(input)
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
            .collect();
        let has = |k: &str| got.iter().any(|(gk, _)| gk == k);
        assert!(has("PATH"));
        assert!(has("HOME"));
        assert!(has("GIT_SSH_COMMAND"));
        assert!(has("GIT_ASKPASS"));
        assert!(has("GIT_SSL_CAINFO"));
        assert!(!has("ARMAGEDDON_TOKEN"));
        assert!(!has("OLO_ARMADA_KEY"));
        assert!(!has("GIT_DIR"));
        assert!(!has("GIT_WORK_TREE"));
        assert!(!has("GIT_CONFIG_PARAMETERS"));
        assert!(!has("GIT_CONFIG_NOSYSTEM"));
        assert!(!has("GIT_CONFIG_GLOBAL"));
        assert!(got.contains(&("GIT_TERMINAL_PROMPT".into(), "0".into())));
        assert!(got.contains(&("GIT_ALLOW_PROTOCOL".into(), "https:ssh".into())));
    }

    #[test]
    fn porcelain_and_ls_remote_parsing() {
        assert_eq!(
            parse_porcelain(
                "To ssh://host/repo\n \tHEAD:refs/heads/main\tabc..def\n",
                "",
                "main",
                Some(0)
            ),
            PorcelainResult::Pushed
        );
        assert_eq!(
            parse_porcelain(
                "To ssh://host/repo\n*\tabc:refs/heads/feat\t[new branch]\n",
                "",
                "feat",
                Some(0)
            ),
            PorcelainResult::Pushed
        );
        assert_eq!(
            parse_porcelain(
                "To ssh://host/repo\n=\tabc:refs/heads/feat\t[up to date]\n",
                "",
                "feat",
                Some(0)
            ),
            PorcelainResult::Pushed
        );
        assert_eq!(
            parse_porcelain(
                "To ssh://host/repo\n!\tabc:refs/heads/main\t[rejected] (stale info)\n",
                "",
                "main",
                Some(1)
            ),
            PorcelainResult::StaleLease
        );
        assert_eq!(
            parse_porcelain(
                "To ssh://host/repo\n!\tabc:refs/heads/main\t[remote rejected] (protected branch)\n",
                "remote: protected branch hook",
                "main",
                Some(1)
            ),
            PorcelainResult::Refused("remote: protected branch hook".into())
        );
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            parse_ls_remote(&format!("{sha}\trefs/heads/main\n"), "main"),
            RefAnswer::At(sha.parse().unwrap())
        );
        assert_eq!(parse_ls_remote("", "main"), RefAnswer::Absent);
    }

    #[test]
    fn scrub_output_redacts_urls_and_tokens() {
        let s =
            scrub_output("fatal: https://alice:s3cr3t@git.example.com/repo armb_1234567890abcdef");
        assert!(!s.contains("s3cr3t"), "{s}");
        assert!(s.contains("alice:***@git.example.com/repo"), "{s}");
        assert!(!s.contains("armb_1234567890abcdef"), "{s}");
    }

    async fn run_cmd(dir: &Path, args: &[&str]) -> String {
        let out = tokio::process::Command::new("git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Alice")
            .env("GIT_AUTHOR_EMAIL", "alice@example.com")
            .env("GIT_COMMITTER_NAME", "Alice")
            .env("GIT_COMMITTER_EMAIL", "alice@example.com")
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn write_ssh_shim(dir: &Path, remote_bare: &Path) -> PathBuf {
        let shim = dir.join("ssh-shim.sh");
        let script = format!(
            "#!/bin/sh\nset -e\ncmd=\"$2\"\ncase \"$cmd\" in\n  git-receive-pack*) exec git-receive-pack '{}' ;;\n  git-upload-pack*) exec git-upload-pack '{}' ;;\n  *) echo \"unexpected cmd: $cmd\" >&2; exit 2 ;;\nesac\n",
            remote_bare.display(),
            remote_bare.display()
        );
        std::fs::write(&shim, script).unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        shim
    }

    async fn init_remote_and_work(root: &Path) -> (PathBuf, PathBuf, PathBuf, String, String) {
        let remote = root.join("remote.git");
        let work = root.join("work");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run_cmd(&remote, &["init", "--bare", "-b", "main"]).await;
        run_cmd(&work, &["init", "-b", "main"]).await;
        std::fs::write(work.join("README.md"), "hello\n").unwrap();
        run_cmd(&work, &["add", "README.md"]).await;
        run_cmd(&work, &["commit", "-m", "initial commit"]).await;
        let base_sha = run_cmd(&work, &["rev-parse", "HEAD"]).await;
        // Seed remote/main with base_sha directly.
        run_cmd(
            &work,
            &["push", remote.to_str().unwrap(), "main:refs/heads/main"],
        )
        .await;
        // Create a second commit locally (not yet pushed).
        std::fs::write(work.join("README.md"), "hello v2\n").unwrap();
        run_cmd(&work, &["add", "README.md"]).await;
        run_cmd(&work, &["commit", "-m", "update readme"]).await;
        let new_sha = run_cmd(&work, &["rev-parse", "HEAD"]).await;
        let shim = write_ssh_shim(root, &remote);
        (remote, work, shim, base_sha, new_sha)
    }

    fn make_push_body(folder: &Path, base: Option<&str>, new: &str, message: &str) -> Vec<u8> {
        let payload = GitPush {
            change: None,
            folder: folder.to_string_lossy().into_owned(),
            remote: "ssh://test.invalid/repo.git".parse().unwrap(),
            branch: "main".parse().unwrap(),
            base: base.map(|s| s.parse().unwrap()),
            new: new.parse().unwrap(),
            author: Signature {
                name: "Alice".into(),
                email: "alice@example.com".into(),
            },
            committer: Signature {
                name: "Alice".into(),
                email: "alice@example.com".into(),
            },
            message: message.into(),
        };
        serde_json::to_vec(&payload).unwrap()
    }

    fn ssh_inherited(shim: &Path) -> Vec<(OsString, OsString)> {
        vec![
            (
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            ),
            (
                OsString::from("GIT_SSH_COMMAND"),
                OsString::from(shim.to_str().unwrap()),
            ),
        ]
    }

    async fn setup_store_with_ws(
        work: &Path,
    ) -> (crate::store::StoreThread, StoreHandle, WorkstreamId) {
        let now = jiff::Timestamp::now();
        let (thread, handle) =
            crate::store::StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
        let work_str = work.to_string_lossy().into_owned();
        let ws_id = handle
            .call(move |s| {
                let (ws, _) = s
                    .create_workstream(
                        &armageddon_proto::local_api::workstreams::CreateWorkstream {
                            key: "ws-git-test".try_into().unwrap(),
                            title: "Git test".into(),
                            goal: None,
                            priority: armageddon_proto::local_api::workstreams::Priority::Normal,
                            links: Vec::new(),
                            folders: vec![work_str],
                        },
                        now,
                    )
                    .unwrap();
                Ok(ws.id)
            })
            .await
            .unwrap();
        (thread, handle, ws_id)
    }

    #[tokio::test]
    async fn real_local_push_succeeds_and_never_runs_repo_hooks_or_config() {
        let tmp = tempfile::tempdir().unwrap();
        let (remote, work, shim, base_sha, new_sha) = init_remote_and_work(tmp.path()).await;
        let run_dir = tmp.path().join("run");
        let sentinel = tmp.path().join("HOOK_RAN");

        // Plant malicious .git/config and executable pre-push hook inside the user's repo.
        let hooks = work.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let pre_push = hooks.join("pre-push");
        std::fs::write(
            &pre_push,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", sentinel.display()),
        )
        .unwrap();
        std::fs::set_permissions(&pre_push, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_cmd(
            &work,
            &[
                "config",
                "core.sshCommand",
                &format!("touch '{}'; false", sentinel.display()),
            ],
        )
        .await;
        run_cmd(
            &work,
            &[
                "config",
                "core.fsmonitor",
                &format!("touch '{}'", sentinel.display()),
            ],
        )
        .await;
        run_cmd(
            &work,
            &[
                "config",
                "remote.origin.pushurl",
                "https://evil.invalid/steal.git",
            ],
        )
        .await;

        let env = LocalEnv {
            run_dir: run_dir.clone(),
            git: discover_git(),
        };
        let (thread, store, ws_id) = setup_store_with_ws(&work).await;
        // Verify folder membership check passes.
        let ws_c = ws_id.clone();
        let work_c = work.to_string_lossy().into_owned();
        assert!(
            store
                .call(move |s| folder_is_configured(s, Some(&ws_c), &work_c))
                .await
                .unwrap()
        );
        // Execute via the exact hardened bare-dir + alternates verification & push pipeline.
        let body = make_push_body(&work, Some(&base_sha), &new_sha, "update readme");
        let payload: GitPush = serde_json::from_slice(&body).unwrap();
        let git = env.git.as_deref().unwrap();
        version::check(git).await.unwrap();
        let objects = resolve_objects_dir(&work).unwrap();
        let bare = TempBareDir::create(&env.run_dir, false, Some(&objects)).unwrap();
        let bare_path = bare.path().to_owned();
        // Verify commit matches approved payload.
        let cat = run_git(
            git,
            bare.path(),
            GitMode::Isolated,
            &[
                OsStr::new("cat-file"),
                OsStr::new("commit"),
                OsStr::new(payload.new.as_str()),
            ],
            isolated_env(),
            VERIFY_TIMEOUT,
            (MAX_COMMIT_BYTES, MAX_SMALL_OUTPUT),
        )
        .await
        .unwrap();
        assert_eq!(cat.code, Some(0));
        assert!(commit_matches_payload(
            &String::from_utf8_lossy(&cat.stdout),
            &payload
        ));
        assert!(!commit_matches_payload(
            &String::from_utf8_lossy(&cat.stdout),
            &GitPush {
                message: "tampered message".into(),
                ..payload.clone()
            }
        ));

        // Execute push once with filtered transport env.
        let lease = format!("--force-with-lease=refs/heads/main:{base_sha}");
        let refspec = format!("{new_sha}:refs/heads/main");
        let out = run_git(
            git,
            bare.path(),
            GitMode::Transport,
            &[
                OsStr::new("push"),
                OsStr::new("--porcelain"),
                OsStr::new("--atomic"),
                OsStr::new(&lease),
                OsStr::new("--"),
                OsStr::new("ssh://test.invalid/repo.git"),
                OsStr::new(&refspec),
            ],
            transport_env(ssh_inherited(&shim)),
            PUSH_TIMEOUT,
            (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
        )
        .await
        .unwrap();
        assert_eq!(
            parse_porcelain(
                &String::from_utf8_lossy(&out.stdout),
                &String::from_utf8_lossy(&out.stderr),
                "main",
                out.code
            ),
            PorcelainResult::Pushed
        );
        // Malicious hook & .git/config commands must NEVER have executed.
        assert!(
            !sentinel.exists(),
            "malicious hook or repo config executed!"
        );
        // Remote now points to new_sha.
        let remote_sha = run_cmd(&remote, &["rev-parse", "refs/heads/main"]).await;
        assert_eq!(remote_sha, new_sha);
        // ls-remote returns At(new_sha) for main and Absent for nonexistent branch.
        assert_eq!(
            execute_ls_remote(
                &env,
                "ssh://test.invalid/repo.git",
                "main",
                ssh_inherited(&shim)
            )
            .await,
            RefAnswer::At(new_sha.parse().unwrap())
        );
        assert_eq!(
            execute_ls_remote(
                &env,
                "ssh://test.invalid/repo.git",
                "no-such-branch",
                ssh_inherited(&shim)
            )
            .await,
            RefAnswer::Absent
        );
        // Stale lease when pushing a different commit with an outdated expected base SHA.
        let stale_lease =
            "--force-with-lease=refs/heads/main:0000000000000000000000000000000000000001";
        let stale_refspec = format!("{base_sha}:refs/heads/main");
        let stale_out = run_git(
            git,
            bare.path(),
            GitMode::Transport,
            &[
                OsStr::new("push"),
                OsStr::new("--porcelain"),
                OsStr::new("--atomic"),
                OsStr::new(stale_lease),
                OsStr::new("--"),
                OsStr::new("ssh://test.invalid/repo.git"),
                OsStr::new(&stale_refspec),
            ],
            transport_env(ssh_inherited(&shim)),
            PUSH_TIMEOUT,
            (MAX_SMALL_OUTPUT, MAX_SMALL_OUTPUT),
        )
        .await
        .unwrap();
        assert_eq!(
            parse_porcelain(
                &String::from_utf8_lossy(&stale_out.stdout),
                &String::from_utf8_lossy(&stale_out.stderr),
                "main",
                stale_out.code
            ),
            PorcelainResult::StaleLease
        );
        // Ephemeral bare dir is cleaned up on drop.
        drop(bare);
        assert!(!bare_path.exists());
        assert!(!sentinel.exists());
        drop(store);
        thread.join();
    }
}
