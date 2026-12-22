//! Build reviewed commits from explicitly selected HEAD blobs. Git runs
//! against a disposable bare repo. Never check out, execute project code,
//! use a project's Git configuration, or write to its worktree or refs.
use crate::domain::{Change, Proposal, Status, Workspace, now};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const REPO: &str = "Select a local Git checkout with a named branch and a regular .git directory.";
const ORIGIN: &str =
    "Use a single SSH or HTTPS origin without embedded credentials or a separate push URL.";
const GIT: &str =
    "Cannot read Git objects. Check Git is installed and select tracked text files at HEAD.";
const STALE: &str = "The repository or reviewed change no longer matches. Request a new review.";
const MAX: usize = 128 * 1024;
#[cfg(test)]
static NEVER: AtomicBool = AtomicBool::new(false);
const MESSAGE: &str = "Apply reviewed Armageddon changes";
type Files = BTreeMap<String, String>;

pub(super) use crate::runtime::valid_path;

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn ssh_origin(url: &str) -> bool {
    let pair = url
        .strip_prefix("git@")
        .and_then(|s| s.split_once(':'))
        .or_else(|| {
            url.strip_prefix("ssh://git@")
                .and_then(|s| s.split_once('/'))
        });
    pair.is_some_and(|(host, path)| {
        host.len() <= 253
            && host.split('.').all(|p| {
                !p.is_empty()
                    && !p.starts_with('-')
                    && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            && valid_path(path)
    })
}

fn https_origin(s: &str) -> bool {
    s.strip_prefix("https://")
        .and_then(|v| v.split_once('/'))
        .is_some_and(|(host, path)| {
            host.contains('.') && valid_path(path) && ssh_origin(&format!("git@{host}:{path}"))
        })
}
fn read(path: &Path, limit: u64) -> Result<String, String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| REPO)?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= limit)
    {
        return Err(REPO.into());
    }
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| REPO)?;
    if text.len() as u64 > limit {
        return Err(REPO.into());
    }
    Ok(text)
}

struct Repository<'a> {
    cancel: &'a AtomicBool,
    started: Instant,
    scratch: tempfile::TempDir,
    git: PathBuf,
    branch: String,
    sha: String,
}

