//! The Coder's acquisition end to end (M8d-coder-acquire): a failed pipeline on the person's
//! own merge request is stamped, read and settled by the daemon itself, offered to the Coder,
//! fixed, and pushed once the person approves. A restart between the two reads reads nothing
//! twice. A merge request that isn't the person's, or one whose head the pipeline's sha
//! doesn't name, starts nothing.
use super::*;
use crate::harness::{DEADLINE, Proc, free_port, history_played, push_to, register_url_at, signal};
use crate::killed::FileSecrets;
use crate::m4;
use crate::relay::Relay;

use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::{ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Instant;

use armageddon_agents::fake::FakeInference;
use armageddon_agents::fake::FakeRuntime;
use armageddon_agents::git::coder::push::Transport;
use armageddon_agents::git::review::repository as repo_identity;
use armageddon_agents::governor::{GovernedInference, GovernedRuntime};
use armageddon_agents::host::memory::FakeLauncher;
use armageddon_agents::runtime::{AdmittedCoder, BoxFuture, Command as Control};
use armageddon_agents::{
    AgentEvent, AgentRuntime, RunResult, RuntimeCaps, RuntimeError, SessionHandle, SessionSpec,
};
use armageddon_bridge::sdk::{Env, Log, Sdk, Token};
use armageddon_core::store::StoreError;
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProjectChange, GetCoderProjects,
};
use armageddon_proto::local_api::agents::review::ReviewDirectory;
use armageddond::agents::Drivers;
use armageddond::daemon::{Config as DaemonConfig, Daemon, Tuning};
use armageddond::pause::{PAUSE_VAR, PausePoint};
use armageddond::timer::SystemTimer;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// The project's remote, as the person's repository names it.
const URL: &str = "https://gitlab.example/pay/api.git";
const SOURCE: &str = "billing-minor-units";
const PROJECT: &str = "gitlab:project:pay/api";
const WAIT: Duration = Duration::from_secs(90);

/// Claude Code, scripted: each admitted Coder is handed to the test, which edits its
/// checkout and reports, as the person's editor would.
struct Script(mpsc::Sender<Peer>);

struct Peer {
    spec: AdmittedCoder,
    commands: mpsc::Receiver<Control>,
    events: mpsc::Sender<AgentEvent>,
}

impl AgentRuntime for Script {
    fn capabilities(&self) -> RuntimeCaps {
        FakeRuntime::new([]).capabilities()
    }

    fn start(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("an ordinary launch")
    }

    fn resume(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("a resume")
    }

    fn admitted_coder(&self, spec: AdmittedCoder) -> Option<SessionHandle> {
        let (tx, commands) = mpsc::channel(8);
        let (events, rx) = mpsc::channel(16);
        self.0
            .try_send(Peer {
                spec,
                commands,
                events,
            })
            .ok();
        Some(SessionHandle::new(tx, rx, Some(std::process::id()), None))
    }
}

