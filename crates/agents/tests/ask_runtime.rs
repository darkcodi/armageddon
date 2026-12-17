//! Ask against the ordinary session driver with a private scripted child.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_agents::{
    Role,
    claude::ClaudeRuntime,
    fake::ManualWall,
    governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger},
    host::{
        AskAdapter, AssistantFinish, AssistantOutcome, AssistantPreview, Backoff, Host, HostError,
        HostSessionId, HostStore, Parts, PermissionParts, Reasked, RunOutcome, SessionRecord, Turn,
        memory::{FakeLauncher, FakeRequests, FakeTools, MemoryStore},
    },
    mcp::RunRef,
    permissions::{PermissionConfig, PreAllowed},
    playbook::ask::Walkthrough,
};
use armageddon_proto::local_api::agents::{
    Failure, SessionState,
    assistant::{Ask, AskCitation, AskDetail, AskReceipt, AskSelection, AskTurn, StepKind},
    settings::RoleSettings,
    transcript::EntryWhat,
};
use common::{Dirs, fake_claude, w};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::{borrow::Cow, sync::Arc, time::Duration};

fn mask(text: &str) -> Cow<'_, str> {
    if text.contains("PRIVATE") {
        text.replace("PRIVATE", "***").into()
    } else {
        text.into()
    }
}

fn question(key: &str, previous: Option<&HostSessionId>) -> Ask {
    Ask {
        key: key.try_into().unwrap(),
        expected_session: previous.cloned(),
        turn: AskTurn::Question {
            text: format!("Question {key} PRIVATE"),
            selection: AskSelection::None,
        },
    }
}

fn script(steps: Vec<Value>) -> Value {
    json!({"panel":true,"on_start":[{"emit":{"type":"system","subtype":"init","model":"reported","session_id":"$SESSION","tools":[],"mcp_servers":[]}}],"turns":[steps]})
}