impl<'a> Repository<'a> {
    fn open(w: &Workspace, cancel: &'a AtomicBool) -> Result<Self, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        if w.archived || !Path::new(&w.folder).is_absolute() {
            return Err(REPO.into());
        }
        let git = fs::canonicalize(&w.folder).map_err(|_| REPO)?.join(".git");
        let objects = git.join("objects");
        if !objects.is_dir()
            || objects.canonicalize().ok().as_ref() != Some(&objects)
            || objects.to_string_lossy().contains([':', '"', '\n'])
            || objects.join("info/alternates").try_exists().unwrap_or(true)
        {
            return Err(REPO.into());
        }
        let head = read(&git.join("HEAD"), 1024)?;
        let branch = head
            .trim_end()
            .strip_prefix("ref: refs/heads/")
            .filter(|s| {
                valid_path(s) && !s.contains("..") && !s.ends_with(".lock") && !s.ends_with('.')
            })
            .ok_or(REPO)?
            .to_owned();
        let reference = format!("refs/heads/{branch}");
        let path = git.join(&reference);
        let sha = if path.try_exists().map_err(|_| REPO)? {
            if path.canonicalize().ok().as_ref() != Some(&path) {
                return Err(REPO.into());
            }
            read(&path, 128)?.trim().to_owned()
        } else {
            read(&git.join("packed-refs"), 4 * 1024 * 1024)?
                .lines()
                .filter_map(|line| line.split_once(' '))
                .find(|(_, name)| *name == reference)
                .ok_or(REPO)?
                .0
                .to_owned()
        };
        if !valid_sha(&sha) {
            return Err(REPO.into());
        }
        let repo = Self {
            cancel,
            started: Instant::now(),
            scratch: tempfile::tempdir().map_err(|_| GIT)?,
            git,
            branch,
            sha,
        };
        repo.run(&["init", "--quiet", "--bare", "--template=", "."], "", 1024)?;
        Ok(repo)
    }

    fn command(&self) -> Result<Command, String> {
        let mut cmd = Command::new("/usr/bin/git");
        cmd.env_clear()
            .current_dir(self.scratch.path())
            .env("HOME", self.scratch.path())
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "ssh")
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.git.join("objects"))
            .env(
                "GIT_CEILING_DIRECTORIES",
                self.scratch.path().parent().ok_or(GIT)?,
            )
            .args([
                "--no-pager",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "gc.auto=0",
            ]);
        Ok(cmd)
    }

    fn run(&self, args: &[&str], input: &str, limit: usize) -> Result<String, String> {
        let mut out = vec![];
        crate::runtime::pump(
            self.command()?.args(args),
            input.as_bytes(),
            self.cancel,
            Duration::from_secs(15)
                .saturating_sub(self.started.elapsed())
                .min(Duration::from_secs(5)),
            limit,
            |chunk| {
                out.extend_from_slice(chunk);
                Ok(())
            },
        )
        .map_err(|_| GIT)?;
        String::from_utf8(out).map_err(|_| "Select UTF-8 text files only.".into())
    }

    // Parse a bounded copy as *data*. No includes, url rewriting, filters,
    // credential helpers, hooks or sshCommand from the original repository.
    fn origin(&self) -> Result<String, String> {
        let config = read(&self.git.join("config"), 256 * 1024)?;
        let values = self.run(
            &["config", "--file", "-", "--no-includes", "--null", "--list"],
            &config,
            256 * 1024,
        )?;
        let mut url = None;
        for record in values.split('\0') {
            if let Some((key, value)) = record.split_once('\n') {
                match key {
                    "remote.origin.pushurl" => return Err(ORIGIN.into()),
                    "remote.origin.url"
                        if url.is_none() && (ssh_origin(value) || https_origin(value)) =>
                    {
                        url = Some(value.to_owned())
                    }
                    "remote.origin.url" => return Err(ORIGIN.into()),
                    _ => (),
                }
            }
        }
        url.ok_or_else(|| ORIGIN.into())
    }

    fn blobs(&self, w: &Workspace) -> Result<BTreeMap<String, (String, String)>, String> {
        if w.files.is_empty() || w.files.len() > 32 || !w.files.iter().all(|s| valid_path(s)) {
            return Err(GIT.into());
        }
        let mut args = vec!["ls-tree", "-z", &self.sha, "--"];
        args.extend(w.files.iter().map(String::as_str));
        let listing = self.run(&args, "", 32768)?;
        let mut files = BTreeMap::new();
        let mut remaining = MAX;
        for line in listing.split_terminator('\0') {
            let (meta, name) = line.split_once('\t').ok_or(GIT)?;
            let parts: Vec<_> = meta.split(' ').collect();
            let [mode, "blob", oid] = parts.as_slice() else {
                return Err(GIT.into());
            };
            if !matches!(*mode, "100644" | "100755")
                || !w.files.iter().any(|p| p == name)
                || !valid_sha(oid)
            {
                return Err(GIT.into());
            }
            let text = self
                .run(&["cat-file", "blob", oid], "", remaining)
                .map_err(|_| "Select tracked UTF-8 files totalling at most 128 KiB.")?;
            if text.contains('\0') {
                return Err(GIT.into());
            }
            remaining -= text.len();
            files.insert(name.to_owned(), (mode.to_string(), text));
        }
        if files.len() != w.files.len() {
            return Err(GIT.into());
        }
        Ok(files)
    }
}

pub(super) fn prepare(w: &Workspace, cancel: &AtomicBool) -> Result<(Files, String), String> {
    let repo = Repository::open(w, cancel)?;
    let files = repo
        .blobs(w)?
        .into_iter()
        .map(|(name, (_, text))| (name, text))
        .collect();
    Ok((files, repo.sha))
}

