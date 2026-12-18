//! The local Coder end to end: a failed pipeline from the mock GitLab, its recorded intake,
//! an offer, a scripted Claude Code that edits its private checkout, and the fix finished
//! unverified with its result kept. The card says "Coder is fixing" while it works.
use super::*;
use armageddon_agents::fake::FakeRuntime;
use armageddon_agents::git::review::repository;
use armageddon_agents::host::coder::Key;
use armageddon_agents::runtime::{AdmittedCoder, BoxFuture, Command as Control};
use armageddon_agents::{
    AgentEvent, AgentRuntime, RunResult, RuntimeCaps, RuntimeError, SessionHandle, SessionSpec,
};
use armageddon_core::store::{CoderObserved, NewRequest, ResultCheck};
use armageddon_proto::RequestOutcome;
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProjectChange, GetCoderProjects,
};
use armageddon_proto::local_api::agents::settings::PutAgentSettings;
use armageddon_proto::local_api::proposals::AgentRole;
use common::topics::Sub;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

pub(super) const PROJECT: &str = "gitlab:project:pay/api";
pub(super) const PIPELINE: &str = "gitlab:pipeline:pay/api#5520";
pub(super) const MR: &str = "gitlab:mr:pay/api!120";
pub(super) const SOURCE: &str = "billing-minor-units";
pub(super) const WAIT: Duration = Duration::from_secs(20);

pub(super) fn git(dir: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new("/usr/bin/git")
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
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The person's bare repository, with the failed pipeline's head on its source branch.
pub(super) fn repo(dir: &Path) -> (String, String) {
    git(dir, &["init", "--bare", "--template=", "api.git"], "");
    let src = dir.join("api.git");
    let body = git(
        &src,
        &["hash-object", "-w", "--stdin"],
        "total * days / 30\n",
    );
    let tree = git(&src, &["mktree"], &format!("100644 blob {body}\tplain\n"));
    let head = git(&src, &["commit-tree", &tree], "observed");
    git(&src, &["update-ref", "refs/heads/main", &head], "");
    git(
        &src,
        &["update-ref", &format!("refs/heads/{SOURCE}"), &head],
        "",
    );
    (src.to_str().unwrap().to_owned(), head)
}

/// Claude Code, scripted: each admitted Coder is handed to the test.
pub(super) struct Script(mpsc::Sender<Peer>);

pub(super) struct Peer {
    pub spec: AdmittedCoder,
    commands: mpsc::Receiver<Control>,
    events: mpsc::Sender<AgentEvent>,
}

impl AgentRuntime for Script {
    fn admitted_coder(&self, spec: AdmittedCoder) -> Option<SessionHandle> {
        let (tx, commands) = mpsc::channel(8);
        let (events, rx) = mpsc::channel(16);
        self.0
            .try_send(Peer {
                spec,
                commands,
                events,
            })
            .ok()?;
        Some(SessionHandle::new(tx, rx, Some(std::process::id()), None))
    }
    fn capabilities(&self) -> RuntimeCaps {
        FakeRuntime::new([]).capabilities()
    }
    fn start(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("an ordinary launch")
    }
    fn resume(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("a resume")
    }
}

impl Peer {
    /// Takes the prompt, waits for the editor's gate, edits the checkout and reports.
    pub(super) async fn edit_and_report(mut self) {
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
        std::fs::write(
            self.spec.cwd().join("plain"),
            "(total * days).div_round(30)\n",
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
            panic!("stdin left open: {}", what(next.as_ref()))
        };
        ack.send(Ok(())).unwrap();
        send(AgentEvent::Exited {
            code: Some(0),
            signal: None,
        });
        self.spec.writers_gone();
    }
}

fn what(c: Option<&Control>) -> &'static str {
    match c {
        None => "closed",
        Some(Control::Send(..)) => "send",
        Some(Control::CloseInput(_)) => "close input",
        Some(Control::Interrupt(_)) => "interrupt",
        Some(Control::Stop(_)) => "stop",
        Some(_) => "other",
    }
}

pub(super) async fn start(h: &mut Harness) -> mpsc::Receiver<Peer> {
    start_with(h, |_| {}).await
}

