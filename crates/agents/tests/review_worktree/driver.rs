//! The restricted launch is exercised only against a scripted process.
//! It does not establish the behaviour of a particular Claude Code release.
use super::{
    Error, Repo, SESSION, card,
    common::{Dirs, ID, SECRET, fake_claude, w},
    evidence, run,
};
use armageddon_agents::{
    Budget, Role, SessionId,
    claude::ClaudeRuntime,
    fake::ManualWall,
    git::review::{Lease, Receipt},
    governor::{Admit, Admitted, GovernedRuntime, Governor, Limits, MemoryLedger, Ticket},
    playbook::review::{Prepared, ReviewExit, ReviewFailure},
};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::oneshot;

fn init() -> Value {
    json!({"type":"system","subtype":"init","model":"opus","tools":["Glob","Read","Grep"],
        "mcp_servers":[],"session_id":"$SESSION"})
}

fn answer(p: &Prepared) -> Value {
    let c = card();
    json!({"type":"result","subtype":"success","is_error":false,"session_id":"$SESSION",
        "total_cost_usd":0.02,
        "result":json!({"review":p.prompt().nonce(),"items":[{"kind":"issue",
            "position":c["payload"]["position"], "text":c["payload"]["text"],
            "uncertainty":"Concurrent refill was not reproduced."}]}).to_string()})
}

fn ticket() -> Ticket {
    Ticket {
        role: Role::Reviewer,
        session: SessionId::parse(ID).unwrap(),
        budget: Some(Budget::usd(0.5).unwrap()),
        resumed: false,
    }
}

struct World {
    repo: Repo,
    receipt: Receipt,
    wall: Arc<ManualWall>,
    ledger: MemoryLedger,
    runtime: GovernedRuntime<ClaudeRuntime>,
    d: Dirs,
}

impl World {
    async fn new() -> Self {
        let repo = Repo::new();
        let receipt = repo.create().await.unwrap();
        let d = Dirs::new(&json!({}));
        let mut env = d.parent_env();
        env.retain(|(k, _)| k != "PATH" && k != "CLAUDE_CONFIG_DIR" && k != "HOME");
        env.extend([
            ("GIT_DIR".into(), SECRET.into()),
            ("PATH".into(), ".:bin::/usr/bin:/bin".into()),
            ("HOME".into(), d.work.clone().into()),
        ]);
        let wall = Arc::new(ManualWall::new(super::WHEN.parse().unwrap(), TimeZone::UTC));
        let ledger = MemoryLedger::default();
        let governor = Governor::open(Limits::proposed(), Arc::new(ledger.clone()), wall.clone())
            .await
            .unwrap();
        let runtime = GovernedRuntime::new(
            ClaudeRuntime::new(fake_claude(), env).with_grace(Duration::from_millis(100)),
            governor,
        );
        Self {
            repo,
            receipt,
            wall,
            ledger,
            runtime,
            d,
        }
    }

    fn lease(&self, id: &str) -> Result<Lease, Error> {
        self.receipt.acquire(
            &self.repo.data,
            &self.repo.mapping,
            &self.repo.binding,
            run(id),
        )
    }

    fn script(&self, init: Value, steps: Vec<Value>) {
        let script = json!({"ignore_term":true,"on_start":[{"emit":init}],"turns":[steps]});
        fs::write(&self.d.script, script.to_string()).unwrap();
    }

    async fn start(&self, t: Ticket) -> (Admitted, Lease) {
        let admitted = w(self.runtime.admit(t)).await.unwrap();
        let lease = self.lease(admitted.run().unwrap().as_str()).unwrap();
        (admitted, lease)
    }

    async fn run(&self, prepared: Prepared) -> ReviewExit {
        let (a, l) = self.start(ticket()).await;
        let (_keep, stop) = oneshot::channel();
        w(prepared.run(
            a,
            l,
            "opus".try_into().unwrap(),
            self.repo.data.join("claude-tmp").join("run"),
            self.wall.as_ref(),
            stop,
        ))
        .await
    }