fn delta(text: &str) -> Value {
    json!({"emit":{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":text}}}})
}

fn good() -> Value {
    script(vec![
        delta("{\"text\":"),
        delta("\"First.\"}\n"),
        delta("{\"text\":\"Second.\"}\n"),
        json!({"emit":{"type":"assistant","message":{"content":[{"type":"text","text":"PRIVATE"}]}}}),
        json!({"emit":{"type":"result","subtype":"success","session_id":"$SESSION","total_cost_usd":0.01,
          "result":"{\"text\":\"Final.\"}\n{\"turn\":\"$TURN\",\"citations\":[\"$SOURCE\"]}"}}),
    ])
}

fn source() -> AskCitation {
    AskCitation::Workstream {
        id: "ws_01JFW0000000000000000PAY42".try_into().unwrap(),
    }
}

struct World {
    host: Host,
    store: MemoryStore,
    ledger: MemoryLedger,
    launcher: Arc<FakeLauncher>,
    tools: Arc<FakeTools>,
    adapter: AskAdapter,
    _held: Option<armageddon_agents::governor::Permit>,
}

async fn open(d: &Dirs, store: MemoryStore, slots: u32) -> World {
    let wall = Arc::new(ManualWall::new(
        "2027-01-10T11:00:00Z".parse().unwrap(),
        TimeZone::UTC,
    ));
    let ledger = MemoryLedger::default();
    let limits = Limits::new(Limit::new(4)).with(Role::Assistant, Limit::new(slots.max(1)));
    let gov = Governor::open(limits, Arc::new(ledger.clone()), wall.clone())
        .await
        .unwrap();
    let held = if slots == 0 {
        Some(gov.permit(Role::Assistant, None).await.unwrap())
    } else {
        None
    };
    let launcher = Arc::new(FakeLauncher::new(&d.work));
    let tools = Arc::new(FakeTools::new(store.clone()));
    let runtime =
        ClaudeRuntime::new(fake_claude(), d.parent_env()).with_grace(Duration::from_millis(100));
    let parts = Parts {
        store: Arc::new(store.clone()),
        runtime: Arc::new(GovernedRuntime::new(runtime, gov)),
        launcher: launcher.clone(),
        wall,
        tools: tools.clone(),
        requests: Arc::new(FakeRequests::new(Reasked::Lost)),
        permissions: PermissionParts {
            config: PermissionConfig::new(Duration::from_secs(60)),
            pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
            backoff: Backoff {
                first: Duration::from_millis(5),
                most: Duration::from_millis(50),
            },
        },
    };
    store.assistant_evidence(
        br#"{"source":0,"data":"PRIVATE"}"#.to_vec(),
        vec![source()],
        None,
    );
    let host=w(Host::open_with_settings(parts,Arc::new(|role|{
        assert_eq!(role,Role::Assistant);
        Some(serde_json::from_value::<RoleSettings>(json!({"role":"assistant","model":"chosen","at_once":1,"per_run_micros":250000})).unwrap())
    }))).await.unwrap();
    World {
        host,
        store,
        ledger,
        launcher,
        tools,
        _held: held,
        adapter: AskAdapter::new(d.work.clone(), mask),
    }
}

impl World {
    async fn ask(&self, q: Ask) -> Result<AskReceipt, HostError> {
        w(self.host.submit_assistant(q, self.adapter.clone())).await
    }
    async fn rest(&self, id: &HostSessionId) -> SessionRecord {
        w(async {
            while self.host.tasks() != (0, 0) {
                tokio::task::yield_now().await;
            }
        })
        .await;
        self.store.record(id).unwrap()
    }
    async fn blocked(&self, id: &HostSessionId) {
        for result in [
            self.host.message(id, "go").await,
            self.host.retry(id).await,
            self.host.more(id, Turn::more("again"), 3).await,
            self.host.open_live(id).await.map(drop),
        ] {
            assert!(matches!(result, Err(HostError::Conflict(_))));
        }
    }
}

#[tokio::test]
async fn one_receipt_one_driver_one_words_entry_and_a_true_follow_up() {
    let d = Dirs::new(&good());
    let x = open(&d, MemoryStore::default(), 1).await;
    let (reached, go) = x.store.hold_next("preview_assistant");
    let request = question("first", None);
    let r = x.ask(request.clone()).await.unwrap();
    let id = &r.session;
    assert_eq!(r.entry.n, 1);
    assert_eq!(
        r.entry.what,
        EntryWhat::You {
            text: "Question first PRIVATE".into()
        }
    );
    w(reached.notified()).await;
    assert_eq!(x.store.entries(id), std::slice::from_ref(&r.entry));
    assert_eq!(x.store.calls_at("preview_assistant").len(), 0);
    go.notify_one();
    let record = x.rest(id).await;
    assert_eq!(record.state, SessionState::Idle);
    assert_eq!(record.model, "reported");
    assert_eq!(record.cost_micros, Some(10000));
    assert!(record.queued_turn.is_none() && record.setup.first.text.is_empty());
    assert!(record.is_panel());
    assert_eq!(
        x.store.entries(id)[1].what,
        EntryWhat::Words {
            text: "Final.".into()
        }
    );
    assert_eq!(x.store.calls_at("preview_assistant").len(), 2);
    assert_eq!(
        x.store.assistant_details()[1],
        AskDetail::Answer {
            n: 2,
            question_n: 1,
            citations: vec![source()],
            steps: vec![]
        }
    );
    let args = d.argv();
    assert!(
        args.windows(2)
            .any(|w| w == ["--session-id", record.claude.as_str()])
    );
    assert!(args.windows(2).any(|w| w == ["--model", "chosen"]));
    assert!(args.windows(2).any(|w| w == ["--max-budget-usd", "0.25"]));
    assert_eq!(x.ledger.entries()[0].reservation.most, Some(250000));
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 10000);
    let first = d.stdin();
    assert_eq!(first.len(), 1);
    assert!(!first[0].contains("PRIVATE"));
    assert!(first[0].contains("Question first ***"));
    assert_eq!(x.ask(request).await.unwrap(), r);
    assert!(x.ask(question("other", None)).await.is_err());
    x.blocked(id).await;
    let follow = x.ask(question("second", Some(id))).await.unwrap();
    assert_eq!(follow.entry.n, 3);
    assert_eq!(x.rest(id).await.state, SessionState::Idle);
    let args2 = d.argv();
    assert!(
        args2
            .windows(2)
            .any(|w| w == ["--resume", record.claude.as_str()])
    );
    for args in [args, args2] {
        assert!(args.windows(2).any(|w| w == ["--tools", ""]));
        for flag in [
            "--restricted",
            "--disable-slash-commands",
            "--strict-mcp-config",
            "--include-partial-messages",
        ] {
            assert!(args.iter().any(|s| s == flag));
        }
        for bad in [
            "--mcp-config",
            "--no-session-persistence",
            "Question",
            "PRIVATE",
            "armctl",
        ] {
            assert!(!args.join(" ").contains(bad));
        }
    }
    let input = d.stdin();
    assert_eq!(input.len(), 2);
    assert!(!input[1].contains("Question first"));
    assert!(input[1].contains("Question second"));
    assert_eq!(x.store.runs().len(), 2);
    assert_eq!(x.ledger.entries().len(), 2);
    assert!(x.launcher.launched().is_empty() && x.tools.calls().is_empty());
    assert!(x.store.asks().is_empty() && x.store.cards().is_empty());
    w(x.host.close()).await;
}

#[tokio::test]
async fn caller_loss_during_acceptance_races_replay_and_rejects_overlap() {
    let d = Dirs::new(&good());
    let x = open(&d, MemoryStore::default(), 0).await;
    let (reached, go) = x.store.hold_next("submit_assistant");
    let h = x.host.clone();
    let adapter = x.adapter.clone();
    let submit =
        tokio::spawn(async move { h.submit_assistant(question("lost", None), adapter).await });
    w(reached.notified()).await;
    submit.abort();
    go.notify_one();
    let q = question("lost", None);
    let (a, b) = tokio::join!(x.ask(q.clone()), x.ask(q.clone()));
    let receipt = a.unwrap();
    assert_eq!(b.unwrap(), receipt);
    let id = &receipt.session;
    x.blocked(id).await;
    let mut altered = q.clone();
    altered.expected_session = Some(id.clone());
    assert!(x.ask(altered).await.is_err());
    assert!(x.ask(question("another", Some(id))).await.is_err());
    assert_eq!(x.store.entries(id).len(), 1);
    let r = x.store.record(id).unwrap();
    assert!(!format!("{r:?}").contains(&r.queued_turn.as_ref().unwrap().text));
    assert!(x.host.start(r.setup).await.is_err());
    w(x.host.stop(id)).await.unwrap();
    assert_eq!(x.rest(id).await.state, SessionState::Stopped);
    assert_eq!(x.ask(q).await.unwrap(), receipt);
    assert!(x.store.runs().is_empty() && d.stdin().is_empty());
    w(x.host.close()).await;
}

#[tokio::test]
async fn only_a_proven_unstarted_turn_can_restart() {
    let d = Dirs::new(&good());
    let x = open(&d, MemoryStore::default(), 0).await;
    let q = question("queued", None);
    let r = x.ask(q.clone()).await.unwrap();
    let id = &r.session;
    w(x.host.close()).await;
    let interrupted = x.store.copy();
    let corrupt = x.store.copy();
    let mut rec = corrupt.record(id).unwrap();
    rec.queued_turn.as_mut().unwrap().text.push('!');
    corrupt.seed(rec);
    let y = open(&d, corrupt, 1).await;
    assert!(matches!(
        y.rest(id).await.state,
        SessionState::Failed {
            why: Failure::Interrupted,
            retry: false
        }
    ));
    assert!(d.stdin().is_empty());
    w(y.host.close()).await;

    interrupted
        .start_run(id.clone(), RunRef("already-open".into()), r.entry.at)
        .await
        .unwrap();
    let y = open(&d, interrupted, 1).await;
    assert!(matches!(
        y.rest(id).await.state,
        SessionState::Failed {
            why: Failure::Interrupted,
            retry: false
        }
    ));
    assert_eq!(y.store.runs()[0].outcome, Some(RunOutcome::Interrupted));
    assert_eq!(y.ask(q.clone()).await.unwrap(), r);
    assert!(d.stdin().is_empty());
    let calls = y.store.calls();
    let last = |name: &str| calls.iter().rposition(|s| *s == name).unwrap();
    assert!(last("finish_assistant") < last("interrupt_runs"));
    w(y.host.close()).await;

    let z = open(&d, x.store.copy(), 1).await;
    assert_eq!(z.rest(id).await.state, SessionState::Idle);
    assert_eq!(z.ask(q).await.unwrap(), r);
    assert_eq!(z.store.runs().len(), 1);
    assert_eq!(d.stdin().len(), 1);
    w(z.host.close()).await;
}

#[tokio::test]
async fn stop_and_restart_preserve_partial_words_without_metadata_or_resend() {
    let d = Dirs::new(&script(vec![
        delta("{\"text\":\"Kept.\"}\n"),
        json!({"await":"interrupt"}),
    ]));
    let x = open(&d, MemoryStore::default(), 1).await;
    let q = question("partial", None);
    let r = x.ask(q.clone()).await.unwrap();
    let id = &r.session;
    w(async {
        while x.store.entries(id).len() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let pending = x.store.pending_assistant().await.unwrap().unwrap();
    assert_eq!(pending.words_n, Some(2));
    let cut = x.store.copy();
    x.blocked(id).await;
    assert_eq!(x.ask(q.clone()).await.unwrap(), r);
    let wrong = AssistantPreview {
        session: id.clone(),
        question_n: 1,
        words_n: Some(2),
        run: RunRef("wrong".into()),
        at: r.entry.at,
        text: "wrong".into(),
    };
    assert!(x.store.preview_assistant(wrong).await.is_err());
    for (question_n, words_n) in [(3, Some(2)), (1, None), (1, Some(4))] {
        let mut record = pending.session.clone();
        record.state = SessionState::Idle;
        record.running_since = None;
        let stale = AssistantFinish {
            session: id.clone(),
            question_n,
            words_n,
            run: pending.run.clone(),
            record,
            at: r.entry.at,
            outcome: AssistantOutcome::Answer {
                text: "stale".into(),
                citations: vec![],
                steps: vec![],
            },
        };
        assert!(x.store.finish_assistant(stale).await.is_err());
    }
    assert_eq!(
        x.store.entries(id)[1].what,
        EntryWhat::Words {
            text: "Kept.".into()
        }
    );
    w(x.host.stop(id)).await.unwrap();
    assert_eq!(x.rest(id).await.state, SessionState::Stopped);
    assert_eq!(x.store.runs()[0].outcome, Some(RunOutcome::Stopped));
    assert!(x.ledger.entries()[0].charge.is_some());
    assert_eq!(x.store.assistant_details().len(), 1);
    w(x.host.close()).await;

    let before = d.stdin();
    let y = open(&d, cut, 1).await;
    assert_eq!(y.store.runs()[0].outcome, Some(RunOutcome::Interrupted));
    assert_eq!(y.store.assistant_details().len(), 1);
    assert_eq!(
        y.store.entries(id)[1].what,
        EntryWhat::Words {
            text: "Kept.".into()
        }
    );
    assert_eq!(y.ask(q).await.unwrap(), r);
    assert_eq!(d.stdin(), before);
    std::fs::write(&d.script, good().to_string()).unwrap();
    y.ask(question("fresh", Some(id))).await.unwrap();
    assert_eq!(y.rest(id).await.state, SessionState::Idle);
    assert_eq!(d.stdin().len(), before.len() + 1);
    assert!(d.stdin().last().unwrap().contains("Question fresh"));
    assert!(d.argv().contains(&"--resume".into()));
    w(y.host.close()).await;
}

#[tokio::test]
async fn protocol_tool_and_process_failures_do_not_authorize_an_answer() {
    for bad in [
        json!({"exit":1}),
        json!({"emit":{"type":"result","subtype":"success","result":"PRIVATE"}}),
        json!({"emit":{"type":"assistant","message":{"content":[{"type":"tool_use","input":{"key":"PRIVATE"},"id":"t","name":"Read"}]}}}),
        json!({"emit":{"type":"control_request","request_id":"1","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"key":"PRIVATE"}}}}),
    ] {
        let d = Dirs::new(&script(vec![
            delta("{\"text\":\"Partial.\"}\n"),
            bad,
            json!({"emit":{"type":"result","subtype":"success","result":"{\"text\":\"Unsafe.\"}\n{\"turn\":\"$TURN\",\"citations\":[]}"}}),
        ]));
        let x = open(&d, MemoryStore::default(), 1).await;
        let r = x.ask(question("test", None)).await.unwrap();
        let rec = x.rest(&r.session).await;
        assert!(matches!(
            rec.state,
            SessionState::Failed { retry: false, .. }
        ));
        assert!(!format!("{:?}", rec.state).contains("PRIVATE"));
        assert_eq!(x.store.assistant_details().len(), 1);
        assert_eq!(
            x.store.entries(&r.session)[1].what,
            EntryWhat::Words {
                text: "Partial.".into()
            }
        );
        assert!(x.store.asks().is_empty() && x.tools.calls().is_empty());
        w(x.host.close()).await;
    }
}

#[tokio::test]
async fn a_refusal_rolls_back_and_a_transient_finish_error_retries_only_the_write() {
    let d = Dirs::new(&good());
    let x = open(&d, MemoryStore::default(), 1).await;
    x.store.refuse_next("submit_assistant", 1);
    let q = question("first", None);
    assert!(x.ask(q.clone()).await.is_err());
    assert!(x.store.sessions().is_empty());
    x.store.refuse_next("finish_assistant", 1);
    let r = x.ask(q).await.unwrap();
    assert_eq!(x.rest(&r.session).await.state, SessionState::Idle);
    assert_eq!(x.store.calls_at("finish_assistant").len(), 2);
    assert_eq!(d.stdin().len(), 1);
    assert_eq!(x.store.entries(&r.session).len(), 2);
    std::fs::write(
        &d.script,
        json!({"on_start":[{"stderr":"PRIVATE history missing"},{"exit":1}]}).to_string(),
    )
    .unwrap();
    x.ask(question("follow", Some(&r.session))).await.unwrap();
    let rec = x.rest(&r.session).await;
    assert!(
        matches!(rec.state,SessionState::Failed{why:Failure::Error{text},retry:false} if text.contains("history") && !text.contains("PRIVATE"))
    );
    assert_eq!(x.store.runs().len(), 2);
    assert!(d.argv().contains(&"--resume".into()));
    w(x.host.close()).await;
}

#[tokio::test]
async fn stop_while_opening_a_run_spends_nothing_and_never_launches() {
    let d = Dirs::new(&good());
    let x = open(&d, MemoryStore::default(), 1).await;
    let (reached, go) = x.store.hold_next("start_run");
    let r = x.ask(question("before", None)).await.unwrap();
    let id = &r.session;
    w(reached.notified()).await;
    let stop = x.host.stop(id);
    tokio::pin!(stop);
    tokio::select! {
        biased;
        _ = &mut stop => panic!("Stop did not wait for the opening write"),
        _ = std::future::ready(()) => {}
    }
    go.notify_one();
    w(stop).await.unwrap();
    let rec = x.rest(id).await;
    assert_eq!(rec.state, SessionState::Stopped);
    assert!(!rec.claude_started && rec.queued_turn.is_none());
    assert_eq!(x.store.runs()[0].outcome, Some(RunOutcome::Stopped));
    assert!(d.stdin().is_empty() && !d.log.join("argv.json").exists());
    x.blocked(id).await;
    x.ask(question("later", Some(id))).await.unwrap();
    assert_eq!(x.rest(id).await.state, SessionState::Idle);
    // Admission to the sole slot proves the unused permit settled.
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 0);
    assert!(d.argv().contains(&"--session-id".into()));
    assert_eq!(d.stdin().len(), 1);
    w(x.host.close()).await;
}

#[tokio::test]
async fn queued_packet_must_match_the_durable_digest_session_and_entry() {
    use sha2::{Digest, Sha256};
    let d = Dirs::new(&good());
    let x = open(&d, MemoryStore::default(), 0).await;
    let q = question("first", None);
    let r = x.ask(q.clone()).await.unwrap();
    w(x.host.close()).await;
    let pending = x.store.pending_assistant().await.unwrap().unwrap();
    let digest: [u8; 32] = Sha256::digest(serde_json::to_vec(&q).unwrap()).into();
    assert_eq!(pending.request_digest, digest);
    assert!(pending.unstarted);
    assert_eq!(pending.question_n, r.entry.n);
    // Recreate the same packet structure with a different submission key
    // and identical user-visible input. Its own checksum is valid.
    let changed = Ask {
        key: "another".try_into().unwrap(),
        ..q.clone()
    };
    let other = x
        .adapter
        .prepare(
            &changed,
            r.session.clone(),
            None,
            r.entry.n,
            armageddon_agents::playbook::ask::Evidence {
                json: br#"{"source":0,"data":"PRIVATE"}"#,
                citations: &[source()],
                walkthrough: None,
            },
            r.entry.at,
        )
        .unwrap();
    for field in ["digest", "session", "question_n"] {
        let copy = x.store.copy();
        let mut rec = pending.session.clone();
        let t = rec.queued_turn.as_mut().unwrap();
        if field == "digest" {
            t.text.clone_from(&other.queued_turn.as_ref().unwrap().text);
        } else {
            let mut packet: Value = serde_json::from_str(&t.text).unwrap();
            packet[field] = if field == "session" {
                json!(copy.new_id().unwrap())
            } else {
                json!(2)
            };
            t.text = packet.to_string();
        }
        copy.seed(rec);
        let y = open(&d, copy, 1).await;
        let interrupted = y.rest(&r.session).await;
        assert!(matches!(
            interrupted.state,
            SessionState::Failed {
                why: Failure::Interrupted,
                retry: false
            }
        ));
        assert!(interrupted.queued_turn.is_none());
        assert!(y.store.runs().is_empty() && d.stdin().is_empty());
        assert_eq!(y.ask(q.clone()).await.unwrap(), r);
        w(y.host.close()).await;
    }
}

#[tokio::test]
async fn the_selected_review_needs_no_invented_citation_and_can_finish_without_deltas() {
    let mut lines: Vec<_> = StepKind::REVIEW
        .iter()
        .map(|kind| json!({"step":kind,"text":"café 🦀"}).to_string())
        .collect();
    lines.push(json!({"turn":"$TURN","citations":[]}).to_string());
    let d = Dirs::new(&script(vec![
        json!({"emit":{"type":"result","subtype":"success",
        "session_id":"$SESSION","result":lines.join("\n")}}),
    ]));
    let x = open(&d, MemoryStore::default(), 1).await;
    let proposal = "prop_01JFP000000000000000000001";
    x.store.assistant_evidence(
        br#"{"source":0}"#.to_vec(),
        vec![AskCitation::Proposal {
            id: proposal.try_into().unwrap(),
            revision: 2,
        }],
        Some(Walkthrough::Review),
    );
    let r = x
        .ask(Ask {
            turn: AskTurn::Walkthrough {
                proposal: proposal.try_into().unwrap(),
                revision: 2,
            },
            ..question("review", None)
        })
        .await
        .unwrap();
    assert_eq!(
        r.entry.what,
        EntryWhat::You {
            text: "Walk me through".into()
        }
    );
    assert_eq!(x.rest(&r.session).await.state, SessionState::Idle);
    assert!(x.store.calls_at("preview_assistant").is_empty());
    assert_eq!(x.store.entries(&r.session).len(), 2);
    let details = x.store.assistant_details();
    let AskDetail::Answer {
        n: 2,
        question_n: 1,
        citations,
        steps,
    } = &details[1]
    else {
        panic!("missing answer")
    };
    assert!(citations.is_empty());
    assert_eq!(steps.len(), 5);
    w(x.host.close()).await;
}

#[tokio::test]
async fn closing_the_host_cuts_the_partial_answer_and_a_replay_never_restarts_it() {
    let d = Dirs::new(&script(vec![
        delta("{\"text\":\"Partial.\"}\n"),
        json!({"await":"interrupt"}),
    ]));
    let x = open(&d, MemoryStore::default(), 1).await;
    let q = question("closing", None);
    let r = x.ask(q.clone()).await.unwrap();
    w(async {
        while x.store.entries(&r.session).len() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    w(x.host.close()).await;
    assert_eq!(x.store.runs()[0].outcome, Some(RunOutcome::Interrupted));
    assert!(x.store.pending_assistant().await.unwrap().is_none());
    let y = open(&d, x.store.copy(), 1).await;
    assert_eq!(y.ask(q).await.unwrap(), r);
    assert!(matches!(
        y.rest(&r.session).await.state,
        SessionState::Failed {
            why: Failure::Interrupted,
            retry: false
        }
    ));
    assert_eq!(
        y.store.entries(&r.session)[1].what,
        EntryWhat::Words {
            text: "Partial.".into()
        }
    );
    assert_eq!(y.store.assistant_details().len(), 1);
    assert_eq!(y.store.runs().len(), 1);
    assert_eq!(d.stdin().len(), 1);
    w(y.host.close()).await;
}
