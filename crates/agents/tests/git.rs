//! The gitdir is the daemon's. Everything under the checkout is the coder's.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use armageddon_agents::git::tracked_changes;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@localhost",
        ])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}

struct Repo {
    _temp: tempfile::TempDir,
    tree: PathBuf,
    dir: PathBuf,
    marker: PathBuf,
    canary: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let tree = root.join("code here");
        git(&root, &["init", "-q", "--template="]);
        fs::write(root.join("tracked"), "old").unwrap();
        git(&root, &["add", "tracked"]);
        git(&root, &["commit", "-qm", "base"]);
        git(&root, &["worktree", "add", "-q", "--detach", "code here"]);
        let link = fs::read_to_string(tree.join(".git")).unwrap();
        let dir = PathBuf::from(link.trim_end().strip_prefix("gitdir: ").unwrap());
        let canary = root.join("watch");
        let marker = root.join("watch.ran");
        fs::write(&canary, "#!/bin/sh\ntouch \"$0.ran\"\nexit 1\n").unwrap();
        fs::set_permissions(&canary, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            _temp: temp,
            tree,
            dir,
            marker,
            canary,
        }
    }

    fn plant(&self, repo: &Path) {
        git(
            repo,
            &["config", "core.fsmonitor", self.canary.to_str().unwrap()],
        );
        // Positive control on our own scratch repository.
        git(repo, &["status", "--porcelain"]);
        fs::remove_file(&self.marker).unwrap();
    }
}

#[test]
fn refuses_a_rewritten_or_redirected_git_file() {
    let r = Repo::new();
    let bad = r.tree.join("other");
    fs::create_dir(&bad).unwrap();
    git(&bad, &["init", "-q", "--template="]);
    r.plant(&bad);
    let link = r.tree.join(".git");
    let saved = r.tree.join("saved");
    fs::rename(&link, &saved).unwrap();
    fs::write(&link, format!("gitdir: {}\n", bad.join(".git").display())).unwrap();
    assert!(tracked_changes(&r.tree, &r.dir).is_err());
    fs::remove_file(&link).unwrap();
    symlink(&saved, &link).unwrap();
    assert!(tracked_changes(&r.tree, &r.dir).is_err());
    assert!(!r.marker.exists());
}

#[test]
fn uses_only_the_pinned_repository_and_disables_its_monitor() {
    let r = Repo::new();
    let nested = r.tree.join("nested");
    fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q", "--template="]);
    r.plant(&nested);
    r.plant(&r.tree);
    assert!(!tracked_changes(&r.tree, &r.dir).unwrap());
    fs::write(r.tree.join("tracked"), "changed").unwrap();
    assert!(tracked_changes(&r.tree, &r.dir).unwrap());
    assert!(tracked_changes(&nested, &r.dir).is_err());
    assert!(!r.marker.exists());
}

#[test]
fn identical_replacement_is_clean_and_staged_and_unstaged_edits_are_dirty() {
    let r = Repo::new();
    r.plant(&r.tree);
    let tracked = r.tree.join("tracked");
    let replacement = r.tree.join("replacement");
    fs::write(&replacement, "old").unwrap();
    fs::rename(&replacement, &tracked).unwrap();
    assert!(!tracked_changes(&r.tree, &r.dir).unwrap());

    fs::write(&tracked, "new contents").unwrap();
    assert!(tracked_changes(&r.tree, &r.dir).unwrap());
    // Stage with the same monitor disabled so only the helper is under test.
    git(&r.tree, &["-c", "core.fsmonitor=false", "add", "tracked"]);
    assert!(tracked_changes(&r.tree, &r.dir).unwrap());
    // A staged change still exists if the worktree matches HEAD again.
    fs::write(&tracked, "old").unwrap();
    assert!(tracked_changes(&r.tree, &r.dir).unwrap());
    assert!(!r.marker.exists());
}