    async fn input(&self) {
        w(async {
            while self.d.stdin().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    fn settings(&self) -> PathBuf {
        let args = self.d.argv();
        let i = args.iter().position(|a| a == "--settings").unwrap();
        PathBuf::from(&args[i + 1])
    }
}

#[tokio::test]
async fn the_only_output_is_one_checked_batch_after_exit() {
    let x = World::new().await;
    let p = evidence(&x.repo);
    let system = p.prompt().system().to_owned();
    let user = p.prompt().user().to_owned();
    x.script(init(), vec![
        json!({"stderr": SECRET}),
        json!({"emit":{"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"r","name":"Read","input":{"file_path":"src/client.rs"}},
            {"type":"text","text":SECRET}]}}}),
        json!({"emit":{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"r","content":SECRET}]}}}),
        json!({"emit":answer(&p)})
    ]);
    let (a, l) = x.start(ticket()).await;
    let cwd = l.cwd().to_path_buf();
    let expected = l.run().clone();
    let (_keep, stop) = oneshot::channel();
    let end = w(p.run(
        a,
        l,
        "opus".try_into().unwrap(),
        x.repo.data.join("claude-tmp").join("run"),
        x.wall.as_ref(),
        stop,
    ))
    .await;
    assert_eq!(end.run, expected);
    assert!(end.binding == x.repo.binding);
    assert_eq!(end.cost_usd, Some(0.02));
    let batch = end.outcome.unwrap();
    assert_eq!(batch.head, x.repo.binding.head);
    assert_eq!(batch.findings.len(), 1);
    assert_eq!(json!(batch.findings[0].comment), card()["payload"]);
    assert_eq!(
        json!(batch.findings[0].packet.provenance)["session"],
        SESSION
    );
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 20_000);
    assert_eq!(
        x.ledger.charges().values().copied().collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(
        fs::read_to_string(x.d.log.join("cwd.txt")).unwrap(),
        cwd.to_str().unwrap()
    );
    assert!(x.lease("released").is_ok());
    let settings = x.settings();
    assert!(!settings.exists());
    assert_eq!(
        x.d.argv(),
        [
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--session-id",
            ID,
            "--restricted",
            "--disable-slash-commands",
            "--tools",
            "Read,Grep,Glob",
            "--strict-mcp-config",
            "--permission-prompt-tool",
            "stdio",
            "--settings",
            settings.to_str().unwrap(),
            "--model",
            "opus",
            "--system-prompt",
            &system,
            "--max-budget-usd",
            "0.5"
        ]
    );
    let env = x.d.env();
    assert!(!env.values().any(|v| v == SECRET));
    assert_eq!(env["PATH"], "/usr/bin:/bin");
    assert_eq!(env["CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS"], "1");
    let tmp = x.repo.data.join("claude-tmp").join("run");
    assert_eq!(env["CLAUDE_CODE_TMPDIR"], tmp.to_str().unwrap());
    let m = fs::symlink_metadata(&tmp).unwrap();
    assert!(
        m.is_dir() && std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777 == 0o700
    );
    assert_eq!(x.d.stdin().len(), 1);
    let input: Value = serde_json::from_str(&x.d.stdin()[0]).unwrap();
    assert!(input["message"]["content"] == user);
}

