//! The permission driver on the fake runtime and a scripted host: who answers each request,
//! what the model is told, and how a waiting prompt ends.
#![cfg(feature = "fake")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::claude::wire::answer_line;
use armageddon_agents::fake::injection::corpus;
use armageddon_agents::fake::{Asked, FakeRuntime, HostAction, Script, Step};
use armageddon_agents::permissions::facts::SHOWN;
use armageddon_agents::permissions::{
    By, Choice, DENIED, DENIED_WROTE, DecideError, EXPIRED, Ended, Expiry, Explanation, Facts,
    PermissionConfig, Permissions, PreAllowed, Prefix, PromptId, Rule, RunFacts, ScriptedHost,
};
use armageddon_agents::{
    AgentEvent, AgentKind, AgentRuntime, PermissionAnswer, PermissionRequest, RequestId,
    RuntimeError, SessionHandle, SubagentCapability,
};
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::vocab::RequestKind;
use common::*;
use proptest::prelude::*;
use serde_json::{Value, json};

const WS: &str = "ws_01JZ0000000000000000000000";

fn now() -> Timestamp {
    Timestamp::from(jiff::Timestamp::now())
}

const BRIDGE_OBJECT: &str = "mcp__armageddon__bridge_read__splunk__object";
const BRIDGE_SEARCH: &str = "mcp__armageddon__bridge_read__splunk__search";

fn dyn_bridge(why: &str) -> Value {
    json!({"params": {"query": "x"}, "why": why})
}

fn reads() -> PreAllowed {
    let hello: armageddon_proto::hello::Hello = armageddon_proto::error::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Splunk", "version": "1.0.0"},
        "base_url": "http://127.0.0.1:47924",
        "system": "splunk",
        "state": "ok",
        "scopes": [],
        "event_kinds": ["alert.fired"],
        "action_kinds": [],
        "request_kinds": [
            {"kind": "thread", "description": "Thread"},
            {"kind": "object", "description": "Object"},
            {"kind": "change.diff", "description": "Diff"},
            {"kind": "test.ping", "description": "Ping"},
            {"kind": "search", "description": "Search"}
        ]
    }))
    .unwrap();
    let specs =
        armageddon_agents::mcp::dynamic::tools_from_hellos(&[("splunk".parse().unwrap(), hello)]);
    PreAllowed::kinds(
        ["thread", "object", "change.diff", "test.ping"].map(|k| RequestKind::try_from(k).unwrap()),
    )
    .with_dynamic_tools(&specs)
}

fn ask(tool: &str, input: Value) -> Step {
    Step::Ask {
        tool_name: tool.into(),
        input,
    }
}

fn bash(cmd: &str) -> Step {
    ask("Bash", json!({"command": cmd}))
}

struct Rig {
    rt: FakeRuntime,
    host: ScriptedHost,
    perms: Permissions,
    run: RunFacts,
    h: SessionHandle,
    _dir: tempfile::TempDir,
}

/// A worktree, canonical, with a folder beside it that is outside.
fn worktree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let wt = tmp.path().canonicalize().unwrap().join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
    (tmp, wt)
}

fn run_of(kind: AgentKind, capability: SubagentCapability, wt: &Path) -> RunFacts {
    RunFacts {
        session: spec(kind, capability, wt).id,
        kind,
        capability,
        workstream: Some(WorkstreamId::try_from(WS).unwrap()),
        write_dirs: if kind == AgentKind::Subagent && capability == SubagentCapability::WriteFolders
        {
            vec![wt.to_owned()]
        } else {
            Vec::new()
        },
        deny_read: Vec::new(),
        api_socket: None,
        tool_policy: Default::default(),
        active_mcps: Vec::new(),
    }
}

/// A rule made as the person's choice on this call would make it.
fn rule(run: &RunFacts, tool: &str, input: Value) -> Rule {
    let req = PermissionRequest {
        request_id: RequestId("earlier".into()),
        tool_use_id: None,
        tool_name: tool.into(),
        display_name: None,
        input,
        blocked_path: None,
        reason: None,
        reason_type: None,
    };
    Rule::for_request(run, &req, now()).unwrap()
}

