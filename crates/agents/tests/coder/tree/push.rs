//! An approved push from a Coder's checkout, on real git, to a local bare remote that the test
//! HOME's global config puts behind the payload's https URL. The commit is the real commit
//! step's.
use super::{
    commit::{AT, make, me, review},
    result::Case,
    *,
};
use armageddon_agents::git::coder::{
    commit::Commit,
    push::{NotRun, PushOutcome, RefOutcome, Transport, remote_ref},
};
use armageddon_agents::git::mirror;
use armageddon_proto::local_action::{GitPush, Signature as Who};
use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

const URL: &str = "https://example.invalid/pay/api.git";

struct Lab {
    c: Case,
    commit: Commit,
    dir: PathBuf,
    remote: PathBuf,
    ssh: PathBuf,
    payload: GitPush,
    env: Vec<(OsString, OsString)>,
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A repository whose config, read, would send the push elsewhere and leave marks.
fn canary(git_dir: &Path, dir: &Path, name: &str) {
    let decoy = dir.join("decoy.git");
    if !decoy.exists() {
        git(dir, &["init", "--bare", "--template=", "decoy.git"], "");
    }
    fs::create_dir_all(git_dir.join("hooks")).unwrap();
    let mark = dir.join("marks").join(name);
    for hook in ["pre-push", "reference-transaction", "post-index-change"] {
        script(
            &git_dir.join("hooks").join(hook),
            &format!("echo {hook} >> '{}'\n", mark.display()),
        );
    }
    fs::write(
        git_dir.join("config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = true\n\tsshCommand = echo ssh >> '{m}'\n\
             \thooksPath = {hooks}\n[url \"{decoy}\"]\n\tinsteadOf = {URL}\n",
            m = mark.display(),
            hooks = git_dir.join("hooks").display(),
            decoy = decoy.display(),
        ),
    )
    .unwrap();
    for d in ["objects", "refs"] {
        fs::create_dir_all(git_dir.join(d)).unwrap();
    }
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

impl Lab {
    async fn new() -> Self {
        Self::make("sha1").await
    }

    async fn make(format: &str) -> Self {
        let c = Case::with(Repo::make(format, "100755")).await;
        let (r, p) = review(&c, "changed", |cwd| {
            fs::write(cwd.join("plain"), "fixed\n").unwrap();
        })
        .await;
        let (commit, _) = make(&c, &r, &p).await.unwrap().unwrap();
        drop(p);
        let dir = c.f.root.parent().unwrap().join("lab");
        let (home, hooks, marks) = (dir.join("home"), dir.join("hooks"), dir.join("marks"));
        for d in [&home, &hooks, &marks] {
            fs::create_dir_all(d).unwrap();
        }
        git(
            &dir,
            &[
                "init",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
                "remote.git",
            ],
            "",
        );
        let remote = dir.join("remote.git");
        // A server of its own: the test HOME's global hooks are the pushing person's.
        let server = remote.join("hooks");
        git(
            &remote,
            &["config", "core.hooksPath", server.to_str().unwrap()],
            "",
        );
        let base = commit.base.as_str().to_owned();
        // The fixture's own git allows no transport.
        let seeded = Command::new(GIT)
            .current_dir(&c.f.src)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "core.hooksPath=/dev/null", "push", "-q"])
            .arg(&remote)
            .arg(format!("{base}:refs/heads/fix"))
            .status()
            .unwrap();
        assert!(seeded.success());
        let ssh = dir.join("local-ssh");
        script(
            &ssh,
            "while [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
        );
        fs::write(
            home.join(".gitconfig"),
            format!(
                "[url \"ssh://local.invalid{}\"]\n\tinsteadOf = {URL}\n\
                 [core]\n\thooksPath = {}\n\tsshCommand = {}\n",
                remote.display(),
                hooks.display(),
                ssh.display()
            ),
        )
        .unwrap();
        // The person's own global hook: it runs, and may leave a child behind.
        script(
            &hooks.join("pre-push"),
            "env > \"$MARKS/pre-push.env\"\n\
             if [ -n \"$LINGER\" ]; then sleep 30 & echo $! > \"$LINGER\"; fi\nexit 0\n",
        );
        let env = [
            ("PATH", "/usr/bin:/bin".into()),
            ("HOME", home.display().to_string()),
            ("MARKS", marks.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let who = Who {
            name: me().name().into(),
            email: me().email().into(),
        };
        let payload = GitPush {
            remote: URL.parse().unwrap(),
            branch: "fix".parse().unwrap(),
            new: commit.sha.clone(),
            project: "gitlab:project:pay/api".parse().unwrap(),
            change: "gitlab:mr:pay/api!120".parse().unwrap(),
            base: commit.base.clone(),
            author: who.clone(),
            committer: who,
            message: commit.message().into(),
        };
        Self {
            c,
            commit,
            dir,
            remote,
            ssh,
            payload,
            env,
        }
    }

    fn set(&mut self, name: &str, value: impl Into<OsString>) {
        self.env.push((name.into(), value.into()));
    }

    fn transport(&self, deadline: Duration) -> Transport {
        Transport::new(GIT.into(), self.env.clone(), deadline)
    }

    async fn push(&self) -> PushOutcome {
        self.push_with(&self.payload).await
    }

    async fn push_with(&self, payload: &GitPush) -> PushOutcome {
        let t = self.transport(Duration::from_secs(30));
        self.c
            .receipt
            .push(&self.c.f.root, &self.c.f.source, payload, &t)
            .await
    }

    async fn read(&self, branch: &str) -> RefOutcome {
        let t = self.transport(Duration::from_secs(30));
        remote_ref(
            &self.c.f.root,
            &self.c.f.source,
            &self.payload.remote,
            &branch.parse().unwrap(),
            &t,
        )
        .await
    }

    /// The remote's branch.
    fn at(&self) -> Option<String> {
        let out = git(
            &self.remote,
            &["for-each-ref", "--format=%(objectname)", "refs/heads/fix"],
            "",
        );
        (!out.is_empty()).then_some(out)
    }

    fn base(&self) -> String {
        self.commit.base.as_str().to_owned()
    }

    fn update(&self, value: &str) {
        git(&self.remote, &["update-ref", "refs/heads/fix", value], "");
    }

    fn marks(&self) -> Vec<String> {
        let mut names = fs::read_dir(self.dir.join("marks"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    /// git reached the remote: the global pre-push hook ran.
    fn ran(&self) -> bool {
        self.dir.join("marks/pre-push.env").exists()
    }

    fn hook_env(&self) -> String {
        fs::read_to_string(self.dir.join("marks/pre-push.env")).unwrap()
    }

    fn pre_receive(&self, body: &str) {
        fs::create_dir_all(self.remote.join("hooks")).unwrap();
        script(&self.remote.join("hooks/pre-receive"), body);
    }

    fn checkout(&self) -> PathBuf {
        self.c.f.dir()
    }

    /// The person's global config: their hooks, `extra`, and the rewriting of the payload's
    /// URL to the local remote unless `rewrite` is false.
    fn global(&self, extra: &str, rewrite: bool) {
        let mut text = format!(
            "[core]\n\thooksPath = {}\n",
            self.dir.join("hooks").display()
        );
        if rewrite {
            text.push_str(&format!(
                "\tsshCommand = {}\n[url \"ssh://local.invalid{}\"]\n\tinsteadOf = {URL}\n",
                self.ssh.display(),
                self.remote.display()
            ));
        }
        text.push_str(extra);
        fs::write(self.dir.join("home/.gitconfig"), text).unwrap();
    }

    /// The person's connected mirror, whose config the push follows.
    fn mirror(&self) -> &Path {
        &self.c.f.src
    }

    fn mirror_config(&self, text: &str) {
        let config = self.mirror().join("config");
        let mut all = fs::read_to_string(&config).unwrap();
        all.push_str(text);
        fs::write(config, all).unwrap();
    }

    /// Another bare remote, its branch at the fix's base.
    fn bare(&self, name: &str) -> PathBuf {
        git(&self.dir, &["init", "--bare", "--template=", name], "");
        let at = self.dir.join(name);
        let seeded = Command::new(GIT)
            .current_dir(&self.c.f.src)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "core.hooksPath=/dev/null", "push", "-q"])
            .arg(&at)
            .arg(format!("{}:refs/heads/fix", self.base()))
            .status()
            .unwrap();
        assert!(seeded.success());
        at
    }

    fn branch_of(&self, remote: &Path) -> String {
        git(
            remote,
            &["for-each-ref", "--format=%(objectname)", "refs/heads/fix"],
            "",
        )
    }
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// The value a file holds once it holds a whole line.
async fn line_of(path: &Path) -> String {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Some(line) = text.strip_suffix('\n')
        {
            return line.to_owned();
        }
        assert!(Instant::now() < until, "nothing in {}", path.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn one_push_lands_the_commit_on_the_branch() {
    for format in ["sha1", "sha256"] {
        let lab = Lab::make(format).await;
        assert_eq!(lab.at(), Some(lab.base()));
        assert_eq!(
            lab.push().await,
            PushOutcome::Pushed {
                at: lab.commit.sha.clone()
            }
        );
        assert_eq!(lab.at().as_deref(), Some(lab.commit.sha.as_str()));
        assert!(lab.ran());
        // Our git dir is gone with the push.
        assert!(!lab.checkout().join("push").exists());
        // The reviewed commit, byte for byte.
        let object = git(
            &lab.remote,
            &["cat-file", "commit", lab.commit.sha.as_str()],
            "",
        );
        assert!(object.contains(&format!("\nparent {}\n", lab.base())));
        assert!(object.contains(&format!("author Dana Ward <dana@example.com> {AT} +0000")));
    }
}

#[tokio::test]
async fn a_moved_or_deleted_branch_fails_the_lease_and_says_where_it_is() {
    let lab = Lab::new().await;
    let parent = lab.c.f.parent.clone();
    lab.update(&parent);
    assert_eq!(
        lab.push().await,
        PushOutcome::StaleLease {
            found: Some(parent.parse().unwrap())
        }
    );
    assert_eq!(lab.at(), Some(parent));
    git(&lab.remote, &["update-ref", "-d", "refs/heads/fix"], "");
    assert_eq!(lab.push().await, PushOutcome::StaleLease { found: None });
    assert_eq!(lab.at(), None);
}

#[tokio::test]
async fn a_branch_already_holding_the_commit_is_pushed() {
    let lab = Lab::new().await;
    let pushed = PushOutcome::Pushed {
        at: lab.commit.sha.clone(),
    };
    assert_eq!(lab.push().await, pushed);
    // The lease at base fails now, and the read finds the fix there.
    assert_eq!(lab.push().await, pushed);
    assert_eq!(lab.at().as_deref(), Some(lab.commit.sha.as_str()));
}

#[tokio::test]
async fn a_remote_hook_refuses_in_its_own_words_without_secrets() {
    let lab = Lab::new().await;
    lab.pre_receive("echo 'no pushes on Friday' >&2\nexit 1\n");
    let PushOutcome::Refused(words) = lab.push().await else {
        panic!("not refused");
    };
    assert_eq!(
        words,
        "remote rejected (pre-receive hook declined) no pushes on Friday"
    );
    assert_eq!(lab.at(), Some(lab.base()));
    let long = "x".repeat(1000);
    lab.pre_receive(&format!(
        "echo 'see https://dana:s3cret@host/x.git' >&2\necho '{long}' >&2\nexit 1\n"
    ));
    let PushOutcome::Refused(words) = lab.push().await else {
        panic!("not refused");
    };
    assert!(words.contains("see https://host/x.git"), "{words}");
    assert!(
        !words.contains("s3cret") && !words.contains("dana"),
        "{words}"
    );
    assert_eq!(words.chars().count(), 200);
}

#[tokio::test]
async fn a_hook_past_the_deadline_is_lost_and_its_group_killed_while_the_lock_holds() {
    let lab = Lab::new().await;
    let pid = lab.dir.join("marks/hung");
    lab.pre_receive(&format!("echo $$ > '{}'\nexec sleep 60\n", pid.display()));
    let t = lab.transport(Duration::from_secs(3));
    let started = Instant::now();
    let (outcome, hung) = tokio::join!(
        lab.c
            .receipt
            .push(&lab.c.f.root, &lab.c.f.source, &lab.payload, &t),
        async {
            let hung = line_of(&pid).await;
            // In flight: the checkout is the push's alone.
            assert!(matches!(lab.c.parked(), Err(Error::Busy)));
            hung
        }
    );
    let PushOutcome::Lost(words) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(words.starts_with("git didn't finish in time"), "{words}");
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(!alive(&hung), "the hook outlived the deadline");
    assert_eq!(lab.at(), Some(lab.base()));
    // Let go once git is gone.
    drop(lab.c.parked().unwrap());
}

#[tokio::test]
async fn a_child_the_persons_hook_leaves_behind_neither_holds_the_answer_nor_is_killed() {
    let mut lab = Lab::new().await;
    let pid = lab.dir.join("linger");
    lab.set("LINGER", &pid);
    let started = Instant::now();
    let outcome = lab.push().await;
    let elapsed = started.elapsed();
    let child = fs::read_to_string(&pid).unwrap().trim().to_owned();
    let still = alive(&child);
    let _ = Command::new("kill").arg(&child).status();
    assert_eq!(
        outcome,
        PushOutcome::Pushed {
            at: lab.commit.sha.clone()
        }
    );
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert!(still, "the person's own child was killed");
}

#[tokio::test]
async fn a_gone_swapped_or_busy_checkout_is_not_run() {
    let lab = Lab::new().await;
    let dir = lab.checkout();
    let away = dir.with_file_name("away");
    // Gone.
    fs::rename(&dir, &away).unwrap();
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Checkout));
    // Swapped: the same contents in a new folder.
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["lock", "meta", "tree", "commit"] {
        fs::rename(away.join(name), dir.join(name)).unwrap();
    }
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Checkout));
    for name in ["lock", "meta", "tree", "commit"] {
        fs::rename(dir.join(name), away.join(name)).unwrap();
    }
    fs::remove_dir(&dir).unwrap();
    fs::rename(&away, &dir).unwrap();
    // In use.
    let held = lab.c.parked().unwrap();
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Checkout));
    drop(held);
    // A lock replaced.
    let lock = dir.join("lock");
    let bytes = fs::read(&lock).unwrap();
    fs::remove_file(&lock).unwrap();
    fs::write(&lock, &bytes).unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Checkout));
    assert!(!lab.ran());
    assert_eq!(lab.at(), Some(lab.base()));
}