#[derive(Serialize, Deserialize)]
struct Review {
    base: String,
    branch: String,
    origin: String,
    created: i64,
    edits: Files,
    additions: Vec<String>,
    commit: String,
}

/// The remote and branch that a push goes to. One that the Lead prepared has them in its request.
pub(super) fn branch(p: &Proposal) -> (Option<&Value>, Option<&Value>) {
    let push = p.payload.get("commit_request").unwrap_or(&p.payload);
    let remote = push.get("remote").or_else(|| push.get("origin"));
    (remote, push.get("branch"))
}

// Fail closed on obsolete or malformed payloads. Rebuilding the commit
// immediately before dispatch independently verifies this classification.
pub(super) fn adds_files(p: &Proposal) -> bool {
    p.payload["additions"]
        .as_array()
        .is_none_or(|v| !v.is_empty())
}

impl Repository<'_> {
    // Check both the pinned tree and the local path. A missing working-tree
    // file can still be tracked, and a local directory can be a symlink.
    fn vacant(&self, name: &str) -> Result<(), String> {
        const CONFLICT: &str =
            "New files must use unused paths without symlinks or conflicting names.";
        let mut local = self.git.parent().ok_or(REPO)?.to_path_buf();
        let mut tree = Some(self.sha.clone());
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            local.push(part);
            match fs::symlink_metadata(&local) {
                Ok(meta) if parts.peek().is_some() && meta.is_dir() => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(CONFLICT.into()),
            }
            let Some(oid) = tree.take() else { continue };
            let listing = self.run(&["ls-tree", "-z", &oid], "", 1024 * 1024)?;
            for record in listing.split_terminator('\0') {
                let (meta, entry) = record.split_once('\t').ok_or(GIT)?;
                if !part.eq_ignore_ascii_case(entry) {
                    continue;
                }
                let next = meta
                    .strip_prefix("040000 tree ")
                    .filter(|id| valid_sha(id))
                    .ok_or(CONFLICT)?;
                if parts.peek().is_none() || entry != part {
                    return Err(CONFLICT.into());
                }
                tree = Some(next.to_owned());
            }
        }
        Ok(())
    }

    fn review(
        &self,
        w: &Workspace,
        base: &str,
        edits: Files,
        created: i64,
    ) -> Result<Proposal, String> {
        if base != self.sha
            || edits.is_empty()
            || edits.values().map(String::len).sum::<usize>() > 64 * 1024
        {
            return Err(STALE.into());
        }
        let origin = self.origin()?;
        let files = self.blobs(w)?;
        self.run(&["read-tree", base], "", 1024)?;
        let mut index = String::new();
        let mut additions = Vec::<String>::new();
        let mut expected = std::collections::BTreeSet::new();
        for (name, content) in &edits {
            if content.contains('\0') {
                return Err(STALE.into());
            }
            let mode = if let Some((mode, old)) = files.get(name) {
                if old == content {
                    continue;
                }
                mode.as_str()
            } else {
                if additions.len() >= crate::runtime::MAX_ADDITIONS
                    || !crate::runtime::valid_addition(name, content)
                    || additions
                        .iter()
                        .any(|prior| prior.eq_ignore_ascii_case(name))
                {
                    return Err(
                        "Only new source files at unused relative paths can be added.".into(),
                    );
                }
                self.vacant(name)?;
                additions.push(name.clone());
                "100644"
            };
            expected.insert(name.as_str());
            let oid = self.run(
                &["hash-object", "--no-filters", "-w", "--stdin"],
                content,
                128,
            )?;
            if !valid_sha(oid.trim()) {
                return Err(GIT.into());
            }
            index.push_str(&format!("{mode} {}\t{name}\n", oid.trim()));
        }
        if index.is_empty() {
            return Err("No file contents changed.".into());
        }
        self.run(&["update-index", "--index-info"], &index, 1024)?;
        let tree = self.run(&["write-tree"], "", 128)?;
        if !valid_sha(tree.trim()) {
            return Err(GIT.into());
        }
        // No inherited Git identity or project settings. Rebuild the exact
        // same commit object on approval, even after restarting the app.
        let commit=self.run(&["hash-object","-w","-t","commit","--stdin"],
            &format!("tree {}\nparent {base}\nauthor Armageddon <armageddon@localhost.invalid> {created} +0000\ncommitter Armageddon <armageddon@localhost.invalid> {created} +0000\n\n{MESSAGE}\n",tree.trim()),128)?.trim().to_string();
        if !valid_sha(&commit) {
            return Err(GIT.into());
        }
        // Refuse any additional index effect, including file/directory
        // collisions that could implicitly remove a tracked file.
        let paths = self.run(
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                base,
                &commit,
                "--",
            ],
            "",
            32768,
        )?;
        if paths
            .split_terminator('\0')
            .collect::<std::collections::BTreeSet<_>>()
            != expected
        {
            return Err(STALE.into());
        }
        let original = self.run(
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-color",
                "--text",
                base,
                &commit,
                "--",
            ],
            "",
            512 * 1024,
        )?;
        if original.trim().is_empty() {
            return Err(STALE.into());
        }
        let target = format!("{origin} · refs/heads/{} · {base} → {commit}", self.branch);
        let payload = serde_json::to_value(Review {
            base: base.into(),
            branch: self.branch.clone(),
            origin,
            edits,
            additions,
            created,
            commit,
        })
        .map_err(|_| GIT)?;
        Ok(Proposal {
            stream: w.id,
            change: Change::Push,
            target,
            original,
            payload,
            body: format!(
                "Push one commit by Armageddon <armageddon@localhost.invalid>\n{MESSAGE}\nTests have not run. Your local branch and working files will stay unchanged."
            ),
            ..Default::default()
        })
    }
}