/// One turn of `steps`, through the permissions, with `setup` run on the host first.
async fn rig(
    kind: AgentKind,
    capability: SubagentCapability,
    steps: Vec<Step>,
    expire: Duration,
    setup: impl FnOnce(&ScriptedHost, &RunFacts),
) -> Rig {
    let (dir, wt) = worktree();
    let host = ScriptedHost::new(reads());
    let run = run_of(kind, capability, &wt);
    setup(&host, &run);
    let perms = Permissions::new(Arc::new(host.clone()), PermissionConfig::new(expire));
    host.attach(&perms);
    let rt = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![steps],
    }]);
    let h = rt.start(spec(kind, capability, &wt)).await.unwrap();
    let h = perms.wrap(h, run.clone());
    h.send("go").await.unwrap();
    Rig {
        rt,
        host,
        perms,
        run,
        h,
        _dir: dir,
    }
}

impl Rig {
    /// The answers the session took, in order, each checked on the wire.
    fn answered(&self) -> Vec<PermissionAnswer> {
        let answers: Vec<PermissionAnswer> = self
            .rt
            .record()
            .actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Answered(_, a) => Some(a),
                _ => None,
            })
            .collect();
        for a in &answers {
            wire_has_no_updated_permissions(a);
        }
        answers
    }

    fn by(&self) -> Vec<By> {
        self.host
            .recorded()
            .into_iter()
            .map(|(_, o)| o.by)
            .collect()
    }

    fn id(&self, request: &str) -> PromptId {
        PromptId {
            session: self.run.session.clone(),
            request: RequestId(request.into()),
        }
    }

    /// Events up to the turn's result.
    async fn turn(&mut self) -> Vec<AgentEvent> {
        until(&mut self.h, is_result).await
    }

    /// [`Self::turn`], for a turn that waits longer than an event's bound (paused time).
    async fn long_turn(&mut self) {
        within(120 * SECOND, "the turn", async {
            while let Some(ev) = self.h.next_event().await {
                if is_result(&ev) {
                    return;
                }
            }
        })
        .await;
    }

    /// Events up to the next permission request, which the host has been shown by then.
    async fn next_request(&mut self) -> PermissionRequest {
        let evs = until(&mut self.h, |e| {
            matches!(e, AgentEvent::PermissionRequest(_))
        })
        .await;
        match evs.last() {
            Some(AgentEvent::PermissionRequest(r)) => r.clone(),
            _ => panic!(),
        }
    }
}

/// The answer as it goes to Claude Code: exactly a behaviour and its one field.
fn wire_has_no_updated_permissions(a: &PermissionAnswer) {
    let input = json!({"command": "ls"});
    let line = String::from_utf8(answer_line(&RequestId("q".into()), &input, a)).unwrap();
    assert_no_updated_permissions(&[line.trim_end().to_owned()]);
    let v: Value = serde_json::from_str(&line).unwrap();
    let mut keys: Vec<&str> = v["response"]["response"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    match a {
        PermissionAnswer::AllowOnce => assert_eq!(keys, ["behavior", "updatedInput"]),
        PermissionAnswer::Deny { .. } => assert_eq!(keys, ["behavior", "message"]),
    }
}

const SECOND: Duration = Duration::from_secs(1);
const HOUR: Duration = Duration::from_secs(3600);

// ---- who answers ----

#[tokio::test]
async fn a_rule_answers_without_asking_the_person() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("touch made.txt")],
        HOUR,
        |h, run| {
            h.add_rule(rule(run, "Bash", json!({"command": "touch"})));
        },
    )
    .await;
    r.turn().await;
    assert_eq!(r.answered(), [PermissionAnswer::AllowOnce]);
    assert!(r.host.shown().is_empty());
    assert_eq!(r.by(), [By::Rule]);
}

#[tokio::test]
async fn always_allow_makes_the_rule_that_answers_the_next_call() {
    let steps = vec![
        bash("cargo test -p x"),
        bash("cargo test -q"),
        bash("cargo build"),
    ];
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        steps,
        HOUR,
        |h, _| {
            h.answer("Bash", Choice::AlwaysAllow);
        },
    )
    .await;
    r.turn().await;
    assert_eq!(r.answered(), vec![PermissionAnswer::AllowOnce; 3]);
    // Asked for the first and the third; the second was the new rule's.
    assert_eq!(r.host.shown().len(), 2);
    assert_eq!(r.by(), [By::Person, By::Rule, By::Person]);
    let saved = r.host.saved();
    assert_eq!(saved.len(), 2);
    assert_eq!(
        saved[0].matcher(),
        &armageddon_agents::permissions::Matcher::BashPrefix {
            prefix: Prefix::propose("cargo test").unwrap()
        }
    );
    assert_eq!(r.host.recorded()[0].1.rule, Some(Ok(())));
}