impl Peer {
    /// Takes the prompt, edits the checkout and reports the fix.
    async fn edit_and_report(mut self) {
        let Some(Control::Send(input, ack)) = timeout(WAIT, self.commands.recv()).await.unwrap()
        else {
            panic!("no prompt")
        };
        ack.send(Ok(())).unwrap();
        let gate = self.spec.take_gate().unwrap();
        let opened = tokio::task::spawn_blocking(move || gate.opened());
        assert!(timeout(WAIT, opened).await.unwrap().unwrap());
        let nonce = input
            .lines()
            .find_map(|l| l.strip_prefix("<<<DATA ")?.strip_suffix(">>>"))
            .unwrap()
            .to_owned();
        let plain = self.spec.cwd().join("src/billing/proration.rs");
        let was = fs::read_to_string(&plain).unwrap();
        fs::write(
            &plain,
            was.replace(
                "plan.price.minor_units() * days / period",
                "(plan.price.minor_units() * days).div_round(30)",
            ),
        )
        .unwrap();
        let session = self.spec.ticket().session.to_string();
        let send = |e| self.events.try_send(e).unwrap();
        send(AgentEvent::Init {
            session_id: session.clone(),
            model: self.spec.model().to_owned(),
            tools: ["Read", "Grep", "Glob", "Edit", "Write", "Bash"]
                .into_iter()
                .map(String::from)
                .collect(),
            mcp_servers: vec![],
            version: "script".into(),
        });
        let answer = json!({"task":nonce,"change":"changed","summary":"Rounded the proration.",
            "checks":[{"kind":"tests","outcome":"passed"}]});
        send(AgentEvent::Result(RunResult {
            subtype: "success".into(),
            session_id: Some(session),
            result: Some(answer.to_string()),
            cost_usd: Some(0.015),
            ..RunResult::default()
        }));
        let next = timeout(WAIT, self.commands.recv()).await.unwrap();
        let Some(Control::CloseInput(ack)) = next else {
            panic!("stdin left open")
        };
        ack.send(Ok(())).unwrap();
        send(AgentEvent::Exited {
            code: Some(0),
            signal: None,
        });
        self.spec.writers_gone();
    }
}