#[tokio::test]
async fn a_changed_administration_or_commit_store_is_not_run() {
    let lab = Lab::new().await;
    let dir = lab.checkout();
    // The sealed administration, changed.
    let description = dir.join("meta/canary");
    fs::write(&description, "x").unwrap();
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Checkout));
    fs::remove_file(&description).unwrap();
    // Our store, reading a third store.
    let alternates = dir.join("commit/objects/info/alternates");
    fs::create_dir_all(alternates.parent().unwrap()).unwrap();
    fs::write(
        &alternates,
        lab.c.f.src.join("objects").display().to_string(),
    )
    .unwrap();
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Commit));
    fs::remove_file(&alternates).unwrap();
    // A tree/.git of the Coder's own.
    let pointer = dir.join("tree/.git");
    let kept = fs::read(&pointer).unwrap();
    fs::remove_file(&pointer).unwrap();
    canary(&pointer, &lab.dir, "pointer");
    assert_eq!(lab.push().await, PushOutcome::NotRun(NotRun::Checkout));
    fs::remove_dir_all(&pointer).unwrap();
    fs::write(&pointer, kept).unwrap();
    assert!(!lab.ran());
    assert_eq!(lab.marks(), Vec::<String>::new());
    assert_eq!(lab.at(), Some(lab.base()));
}