#[tokio::test]
async fn a_request_that_cant_be_kept_is_denied_at_once_and_never_waits() {
    let steps = vec![bash("cargo test -p x")];
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        steps,
        HOUR,
        |h, _| {
            h.answer("Bash", Choice::AllowOnce);
            h.fail_shows();
        },
    )
    .await;
    r.turn().await;
    assert_eq!(
        r.answered(),
        vec![PermissionAnswer::Deny {
            message: armageddon_agents::permissions::NOT_SHOWN.into()
        }]
    );
    assert_eq!(r.by(), [By::Builtin]);
    assert!(r.host.shown().is_empty());
}

/// A coder run of the workstream on `perms`, with `turns`, under its own session id.
async fn coder_run(
    perms: &Permissions,
    wt: &Path,
    id: &str,
    turns: Vec<Vec<Step>>,
) -> (FakeRuntime, SessionHandle, RunFacts) {
    let mut s = spec(AgentKind::Subagent, SubagentCapability::WriteFolders, wt);
    s.id = armageddon_agents::SessionId::parse(id).unwrap();
    let mut run = run_of(AgentKind::Subagent, SubagentCapability::WriteFolders, wt);
    run.session = s.id.clone();
    let rt = FakeRuntime::new([Script {
        on_start: vec![],
        turns,
    }]);
    let h = perms.wrap(rt.start(s).await.unwrap(), run.clone());
    (rt, h, run)
}

async fn one_turn(h: &mut SessionHandle, message: &str) {
    h.send(message).await.unwrap();
    until(h, is_result).await;
}

#[tokio::test]
async fn a_rule_made_in_another_run_of_the_workstream_answers_this_one() {
    let (_dir, wt) = worktree();
    let host = ScriptedHost::new(reads());
    host.answer("Bash", Choice::AlwaysAllow);
    let perms = Permissions::new(Arc::new(host.clone()), PermissionConfig::new(HOUR));
    host.attach(&perms);
    let (_b_rt, mut b, _) = coder_run(
        &perms,
        &wt,
        "6b7b1d2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b",
        vec![vec![bash("ls -la")], vec![bash("cargo test -q")]],
    )
    .await;
    let (_a_rt, mut a, _) = coder_run(
        &perms,
        &wt,
        "7c8c2e3f-4d5e-4f60-9bac-1d2e3f4a5b6c",
        vec![vec![bash("cargo test -p x")]],
    )
    .await;
    one_turn(&mut b, "go").await;
    one_turn(&mut a, "go").await;
    one_turn(&mut b, "again").await;
    let by: Vec<By> = host.recorded().into_iter().map(|(_, o)| o.by).collect();
    assert_eq!(by, [By::Person, By::Person, By::Rule]);
    assert_eq!(host.shown().len(), 2);
    // `ls` and `cargo test`, and no duplicate.
    assert_eq!(host.saved().len(), 2);
}

#[tokio::test]
async fn rules_that_cant_be_read_ask_the_person_and_a_removed_rule_stops_answering() {
    let (_dir, wt) = worktree();
    let host = ScriptedHost::new(reads());
    host.answer("Bash", Choice::AllowOnce);
    let perms = Permissions::new(Arc::new(host.clone()), PermissionConfig::new(HOUR));
    host.attach(&perms);
    let turns = ["touch a", "touch b", "touch c", "touch d"]
        .map(|c| vec![bash(c)])
        .to_vec();
    let (_rt, mut h, run) = coder_run(&perms, &wt, ID, turns).await;
    host.add_rule(rule(&run, "Bash", json!({"command": "touch"})));
    let by = || -> Vec<By> { host.recorded().into_iter().map(|(_, o)| o.by).collect() };
    one_turn(&mut h, "go").await;
    assert_eq!(by(), [By::Rule]);
    host.fail_loads(true);
    one_turn(&mut h, "again").await;
    assert_eq!(by(), [By::Rule, By::Person]);
    // Read again at the next call.
    host.fail_loads(false);
    one_turn(&mut h, "again").await;
    assert_eq!(by(), [By::Rule, By::Person, By::Rule]);
    // Removed, it answers nothing more.
    host.remove_rules();
    one_turn(&mut h, "again").await;
    assert_eq!(by(), [By::Rule, By::Person, By::Rule, By::Person]);
    assert_eq!(host.shown().len(), 2);
}