/// The test's git, with its own HOME only: never the person's.
fn transport(home: &std::path::Path) -> Transport {
    Transport::new(
        "/usr/bin/git".into(),
        [
            ("HOME".into(), home.as_os_str().to_owned()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ],
        Duration::from_secs(120),
    )
}

/// The project's remote: a bare repository with the merge request's head on its source
/// branch, which the test's HOME maps `URL` to.
struct Remote {
    dir: PathBuf,
    head: String,
}

/// The remote's own git: the local file transport, no hooks, the fixture's identity. The
/// shared helper allows no protocol at all, so nothing reaches a network from a test.
fn git_at(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Process::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the remote's git failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

impl Remote {
    fn new(e: &E2e, head: &str) -> Self {
        Self::new_at(e.root.path(), head)
    }

    fn new_at(root: &Path, head: &str) -> Self {
        let dir = root.join("remote.git");
        fs::create_dir(&dir).unwrap();
        git_at(&dir, &["init", "--bare", "--template="]);
        // The branch starts at the merge request's head, objects and all.
        git_at(
            &root.join("billing.git"),
            &[
                "push",
                "-q",
                &dir.display().to_string(),
                &format!("{head}:refs/heads/{SOURCE}"),
            ],
        );
        git_at(
            &root.join("billing.git"),
            &["config", "remote.origin.url", URL],
        );
        let home = root.join("githome");
        fs::create_dir(&home).unwrap();
        let ssh = home.join("local-ssh");
        fs::write(
            &ssh,
            "#!/bin/sh\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            home.join(".gitconfig"),
            format!(
                "[user]\n\tname = Zed Ward\n\temail = zed@example.dev\n\
                 [core]\n\tsshCommand = {}\n\
                 [url \"ssh://local.invalid{}\"]\n\tinsteadOf = {URL}\n",
                ssh.display(),
                root.join("remote.git").display()
            ),
        )
        .unwrap();
        Self {
            dir,
            head: head.to_owned(),
        }
    }

    /// The remote's branch.
    fn at(&self) -> String {
        git_at(&self.dir, &["rev-parse", &format!("refs/heads/{SOURCE}")])
    }

    /// The commit the branch's tip grew on.
    fn parent(&self) -> String {
        git_at(&self.dir, &["rev-parse", &format!("refs/heads/{SOURCE}^")])
    }

    /// The tip commit's author and email, as `git log` formats it.
    fn author(&self) -> String {
        git_at(
            &self.dir,
            &[
                "log",
                "-1",
                "--format=%an <%ae>",
                &format!("refs/heads/{SOURCE}"),
            ],
        )
    }
}

/// This story's one hunk, as the fixture's repository is built from it.
fn diff() -> ChangeDiffResult {
    let told: Value = toml::from_str(STORY).unwrap();
    let mr = told["object"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["ref"] == MR)
        .unwrap();
    serde_json::from_value(mr["diff"].clone()).unwrap()
}

/// The story as text: this test's local repository in it, `author` the merge request's, and
/// the pipeline's sha set to the base when `moved` (a head the pipeline's sha doesn't name).
fn story_text(author: &str, moved: bool, d: &ChangeDiffResult, base: &str, head: &str) -> String {
    let start = STORY.find(&format!("ref = \"{MR}\"")).unwrap();
    let end = STORY.find("ref = \"gitlab:mr:pay/api!121\"").unwrap();
    let objects = STORY.get(start..end).unwrap();
    assert_eq!(objects.matches(d.head_sha.as_str()).count(), 3);
    assert_eq!(objects.matches(d.base_sha.as_str()).count(), 1);
    let mut local = objects
        .replace(d.head_sha.as_str(), head)
        .replace(d.base_sha.as_str(), base)
        .replacen("author = \"zzz\"", &format!("author = \"{author}\""), 1);
    if moved {
        local = local.replacen(
            &format!(", sha = \"{head}\""),
            &format!(", sha = \"{base}\""),
            1,
        );
    }
    STORY
        .replace(objects, &local)
        .replace("2026-12-15T11:24:00Z", START)
        .replace("until = \"11:22\"", "until = \"11:17\"")
        .replace("until = \"11:20\"", "until = \"11:17\"")
}

/// The daemon with the Coder injected, its GitLab mock and its project: the failure's whole
/// run, from the scan that brings it to the push card.
struct Rig {
    e: E2e,
    timer: Arc<ManualTimer>,
    mock: PrivateMock,
    clock: FakeClock,
    remote: Remote,
    peers: mpsc::Receiver<Peer>,
}

/// Boots the rig for `author`'s merge request, at the head the pipeline names unless `moved`.
async fn rig(author: &str, moved: bool) -> Rig {
    let at: Timestamp = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at.as_jiff()));
    let clock = FakeClock::manual_at(at);
    let mut e = E2e::prepare(timer.clone());
    let rig_timer = timer.clone();
    let d = diff();
    let (base, head) = repository(&e, &d);
    let remote = Remote::new(&e, &head);
    let (tx, peers) = mpsc::channel(2);
    let verdicts = json!({"verdicts":[
        {"event":"e1","kind":"update","needs_you":false,"why_now":"CI failed."}
    ]});
    let root = e.root.path().to_owned();
    let git = transport(&e.path("githome"));
    e.boot_with(move |config| {
        config.tuning.git = git;
        config.tuning.agents = Some(armageddond::agents::Config::InjectedCoder(Box::new(
            move |gov| Drivers {
                runtime: Arc::new(GovernedRuntime::new(Script(tx), gov.clone())),
                inference: Arc::new(GovernedInference::new(
                    FakeInference::new([FakeInference::value(verdicts.clone())]),
                    gov,
                )),
                launcher: Arc::new(FakeLauncher::new(&root)),
            },
        )));
    })
    .await;
    let mut api = e.api().await;
    let story = Scenario::parse(&story_text(author, moved, &d, &base, &head)).unwrap();
    let mock = start(&e, &mut api, clock.clone(), "gitlab", story).await;
    // The person turns local fixes on. The daemon's settings route for it is not served yet:
    // the store is its one writer today, as the daemon's own tests drive it.
    let directory: ReviewDirectory = e
        .path("billing.git")
        .display()
        .to_string()
        .try_into()
        .unwrap();
    let identity = repo_identity(&directory).unwrap();
    let view = e
        .running()
        .store()
        .call(|s| {
            s.coder_projects(&GetCoderProjects {
                bridge: "gitlab".parse().unwrap(),
            })
            .map_err(|e| StoreError::Decode {
                what: "coder projects",
                message: e.to_string(),
            })
        })
        .await
        .unwrap();
    let timer = e.timer.clone();
    e.running()
        .store()
        .call(move |s| {
            s.apply_coder_project(
                &ApplyCoderProject {
                    bridge: "gitlab".parse().unwrap(),
                    revision: view.revision,
                    change: CoderProjectChange::EnableLocalFixes {
                        project: PROJECT.parse().unwrap(),
                        account: "U0ZZZ".parse().unwrap(),
                        directory,
                    },
                },
                Some(identity),
                timer.now(),
            )
            .map_err(|e| StoreError::Decode {
                what: "coder project",
                message: e.to_string(),
            })
            .map(|_| ())
        })
        .await
        .unwrap();
    project(&mut api).await;
    drop(api);
    Rig {
        e,
        timer: rig_timer,
        mock,
        clock,
        remote,
        peers,
    }
}