pub(super) fn propose(
    w: &Workspace,
    base: &str,
    edits: Files,
    cancel: &AtomicBool,
) -> Result<Proposal, String> {
    Repository::open(w, cancel)?.review(w, base, edits, now())
}

type Commit = armageddon_agents::mcp::catalogue::ProposeGitPush;

pub(super) fn review_commit(a: &Commit) -> Result<Proposal, String> {
    let cancel = AtomicBool::new(false);
    let repo = Repository::open(
        &Workspace {
            folder: a.folder.clone(),
            ..Default::default()
        },
        &cancel,
    )?;
    let base = a
        .base
        .as_deref()
        .filter(|b| valid_sha(b))
        .ok_or("Supply the exact remote base commit")?;
    if repo.origin()? != a.remote || repo.branch != a.branch || repo.sha != a.new || base == a.new {
        return Err(STALE.into());
    }
    repo.run(&["merge-base", "--is-ancestor", base, &a.new], "", 1024)?;
    let log = repo.run(
        &[
            "log",
            "--no-show-signature",
            "--format=%H %an <%ae> %cn <%ce>%n%B",
            &format!("{base}..{}", a.new),
            "--",
        ],
        "",
        131072,
    )?;
    let diff = repo.run(
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--binary",
            base,
            &a.new,
            "--",
        ],
        "",
        1024 * 1024,
    )?;
    if log.is_empty() || diff.is_empty() {
        return Err(STALE.into());
    }
    Ok(Proposal {
        change: Change::Push,
        target: format!("{} · {} · {base} → {}", a.remote, a.branch, a.new),
        body: format!("{}\n{log}", a.why_now),
        original: diff,
        payload: serde_json::json!({"commit_request":a}),
        ..Default::default()
    })
}

