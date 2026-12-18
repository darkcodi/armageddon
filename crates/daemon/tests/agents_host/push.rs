//! An approved Coder fix pushed for real (M8d-push-exec): the scripted Coder makes the fix in
//! its private checkout, its card is approved, and the daemon runs `git push` with the test's
//! own git setup. The remote is a bare repository of the test's, reached through its HOME's
//! `url.insteadOf`. Its hooks count every push that reaches it, in `marks/pushes`.
use super::coder::{Peer, SOURCE, WAIT, git, observe, repo, sql, start_with};
use super::*;
use armageddon_agents::git::coder::push::Transport;
use common::api::Client;
use std::io::BufRead as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// The project's remote, as the person's mirror names it.
const URL: &str = "https://gitlab.example/pay/api.git";
/// Set in a daemon process of [`a_push_daemon_process`]'s: the test's folder.
const CHILD_ROOT: &str = "ARMAGEDDON_PUSH_DAEMON_ROOT";
const READY: &str = "@@push-daemon-ready@@";

/// The test's remote and its hooks.
struct Lab {
    remote: PathBuf,
    marks: PathBuf,
    /// The MR's head: where the remote's branch is before the push.
    head: String,
}

impl Lab {
    /// The bare remote at `head`, its hooks, and the test HOME's git setup.
    fn new(h: &Harness, mirror: &Path, head: &str) -> Self {
        let dir = h.root.path().join("lab");
        let (server, marks) = (dir.join("server"), dir.join("marks"));
        for d in [&server, &marks] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&dir, &["init", "--bare", "--template=", "remote.git"], "");
        let remote = dir.join("remote.git");
        git(
            &remote,
            &["config", "core.hooksPath", server.to_str().unwrap()],
            "",
        );
        git(
            mirror,
            &[
                "push",
                "-q",
                remote.to_str().unwrap(),
                &format!("{head}:refs/heads/{SOURCE}"),
            ],
            "",
        );
        git(mirror, &["config", "remote.origin.url", URL], "");
        let m = marks.display();
        // Every push that reaches the remote is counted. Marks steer it: refuse, hold until
        // released (then refuse or not), or take long before or after the branch moves.
        hook(
            &server.join("pre-receive"),
            &format!(
                "cat >/dev/null\necho run >> {m}/pushes\n\
                 if [ -f {m}/refuse ]; then echo 'Pushes to this branch are frozen.' >&2; exit 1; fi\n\
                 if [ -f {m}/hold ]; then echo held > {m}/reached; i=0\n\
                   while [ ! -f {m}/release ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done\n\
                   if [ -f {m}/refuse-after ]; then echo done > {m}/done; exit 1; fi\n\
                 fi\n\
                 if [ -f {m}/slow ]; then sleep 30; fi\nexit 0"
            ),
        );
        hook(
            &server.join("post-receive"),
            &format!("cat >/dev/null\nif [ -f {m}/slow-after ]; then sleep 30; fi\nexit 0"),
        );
        let ssh = dir.join("local-ssh");
        hook(
            &ssh,
            "while [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
        );
        std::fs::write(
            h.home.join(".gitconfig"),
            format!(
                "[user]\n\tname = Zed Ward\n\temail = zed@example.dev\n\
                 [core]\n\tsshCommand = {}\n\
                 [url \"ssh://local.invalid{}\"]\n\tinsteadOf = {URL}\n",
                ssh.display(),
                remote.display()
            ),
        )
        .unwrap();
        Self {
            remote,
            marks,
            head: head.to_owned(),
        }
    }

    fn mark(&self, name: &str) {
        std::fs::write(self.marks.join(name), "").unwrap();
    }

    /// How many pushes reached the remote.
    fn pushes(&self) -> usize {
        std::fs::read_to_string(self.marks.join("pushes"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    /// The remote's branch.
    fn at(&self) -> String {
        git(
            &self.remote,
            &["rev-parse", &format!("refs/heads/{SOURCE}")],
            "",
        )
    }

    /// Moves the remote's branch to a commit of its own, on the MR's head.
    fn move_on(&self) -> String {
        let tree = git(
            &self.remote,
            &["rev-parse", &format!("{}^{{tree}}", self.head)],
            "",
        );
        let moved = git(
            &self.remote,
            &["commit-tree", &tree, "-p", &self.head],
            "someone else's commit",
        );
        git(
            &self.remote,
            &["update-ref", &format!("refs/heads/{SOURCE}"), &moved],
            "",
        );
        moved
    }

    /// Waits for `name` to hold `want`, within WAIT.
    async fn until_mark(&self, name: &str, want: &str) {
        let path = self.marks.join(name);
        until(&format!("the mark {name}"), async || {
            std::fs::read_to_string(&path).is_ok_and(|s| s.trim() == want)
        })
        .await;
    }
}

fn hook(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The test's git: its HOME only, never the person's.
fn transport(h: &Harness, git: &str, deadline: Duration) -> Transport {
    Transport::new(
        git.into(),
        [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), h.home.clone().into_os_string()),
        ],
        deadline,
    )
}

/// A daemon with the scripted Coder and `git`.
async fn boot(h: &mut Harness, git: Transport) -> mpsc::Receiver<Peer> {
    start_with(h, move |c| c.tuning.git = git).await
}

/// The bridge, the failure and the scripted Coder's fix, up to its push card: the card's id,
/// the lab and the commit to push.
async fn card(h: &mut Harness, git: Transport) -> (String, Lab, String, Fake) {
    let mut peers = boot(h, git).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "GitLab", &fake.url))
        .await;
    let mut hello = common::hello(&fake.url);
    hello["system"] = json!("gitlab");
    hello["account"] = json!({"id":"U0ZZZ","name":"zzz","display_name":"Zed Ward"});
    hello["scopes"] =
        json!([{"id":"project:pay/api","label":"pay/api","kind":"project","interval_seconds":300}]);
    hello["event_kinds"] = json!(["pipeline.failed"]);
    hello["request_kinds"] = json!([{"kind":"object"},{"kind":"test.ping"}]);
    let (code, reply) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(code, 200, "{reply}");
    let (directory, head) = repo(h.root.path());
    let lab = Lab::new(h, Path::new(&directory), &head);
    let key = observe(h, directory, &head).await;
    let coder = h.daemon().coder().unwrap().clone();
    timeout(WAIT, coder.offer(key)).await.unwrap().unwrap();
    let peer = timeout(WAIT, peers.recv()).await.unwrap().unwrap();
    peer.edit_and_report().await;
    until("the push card", async || {
        sql::<i64>(h, "SELECT count(*) FROM pushes") == 1
    })
    .await;
    let id: String = sql(h, "SELECT proposal_id FROM pushes");
    let new: String = sql(h, "SELECT new FROM pushes");
    assert_eq!(state(&mut app, &id).await["state"], "pending");
    (id, lab, new, fake)
}