/// As [`start`], with `tune` applied to the daemon's config last.
pub(super) async fn start_with(
    h: &mut Harness,
    tune: impl FnOnce(&mut armageddond::daemon::Config),
) -> mpsc::Receiver<Peer> {
    h.stop().await;
    let (tx, peers) = mpsc::channel(2);
    let launcher = Arc::new(armageddon_agents::host::memory::FakeLauncher::new(
        h.root.path(),
    ));
    let mut config = h.config();
    config.tuning.dev = false;
    config.tuning.agents = Some(Config::InjectedCoder(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(Script(tx), gov)),
        inference: Arc::new(FakeInference::default()),
        launcher,
    })));
    tune(&mut config);
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    peers
}

pub(super) fn sql<T: rusqlite::types::FromSql>(h: &Harness, q: &str) -> T {
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .query_row(q, [], |r| r.get(0))
        .unwrap()
}

/// What the Coder's intake (M8d) will record: the event and its two reads, then the failure.
pub(super) async fn observe(h: &Harness, directory: String, head: &str) -> Key {
    enable(h, directory).await;
    fail(h, PIPELINE, MR, head).await
}

/// The coder project on `directory`, its workstream and the Coder on.
pub(super) async fn enable(h: &Harness, directory: String) {
    h.app()
        .await
        .ok(
            "workstreams.create",
            json!({"key": "fix-120", "title": "Fix !120"}),
        )
        .await;
    let store = h.daemon().store().clone();
    store
        .call(move |s| {
            let now = jiff::Timestamp::now();
            let view = s
                .coder_projects(&GetCoderProjects {
                    bridge: "b1".parse().unwrap(),
                })
                .unwrap();
            let directory: armageddon_proto::local_api::agents::review::ReviewDirectory =
                directory.try_into().unwrap();
            let identity = repository(&directory).unwrap();
            let op = ApplyCoderProject {
                bridge: "b1".parse().unwrap(),
                revision: view.revision,
                change: CoderProjectChange::EnableLocalFixes {
                    project: PROJECT.parse().unwrap(),
                    account: "U0ZZZ".parse().unwrap(),
                    directory,
                },
            };
            s.apply_coder_project(&op, Some(identity), now).unwrap();
            let mut settings = s.agent_settings().unwrap();
            for r in &mut settings.roles {
                if r.role == AgentRole::Coder {
                    r.at_once = 1;
                }
            }
            s.put_agent_settings(&PutAgentSettings { settings })
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
}

/// `pipeline` failed on `mr` at `head`: the event, its two reads and the observed failure.
pub(super) async fn fail(h: &Harness, pipeline: &str, mr: &str, head: &str) -> Key {
    let store = h.daemon().store().clone();
    let event = json!({"id":pipeline,"subject":pipeline,"kind":"pipeline.failed",
        "scope":"project:pay/api","occurred_at":jiff::Timestamp::now().to_string(),"refs":[mr],
        "location":{"ref":PROJECT,"label":"pay/api"},
        "fields":{"status":"failed","failed_jobs":["test_proration"]}});
    let (status, reply) = h.push("b1", "/v1/events", &json!({"events":[event]})).await;
    assert_eq!(status, 200, "{reply}");
    let generation: i64 = sql(
        h,
        &format!("SELECT change_seq FROM events WHERE id='{pipeline}'"),
    );
    let registration: [u8; 16] = sql(h, "SELECT registration FROM coder_projects");
    let coder: String = sql(h, "SELECT id FROM coder_projects");
    let workstream: String = sql(h, "SELECT id FROM workstreams");
    let head = head.to_owned();
    let key = Key {
        bridge: "b1".parse().unwrap(),
        registration,
        pipeline: pipeline.parse().unwrap(),
        change: mr.parse().unwrap(),
        generation: u64::try_from(generation).unwrap(),
    };
    let generation = key.generation;
    let (pipeline, mr) = (pipeline.to_owned(), mr.to_owned());
    store
        .call(move |s| {
            let mut read = |subject: &str, fields: Value| {
                let at = jiff::Timestamp::now();
                let q = NewRequest {
                    id: armageddon_core::ids::request_id(at).unwrap(),
                    bridge: "b1".parse().unwrap(),
                    kind: "object".parse().unwrap(),
                    params: serde_json::from_value(json!({"ref":subject})).unwrap(),
                    deadline: (at + jiff::SignedDuration::from_mins(5)).into(),
                };
                s.new_request(&q, at).unwrap();
                s.request_sent(&q.id, at).unwrap();
                let outcome: RequestOutcome = serde_json::from_value(json!({
                    "request_id":q.id,"status":"completed","at":at.to_string(),
                    "result":{"ref":subject,"fields":fields}}))
                .unwrap();
                s.record_outcome(&q.bridge, &outcome, &ResultCheck::Valid, at)
                    .unwrap();
                q.id
            };
            let change_read = read(
                &mr,
                json!({"state":"opened","author":"zzz","source_branch":SOURCE,
                    "target_branch":"main","head_sha":head,"pipeline_status":"failed",
                    "failed_jobs":["test_proration"],"approvals":0,"approvals_required":2}),
            );
            let pipeline_read = read(
                &pipeline,
                json!({"status":"failed","ref":SOURCE,"sha":head,
                    "failed_jobs":["test_proration"],"duration_seconds":412}),
            );
            s.coder_observed(&CoderObserved {
                generation,
                bridge: "b1".parse().unwrap(),
                registration,
                coder: coder.parse().unwrap(),
                workstream: workstream.parse().unwrap(),
                change: mr.parse().unwrap(),
                pipeline: pipeline.parse().unwrap(),
                head: head.parse().unwrap(),
                failed: "test_proration".into(),
                observed_at: jiff::Timestamp::now().into(),
                change_read,
                pipeline_read,
            })
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    key
}

pub(super) fn line(sub: &Sub) -> Value {
    let (_, card) = sub.model.items.iter().next().unwrap();
    card.get("line").cloned().unwrap_or(Value::Null)
}

#[tokio::test]
async fn a_failed_pipeline_is_fixed_in_its_private_checkout_and_kept_unverified() {
    let mut h = Harness::prepare(Options::default());
    let mut peers = start(&mut h).await;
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
    let key = observe(&h, directory, &head).await;
    let mut sub = Sub::new(&h, "workstreams").await;
    assert_eq!(line(&sub), Value::Null);

    let coder = h.daemon().coder().unwrap().clone();
    let session = timeout(WAIT, coder.offer(key.clone()))
        .await
        .unwrap()
        .unwrap();
    let fixing = json!({"line":"fixing","role":"coder","failed":"test_proration"});
    timeout(WAIT, async {
        while line(&sub) != fixing {
            sub.next().await;
        }
    })
    .await
    .unwrap();
    let peer = timeout(WAIT, peers.recv()).await.unwrap().unwrap();
    let checkout = peer.spec.cwd().to_owned();
    assert!(checkout.starts_with(h.data.join("coder")));
    peer.edit_and_report().await;

    until("the fix finished", async || {
        sql::<String>(&h, "SELECT phase FROM coder_jobs") != "started"
    })
    .await;
    assert_eq!(
        sql::<String>(&h, "SELECT outcome FROM coder_jobs"),
        "unverified"
    );
    let result: Value =
        serde_json::from_str(&sql::<String>(&h, "SELECT result FROM coder_jobs")).unwrap();
    assert_eq!(result["assessment"], "edits", "{result}");
    assert_eq!(result["report"]["summary"], "Rounded the proration.");
    // The files as observed in the checkout, never as the editor described them.
    assert_eq!(result["files"][0]["path"], "plain", "{result}");
    // No push needs the checkout: it is retired, removed and the job closed.
    until("the checkout removed", async || {
        sql::<String>(&h, "SELECT phase FROM coder_jobs") == "closed"
    })
    .await;
    assert!(!checkout.exists());
    timeout(WAIT, async {
        while line(&sub) == fixing {
            sub.next().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(line(&sub), Value::Null);
    let listed = app.ok("agents.list", json!({})).await;
    let row = &listed["sessions"][0];
    assert_eq!(row["id"], session.as_str());
    assert_eq!(row["state"]["state"], "done", "{listed}");
    // The same failure offered again is the same job, never a second run.
    assert_eq!(
        timeout(WAIT, coder.offer(key)).await.unwrap().unwrap(),
        session
    );
    assert!(peers.try_recv().is_err());
    assert!(fake.action_calls().is_empty() && fake.puts().is_empty());
    h.stop_now().await;
}