/// The Coder on, as the person sets it.
async fn project(api: &mut Api) {
    let settings = api.ok("agents.settings_get", json!({})).await;
    let mut settings: Value = serde_json::from_value(settings).unwrap();
    for role in settings["roles"].as_array_mut().unwrap() {
        if role["role"] == "coder" {
            role["at_once"] = json!(1);
        }
    }
    api.ok("agents.settings_put", json!({"settings": settings}))
        .await;
}

impl Rig {
    /// The scan that brings the failed pipeline, one step of the clock past it.
    async fn trigger(&mut self) {
        let step = Duration::from_secs(121);
        self.timer.advance(step);
        self.clock.advance(step);
        self.e
            .until("coverage", "the scheduled project scan", async |api| {
                let report: Value = api
                    .ok(
                        "coverage",
                        json!({"bridge":"gitlab","scope":SCOPE,"from":START}),
                    )
                    .await;
                let scope = report["scopes"].as_array()?.first()?.clone();
                (scope["timeline"].as_array()?.last()?["to"] == report["to"]).then_some(scope)
            })
            .await;
    }

    /// The read requests' refs, as the daemon made them of GitLab, in order.
    fn reads(&self) -> Vec<String> {
        self.mock
            .calls
            .of("POST", "/v1/requests")
            .iter()
            .map(|s| s.json()["params"]["ref"].as_str().unwrap().to_owned())
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        read_db(&self.e).query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_pipeline_is_acquired_fixed_and_pushed_once_approved() {
    let mut rig = rig("zzz", false).await;
    rig.trigger().await;
    // The whole acquisition: stamped, read, settled, offered, fixed.
    let peer = timeout(WAIT, rig.peers.recv()).await.unwrap().unwrap();
    peer.edit_and_report().await;
    // Two reads exactly, the merge request then the pipeline: nothing else asked of GitLab.
    assert_eq!(rig.reads(), [MR, PIPELINE]);
    // The push card, pending until approved, in the merge request's workstream.
    let (id, new) = rig
        .e
        .until("workstreams", "the push card", async |api| {
            let _ = api;
            read_db(&rig.e)
                .query_row("SELECT proposal_id,new FROM pushes", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .ok()
        })
        .await;
    let card = m4::get(&mut rig.e.api().await, &id).await;
    assert_eq!(card["brief"]["state"]["state"], "pending", "{card}");
    assert_eq!(
        rig.count(&format!(
            "SELECT count(*) FROM workstream_links WHERE ref='{MR}'"
        )),
        1,
        "the settle's workstream links the merge request"
    );
    assert_eq!(rig.count("SELECT count(*) FROM coder_intake"), 1);
    assert!(rig.mock.calls.of("POST", "/v1/actions").is_empty());
    // Approve: the one fix lands on the remote's branch, on the head it was read at.
    let mut api = rig.e.api().await;
    m4::approve(&mut api, &id).await;
    let sent = loop {
        let card = m4::get(&mut api, &id).await;
        let state = card["brief"]["state"]["state"].as_str().unwrap_or_default();
        if state != "pending" && state != "sending" {
            break card;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(sent["brief"]["state"]["state"], "sent", "{sent}");
    assert_eq!(rig.remote.at(), new);
    assert_eq!(rig.remote.parent(), rig.remote.head);
    assert_eq!(rig.remote.author(), "Zed Ward <zed@example.dev>");
    let activity = api.ok("activity.list", json!({"limit": 50})).await;
    let item = activity["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item"]["type"] == "action" && i["item"]["proposal"]["id"] == id.as_str())
        .unwrap_or_else(|| panic!("not in Activity: {activity}"));
    assert_eq!(
        item["item"]["proposal"]["state"]["state"], "sent",
        "Activity says sent: {item}"
    );
    drop(api);
    rig.e.stop().await;
    rig.mock.bridge.stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_request_that_is_not_the_persons_starts_nothing() {
    let mut rig = rig("sam", false).await;
    rig.trigger().await;
    rig.e
        .until("workstreams", "the acquisition refused", async |api| {
            let _ = api;
            (rig.count("SELECT count(*) FROM coder_acquire WHERE stage='refused'") == 1)
                .then_some(())
        })
        .await;
    assert_eq!(
        rig.count("SELECT count(*) FROM coder_intake"),
        0,
        "no failure was recorded"
    );
    assert_eq!(rig.count("SELECT count(*) FROM coder_jobs"), 0);
    // Both reads were still made; nothing was offered, nothing sent.
    assert_eq!(rig.reads(), [MR, PIPELINE]);
    assert!(
        timeout(Duration::from_secs(2), rig.peers.recv())
            .await
            .is_err()
    );
    assert!(rig.mock.calls.of("POST", "/v1/actions").is_empty());
    rig.e.stop().await;
    rig.mock.bridge.stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_the_pipelines_sha_does_not_name_starts_nothing() {
    let mut rig = rig("zzz", true).await;
    rig.trigger().await;
    rig.e
        .until("workstreams", "the acquisition refused", async |api| {
            let _ = api;
            (rig.count("SELECT count(*) FROM coder_acquire WHERE stage='refused'") == 1)
                .then_some(())
        })
        .await;
    assert_eq!(rig.count("SELECT count(*) FROM coder_intake"), 0);
    assert_eq!(rig.count("SELECT count(*) FROM coder_jobs"), 0);
    assert!(
        timeout(Duration::from_secs(2), rig.peers.recv())
            .await
            .is_err()
    );
    rig.e.stop().await;
    rig.mock.bridge.stop(Duration::from_secs(5)).await;
}

/// The test's folder, for [`coder_crash_daemon`].
const CRASH_ROOT: &str = "ARMAGEDDON_E2E_CODER_CRASH_ROOT";
/// The port it listens on.
const CRASH_PORT: &str = "ARMAGEDDON_E2E_CODER_CRASH_PORT";
const CRASH_READY: &str = "@@coder-ready@@";

/// The daemon, when this test binary is run as a process of its own for Story 2: it serves
/// `CRASH_ROOT` on `CRASH_PORT` with the scripted Coder injected, pauses for SIGKILL when
/// `ARMAGEDDON_DAEMON_PAUSE_AT` names a point, and takes `enable` on stdin to turn local
/// fixes on for `billing.git`. Without the variables, it returns at once.
#[test]
#[ignore = "the daemon a coder restart test runs as a process of its own"]
fn coder_crash_daemon() {
    let (Some(root), Some(port)) = (std::env::var_os(CRASH_ROOT), std::env::var_os(CRASH_PORT))
    else {
        return;
    };
    let root = PathBuf::from(root);
    let port: u16 = port.to_str().unwrap().parse().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let (tx, mut peers) = mpsc::channel::<Peer>(4);
        tokio::spawn(async move {
            while let Some(peer) = peers.recv().await {
                peer.edit_and_report().await;
            }
        });
        let verdicts = json!({"verdicts":[
            {"event":"e1","kind":"update","needs_you":false,"why_now":"CI failed."}
        ]});
        let launcher_root = root.clone();
        let config = DaemonConfig {
            data_dir: root.join("data"),
            socket: root.join("run/api.sock"),
            listen: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            secrets: Arc::new(FileSecrets::at(root.join("secrets.json"))),
            timer: Arc::new(SystemTimer),
            app_path: Some(std::env::current_exe().unwrap()),
            tuning: Tuning {
                git: transport(&root.join("githome")),
                agents: Some(armageddond::agents::Config::InjectedCoder(Box::new(
                    move |gov| Drivers {
                        runtime: Arc::new(GovernedRuntime::new(Script(tx), gov.clone())),
                        inference: Arc::new(GovernedInference::new(
                            FakeInference::new([FakeInference::value(verdicts.clone())]),
                            gov,
                        )),
                        launcher: Arc::new(FakeLauncher::new(&launcher_root)),
                    },
                ))),
                ..Tuning::default()
            },
        };
        let running = Daemon::start(config).await.unwrap();
        println!("{CRASH_READY}");
        let (line_tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { return };
                if line_tx.send(line).is_err() {
                    return;
                }
            }
        });
        while let Some(line) = lines.recv().await {
            if line == "enable" {
                let directory: ReviewDirectory = root
                    .join("billing.git")
                    .display()
                    .to_string()
                    .try_into()
                    .unwrap();
                let identity = repo_identity(&directory).unwrap();
                let view = running
                    .store()
                    .call(|s| {
                        s.coder_projects(&GetCoderProjects {
                            bridge: "gitlab".parse().unwrap(),
                        })
                        .map_err(|e| StoreError::Decode {
                            what: "coder projects",
                            message: e.to_string(),
                        })
                    })
                    .await
                    .unwrap();
                let now = jiff::Timestamp::now();
                running
                    .store()
                    .call(move |s| {
                        s.apply_coder_project(
                            &ApplyCoderProject {
                                bridge: "gitlab".parse().unwrap(),
                                revision: view.revision,
                                change: CoderProjectChange::EnableLocalFixes {
                                    project: PROJECT.parse().unwrap(),
                                    account: "U0ZZZ".parse().unwrap(),
                                    directory,
                                },
                            },
                            Some(identity),
                            now,
                        )
                        .map_err(|e| StoreError::Decode {
                            what: "coder project",
                            message: e.to_string(),
                        })
                        .map(|_| ())
                    })
                    .await
                    .unwrap();
                println!("@@enabled@@");
            } else if line == "stop" {
                running.stop().await;
                println!("@@stopped@@");
                return;
            }
        }
        std::future::pending::<()>().await;
    });
}

struct CoderCrashDaemon {
    proc: Proc,
    stdin: ChildStdin,
    lines: Receiver<String>,
    base: String,
}

impl CoderCrashDaemon {
    fn start(root: &Path, port: u16, point: Option<PausePoint>) -> Self {
        let tmp = root.join("tmp");
        fs::create_dir_all(&tmp).unwrap();
        let mut command = Process::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "coder::intake::coder_crash_daemon",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", &tmp)
            .env(CRASH_ROOT, root)
            .env(CRASH_PORT, port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(point) = point {
            command.env(PAUSE_VAR, point.name());
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut daemon = Self {
            proc: Proc(child),
            stdin,
            lines,
            base: format!("http://127.0.0.1:{port}"),
        };
        daemon.line(|l| l == CRASH_READY, "the coder crash daemon serves");
        daemon
    }

    fn line(&mut self, wanted: impl Fn(&str) -> bool, what: &str) -> String {
        let end = Instant::now() + DEADLINE;
        loop {
            match self
                .lines
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                Ok(line) if wanted(&line) => return line,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => panic!("{what}: not within {DEADLINE:?}"),
                Err(RecvTimeoutError::Disconnected) => panic!("{what}: the daemon ended"),
            }
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn kill(mut self) {
        signal(self.proc.pid(), "KILL");
        let ended = self.proc.0.wait().unwrap();
        assert_eq!(ended.signal(), Some(9), "{ended:?}");
    }

    fn stop(mut self) {
        self.send("stop");
        self.line(|l| l == "@@stopped@@", "the coder crash daemon stopped");
        let ended = self.proc.0.wait().unwrap();
        assert!(ended.success(), "{ended:?}");
    }
}

/// Real-time GitLab story for Story 2: only the two objects (!120 and #5520) and an empty
/// initial history up to `now`; the test pushes the failed pipeline event once enabled.
fn live_story(now: jiff::Timestamp, base: &str, head: &str) -> Scenario {
    let text = format!(
        r#"now = "{now}"
history = "1h"

[bridge]
name = "gitlab-bridge"
version = "2.1.0"
system = "gitlab"
account = {{ id = "U0ZZZ", name = "zzz", display_name = "Zed Ward" }}
event_kinds = ["change.opened", "change.updated", "pipeline.failed", "pipeline.succeeded"]
requests = [
    {{ kind = "object", label = "Pipeline status" }},
    {{ kind = "change.diff", label = "Read a file" }},
]

[settings]
schema = {{ type = "object", properties = {{ base_url = {{ type = "string", title = "GitLab URL", format = "uri" }} }} }}
values = {{ base_url = "https://gitlab.acme.dev" }}

[[scope]]
id = "{SCOPE}"
label = "pay/api"
kind = "project"
every = "10m"
history = [{{ until = "{now}" }}]

[[object]]
ref = "{MR}"
scope = "{SCOPE}"
title = "!120 Billing: move to minor units"
url = "https://gitlab.acme.dev/pay/api/-/merge_requests/120"
text = "Amounts are i64 minor units from the API to the ledger; f64 is gone from billing."
text_format = "plain"
fields = {{ state = "opened", author = "zzz", source_branch = "{SOURCE}", target_branch = "main", head_sha = "{head}", pipeline_status = "failed", failed_jobs = ["test_proration"], approvals = 0, approvals_required = 2 }}

[object.diff]
head_sha = "{head}"
base_sha = "{base}"

[[object.diff.files]]
path = "src/billing/proration.rs"
status = "modified"
diff = '''
@@ -40,5 +40,5 @@ pub fn prorate(plan: &Plan, from: Date, to: Date) -> Money {{
     let days = (to - from).whole_days();
     let period = plan.period_days();
-    let amount = plan.price.as_f64() * days as f64 / period as f64;
-    Money::from_f64(amount.round())
+    let amount = plan.price.minor_units() * days / period;
+    Money::from_minor_units(amount)
 }}
'''

[[object]]
ref = "{PIPELINE}"
scope = "{SCOPE}"
title = "Pipeline #5520 on {SOURCE}"
url = "https://gitlab.acme.dev/pay/api/-/pipelines/5520"
text = "test_proration failed: assertion `left == right` failed, left: 1666, right: 1667"
text_format = "plain"
fields = {{ status = "failed", ref = "{SOURCE}", sha = "{head}", failed_jobs = ["test_proration"], duration_seconds = 412 }}
"#
    );
    Scenario::parse(&text).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_between_the_reads_reads_nothing_twice() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path().join("run");
    fs::create_dir(&run).unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = run.join("api.sock");
    let daemon_port = free_port();

    let d = diff();
    let (base, head) = repository_at(root.path(), &d);
    let _remote = Remote::new_at(root.path(), &head);

    // The mock runs in this test process behind recording relays, so it outlives the kill
    // and keeps every POST /v1/requests across both daemon runs.
    let mut first = CoderCrashDaemon::start(
        root.path(),
        daemon_port,
        Some(PausePoint::CoderBetweenReads),
    );
    let mut api = Api::connect(&socket).await;
    let mock_port = free_port();
    let calls = Relay::start(mock_port);
    let token = register_url_at(&mut api, "gitlab", calls.port).await;
    let pushes = Relay::start(daemon_port);
    pushes.rewrite(
        &format!("http://127.0.0.1:{mock_port}"),
        &format!("http://127.0.0.1:{}", calls.port),
    );
    let state_dir = root.path().join("gitlab");
    fs::create_dir_all(&state_dir).unwrap();
    let start_bridge = |story: Scenario| {
        let env = Env {
            daemon: format!("http://127.0.0.1:{}", pushes.port)
                .as_str()
                .try_into()
                .unwrap(),
            bridge_id: "gitlab".try_into().unwrap(),
            token: Token::new(&token).unwrap(),
            state_dir: state_dir.clone(),
            port: mock_port,
        };
        async move {
            Sdk::new(armageddon_mock::Mock::new(story), env)
                .log(Log::to(|_, _| {}))
                .start()
                .await
                .unwrap()
        }
    };
    let story_at = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(5);
    let bridge = start_bridge(live_story(story_at, &base, &head)).await;
    let wait_history = Instant::now() + DEADLINE;
    while !history_played(&mut api, "gitlab").await {
        assert!(Instant::now() < wait_history, "initial mock history");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    first.send("enable");
    first.line(|l| l == "@@enabled@@", "local fixes enabled");
    project(&mut api).await;
    drop(api);

    // Push the failed pipeline event now: occurred_at is after enabled_at and watched_since.
    let at = jiff::Timestamp::now().to_string();
    let (status, body) = push_to(
        &first.base,
        &token,
        "/v1/events",
        &json!({"events": [{
            "id": PIPELINE,
            "kind": "pipeline.failed",
            "occurred_at": at,
            "scope": SCOPE,
            "subject": PIPELINE,
            "subject_title": "!120 Billing: move to minor units",
            "title": "Pipeline #5520 failed",
            "text": FAILURE,
            "text_format": "plain",
            "url": "https://gitlab.acme.dev/pay/api/-/pipelines/5520",
            "refs": [MR],
            "fields": {"status": "failed", "failed_jobs": ["test_proration"]}
        }]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    // Stop the daemon right after the merge request read settles and before the pipeline read
    // is reserved, then SIGKILL it.
    let paused = format!("@@paused {}@@", PausePoint::CoderBetweenReads.name());
    first.line(|l| l == paused, "paused between reads");
    assert_eq!(
        calls
            .of("POST", "/v1/requests")
            .iter()
            .map(|c| c.json()["params"]["ref"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        [MR],
        "only the merge request read ran before the kill"
    );
    first.kill();
    bridge.stop(Duration::from_secs(5)).await;

    // Start the daemon again on the same folder and port, with no pause, and reconnect the
    // bridge so it sends a fresh hello (fixed.rs never borrows a restored URL's authority):
    // it finishes from the pipeline read without reading the merge request a second time.
    let second = CoderCrashDaemon::start(root.path(), daemon_port, None);
    let bridge = start_bridge(live_story(story_at, &base, &head)).await;
    let db_path = root.path().join("data/armageddon.db");
    let count = |sql: &str| -> i64 {
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    };
    let end = Instant::now() + WAIT;
    while count("SELECT count(*) FROM pushes") == 0 {
        assert!(Instant::now() < end, "the push card after restart");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let reqs = calls.of("POST", "/v1/requests");
    let refs: Vec<String> = reqs
        .iter()
        .map(|c| c.json()["params"]["ref"].as_str().unwrap().to_owned())
        .collect();
    let ids: BTreeSet<String> = reqs
        .iter()
        .map(|c| c.json()["request_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(refs, [MR, PIPELINE], "each read ran once across the kill");
    assert_eq!(ids.len(), 2, "two distinct read request ids: {ids:?}");
    assert_eq!(count("SELECT count(*) FROM coder_acquire"), 1);
    assert_eq!(
        count("SELECT count(*) FROM coder_acquire WHERE stage='observed'"),
        1
    );
    assert_eq!(count("SELECT count(*) FROM coder_intake"), 1);
    assert_eq!(count("SELECT count(*) FROM coder_jobs"), 1);
    assert_eq!(count("SELECT count(*) FROM agent_sessions"), 1);
    assert_eq!(count("SELECT count(*) FROM pushes"), 1);

    second.stop();
    bridge.stop(Duration::from_secs(5)).await;
}