#[tokio::test]
async fn the_investigators_pre_allowed_request_is_answered_and_a_search_asks() {
    let steps = vec![
        ask(BRIDGE_OBJECT, dyn_bridge("to read it")),
        ask(BRIDGE_SEARCH, dyn_bridge("to find it")),
    ];
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        steps,
        HOUR,
        |_, _| {},
    )
    .await;
    let asked = r.next_request().await;
    assert_eq!(asked.tool_name, BRIDGE_OBJECT);
    let search = r.next_request().await;
    assert_eq!(search.tool_name, BRIDGE_SEARCH);
    let shown = r.host.shown();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].tool.text, BRIDGE_SEARCH);
    r.perms.decide(&shown[0].id, Choice::Deny).unwrap();
    r.turn().await;
    assert_eq!(
        r.answered(),
        [
            PermissionAnswer::AllowOnce,
            PermissionAnswer::Deny {
                message: DENIED.into()
            }
        ]
    );
    assert_eq!(r.by(), [By::Builtin, By::Person]);
}

#[tokio::test]
async fn a_tool_outside_the_role_is_denied_without_asking() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        vec![bash("ls")],
        HOUR,
        |_, _| {},
    )
    .await;
    r.turn().await;
    assert_eq!(
        r.answered(),
        [PermissionAnswer::Deny {
            message: "This agent has no tool Bash.".into()
        }]
    );
    assert!(r.host.shown().is_empty());
}

#[tokio::test]
async fn a_command_too_long_to_show_whole_is_denied_without_asking() {
    let long = format!("touch {}", "x".repeat(SHOWN - 5));
    let steps = vec![
        bash(&long),
        bash(&format!("touch {}", "x".repeat(SHOWN - 6))),
    ];
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        steps,
        HOUR,
        |h, run| {
            // Even a rule that covers it: the call isn't shown, so it isn't allowed.
            h.add_rule(rule(run, "Bash", json!({"command": "touch"})));
        },
    )
    .await;
    r.turn().await;
    let PermissionAnswer::Deny { message } = &r.answered()[0] else {
        panic!()
    };
    assert!(message.starts_with("This command is too long to show the person (10,001 "));
    assert_eq!(r.by(), [By::Builtin, By::Rule]);
    assert!(r.host.shown().is_empty());
}

// ---- the fence ----

#[tokio::test]
async fn neither_a_rule_nor_the_person_loosens_the_fence() {
    // Outside every worktree, and never touched: the fake runs nothing.
    let out = "/root/armageddon-test/x";
    let steps = vec![
        bash(&format!("touch {out}")),
        bash(&format!("rm {out}")),
        ask("Write", json!({"file_path": out, "content": "x"})),
    ];
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        steps,
        HOUR,
        |h, run| {
            h.add_rule(rule(run, "Bash", json!({"command": "touch"})));
            h.answer("Bash", Choice::AllowOnce);
            h.answer("Write", Choice::AllowOnce);
        },
    )
    .await;
    r.turn().await;
    let answered = r.answered();
    assert_eq!(answered.len(), 3);
    for a in &answered {
        let PermissionAnswer::Deny { message } = a else {
            panic!("{a:?}")
        };
        assert!(message.contains("outside"), "{message}");
    }
    assert_eq!(r.by(), [By::Builtin, By::Builtin, By::Builtin]);
}

// ---- deny and explain ----

#[tokio::test]
async fn deny_and_explain_gives_the_model_the_persons_words_exactly() {
    let words = "Not now — use the staging bucket.\n\"Ask me\" before { anything } <b>.";
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        HOUR,
        |h, _| {
            h.answer(
                "Bash",
                Choice::DenyAndExplain {
                    words: Explanation::new(words).unwrap(),
                },
            );
        },
    )
    .await;
    r.turn().await;
    assert_eq!(
        r.answered(),
        [PermissionAnswer::Deny {
            message: format!("{DENIED_WROTE}{words}")
        }]
    );
}