async fn state(app: &mut Client, id: &str) -> Value {
    app.ok("proposals.get", json!({"id": id})).await["brief"]["state"].clone()
}

async fn approve(app: &mut Client, id: &str) {
    let proposal: armageddon_proto::local_api::proposals::Proposal =
        serde_json::from_value(app.ok("proposals.get", json!({"id": id})).await).unwrap();
    let armageddon_proto::local_api::proposals::What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let hash = proposal.payload_hash().unwrap().unwrap();
    app.ok(
        "proposals.approve",
        json!({"id": id, "revision": brief.revision, "payload_hash": hash}),
    )
    .await;
}

/// Waits for the card to leave `sending`, and gives its state.
async fn settled(h: &Harness, id: &str) -> Value {
    let mut app = h.app().await;
    let mut last = Value::Null;
    until(&format!("{id} settled"), async || {
        last = state(&mut app, id).await;
        last["state"] != "sending" && last["state"] != "pending"
    })
    .await;
    last
}

/// Waits until a read of the branch was made and answered: the card's state is then the
/// read's, never the lost answer's on its way to it.
async fn read_answered(h: &Harness) {
    until("a read answered", async || {
        sql::<bool>(h, "SELECT reads >= 1 AND calling IS NULL FROM local_calls")
    })
    .await;
}