#[tokio::test]
async fn exact_admission_and_evidence_are_required_even_for_an_empty_review() {
    let mut x = World::new().await;
    let p = evidence(&x.repo);
    let empty = json!({"review":p.prompt().nonce(),"items":[]});
    let mut result = answer(&p);
    result["result"] = json!(empty.to_string());
    result["startup_failure_reason"] = Value::Null;
    x.script(init(), vec![json!({"emit":result})]);
    for mode in [
        "other role",
        "resume",
        "wrong run",
        "stopped",
        "lost sender",
        "wrong head",
    ] {
        let mut t = ticket();
        t.resumed = mode == "resume";
        if mode == "other role" {
            t.role = Role::Coder;
        }
        let (a, mut l) = x.start(t).await;
        if mode == "wrong run" {
            drop(l);
            l = x.lease("unrelated").unwrap();
        }
        let (tx, stop) = oneshot::channel();
        let mut expected = ReviewFailure::Mismatch;
        if mode == "stopped" {
            tx.send(()).unwrap();
            expected = ReviewFailure::Stopped;
        } else if mode == "lost sender" {
            drop(tx);
            expected = ReviewFailure::Stopped;
        }
        let head = x.repo.binding.head.clone();
        if mode == "wrong head" {
            x.repo.binding.head = "a".repeat(40).try_into().unwrap();
        }
        let bad = evidence(&x.repo);
        x.repo.binding.head = head;
        let end = w(bad.run(
            a,
            l,
            "opus".try_into().unwrap(),
            x.repo.data.join("claude-tmp").join("run"),
            x.wall.as_ref(),
            stop,
        ))
        .await;
        assert_eq!(end.outcome.err(), Some(expected), "{mode}");
        assert!(!x.d.log.exists());
    }
    let batch = x.run(p).await.outcome.unwrap();
    assert!(batch.findings.is_empty());
    assert!(x.ledger.entries().iter().all(|e| e.charge.is_some()));
}