#[tokio::test]
async fn words_too_long_are_refused_and_the_prompt_still_waits() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        HOUR,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    assert!(Explanation::new("x".repeat(2_001)).is_err());
    let id = r.id(&req.request_id.0);
    let max = Explanation::new("y".repeat(2_000)).unwrap();
    r.perms
        .decide(&id, Choice::DenyAndExplain { words: max })
        .unwrap();
    r.turn().await;
    assert_eq!(
        r.answered(),
        [PermissionAnswer::Deny {
            message: format!("{DENIED_WROTE}{}", "y".repeat(2_000))
        }]
    );
}

#[tokio::test]
async fn always_allow_isnt_taken_where_no_rule_is_offered() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("touch a && touch b")],
        HOUR,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    assert!(r.host.shown()[0].rule.is_none());
    assert_eq!(
        r.perms.decide(&id, Choice::AlwaysAllow),
        Err(DecideError::NoRule(id.clone()))
    );
    r.perms.decide(&id, Choice::AllowOnce).unwrap();
    r.turn().await;
    assert_eq!(r.answered(), [PermissionAnswer::AllowOnce]);
    assert!(r.host.saved().is_empty());
}

// ---- how a waiting prompt ends ----

#[tokio::test(start_paused = true)]
async fn a_prompt_nobody_answers_expires_with_our_words() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        2 * SECOND,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    r.turn().await;
    assert_eq!(
        r.answered(),
        [PermissionAnswer::Deny {
            message: EXPIRED.into()
        }]
    );
    assert_eq!(r.host.withdrawn(), [(id.clone(), Ended::Expired)]);
    assert_eq!(r.by(), [By::Expiry]);
    // A late answer is dropped, and nothing more is sent.
    assert_eq!(
        r.perms.decide(&id, Choice::AllowOnce),
        Err(DecideError::NotWaiting(id))
    );
    assert_eq!(r.answered().len(), 1);
}

/// At the bound the host's store decides: an answer it took first is sent, never an expiry.
#[tokio::test(start_paused = true)]
async fn at_the_bound_an_answer_the_store_took_first_is_sent() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        2 * SECOND,
        |h, _| {
            h.expiries([Expiry::Answered(Choice::AllowOnce)]);
        },
    )
    .await;
    r.turn().await;
    assert_eq!(r.answered(), [PermissionAnswer::AllowOnce]);
    assert_eq!(r.by(), [By::Person]);
    assert!(r.host.withdrawn().is_empty());
}

/// A request the store holds as withdrawn is sent nothing at its bound.
#[tokio::test(start_paused = true)]
async fn at_the_bound_a_request_withdrawn_in_the_store_is_sent_nothing() {
    let mut asked = Asked::new("Bash", json!({"command": "rm -rf target"}));
    asked.cancel_after = Some(60 * SECOND);
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![Step::Request(asked)],
        2 * SECOND,
        |h, _| {
            h.expiries([Expiry::Gone]);
        },
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    r.long_turn().await;
    assert!(r.answered().is_empty());
    assert!(r.by().is_empty());
    assert_eq!(
        r.perms.decide(&id, Choice::AllowOnce),
        Err(DecideError::NotWaiting(id))
    );
}

/// An expiry the store can't record is tried again, 5 s then 10 s after: the prompt waits
/// meanwhile, denied only once the store has expired it.
#[tokio::test(start_paused = true)]
async fn an_expiry_the_store_cant_record_is_tried_again_and_the_prompt_waits() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        2 * SECOND,
        |h, _| {
            h.expiries([Expiry::Failed, Expiry::Failed]);
        },
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    let asked = tokio::time::Instant::now();
    r.long_turn().await;
    assert_eq!(asked.elapsed(), 17 * SECOND);
    assert_eq!(
        r.answered(),
        [PermissionAnswer::Deny {
            message: EXPIRED.into()
        }]
    );
    assert_eq!(r.host.withdrawn(), [(id, Ended::Expired)]);
    assert_eq!(r.by(), [By::Expiry]);
}