/// `local_calls`' answer and how many reads were made.
fn local(h: &Harness) -> (Option<String>, i64) {
    (
        sql(h, "SELECT answer FROM local_calls"),
        sql(h, "SELECT reads FROM local_calls"),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_fix_lands_on_the_mrs_branch_once() {
    let mut h = Harness::prepare(Options::default());
    let setup = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, new, _fake) = card(&mut h, setup).await;
    approve(&mut h.app().await, &id).await;
    assert_eq!(settled(&h, &id).await["state"], "sent");
    assert_eq!(lab.at(), new);
    // The fix's own commit, on the MR's head, in the person's name.
    assert_eq!(
        git(&lab.remote, &["rev-parse", &format!("{new}^")], ""),
        lab.head
    );
    assert_eq!(
        git(&lab.remote, &["log", "-1", "--format=%an <%ae>", &new], ""),
        "Zed Ward <zed@example.dev>"
    );
    assert_eq!(lab.pushes(), 1);
    assert_eq!(local(&h), (Some("pushed".into()), 0));
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_branch_is_not_sent_and_says_where_it_is() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, _new, _fake) = card(&mut h, git).await;
    let moved = lab.move_on();
    approve(&mut h.app().await, &id).await;
    let state = settled(&h, &id).await;
    assert_eq!(state["state"], "not_sent", "{state}");
    assert_eq!(state["precondition"], "remote_ref_at", "{state}");
    assert_eq!(state["found"], moved.as_str(), "{state}");
    assert_eq!(lab.at(), moved);
    // The lease failed before any push reached the remote.
    assert_eq!(lab.pushes(), 0);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_hook_refuses_in_its_own_words() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, _new, _fake) = card(&mut h, git).await;
    lab.mark("refuse");
    approve(&mut h.app().await, &id).await;
    let state = settled(&h, &id).await;
    assert_eq!(state["state"], "failed", "{state}");
    assert!(
        state
            .to_string()
            .contains("Pushes to this branch are frozen."),
        "{state}"
    );
    assert_eq!(lab.at(), lab.head);
    assert_eq!(lab.pushes(), 1);
    assert_eq!(local(&h).0.as_deref(), Some("refused"));
    h.stop_now().await;
}

/// git cut at its deadline: whether the branch moved is unknown, and a read settles it. Here
/// the remote refused nothing yet: the branch never moved, and the card asks you.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_cut_at_its_deadline_before_the_branch_moved_is_read_as_not_landed() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(3));
    let (id, lab, _new, _fake) = card(&mut h, git).await;
    lab.mark("slow");
    approve(&mut h.app().await, &id).await;
    read_answered(&h).await;
    let state = settled(&h, &id).await;
    assert_eq!(state["state"], "unknown", "{state}");
    assert_eq!(local(&h).0.as_deref(), Some("lost"));
    assert_eq!(lab.at(), lab.head);
    assert_eq!(lab.pushes(), 1);
    h.stop_now().await;
}

/// The same, cut after the branch moved: the read finds the commit, and the card is Sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_cut_at_its_deadline_after_the_branch_moved_is_read_as_sent() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(3));
    let (id, lab, new, _fake) = card(&mut h, git).await;
    lab.mark("slow-after");
    approve(&mut h.app().await, &id).await;
    read_answered(&h).await;
    assert_eq!(settled(&h, &id).await["state"], "sent");
    assert_eq!(local(&h), (Some("lost".into()), 1));
    assert_eq!(lab.at(), new);
    assert_eq!(lab.pushes(), 1);
    h.stop_now().await;
}

/// A daemon stopped mid-push kills git's group: the next start reads the branch and never
/// pushes again.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_cut_by_a_stop_is_read_at_the_next_start_and_never_pushed_again() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, _new, _fake) = card(&mut h, git.clone()).await;
    lab.mark("hold");
    approve(&mut h.app().await, &id).await;
    lab.until_mark("reached", "held").await;
    h.stop().await;
    assert_eq!(lab.pushes(), 1);
    let _peers = boot(&mut h, git).await;
    read_answered(&h).await;
    assert_eq!(settled(&h, &id).await["state"], "unknown");
    assert_eq!(lab.at(), lab.head);
    lab.mark("release");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(lab.pushes(), 1);
    h.stop_now().await;
}

/// The child of [`a_push_killed_with_the_daemon`]: a daemon process on the test's folder, with
/// the production git setup from its own environment (HOME is the test's) and no agents.
/// Without the variable, it does nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_daemon_process() {
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        return;
    };
    let root = PathBuf::from(root);
    let config = armageddond::daemon::Config {
        data_dir: root.join("data"),
        socket: root.join("run/api.sock"),
        listen: "127.0.0.1:0".parse().unwrap(),
        secrets: Arc::new(armageddon_core::secrets::MemorySecrets::new()),
        timer: Arc::new(armageddond::timer::SystemTimer),
        app_path: Some(std::env::current_exe().unwrap()),
        tuning: armageddond::daemon::Tuning {
            inherited_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            ..armageddond::daemon::Tuning::default()
        },
    };
    let _running = Daemon::start(config).await.unwrap();
    println!("{READY}");
    std::future::pending::<()>().await;
}

/// The daemon process, ready: it and its stdout's lines.
fn child(h: &Harness) -> std::process::Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["push::a_push_daemon_process", "--exact", "--nocapture"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &h.home)
        .env(CHILD_ROOT, h.root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if line.contains(READY) {
                let _ = tx.send(());
            }
        }
    });
    rx.recv_timeout(WAIT).expect("the daemon process started");
    child
}