#[tokio::test]
async fn missing_mismatched_or_duplicate_results_never_publish() {
    let x = World::new().await;
    for case in [
        "tools",
        "endpoint",
        "session",
        "missing init",
        "tool",
        "permission",
        "wrong result",
        "nonce",
        "extra",
        "partial",
        "duplicate",
        "failed",
        "budget",
        "exit",
        "missing",
        "late garbage",
        "non-string tool",
        "duplicate session",
        "missing status",
        "startup failure",
        "malformed startup failure",
    ] {
        let p = evidence(&x.repo);
        let mut start = init();
        let mut result = answer(&p);
        let mut before = Vec::new();
        let mut after = Vec::new();
        match case {
            "tools" => start["tools"] = json!(["Read","Grep","Glob","Bash"]),
            "endpoint" => start["mcp_servers"] = json!([{"name":"armageddon"}]),
            "session" => start["session_id"]=json!("wrong"),
            "missing init" => start=json!({"type":"other"}),
            "tool" => before.push(json!({"emit":{"type":"assistant","message":{"content":[
                {"type":"tool_use","name":"mcp__armageddon__propose_action"}]}}})),
            "permission" => before.push(json!({"emit":{"type":"control_request","request_id":"p","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}})),
            "wrong result" => result["session_id"]=json!("wrong"),
            "nonce" => result["result"]=json!("{\"review\":\"stale\",\"items\":[]}"),
            "extra" => result["structured_output"]=json!({}),
            "partial" => result["result"]=json!("{"),
            "duplicate" => after.push(json!({"emit":result})),
            "failed" => result["is_error"]=json!(true),
            "budget" => result["subtype"]=json!("error_max_budget_usd"),
            "exit" => after.push(json!({"exit":1})),
            "missing" => before.push(json!({"exit":0})),
            "late garbage" => after.push(json!({"raw":"partial"})),
            "duplicate session" => before.push(json!({"raw":r#"{"type":"other","session_id":"x","session_id":"y"}"#})),
            "missing status" => result["is_error"] = Value::Null,
            "startup failure" => result["startup_failure_reason"] = json!("not started"),
            "malformed startup failure" => result["startup_failure_reason"] = json!({"reason":"not started"}),
            "non-string tool" => start["tools"]=json!(["Read","Grep","Glob",null]),
            _ => panic!("unknown case")
        }
        before.push(json!({"emit":result}));
        before.extend(after);
        x.script(start, before);
        let error = x
            .run(p)
            .await
            .outcome
            .err()
            .unwrap_or_else(|| panic!("accepted {case}"));
        assert_ne!(error, ReviewFailure::Uncertain, "{case}");
        if case == "budget" {
            assert_eq!(error, ReviewFailure::Budget);
        }
        assert!(x.lease("after").is_ok());
    }
}

#[tokio::test]
async fn stop_waits_for_the_stubborn_reader_and_its_private_settings() {
    let x = World::new().await;
    let p = evidence(&x.repo);
    // Bound even a broken shutdown. Readiness comes from the stdin record.
    x.script(init(), vec![json!({"sleep_ms": 10_000})]);
    let (a, l) = x.start(ticket()).await;
    let (tx, stop) = oneshot::channel();
    let mut running = Box::pin(p.run(
        a,
        l,
        "opus".try_into().unwrap(),
        x.repo.data.join("claude-tmp").join("run"),
        x.wall.as_ref(),
        stop,
    ));
    tokio::select! {
        _ = &mut running => panic!("reader exited early"),
        () = x.input() => {}
    }
    let path = x.settings();
    assert!(
        path.starts_with(x.repo.data.join("claude-settings")),
        "settings {} not under claude-settings",
        path.display()
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o400
    );
    assert_eq!(
        fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o500
    );
    let settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        settings,
        json!({"autoMemoryEnabled":false,"includeGitInstructions":false,"permissions":{"allow":[]}})
    );
    let held = matches!(x.lease("busy"), Err(Error::Busy));
    tx.send(()).unwrap();
    let end = w(running).await;
    assert!(held);
    assert_eq!(end.outcome.err(), Some(ReviewFailure::Stopped));
    assert!(!path.exists());
    assert!(x.lease("after").is_ok());
    assert!(x.ledger.entries()[0].charge.unwrap().estimated);
}

#[tokio::test]
async fn dropping_the_consumer_leaves_the_lease_with_the_process() {
    let x = World::new().await;
    let p = evidence(&x.repo);
    // Bound even a broken shutdown. Readiness comes from the stdin record.
    x.script(init(), vec![json!({"sleep_ms": 10_000})]);
    let (a, l) = x.start(ticket()).await;
    let (tx, stop) = oneshot::channel();
    let mut running = Box::pin(p.run(
        a,
        l,
        "opus".try_into().unwrap(),
        x.repo.data.join("claude-tmp").join("run"),
        x.wall.as_ref(),
        stop,
    ));
    tokio::select! {
        _ = &mut running => panic!("reader exited early"),
        () = x.input() => {}
    }
    drop(running);
    // The driver cannot have reaped the child on this current-thread runtime yet.
    let held = matches!(x.lease("busy"), Err(Error::Busy));
    drop(tx);
    w(async {
        while x.ledger.entries()[0].charge.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(held);
    assert!(x.lease("after").is_ok());
    assert!(!x.settings().exists());
}

#[tokio::test]
async fn the_scripted_reader_checks_the_evidence_and_answers_the_live_prompt() {
    let x = World::new().await;
    let c = card();
    let mut diff = c["context"]["diff"]["diff"].clone();
    diff["head_sha"] = json!(x.repo.binding.head);
    let issue = json!({"kind":"issue","text":c["payload"]["text"],
        "position":c["payload"]["position"],"uncertainty":"Concurrent refill was not reproduced."});
    let write = |expected: &Value| {
        let script = json!({"checked_review":{"diff":expected,"items":[issue]}});
        fs::write(&x.d.script, script.to_string()).unwrap();
    };
    let mut wrong = diff.clone();
    wrong["head_sha"] = json!(c["context"]["diff"]["diff"]["head_sha"]);
    write(&wrong);
    assert!(x.run(evidence(&x.repo)).await.outcome.is_err());
    write(&diff);
    for _ in 0..2 {
        // Fresh nonce per prompt. The script never receives a copy.
        let review = x.run(evidence(&x.repo)).await.outcome.unwrap();
        assert_eq!(review.findings.len(), 1);
        assert_eq!(json!(review.findings[0].comment), c["payload"]);
    }
    let trace = fs::read_to_string(x.d.log.join("reader")).unwrap();
    assert_eq!(trace, "start\nstart\nchecked\nstart\nchecked\n");
    assert_eq!(fs::read_dir(&x.d.log).unwrap().count(), 1);
}