/// A commit-tree into our store, as the commit step would.
fn commit_tree(lab: &Lab, args: &[&str], message: &str) -> String {
    let dir = lab.checkout();
    let date = format!("@{AT} +0000");
    let mut child = Command::new(GIT)
        .current_dir(&dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OBJECT_DIRECTORY", dir.join("commit/objects"))
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", dir.join("meta/objects"))
        .env("GIT_AUTHOR_NAME", me().name())
        .env("GIT_AUTHOR_EMAIL", me().email())
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", me().name())
        .env("GIT_COMMITTER_EMAIL", me().email())
        .env("GIT_COMMITTER_DATE", &date)
        .arg("--git-dir=meta")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(message.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn a_commit_not_exactly_the_payloads_is_not_run() {
    let lab = Lab::new().await;
    let other = Who {
        name: "Sam Lee".into(),
        email: "sam@example.com".into(),
    };
    let mut cases = Vec::new();
    let mut p = lab.payload.clone();
    p.base = lab.c.f.parent.parse().unwrap();
    cases.push(("parent", p));
    let mut p = lab.payload.clone();
    p.author = other.clone();
    cases.push(("author", p));
    let mut p = lab.payload.clone();
    p.committer = other;
    cases.push(("committer", p));
    let mut p = lab.payload.clone();
    p.message.push('.');
    cases.push(("message", p));
    let mut p = lab.payload.clone();
    p.branch = "bad..name".parse().unwrap();
    cases.push(("branch", p));
    let mut p = lab.payload.clone();
    p.new = "1".repeat(40).parse().unwrap();
    cases.push(("missing", p));
    // A real commit with two parents, otherwise the payload's.
    let root = commit_tree(&lab, &["commit-tree", &lab.commit.tree, "-F", "-"], "other");
    let merge = commit_tree(
        &lab,
        &[
            "commit-tree",
            &lab.commit.tree,
            "-p",
            &lab.base(),
            "-p",
            &root,
            "-F",
            "-",
        ],
        lab.commit.message(),
    );
    let mut p = lab.payload.clone();
    p.new = merge.parse().unwrap();
    cases.push(("two parents", p));
    // The same commit made again is the payload's: the check isn't by id alone.
    let again = commit_tree(
        &lab,
        &[
            "commit-tree",
            &lab.commit.tree,
            "-p",
            &lab.base(),
            "-F",
            "-",
        ],
        lab.commit.message(),
    );
    assert_eq!(again, lab.commit.sha.as_str());
    for (what, p) in cases {
        assert_eq!(
            lab.push_with(&p).await,
            PushOutcome::NotRun(NotRun::Commit),
            "{what}"
        );
    }
    assert!(!lab.ran());
    assert_eq!(lab.at(), Some(lab.base()));
}

#[tokio::test]
async fn nothing_the_coder_or_the_parent_env_names_is_read_and_the_persons_setup_is() {
    let mut lab = Lab::new().await;
    // The Coder's nested repository, in the tree.
    canary(&lab.checkout().join("tree/src/.git"), &lab.dir, "nested");
    // The daemon's own GIT_* naming another repository and config.
    let parent = lab.dir.join("parent.git");
    canary(&parent, &lab.dir, "parent");
    lab.set("GIT_DIR", &parent);
    lab.set("GIT_WORK_TREE", lab.checkout().join("tree"));
    lab.set("GIT_CONFIG_GLOBAL", parent.join("config"));
    lab.set("GIT_CONFIG_PARAMETERS", "'core.hookspath'='/nonexistent'");
    lab.set("GIT_INDEX_FILE", lab.dir.join("index"));
    lab.set("GIT_TERMINAL_PROMPT", "1");
    let ssh_cmd = format!("{} -o BatchMode=yes", lab.ssh.display());
    lab.set("GIT_SSH_COMMAND", &ssh_cmd);
    assert_eq!(
        lab.push().await,
        PushOutcome::Pushed {
            at: lab.commit.sha.clone()
        }
    );
    assert_eq!(lab.marks(), ["pre-push.env"]);
    let env = lab.hook_env();
    let has = |line: &str| env.lines().any(|l| l == line);
    let named = |name: &str| env.lines().any(|l| l.starts_with(&format!("{name}=")));
    assert!(has(&format!("GIT_SSH_COMMAND={ssh_cmd}")), "{env}");
    assert!(has("GIT_ALLOW_PROTOCOL=ssh:https"), "{env}");
    assert!(has("GIT_TERMINAL_PROMPT=0"), "{env}");
    for gone in ["GIT_WORK_TREE", "GIT_CONFIG_PARAMETERS", "GIT_INDEX_FILE"] {
        assert!(!named(gone), "{gone}: {env}");
    }
    // No config file of the parent's or the person's: theirs comes as command scope.
    assert!(has("GIT_CONFIG_GLOBAL=/dev/null"), "{env}");
    assert!(has("GIT_CONFIG_NOSYSTEM=1"), "{env}");
    assert!(!has(&format!("GIT_DIR={}", parent.display())), "{env}");
    let decoy = git(&lab.dir.join("decoy.git"), &["for-each-ref"], "");
    assert_eq!(decoy, "");
}

#[tokio::test]
async fn a_push_left_behind_by_a_crash_is_replaced() {
    let lab = Lab::new().await;
    let left = lab.checkout().join("push");
    fs::create_dir(&left).unwrap();
    fs::set_permissions(&left, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(left.join("hooks")).unwrap();
    fs::write(left.join("config"), "[core]\n\tbare = false\n").unwrap();
    assert_eq!(
        lab.push().await,
        PushOutcome::Pushed {
            at: lab.commit.sha.clone()
        }
    );
    assert!(!left.exists());
}

#[tokio::test]
async fn git_that_cannot_start_sends_nothing() {
    let lab = Lab::new().await;
    let t = Transport::new(
        lab.dir.join("no-git"),
        lab.env.clone(),
        Duration::from_secs(5),
    );
    let outcome = lab
        .c
        .receipt
        .push(&lab.c.f.root, &lab.c.f.source, &lab.payload, &t)
        .await;
    assert!(
        matches!(&outcome, PushOutcome::NotStarted(w) if w.starts_with("git could not start")),
        "{outcome:?}"
    );
    let read = remote_ref(
        &lab.c.f.root,
        &lab.c.f.source,
        &lab.payload.remote,
        &lab.payload.branch,
        &t,
    )
    .await;
    assert!(matches!(read, RefOutcome::NoAnswer(_)), "{read:?}");
    assert_eq!(lab.at(), Some(lab.base()));
}

#[tokio::test]
async fn the_read_says_where_the_branch_is_or_that_there_is_none() {
    let mut lab = Lab::new().await;
    assert_eq!(
        lab.read("fix").await,
        RefOutcome::At(lab.commit.base.clone())
    );
    assert_eq!(lab.read("nope").await, RefOutcome::Absent);
    // Only a ref that ends with the name.
    git(
        &lab.remote,
        &["update-ref", "refs/heads/old/refs/heads/fix", &lab.base()],
        "",
    );
    git(&lab.remote, &["update-ref", "-d", "refs/heads/fix"], "");
    assert_eq!(lab.read("fix").await, RefOutcome::Absent);
    // The read made its folder beside the checkouts, never in one.
    assert!(lab.c.f.root.join("read/config").exists());
    // An unreachable remote.
    let ssh: armageddon_proto::local_action::RemoteUrl =
        "ssh://git@example.invalid/pay/api.git".parse().unwrap();
    lab.set(
        "GIT_SSH_COMMAND",
        "echo 'ssh: no route to host' >&2; exit 255;:",
    );
    let t = lab.transport(Duration::from_secs(20));
    let read = remote_ref(
        &lab.c.f.root,
        &lab.c.f.source,
        &ssh,
        &lab.payload.branch,
        &t,
    )
    .await;
    assert!(
        matches!(&read, RefOutcome::NoAnswer(w)
            if w.starts_with("the remote's branch couldn't be read") && w.contains("no route to host")),
        "{read:?}"
    );
    // One that never answers.
    let pid = lab.dir.join("marks/ssh");
    lab.set(
        "GIT_SSH_COMMAND",
        format!("echo $$ > '{}'; exec sleep 60;:", pid.display()),
    );
    let t = lab.transport(Duration::from_secs(2));
    let read = remote_ref(
        &lab.c.f.root,
        &lab.c.f.source,
        &ssh,
        &lab.payload.branch,
        &t,
    )
    .await;
    assert!(
        matches!(&read, RefOutcome::NoAnswer(w) if w.starts_with("git didn't finish in time")),
        "{read:?}"
    );
    assert!(!alive(&line_of(&pid).await));
}

#[tokio::test]
async fn a_lease_failed_by_the_fix_landing_late_reads_it_there_and_is_pushed() {
    let mut lab = Lab::new().await;
    let pushed = PushOutcome::Pushed {
        at: lab.commit.sha.clone(),
    };
    // The fix is there, as a push whose answer was lost may leave it.
    assert_eq!(lab.push().await, pushed);
    // A server showing the push its branch elsewhere, and the read after it the fix.
    let ssh = lab.dir.join("ssh");
    let (r, log) = (lab.remote.display(), lab.dir.join("marks/ssh.log"));
    script(
        &ssh,
        &format!(
            "echo \"$2\" >> '{log}'\ncase \"$2\" in\n\
             git-receive-pack*) {GIT} --git-dir='{r}' update-ref refs/heads/fix {parent}\n\
             exec {GIT} receive-pack '{r}';;\n\
             git-upload-pack*) {GIT} --git-dir='{r}' update-ref refs/heads/fix {new}\n\
             exec {GIT} upload-pack '{r}';;\nesac\nexit 1\n",
            log = log.display(),
            parent = lab.c.f.parent,
            new = lab.commit.sha,
        ),
    );
    lab.set("GIT_SSH_COMMAND", &ssh);
    lab.set("GIT_SSH_VARIANT", "simple");
    let mut p = lab.payload.clone();
    p.remote = "ssh://example.invalid/pay/api.git".parse().unwrap();
    assert_eq!(lab.push_with(&p).await, pushed);
    let served = fs::read_to_string(&log).unwrap();
    assert_eq!(
        served,
        "git-receive-pack '/pay/api.git'\ngit-upload-pack '/pay/api.git'\n"
    );
    assert_eq!(lab.at().as_deref(), Some(lab.commit.sha.as_str()));
}

#[tokio::test]
async fn a_push_dropped_before_git_exits_takes_its_group_with_it() {
    let lab = Lab::new().await;
    let pid = lab.dir.join("marks/hung");
    lab.pre_receive(&format!("echo $$ > '{}'\nexec sleep 60\n", pid.display()));
    let hung = tokio::select! {
        outcome = lab.push() => panic!("{outcome:?}"),
        hung = line_of(&pid) => hung,
    };
    let until = Instant::now() + Duration::from_secs(10);
    while alive(&hung) {
        assert!(Instant::now() < until, "the hook outlived its dropped push");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(lab.at(), Some(lab.base()));
}

#[tokio::test]
async fn a_work_include_that_matches_the_mirror_carries_the_push_over_its_ssh_command() {
    let mut lab = Lab::new().await;
    let other = lab.bare("work.git");
    let ran = lab.dir.join("marks/ssh");
    let ssh = lab.dir.join("work-ssh");
    script(
        &ssh,
        &format!(
            "echo \"$@\" >> '{}'\nexec git receive-pack '{}'\n",
            ran.display(),
            other.display()
        ),
    );
    let include = lab.dir.join("home/work.inc");
    fs::write(
        &include,
        format!("[core]\n\tsshCommand = {}\n", ssh.display()),
    )
    .unwrap();
    // As people write it: the folder their work repositories are in.
    let folder = lab.mirror().parent().unwrap().display();
    lab.global(
        &format!(
            "[includeIf \"gitdir:{folder}/\"]\n\tpath = {}\n",
            include.display()
        ),
        true,
    );
    lab.payload.remote = "ssh://git@example.invalid/pay/api.git".parse().unwrap();
    assert_eq!(
        lab.push().await,
        PushOutcome::Pushed {
            at: lab.commit.sha.clone()
        }
    );
    assert_eq!(lab.branch_of(&other), lab.commit.sha.as_str());
    assert!(
        fs::read_to_string(&ran)
            .unwrap()
            .contains("git@example.invalid"),
        "the work command carried it"
    );
    // The read after a lease goes the same way.
    assert_eq!(
        lab.read("fix").await,
        RefOutcome::At(lab.commit.sha.clone())
    );
    assert_eq!(lab.at(), Some(lab.base()));
}

#[tokio::test]
async fn the_mirrors_own_rewriting_sends_the_push_where_it_says() {
    let lab = Lab::new().await;
    let other = lab.bare("own.git");
    lab.global("", false);
    lab.mirror_config(&format!(
        "[core]\n\tsshCommand = {}\n[url \"ssh://local.invalid{}\"]\n\tinsteadOf = {URL}\n",
        lab.ssh.display(),
        other.display()
    ));
    assert_eq!(
        lab.push().await,
        PushOutcome::Pushed {
            at: lab.commit.sha.clone()
        }
    );
    assert_eq!(lab.branch_of(&other), lab.commit.sha.as_str());
    assert_eq!(lab.at(), Some(lab.base()));
}

/// What the push and the draft read of the mirror's config.
const SETUP: &str = r"^(core\.(sshcommand|askpass|gitproxy|hookspath)|ssh\.variant|url\..+\.(insteadof|pushinsteadof)|(http|credential|protocol)\..+)$";
const IDENTITY: &str = r"^(user|author|committer)\.(name|email)$|^remote\..+\.(url|pushurl)$";
/// What git's output is cut to.
const KEPT: usize = 64 << 10;

impl Lab {
    /// git's list of the mirror's config for `keys`, as the push reads it.
    fn listed(&self, keys: &str) -> Vec<u8> {
        let mut named = OsString::from("--git-dir=");
        named.push(self.mirror());
        let out = Command::new(GIT)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .arg(named)
            .args(["config", "-z", "--show-scope", "--get-regexp", keys])
            .output()
            .unwrap();
        out.stdout
    }

    /// Global entries for `keys` after what git lists before them, so that the list's first
    /// [`KEPT`] bytes end exactly where an entry does, and more follow: a cut list that reads
    /// as whole. `entry(n, pad)` is an entry's config text and the bytes git lists for it.
    fn aligned(&self, keys: &str, entry: impl Fn(usize, usize) -> (String, String)) -> String {
        let listed = self.listed(keys);
        // The system and global entries git lists before ours; the mirror's own come after.
        let mut before = 0;
        for part in listed
            .split_inclusive(|b| *b == 0)
            .collect::<Vec<_>>()
            .chunks(2)
        {
            if part[0] != b"local\0" {
                before += part.iter().map(|p| p.len()).sum::<usize>();
            }
        }
        let (unit, mut n) = (entry(0, 63).1.len(), 0);
        let mut left = KEPT - before;
        let mut text = String::new();
        let least = entry(0, 0).1.len();
        while left >= unit + least {
            text.push_str(&entry(n, 63).0);
            (left, n) = (left - unit, n + 1);
        }
        let (last, bytes) = entry(n, left - least);
        assert_eq!(bytes.len(), left);
        text.push_str(&last);
        for m in 1..=50 {
            text.push_str(&entry(n + m, 0).0);
        }
        text
    }
}

#[tokio::test]
async fn a_mirror_config_cut_where_an_entry_ends_is_refused_whole() {
    let lab = Lab::new().await;
    lab.global("", true);
    let url = lab.aligned(SETUP, |n, pad| {
        let base = format!("https://a.example/{n:05}/{}", "x".repeat(pad));
        (
            format!("[url \"{base}\"]\n\tinsteadOf = https://b.example/\n"),
            format!("global\0url.{base}.insteadof\nhttps://b.example/\0"),
        )
    });
    let remotes = lab.aligned(IDENTITY, |n, pad| {
        let name = format!("r{n:05}{}", "x".repeat(pad));
        (
            format!("[remote \"{name}\"]\n\turl = https://h.example/x.git\n"),
            format!("global\0remote.{name}.url\nhttps://h.example/x.git\0"),
        )
    });
    lab.global(&format!("{url}{remotes}"), true);
    // Both lists go past what is kept, which ends where an entry does.
    for keys in [SETUP, IDENTITY] {
        let listed = lab.listed(keys);
        assert!(
            listed.len() > KEPT && listed[KEPT - 1] == 0,
            "{}",
            listed.len()
        );
    }
    let words = "Your connected repository's git config couldn't be read.";
    assert_eq!(lab.push().await, PushOutcome::NotStarted(words.into()));
    assert!(!lab.ran());
    assert_eq!(lab.at(), Some(lab.base()));
    assert_eq!(lab.read("fix").await, RefOutcome::NoAnswer(words.into()));
    // The draft's read of the mirror is refused the same way.
    let t = lab.transport(Duration::from_secs(30));
    let source = "fix".parse().unwrap();
    assert_eq!(
        mirror::read(&t, Path::new(GIT), lab.mirror(), &source).await,
        Err("Your connected repository couldn't be read.".into())
    );
}

#[tokio::test]
async fn the_mirrors_values_never_reach_words_or_debug() {
    let lab = Lab::new().await;
    lab.global("[http]\n\textraHeader = X-C: canary-header\n", false);
    // A rewriting with a password, to a port nothing answers.
    lab.mirror_config(&format!(
        "[url \"https://dana:canary-pw@127.0.0.1:9/pay/api.git\"]\n\tinsteadOf = {URL}\n\
         [credential \"https://canary-user@127.0.0.1\"]\n\thelper = canary-helper\n\
         [core]\n\tsshCommand = canary-ssh\n"
    ));
    let t = lab.transport(Duration::from_secs(30));
    let setup = mirror::setup(&t, lab.mirror()).await.unwrap();
    let printed = format!("{setup:?} {setup:#?}");
    assert!(
        printed.contains("credential") && printed.contains("url"),
        "{printed}"
    );
    let lost = lab.push().await;
    let PushOutcome::Lost(words) = &lost else {
        panic!("{lost:?}");
    };
    assert!(words.contains("127.0.0.1"), "{words}");
    let read = lab.read("fix").await;
    let RefOutcome::NoAnswer(said) = &read else {
        panic!("{read:?}");
    };
    for text in [&printed, words, said] {
        assert!(!text.contains("canary"), "{text}");
    }
    assert_eq!(lab.at(), Some(lab.base()));
}

#[tokio::test]
async fn generic_and_url_scoped_headers_are_each_sent_once_in_gits_order() {
    let lab = Lab::new().await;
    lab.global("[http]\n\textraHeader = X-A: g1\n", true);
    lab.mirror_config("[http \"https://example.invalid/\"]\n\textraHeader = X-A: u1\n");
    assert_eq!(
        lab.push().await,
        PushOutcome::Pushed {
            at: lab.commit.sha.clone()
        }
    );
    // Extract the exact GIT_CONFIG_* environment passed to git push.
    let hook_env = lab.hook_env();
    let cfg_env: Vec<(&str, &str)> = hook_env
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(k, _)| k.starts_with("GIT_CONFIG_"))
        .collect();
    // Verify git sees both headers once each in scope order (generic then URL-scoped)
    // under the exact GIT_CONFIG_* environment passed to git push, without cleartext http.
    let out = Command::new(GIT)
        .env_clear()
        .envs(cfg_env.iter().copied())
        .args(["config", "--get-regexp", r"^http(\..+)?\.extraheader$"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    let lines: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        lines,
        [
            "http.extraheader X-A: g1",
            "http.https://example.invalid/.extraheader X-A: u1",
        ]
    );
    // And git's urlmatch resolves the URL-scoped header for example.invalid and generic elsewhere.
    let matched = Command::new(GIT)
        .env_clear()
        .envs(cfg_env.iter().copied())
        .args(["config", "--get-urlmatch", "http.extraheader", URL])
        .output()
        .unwrap();
    assert!(matched.status.success());
    assert_eq!(String::from_utf8(matched.stdout).unwrap().trim(), "X-A: u1");
    let other = Command::new(GIT)
        .env_clear()
        .envs(cfg_env.iter().copied())
        .args([
            "config",
            "--get-urlmatch",
            "http.extraheader",
            "https://other.invalid/pay/api.git",
        ])
        .output()
        .unwrap();
    assert!(other.status.success());
    assert_eq!(String::from_utf8(other.stdout).unwrap().trim(), "X-A: g1");
}

#[tokio::test]
async fn another_repository_in_the_mirrors_place_sends_nothing() {
    let lab = Lab::new().await;
    let aside = lab.dir.join("mirror-aside");
    fs::rename(lab.mirror(), &aside).unwrap();
    let mirror = lab.mirror().to_str().unwrap();
    git(
        lab.mirror().parent().unwrap(),
        &["init", "--bare", "--template=", "-q", mirror],
        "",
    );
    let words = "Your connected repository isn't the one this fix was made from.";
    assert_eq!(lab.push().await, PushOutcome::NotStarted(words.into()));
    assert!(!lab.ran());
    assert_eq!(lab.at(), Some(lab.base()));
    assert_eq!(lab.read("fix").await, RefOutcome::NoAnswer(words.into()));
}

#[tokio::test]
async fn a_cut_list_of_the_remotes_refs_is_no_answer() {
    let lab = Lab::new().await;
    // Branches whose names end like the fix's, all listed before it, past what is kept.
    let mut refs = String::new();
    for n in 0..1100 {
        refs.push_str(&format!(
            "create refs/heads/a{n:05}/refs/heads/fix {}\n",
            lab.base()
        ));
    }
    git(&lab.remote, &["update-ref", "--stdin"], &refs);
    let read = lab.read("fix").await;
    assert!(
        matches!(&read, RefOutcome::NoAnswer(w) if w.starts_with("the remote's branch couldn't be read")),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_config_read_that_never_ends_is_cut_at_its_own_bound() {
    let lab = Lab::new().await;
    // Reading an include that is a pipe waits for a writer that never comes.
    let pipe = lab.dir.join("home/pipe.inc");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    lab.global(&format!("[include]\n\tpath = {}\n", pipe.display()), true);
    // However long the person may take over a push, a config read takes ten seconds at most.
    let t = lab.transport(Duration::from_secs(600));
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(60),
        lab.c
            .receipt
            .push(&lab.c.f.root, &lab.c.f.source, &lab.payload, &t),
    )
    .await
    .expect("the read is bounded");
    assert_eq!(
        outcome,
        PushOutcome::NotStarted("Your connected repository's git config couldn't be read.".into())
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(10) && took < Duration::from_secs(25),
        "{took:?}"
    );
    assert!(!lab.ran());
}

#[tokio::test]
async fn an_old_or_unparseable_git_is_refused_before_checkout_push_or_remote_ref() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    let lab = Lab::new().await;
    let invoked = lab.dir.join("invoked");
    let wrapper = |name: &str, version_line: &str| {
        let path = lab.dir.join(name);
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{version_line}'; exit 0; fi\n\
             echo called >> {}\nexit 99\n",
            invoked.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };

    // 1. Checkout creation refuses an old git before running the checkpoint or making dirs.
    let old = wrapper("git-old", "git version 2.30.2");
    let checkpoint_ran = std::sync::Arc::new(AtomicBool::new(false));
    let seen = checkpoint_ran.clone();
    let fresh_root = lab.dir.join("fresh-coder");
    std::fs::create_dir(&fresh_root).unwrap();
    std::fs::set_permissions(&fresh_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let created = armageddon_agents::git::coder::create(
        &fresh_root,
        &old,
        lab.c.f.source.clone(),
        lab.c.f.binding(),
        move |_| {
            let seen = seen.clone();
            async move {
                seen.store(true, Ordering::SeqCst);
                true
            }
        },
    )
    .await;
    assert!(
        matches!(
            created,
            Err(armageddon_agents::git::coder::Error::GitVersion)
        ),
        "expected GitVersion"
    );
    assert!(!checkpoint_ran.load(Ordering::SeqCst));

    // 2. Push and remote_ref refuse an old git and an unparseable git without invoking them.
    let bad = wrapper("git-unparseable", "strange-vcs 9.9");
    for (git_bin, want) in [
        (
            old,
            "Git 2.30.2 is too old for Armageddon's Coder (needs 2.32.0 or newer).",
        ),
        (
            bad,
            "Couldn't read git's version (strange-vcs 9.9). Armageddon's Coder needs git 2.32.0 or newer.",
        ),
    ] {
        let t = Transport::new(git_bin, lab.env.clone(), Duration::from_secs(10));
        let pushed = lab
            .c
            .receipt
            .push(&lab.c.f.root, &lab.c.f.source, &lab.payload, &t)
            .await;
        assert_eq!(pushed, PushOutcome::NotStarted(want.into()));
        let read = armageddon_agents::git::coder::push::remote_ref(
            &lab.c.f.root,
            &lab.c.f.source,
            &lab.payload.remote,
            &lab.payload.branch,
            &t,
        )
        .await;
        assert_eq!(read, RefOutcome::NoAnswer(want.into()));
    }
    assert!(
        !invoked.exists(),
        "git subcommands must never run below floor"
    );
    assert!(!lab.ran());
}

#[tokio::test]
async fn push_and_read_pin_ssh_https_protocol_and_block_ext_file_and_http() {
    let lab = Lab::new().await;
    let ext_mark = lab.dir.join("marks/ext-ran");

    // 1. ext:: rewrite + protocol.ext.allow = always in mirror config is blocked by both
    // mirror::family and GIT_ALLOW_PROTOCOL=ssh:https.
    lab.global("", false);
    lab.mirror_config(&format!(
        "[protocol \"ext\"]\n\tallow = always\n\
         [url \"ext::sh -c 'touch {}'\"]\n\tinsteadOf = {URL}\n",
        ext_mark.display()
    ));
    let _ = lab.push().await;
    assert!(!ext_mark.exists(), "ext:: protocol must never execute");

    // 2. Local file path rewrite (no ssh://) is rejected by GIT_ALLOW_PROTOCOL=ssh:https.
    let lab2 = Lab::new().await;
    lab2.global("", false);
    lab2.mirror_config(&format!(
        "[url \"{}\"]\n\tinsteadOf = {URL}\n",
        lab2.remote.display()
    ));
    let out = lab2.push().await;
    assert!(
        matches!(out, PushOutcome::Lost(_) | PushOutcome::Refused(_)),
        "file transport must be refused, got {out:?}"
    );
    assert_eq!(lab2.at(), Some(lab2.base()));

    // 3. Cleartext http:// is blocked before connecting to any TCP listener.
    let lab3 = Lab::new().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    lab3.global("", false);
    lab3.mirror_config(&format!(
        "[url \"http://127.0.0.1:{port}/pay/api.git\"]\n\tinsteadOf = {URL}\n"
    ));
    let out3 = lab3.push().await;
    assert!(
        matches!(out3, PushOutcome::Lost(_) | PushOutcome::Refused(_)),
        "cleartext http transport must be refused, got {out3:?}"
    );
    assert!(
        listener.accept().is_err(),
        "git must never connect over cleartext http://"
    );
}

#[tokio::test]
async fn remote_ref_refuses_invalid_branch_format() {
    let lab = Lab::new().await;
    for bad in ["bad..name", ".hidden", "fix.lock", "a//b", "a@{b"] {
        let branch = bad.parse().unwrap();
        let t = lab.transport(Duration::from_secs(10));
        let res = remote_ref(
            &lab.c.f.root,
            &lab.c.f.source,
            &lab.payload.remote,
            &branch,
            &t,
        )
        .await;
        assert!(
            matches!(res, RefOutcome::NoAnswer(_)),
            "{bad} must be refused, got {res:?}"
        );
    }
    assert!(!lab.ran());
}