pub(super) fn execute(w: &Workspace, p: &Proposal, cancel: &AtomicBool) -> Result<String, String> {
    if w.id != p.stream
        || p.status != Status::Sending
        || p.change != Change::Push
        || cancel.load(Ordering::Acquire)
    {
        return Err(STALE.into());
    }
    let (repo, origin, branch, base, commit, rebuilt) =
        if let Some(value) = p.payload.get("commit_request") {
            let a: Commit = serde_json::from_value(value.clone()).map_err(|_| STALE)?;
            if !w.folders.contains(&a.folder) {
                return Err(STALE.into());
            }
            let rebuilt = review_commit(&a)?;
            let repo = Repository::open(
                &Workspace {
                    folder: a.folder,
                    ..Default::default()
                },
                cancel,
            )?;
            (
                repo,
                a.remote,
                a.branch,
                a.base.ok_or(STALE)?,
                a.new,
                rebuilt,
            )
        } else {
            let review: Review = serde_json::from_value(p.payload.clone()).map_err(|_| STALE)?;
            let repo = Repository::open(w, cancel)?;
            let rebuilt = repo.review(w, &review.base, review.edits, review.created)?;
            (
                repo,
                review.origin,
                review.branch,
                review.base,
                review.commit,
                rebuilt,
            )
        };
    if rebuilt.payload != p.payload
        || rebuilt.target != p.target
        || rebuilt.original != p.original
        || rebuilt.body != p.body
    {
        return Err(STALE.into());
    }
    if https_origin(&origin) {
        let mut cmd = repo.command()?;
        cmd.env("GIT_ALLOW_PROTOCOL", "https").args([
            "-c",
            "http.followRedirects=false",
            "-c",
            "credential.helper=",
        ]);
        return push(cmd, &origin, &branch, &base, &commit, cancel);
    }
    let socket =
        env::var_os("SSH_AUTH_SOCK").ok_or("Start an SSH agent before approving a Git push.")?;
    let mut cmd = repo.command()?;
    cmd.env("SSH_AUTH_SOCK", socket)
        // Git appends the host and remote command as separate arguments.
        // Keep this string entirely static. No user or project SSH config,
        // private key files, interactive prompts or automatic host trust.
        .env("GIT_SSH_COMMAND", "/usr/bin/ssh -F /dev/null -o BatchMode=yes -o StrictHostKeyChecking=yes -o IdentityFile=none -o UpdateHostKeys=no -o ForwardAgent=no -o ConnectTimeout=15")
        .env("GIT_SSH_VARIANT", "ssh")
        .env("SSH_ASKPASS_REQUIRE", "never");
    push(cmd, &origin, &branch, &base, &commit, cancel)
}

