//! Git run by the daemon after a coder has had write access to a linked worktree.
//! The caller keeps the canonical pair it created, with the repository and its
//! configuration outside the sandbox. Never discover either path from the coder.

pub mod coder;
pub mod mirror;
pub mod review;
pub mod version;

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// Staged or unstaged changes to tracked files. Untracked files and submodules
/// are deliberately excluded. Run on a blocking worker after parking the coder.
pub fn tracked_changes(worktree: &Path, git_dir: &Path) -> io::Result<bool> {
    // Compare the index to HEAD, then the worktree to the index. A single
    // comparison to HEAD misses staged edits undone only in the worktree.
    // Unlike diff-index, diff checks contents when only stat data changed.
    for args in [&["--cached", "HEAD"][..], &[]] {
        let status = command(worktree, git_dir)?
            .args([
                "diff",
                "--quiet",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=all",
            ])
            .args(args)
            .arg("--")
            .status()?;
        match status.code() {
            Some(0) => (),
            Some(1) => return Ok(true),
            _ => return Err(io::Error::other("git could not check tracked changes")),
        }
    }
    Ok(false)
}

fn command(worktree: &Path, git_dir: &Path) -> io::Result<Command> {
    check_link(worktree, git_dir)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::env::split_paths(&path).filter(|p| p.is_absolute()))
        .map_err(io::Error::other)?;
    if path.is_empty() {
        return Err(io::Error::other("git needs an absolute search path"));
    }
    let mut git = Command::new("git");
    git.env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .current_dir(git_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(["--no-pager", "--no-optional-locks", "--git-dir"])
        .arg(git_dir)
        .arg("--work-tree")
        .arg(worktree);
    for setting in [
        "core.fsmonitor=false",
        "core.hooksPath=/dev/null",
        "submodule.recurse=false",
        "commit.gpgSign=false",
        "maintenance.auto=false",
    ] {
        git.args(["-c", setting]);
    }
    Ok(git)
}

/// Reject a changed pointer even though Git itself gets both paths explicitly.
/// A replacement link, pipe or very large file must never delay the check.
fn check_link(worktree: &Path, git_dir: &Path) -> io::Result<()> {
    let changed = || io::Error::new(io::ErrorKind::InvalidData, "worktree link changed");
    if !worktree.is_absolute()
        || !git_dir.is_absolute()
        || git_dir.starts_with(worktree)
        || worktree.canonicalize()? != worktree
        || git_dir.canonicalize()? != git_dir
    {
        return Err(changed());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(worktree.join(".git"))?;
    if !file.metadata()?.is_file() {
        return Err(changed());
    }
    let expected = [
        b"gitdir: ".as_slice(),
        git_dir.as_os_str().as_bytes(),
        b"\n",
    ]
    .concat();
    let mut actual = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)?;
    if actual != expected {
        return Err(changed());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn command_sets_full_git_isolation_env() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let git_dir = root.join("meta");
        let worktree = root.join("tree");
        std::fs::create_dir(&git_dir).unwrap();
        std::fs::create_dir(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        let cmd = command(&worktree, &git_dir).unwrap();
        let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();
        for (k, v) in [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("LC_ALL", "C"),
        ] {
            assert!(
                envs.contains(&(OsStr::new(k), Some(OsStr::new(v)))),
                "missing {k}={v} in {envs:?}"
            );
        }
    }
}