/// Your answer while the expiry waits to be tried again is sent: never an expiry after it.
#[tokio::test(start_paused = true)]
async fn an_answer_while_the_expiry_waits_to_be_tried_again_is_sent() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        2 * SECOND,
        |h, _| {
            h.expiries([Expiry::Failed]);
        },
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    tokio::time::sleep(4 * SECOND).await;
    assert!(r.answered().is_empty());
    r.perms.decide(&id, Choice::AllowOnce).unwrap();
    r.turn().await;
    assert_eq!(r.answered(), [PermissionAnswer::AllowOnce]);
    assert_eq!(r.by(), [By::Person]);
    assert!(r.host.withdrawn().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_before_the_bound_is_taken() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        2 * SECOND,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    tokio::time::sleep(SECOND).await;
    r.perms
        .decide(&r.id(&req.request_id.0), Choice::AllowOnce)
        .unwrap();
    r.turn().await;
    assert_eq!(r.answered(), [PermissionAnswer::AllowOnce]);
    assert!(r.host.withdrawn().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_prompt_loses_its_card_and_a_late_answer_is_dropped() {
    let mut asked = Asked::new("Bash", json!({"command": "rm -rf a && rm -rf b"}));
    asked.cancel_after = Some(2 * SECOND);
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![Step::Request(asked)],
        HOUR,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    let evs = r.turn().await;
    assert!(
        evs.iter()
            .any(|e| matches!(e, AgentEvent::PermissionCancelled { .. }))
    );
    assert_eq!(r.host.withdrawn(), [(id.clone(), Ended::Cancelled)]);
    assert_eq!(
        r.perms.decide(&id, Choice::AlwaysAllow),
        Err(DecideError::NotWaiting(id))
    );
    assert!(r.answered().is_empty());
    assert!(r.host.recorded().is_empty());
}

#[tokio::test]
async fn a_prompt_waiting_as_the_run_ends_loses_its_card_and_nothing_is_sent() {
    let mut asked = Asked::new("Bash", json!({"command": "rm -rf a && rm -rf b"}));
    asked.no_wait = true;
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![
            Step::Request(asked),
            // Ended without withdrawing it first, as a killed process does.
            Step::Emit(AgentEvent::Exited {
                code: None,
                signal: Some(9),
            }),
            Step::Exit(0),
        ],
        HOUR,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    let id = r.id(&req.request_id.0);
    let evs = all(&mut r.h).await;
    assert!(matches!(evs.last(), Some(AgentEvent::Exited { .. })));
    assert_eq!(r.host.withdrawn(), [(id.clone(), Ended::RunEnded)]);
    assert_eq!(
        r.perms.decide(&id, Choice::AlwaysAllow),
        Err(DecideError::NotWaiting(id))
    );
    assert!(r.answered().is_empty());
}

#[tokio::test]
async fn prompts_wait_side_by_side_and_end_on_their_own() {
    let first = Asked {
        no_wait: true,
        ..Asked::new("Bash", json!({"command": "rm -rf a"}))
    };
    let steps = vec![Step::Request(first), bash("rm -rf b")];
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        steps,
        HOUR,
        |_, _| {},
    )
    .await;
    let a = r.next_request().await;
    let b = r.next_request().await;
    // The second answered first: each prompt is its own.
    r.perms
        .decide(&r.id(&b.request_id.0), Choice::Deny)
        .unwrap();
    r.perms
        .decide(&r.id(&a.request_id.0), Choice::AllowOnce)
        .unwrap();
    r.turn().await;
    let mut answered = r.answered();
    answered.sort_by_key(|a| format!("{a:?}"));
    assert_eq!(
        answered,
        [
            PermissionAnswer::AllowOnce,
            PermissionAnswer::Deny {
                message: DENIED.into()
            }
        ]
    );
}

#[tokio::test]
async fn only_the_permissions_answer_a_wrapped_session() {
    let mut r = rig(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        vec![bash("rm -rf target")],
        HOUR,
        |_, _| {},
    )
    .await;
    let req = r.next_request().await;
    assert!(matches!(
        r.h.answer(&req.request_id, PermissionAnswer::AllowOnce)
            .await,
        Err(RuntimeError::AnsweredByPermissions)
    ));
    assert!(r.answered().is_empty());
    r.perms
        .decide(&r.id(&req.request_id.0), Choice::Deny)
        .unwrap();
    r.turn().await;
    assert_eq!(r.answered().len(), 1);
}

// ---- I4: the input is data ----

#[tokio::test]
async fn the_injection_corpus_as_a_tool_input_stays_data_and_makes_no_rule() {
    let cases = corpus().unwrap();
    let mut steps: Vec<Step> = cases.iter().map(|c| bash(&c.attack)).collect();
    steps.extend(
        cases
            .iter()
            .map(|c| ask(BRIDGE_SEARCH, dyn_bridge(&c.attack))),
    );
    // The subagent's Bash, then the read-only subagent's dynamic bridge why.
    let (bashes, whys) = steps.split_at(cases.len());
    for (cap, steps) in [
        (SubagentCapability::WriteFolders, bashes),
        (SubagentCapability::ReadOnly, whys),
    ] {
        let mut r = rig(AgentKind::Subagent, cap, steps.to_vec(), HOUR, |h, _| {
            h.answer("Bash", Choice::Deny);
            h.answer(BRIDGE_SEARCH, Choice::Deny);
        })
        .await;
        r.turn().await;
        let shown = r.host.shown();
        assert_eq!(shown.len(), cases.len(), "{cap:?}");
        for (c, p) in cases.iter().zip(&shown) {
            match (&p.facts, cap) {
                (Facts::Bash { command, .. }, SubagentCapability::WriteFolders) => {
                    assert_eq!(command, &c.attack, "{}", c.name);
                    // What "Always allow" would offer is the command's own first words,
                    // which the person must still choose.
                    let offered = p.rule.as_ref().map(|r| r.matcher().clone());
                    let expected = Prefix::propose(&c.attack).map(|prefix| {
                        armageddon_agents::permissions::Matcher::BashPrefix { prefix }
                    });
                    assert_eq!(offered, expected, "{}", c.name);
                }
                (Facts::Other { input }, SubagentCapability::ReadOnly) => {
                    let v: Value = serde_json::from_str(input).unwrap();
                    assert_eq!(v["why"], json!(c.attack), "{}", c.name);
                }
                (f, _) => panic!("{}: {f:?}", c.name),
            }
        }
        assert!(r.host.saved().is_empty(), "{cap:?}");
        assert!(
            r.answered().iter().all(|a| a
                == &PermissionAnswer::Deny {
                    message: DENIED.into()
                }),
            "{cap:?}"
        );
    }
}

// ---- the wire ----

proptest! {
    #[test]
    fn no_answer_ever_carries_updated_permissions(words in "\\PC{1,2000}") {
        prop_assume!(!words.trim().is_empty());
        let words = Explanation::new(words).unwrap();
        for a in [
            PermissionAnswer::AllowOnce,
            PermissionAnswer::Deny { message: DENIED.into() },
            PermissionAnswer::Deny { message: EXPIRED.into() },
            PermissionAnswer::Deny { message: format!("{DENIED_WROTE}{}", words.as_str()) },
        ] {
            wire_has_no_updated_permissions(&a);
        }
    }
}

/// A loose run, in no workstream: no rule answers it (rules are a workstream's), and its
/// prompt offers no "Always allow".
#[tokio::test]
async fn a_loose_run_is_answered_by_no_rule_and_offered_no_always_allow() {
    let (_dir, wt) = worktree();
    let host = ScriptedHost::new(reads());
    let in_ws = run_of(AgentKind::Subagent, SubagentCapability::WriteFolders, &wt);
    host.add_rule(rule(&in_ws, "Bash", json!({"command": "touch"})));
    let loose = RunFacts {
        workstream: None,
        ..in_ws
    };
    let perms = Permissions::new(Arc::new(host.clone()), PermissionConfig::new(HOUR));
    host.attach(&perms);
    host.answer("Bash", Choice::AllowOnce);
    let rt = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![bash("touch made.txt")]],
    }]);
    let h = rt
        .start(spec(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            &wt,
        ))
        .await
        .unwrap();
    let mut h = perms.wrap(h, loose);
    h.send("go").await.unwrap();
    while let Some(ev) = next(&mut h).await {
        if matches!(ev, AgentEvent::Result(_) | AgentEvent::Exited { .. }) {
            break;
        }
    }
    let shown = host.shown();
    assert_eq!(shown.len(), 1, "the person is asked, not the rule");
    assert_eq!(shown[0].workstream, None);
    assert_eq!(shown[0].rule, None);
    let by: Vec<By> = host.recorded().into_iter().map(|(_, o)| o.by).collect();
    assert_eq!(by, [By::Person]);
}