fn push(
    mut cmd: Command,
    url: &str,
    branch: &str,
    base: &str,
    commit: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled before dispatch".into());
    }
    let reference = format!("refs/heads/{branch}");
    // The commit was rebuilt with exactly one parent equal to base. A
    // server-side lease also rejects races with a remote rewind/deletion.
    cmd.args([
        "push",
        "--no-verify",
        "--porcelain",
        "--no-follow-tags",
        "--recurse-submodules=no",
        &format!("--force-with-lease={reference}:{base}"),
        "--",
        url,
        &format!("{commit}:{reference}"),
    ]);
    let mut reply = vec![];
    let sent = crate::runtime::pump(
        &mut cmd,
        &[],
        cancel,
        Duration::from_secs(60),
        128 * 1024,
        |bytes| {
            reply.extend_from_slice(bytes);
            Ok(())
        },
    );
    let text = String::from_utf8_lossy(&reply);
    if sent.is_ok()
        && text
            .lines()
            .any(|line| line.starts_with(" \t") || line.starts_with("=\t"))
    {
        Ok(format!("Confirmed {commit} on {reference}"))
    } else if text
        .lines()
        .any(|line| line.starts_with("!\t") && line.contains("[rejected]"))
    {
        Err("Git rejected the push. Refresh the branch and request a new review.".into())
    } else {
        Err(format!(
            "Unknown: check {reference} for {commit} before any further push."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .env_clear()
            .current_dir(path)
            .env("HOME", path)
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_string()
    }
    fn checkout() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "--template=", "-b", "topic"]);
        fs::write(root.join("lib.rs"), "old\n").unwrap();
        std::os::unix::fs::symlink("lib.rs", root.join("link.rs")).unwrap();
        git(root, &["add", "lib.rs", "link.rs"]);
        git(root, &["commit", "-m", "base"]);
        git(
            root,
            &[
                "remote",
                "add",
                "origin",
                "git@example.invalid:group/project.git",
            ],
        );
        fs::write(root.join("lib.rs"), "local modifications\n").unwrap();
        let w = Workspace {
            id: 2,
            files: vec!["lib.rs".into()],
            folder: root.to_str().unwrap().into(),
            ..Default::default()
        };
        (dir, w)
    }
    fn edits(text: &str) -> Files {
        Files::from([("lib.rs".into(), text.into())])
    }

    #[test]
    fn selection_rejects_traversal_symlinks_and_unsafe_remote_commands() {
        for path in [
            "/outside",
            "a/../../secret",
            ".env",
            "foo/.git/file",
            "-flag",
            "a\nb",
            "bad;name",
        ] {
            assert!(!valid_path(path));
        }
        for url in [
            "git@-oProxyCommand:path",
            "file:///tmp/a",
            "https://test",
            "git@host:foo;cmd",
            "ext::cmd",
            "ssh://git@host/../secret",
        ] {
            assert!(!ssh_origin(url))
        }
        assert!(ssh_origin("ssh://git@example.invalid/team/repo.git"));
        let (dir, mut w) = checkout();
        w.files = vec!["link.rs".into()];
        assert!(prepare(&w, &NEVER).is_err());
        w.files = vec!["lib.rs".into()];
        git(
            dir.path(),
            &["config", "remote.origin.pushurl", "file:///no"],
        );
        assert!(Repository::open(&w, &NEVER).unwrap().origin().is_err());
    }

    #[test]
    fn review_uses_committed_content_and_refuses_a_changed_destination() {
        let (dir, w) = checkout();
        let root = dir.path();
        git(root, &["pack-refs", "--all"]);
        git(root, &["config", "core.hooksPath", "broken"]);
        git(root, &["config", "core.sshCommand", "false"]);
        let (files, base) = prepare(&w, &NEVER).unwrap();
        assert_eq!(files["lib.rs"], "old\n");
        let mut p = propose(&w, &base, edits("new\n"), &NEVER).unwrap();
        assert!(p.original.contains("-old\n+new\n"));
        assert!(p.target.contains("refs/heads/topic"));
        assert!(p.target.contains("git@example.invalid:group/project.git"));
        assert_eq!(git(root, &["rev-parse", "HEAD"]), base);
        assert_eq!(
            fs::read_to_string(root.join("lib.rs")).unwrap(),
            "local modifications\n"
        );
        assert!(
            propose(
                &w,
                &base,
                Files::from([("other".into(), "new".into())]),
                &NEVER
            )
            .is_err()
        );
        assert!(execute(&w, &p, &NEVER).is_err());
        p.status = Status::Sending;
        git(
            root,
            &[
                "remote",
                "set-url",
                "origin",
                "git@example.invalid:group/changed.git",
            ],
        );
        assert_eq!(execute(&w, &p, &NEVER).unwrap_err(), STALE);
    }

    #[test]
    fn actual_commit_review_uses_git_objects_and_rejects_changed_head() {
        let (tmp, w) = checkout();
        let path = tmp.path();
        let base = git(path, &["rev-parse", "HEAD"]).trim().to_owned();
        git(path, &["add", "lib.rs"]);
        git(path, &["commit", "-m", "Local edit"]);
        let new = git(path, &["rev-parse", "HEAD"]).trim().to_owned();
        let a = Commit {
            folder: w.folder,
            remote: "git@example.invalid:group/project.git".into(),
            branch: "topic".into(),
            base: Some(base),
            new,
            author_name: "Test".into(),
            author_email: "test@example.invalid".into(),
            committer_name: "Test".into(),
            committer_email: "test@example.invalid".into(),
            message: "Local edit".into(),
            change: None,
            why_now: "Review".into(),
        };
        let draft = review_commit(&a).unwrap();
        assert_eq!(draft.status, Status::Pending);
        assert!(https_origin("https://example.invalid/group/project.git"));
        assert!(!https_origin(
            "https://token@example.invalid/group/project.git"
        ));
        assert!(
            draft.original.contains("local modifications") && draft.body.contains("Local edit")
        );
        git(path, &["commit", "--allow-empty", "-m", "Moved"]);
        assert!(review_commit(&a).is_err());
    }

    #[test]
    fn additions_are_reviewed_as_regular_blobs_without_touching_the_worktree() {
        let (dir, w) = checkout();
        let (_, base) = prepare(&w, &NEVER).unwrap();
        let mut draft = edits("changed\n");
        draft.insert("src/new.rs".into(), "fn sample() {}\n".into());
        let p = propose(&w, &base, draft, &NEVER).unwrap();
        assert!(adds_files(&p));
        assert_eq!(p.payload["additions"], serde_json::json!(["src/new.rs"]));
        assert!(p.original.contains("new file mode 100644"));
        assert!(p.original.contains("+fn sample() {}"));
        assert!(!dir.path().join("src").exists());
        let edit = propose(&w, &base, edits("new\n"), &NEVER).unwrap();
        assert!(!adds_files(&edit));

        // A local file appearing after review also invalidates the proposal.
        let mut sending = p;
        sending.status = Status::Sending;
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/new.rs"), "other").unwrap();
        assert!(execute(&w, &sending, &NEVER).is_err());
    }

    #[test]
    fn additions_cannot_replace_tracked_files_or_traverse_symlinks() {
        let (dir, w) = checkout();
        let root = dir.path();
        fs::write(root.join("other.rs"), "tracked").unwrap();
        git(root, &["add", "other.rs"]);
        git(root, &["commit", "-m", "add unselected file"]);
        fs::remove_file(root.join("other.rs")).unwrap();
        fs::remove_file(root.join("link.rs")).unwrap();
        std::os::unix::fs::symlink(".", root.join("local_link")).unwrap();
        fs::write(root.join("untracked.rs"), "not tracked").unwrap();
        let (_, base) = prepare(&w, &NEVER).unwrap();
        for path in [
            "other.rs",
            "Other.rs",
            "other.rs/sub.rs",
            "local_link/helper.rs",
            "link.rs",
            "link.rs/helper.rs",
            "untracked.rs",
            "../bad.rs",
            ".git/bad.rs",
        ] {
            let draft = Files::from([(path.to_owned(), "new".into())]);
            assert!(
                propose(&w, &base, draft, &NEVER).is_err(),
                "unexpectedly accepted {path}"
            );
        }
    }

    #[test]
    fn local_only_push_requires_exact_remote_head() {
        let (dir, w) = checkout();
        let root = dir.path();
        git(root, &["init", "--bare", "--template=", "local.git"]);
        git(root, &["push", "local.git", "HEAD:refs/heads/topic"]);
        let path = root.join("local.git");
        let remote = path.to_str().unwrap();
        let (_, base) = prepare(&w, &NEVER).unwrap();
        let dispatch = |text: &str| {
            let repo = Repository::open(&w, &NEVER).unwrap();
            let p = repo.review(&w, &base, edits(text), now()).unwrap();
            let mut cmd = repo.command()?;
            cmd.env("GIT_ALLOW_PROTOCOL", "file");
            push(
                cmd,
                remote,
                "topic",
                &base,
                p.payload["commit"].as_str().unwrap(),
                &NEVER,
            )
        };
        dispatch("first\n").unwrap();
        assert_eq!(git(&path, &["show", "refs/heads/topic:lib.rs"]), "first");
        assert!(dispatch("second\n").unwrap_err().contains("rejected"));
        assert_eq!(git(&path, &["show", "refs/heads/topic:lib.rs"]), "first");
        assert_eq!(git(root, &["rev-parse", "HEAD"]), base);
    }
}