/// A daemon SIGKILLed mid-push: git outlives it, and may still land. The restart only reads
/// the branch, and the remote sees one push, landed or refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_killed_with_the_daemon_is_read_at_the_next_start_and_never_pushed_again() {
    for landed in [true, false] {
        let mut h = Harness::prepare(Options::default());
        let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
        let (id, lab, new, _fake) = card(&mut h, git.clone()).await;
        h.stop().await;
        lab.mark("hold");
        if !landed {
            lab.mark("refuse-after");
        }
        let mut daemon = child(&h);
        approve(&mut h.app().await, &id).await;
        lab.until_mark("reached", "held").await;
        // SIGKILL, to this test's own child by its PID: no stop runs, and git outlives it.
        daemon.kill().unwrap();
        daemon.wait().unwrap();
        lab.mark("release");
        if landed {
            until("the orphaned push landed", async || lab.at() == new).await;
        } else {
            lab.until_mark("done", "done").await;
        }
        let _peers = boot(&mut h, git).await;
        read_answered(&h).await;
        let state = settled(&h, &id).await;
        if landed {
            assert_eq!(state["state"], "sent", "{state}");
        } else {
            assert_eq!(state["state"], "unknown", "{state}");
            assert_eq!(lab.at(), lab.head);
        }
        assert_eq!(local(&h).0.as_deref(), Some("lost"));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(lab.pushes(), 1, "landed: {landed}");
        h.stop_now().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_with_no_git_to_run_fails_in_words_and_sends_nothing() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, _new, _fake) = card(&mut h, git).await;
    let missing = h.root.path().join("no/git");
    let gone = transport(&h, missing.to_str().unwrap(), WAIT);
    let _peers = boot(&mut h, gone).await;
    approve(&mut h.app().await, &id).await;
    let state = settled(&h, &id).await;
    assert_eq!(state["state"], "failed", "{state}");
    assert!(state.to_string().contains("git could not start"), "{state}");
    assert_eq!(local(&h).0.as_deref(), Some("refused"));
    assert_eq!(lab.at(), lab.head);
    assert_eq!(lab.pushes(), 0);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_whose_checkout_is_gone_is_not_sent_and_runs_nothing() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, _new, _fake) = card(&mut h, git).await;
    let session: String = sql(&h, "SELECT session FROM pushes");
    let checkouts: Vec<PathBuf> = std::fs::read_dir(h.data.join("coder"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(&session))
        .collect();
    assert_eq!(checkouts.len(), 1, "{checkouts:?}");
    std::fs::remove_dir_all(&checkouts[0]).unwrap();
    approve(&mut h.app().await, &id).await;
    let state = settled(&h, &id).await;
    assert_eq!(state["state"], "not_sent", "{state}");
    assert_eq!(state["precondition"], "the checkout", "{state}");
    assert_eq!(local(&h).0.as_deref(), Some("not_run"));
    assert_eq!(lab.at(), lab.head);
    assert_eq!(lab.pushes(), 0);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_git_disables_the_coder_and_refuses_an_approved_push_in_words() {
    let mut h = Harness::prepare(Options::default());
    let git = transport(&h, "/usr/bin/git", Duration::from_secs(120));
    let (id, lab, _new, _fake) = card(&mut h, git).await;

    // Restart with a fake git reporting 2.30.2: the daemon still boots cleanly, the Coder
    // lane stays disabled, and approving the pending push card refuses with clear words
    // without running `git push`.
    let invoked = h.root.path().join("old-git-invoked");
    let old_git = h.root.path().join("old-git");
    hook(
        &old_git,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo 'git version 2.30.2'; exit 0; fi\n\
             echo called >> {}\nexit 99",
            invoked.display()
        ),
    );
    let old = transport(&h, old_git.to_str().unwrap(), WAIT);
    let _peers = boot(&mut h, old).await;
    assert!(
        h.daemon().coder().is_none(),
        "local Coder lane stays disabled when git is below floor"
    );
    approve(&mut h.app().await, &id).await;
    let state = settled(&h, &id).await;
    assert_eq!(state["state"], "failed", "{state}");
    assert!(
        state
            .to_string()
            .contains("Git 2.30.2 is too old for Armageddon's Coder (needs 2.32.0 or newer)."),
        "{state}"
    );
    assert_eq!(local(&h).0.as_deref(), Some("refused"));
    assert!(!invoked.exists(), "git push never ran");
    assert_eq!(lab.at(), lab.head);
    assert_eq!(lab.pushes(), 0);
    h.stop_now().await;
}
