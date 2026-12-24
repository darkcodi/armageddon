//! The host's questions (`ask_user`) and `bridge_request` answers: each kept by the session's
//! task before the agent hears of it, a question waiting across its run's end and a restart,
//! your answer running the session again. Every wait reads the store's recorded history.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::world::*;
use armageddon_agents::mcp::result::{DATA_NOTE, PERSON_NOTE};
use armageddon_proto::local_api::agents::asks::{Question, QuestionAnswer};

fn count(calls: &[&str], call: &str) -> usize {
    calls.iter().filter(|c| **c == call).count()
}

/// A run that waits at `g` (the agent asks meanwhile), then ends its turn.
fn asking(g: &Gate) -> Script {
    turns(vec![vec![Step::Gate(g.clone())]])
}

/// A run whose one turn ends at once.
fn replies() -> Script {
    turns(vec![vec![result("thanks")]])
}

fn choice(index: u32) -> QuestionAnswer {
    QuestionAnswer::Choice { index }
}

/// Waits until the session's runs have all ended in the store.
async fn runs_ended(x: &World, n: usize) {
    x.waits_for("the runs to end", || {
        let runs = x.store.runs();
        runs.len() == n && runs.iter().all(|r| r.ended_at.is_some())
    })
    .await;
}

/// Asks, and lets the run end: the session at rest, needing you for the question.
async fn asked(x: &World, g: &Gate) -> (HostSessionId, AskId) {
    let id = x.start().await;
    let done = x
        .ask_user(0, "Which total?", &["Rounded", "Exact"])
        .await
        .unwrap();
    assert_eq!(done.words, DoneWords::Asked);
    let ask = x.needs_you_for_question(&id).await;
    g.open();
    runs_ended(x, 1).await;
    x.no_tasks().await;
    (id, ask)
}

#[tokio::test]
async fn a_question_waits_and_its_run_ends_with_the_session_needing_you() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let (id, ask) = asked(&x, &g).await;
    let asks = x.store.asks();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].id, ask);
    assert_eq!(asks[0].state, AskState::Waiting);
    let r = x.store.record(&id).unwrap();
    assert!(
        matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask),
        "{r:?}"
    );
    assert_eq!(r.running_since, None);
    assert_eq!(r.question.as_ref().map(|q| q.id.clone()), Some(ask));
    assert!(x.ask_entries(&id).is_empty());
}

#[tokio::test]
async fn the_agent_hears_it_asked_only_once_the_store_has_the_question() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(vec![asking(&g)], store.clone(), HOUR).await;
    let id = x.start().await;
    x.launched(0).await;
    let (reached, go) = store.hold_next("ask");
    let asking = {
        let (run, tools) = x.run_tools(0);
        tokio::spawn(async move {
            let a = AskUser {
                question: "Which total?".into(),
                choices: None,
                workstream: None,
                replaces: None,
            };
            let key =
                CallKey::of(&run, McpTool::AskUser, &serde_json::to_value(&a).unwrap()).unwrap();
            tools.ask_user(&run, key, a).await
        })
    };
    w(reached.notified()).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!asking.is_finished());
    assert!(store.asks().is_empty());
    go.notify_one();
    let done = w(asking).await.unwrap().unwrap();
    assert_eq!(done.words, DoneWords::Asked);
    assert_eq!(store.asks().len(), 1);
    x.needs_you_for_question(&id).await;
    g.open();
}

#[tokio::test]
async fn your_answer_after_the_run_queues_a_run_whose_turn_quotes_the_question() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let (id, ask) = asked(&x, &g).await;
    x.answer_question(&ask, choice(1)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    assert_eq!(r.question, None);
    let states = x.store.states(&id);
    let at = states
        .iter()
        .position(|s| matches!(s, SessionState::NeedsYou { .. }))
        .unwrap();
    assert!(
        matches!(states[at + 1], SessionState::Queued { .. }),
        "{states:?}"
    );
    let sent = x.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].starts_with(QUESTION_ANSWERED), "{}", sent[1]);
    assert!(sent[1].contains(PERSON_NOTE));
    assert!(
        sent[1].contains("Only the `answer` field is from the person"),
        "{}",
        sent[1]
    );
    assert!(sent[1].contains("Which total?"));
    assert!(sent[1].contains(r#""choice":"Exact""#), "{}", sent[1]);
    assert!(matches!(x.row(&ask).await.state, AskState::Answered { .. }));
    assert_eq!(x.ask_entries(&id).len(), 1);
    assert_eq!(x.launcher.launched().len(), 2);
}

#[tokio::test]
async fn your_answer_during_the_run_is_its_next_message() {
    let (g1, g2) = (Gate::default(), Gate::default());
    let x = world(vec![turns(vec![
        vec![Step::Gate(g1.clone())],
        vec![Step::Gate(g2.clone()), result("thanks")],
    ])])
    .await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    let answering = {
        let host = x.host.clone();
        let ask = ask.clone();
        let at = x.wall_now();
        tokio::spawn(async move { host.answer_question(&ask, words("Rounded"), at).await })
    };
    // Its process takes the answer once its turn has ended.
    x.answer_kept(&ask).await;
    g1.open();
    w(answering).await.unwrap().unwrap();
    // The same call again, now answered: the answer at once.
    let again = x.ask_user(0, "Which total?", &[]).await.unwrap();
    assert_eq!(again.words, DoneWords::AnswerCame);
    assert!(again.data.value().to_string().contains("Rounded"));
    g2.open();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    let sent = x.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].starts_with(QUESTION_ANSWERED));
    assert!(sent[1].contains("Rounded"));
    assert_eq!(x.launcher.launched().len(), 1);
    assert_eq!(x.store.asks().len(), 1);
    assert_eq!(x.ask_entries(&id).len(), 1);
}

#[tokio::test]
async fn one_question_at_a_time_and_the_same_call_again_is_the_first() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let id = x.start().await;
    let first = x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    let second = x.ask_user(0, "And the currency?", &[]).await;
    match second {
        Err(ToolError::Refused(d)) => assert!(d.value().to_string().contains("one at a time")),
        r => panic!("{r:?}"),
    }
    let again = x.ask_user(0, "Which total?", &[]).await.unwrap();
    assert_eq!(again.words, DoneWords::Asked);
    assert_eq!(again.data, first.data);
    assert_eq!(x.store.asks().len(), 1);
    assert_eq!(x.store.asks()[0].id, ask);
    g.open();
    runs_ended(&x, 1).await;
}

#[tokio::test]
async fn a_message_is_refused_and_stop_withdraws_the_question() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let (id, ask) = asked(&x, &g).await;
    assert_eq!(
        w(x.host.message(&id, "hi")).await,
        Err(HostError::Conflict("answer its question first, or Stop"))
    );
    w(x.host.stop(&id)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Stopped);
    assert_eq!(r.question, None);
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    let entries = x.ask_entries(&id);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, ask);
    // Too late now: how and when it ended.
    assert!(matches!(
        x.answer_question(&ask, words("Rounded")).await,
        Err(HostError::AskEnded {
            state: AskState::Withdrawn { .. }
        })
    ));
}

#[tokio::test]
async fn a_stop_during_the_run_withdraws_the_question() {
    let g = Gate::default();
    let x = world(vec![turns(vec![vec![Step::Gate(g.clone()), Step::Hang]])]).await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    assert_eq!(
        w(x.host.message(&id, "hi")).await,
        Err(HostError::Conflict("answer its question first, or Stop"))
    );
    // The fake reads the Stop once past its gate.
    let stopping = {
        let host = x.host.clone();
        let id = id.clone();
        tokio::spawn(async move { host.stop(&id).await })
    };
    g.open();
    w(stopping).await.unwrap().unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Stopped);
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    assert_eq!(x.ask_entries(&id).len(), 1);
}

#[tokio::test]
async fn a_permission_after_the_question_waits_beside_it() {
    let g = Gate::default();
    let x = world(vec![
        turns(vec![vec![
            Step::Gate(g.clone()),
            bash_call(1, "cargo test"),
            bash("cargo test"),
            tool_done(1, false),
        ]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let question = x.needs_you_for_question(&id).await;
    g.open();
    x.waits_for("the permission's row", || x.store.asks().len() == 2)
        .await;
    let permission = x
        .store
        .asks()
        .into_iter()
        .find(|a| a.id != question)
        .unwrap()
        .id;
    // Still needing you for the question it named first.
    assert!(matches!(
        x.state(&id),
        SessionState::NeedsYou { ask } if ask.id == question
    ));
    x.answer(&permission, PermissionChoice::AllowOnce)
        .await
        .unwrap();
    runs_ended(&x, 1).await;
    x.no_tasks().await;
    let r = x.store.record(&id).unwrap();
    assert!(matches!(&r.state, SessionState::NeedsYou { ask } if ask.id == question));
    x.answer_question(&question, words("Exact")).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
}

#[tokio::test]
async fn answering_the_permission_named_first_names_the_question() {
    let g = Gate::default();
    let x = world(vec![
        turns(vec![vec![
            bash_call(1, "cargo test"),
            bash("cargo test"),
            tool_done(1, false),
            Step::Gate(g.clone()),
        ]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    let permission = x.needs_you(&id).await;
    // The agent asks beside the request it waits on.
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let question = x
        .store
        .asks()
        .into_iter()
        .find(|a| a.id != permission)
        .unwrap()
        .id;
    assert!(matches!(
        x.state(&id),
        SessionState::NeedsYou { ask } if ask.id == permission
    ));
    let from = x.store.states(&id).len();
    x.answer(&permission, PermissionChoice::AllowOnce)
        .await
        .unwrap();
    let next = x.recorded(&id, "the next state", from, |_| true).await;
    assert!(
        matches!(&next, SessionState::NeedsYou { ask } if ask.id == question),
        "{next:?}"
    );
    g.open();
    runs_ended(&x, 1).await;
    x.no_tasks().await;
    assert!(matches!(
        x.state(&id),
        SessionState::NeedsYou { ask } if ask.id == question
    ));
    assert_eq!(x.answered().len(), 1);
}

#[tokio::test]
async fn a_failed_run_withdraws_its_question_and_retry_says_so() {
    let g = Gate::default();
    let x = world(vec![
        turns(vec![vec![Step::Gate(g.clone()), Step::Exit(1)]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    g.open();
    let r = x.at_rest(&id).await;
    assert!(
        matches!(r.state, SessionState::Failed { retry: true, .. }),
        "{r:?}"
    );
    assert_eq!(r.question, None);
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    assert_eq!(x.ask_entries(&id).len(), 1);
    w(x.host.retry(&id)).await.unwrap();
    x.at_rest(&id).await;
    let sent = x.sent();
    assert_eq!(sent[1], format!("{GO_ON}\n\n{QUESTION_WITHDRAWN}"));
}

#[tokio::test]
async fn a_message_after_a_failure_with_a_question_carries_its_line_first() {
    let g = Gate::default();
    let x = world(vec![
        turns(vec![vec![
            Step::Gate(g.clone()),
            Step::Emit(AgentEvent::Result(RunResult {
                subtype: "error_during_execution".into(),
                is_error: true,
                errors: vec!["boom".into()],
                ..RunResult::default()
            })),
        ]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    x.needs_you_for_question(&id).await;
    g.open();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Failed { .. }), "{r:?}");
    w(x.host.message(&id, "Use the exact total."))
        .await
        .unwrap();
    x.at_rest(&id).await;
    assert_eq!(
        x.sent()[1],
        format!("{QUESTION_WITHDRAWN}\n\nUse the exact total.")
    );
}

#[tokio::test]
async fn a_runs_end_the_store_refuses_is_tried_until_it_keeps_the_question() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(vec![asking(&g)], store.clone(), HOUR).await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    store.refuse_next("end_run", 2);
    g.open();
    runs_ended(&x, 1).await;
    x.no_tasks().await;
    assert_eq!(count(&store.calls(), "end_run"), 3);
    let r = store.record(&id).unwrap();
    assert!(matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask));
    assert_eq!(x.row(&ask).await.state, AskState::Waiting);
}

// ---- the restart ----

/// A store holding a coder session whose run asked a question: needing you for it, its run
/// ended (`ended`), or else under way with a permission request named beside it.
async fn seeded(
    dir: &std::path::Path,
    ended: bool,
    resumed: bool,
) -> (TestStore, HostSessionId, AskId) {
    let store = TestStore::default();
    let s: &dyn HostStore = &store;
    let at: armageddon_proto::time::Timestamp = "2027-01-10T10:00:00Z".parse().unwrap();
    let id = s.new_id().unwrap();
    let mut rec = SessionRecord {
        id: id.clone(),
        claude: armageddon_agents::SessionId::random(),
        setup: coder_in(dir),
        model: "claude-x".into(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        },
        started_at: at,
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        claude_started: true,
        cut_mid_turn: false,
        resumed_after_restart: resumed,
        queued_turn: None,
        bridge_waits: Vec::new(),
        question: None,
        open_tools: Vec::new(),
        given_through: None,
        pressed_through: None,
        turn_source: armageddon_agents::mcp::TurnSource::EventDriven,
    };
    s.save(rec.clone(), at).await.unwrap();
    s.start_run(id.clone(), RunRef(format!("{id}/run1")), at)
        .await
        .unwrap();
    rec.state = SessionState::Working { doing: None };
    rec.running_since = Some(at);
    s.save(rec.clone(), at).await.unwrap();
    let q = WaitingQuestion {
        id: s.new_ask_id().unwrap(),
        key: "run1:k".into(),
        question: Question {
            question: "Which total?".into(),
            choices: vec![],
        },
        asked_at: at,
    };
    let mut next = rec.clone();
    next.question = Some(q.clone());
    next.state = SessionState::NeedsYou {
        ask: Box::new(q.brief()),
    };
    s.ask(
        NewAsk {
            id: q.id.clone(),
            session: id.clone(),
            key: q.key.clone(),
            what: AskWhat::Question(q.question.clone()),
            rule: None,
            asked_at: at,
            by_rule: false,
        },
        Some(next.clone()),
    )
    .await
    .unwrap();
    if ended {
        next.running_since = None;
        s.end_run(id.clone(), RunOutcome::Rested, at, Some(next))
            .await
            .unwrap();
    } else {
        let p = s.new_ask_id().unwrap();
        let what = AskWhat::Permission(armageddon_proto::local_api::agents::asks::Permission {
            tool: armageddon_proto::local_api::agents::asks::Cut::new("Bash", 200),
            display_name: None,
            call: Call::Other { input: "{}".into() },
            always_allow: None,
        });
        let mut on = next.clone();
        on.state = SessionState::NeedsYou {
            ask: Box::new(armageddon_proto::local_api::agents::asks::AskBrief {
                id: p.clone(),
                what: what.clone(),
            }),
        };
        s.ask(
            NewAsk {
                id: p,
                session: id.clone(),
                key: "run1:p".into(),
                what,
                rule: None,
                asked_at: at,
                by_rule: false,
            },
            Some(on),
        )
        .await
        .unwrap();
    }
    (store, id, q.id)
}

async fn restarted(ended: bool, resumed: bool) -> (World, HostSessionId, AskId) {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let (store, id, ask) = seeded(dir.path(), ended, resumed).await;
    let x = world_in(vec![replies()], store, HOUR, dir).await;
    (x, id, ask)
}

#[tokio::test]
async fn a_restart_leaves_a_question_needing_you_and_your_answer_runs_it() {
    let (x, id, ask) = restarted(true, false).await;
    let r = x.store.record(&id).unwrap();
    assert!(matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask));
    assert_eq!(r.queued_turn, None);
    assert!(x.launcher.launched().is_empty());
    x.answer_question(&ask, words("Rounded")).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    let sent = x.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with(QUESTION_ANSWERED));
}

#[tokio::test]
async fn a_restart_names_the_question_for_a_permission_and_your_answer_carries_its_line() {
    for resumed in [false, true] {
        let (x, id, ask) = restarted(false, resumed).await;
        let r = x.store.record(&id).unwrap();
        assert!(
            matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask),
            "{r:?}"
        );
        assert_eq!(r.running_since, None);
        assert!(r.cut_mid_turn);
        assert_eq!(r.question.as_ref().map(|q| q.id.clone()), Some(ask.clone()));
        // The permission went with the run; its entry is in.
        assert_eq!(x.ask_entries(&id).len(), 1);
        assert!(x.launcher.launched().is_empty());
        x.answer_question(&ask, words("Rounded")).await.unwrap();
        assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
        let sent = x.sent();
        assert_eq!(sent.len(), 1);
        let (line, answer) = sent[0].split_once("\n\n").unwrap();
        assert_eq!(line, RESTARTED);
        assert!(answer.starts_with(QUESTION_ANSWERED));
    }
}

// ---- bridge answers ----

fn answer_of(v: serde_json::Value) -> Data {
    Data::from(v)
}

async fn bridge_answered(
    x: &World,
    id: &HostSessionId,
    key: &CallKey,
    v: serde_json::Value,
) -> Result<(), HostError> {
    let wait = x
        .store
        .record(id)
        .unwrap()
        .bridge_waits
        .into_iter()
        .find(|w| w.key == key.as_str())
        .unwrap();
    w(x.host.bridge_answered(id, wait, answer_of(v))).await
}

/// A run that asks one bridge request while it waits at `g`, then rests Idle: its key.
async fn waiting_on_one(x: &World, g: &Gate) -> (HostSessionId, CallKey) {
    let id = x.start().await;
    let (key, done) = x.bridge(0, "PROJ-1").await;
    assert_eq!(done.unwrap().words, DoneWords::RequestSent);
    g.open();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    (id, key)
}

#[tokio::test]
async fn a_bridge_answer_runs_the_waiting_session_with_it_as_data() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let (id, key) = waiting_on_one(&x, &g).await;
    let r = x.store.record(&id).unwrap();
    assert_eq!(
        r.model,
        armageddon_agents::RoleSpec::of(AgentKind::Subagent, SubagentCapability::WriteFolders)
            .default_model
    );
    assert_eq!(r.bridge_waits.len(), 1);
    assert_eq!(r.bridge_waits[0].key, key.as_str());
    bridge_answered(&x, &id, &key, json!({"issues": ["PROJ-1: totals off"]}))
        .await
        .unwrap();
    let r = x.at_rest(&id).await;
    assert!(r.bridge_waits.is_empty());
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].starts_with(BRIDGE_ANSWERED), "{}", sent[1]);
    assert!(sent[1].contains(DATA_NOTE));
    assert!(sent[1].contains("PROJ-1: totals off"));
}

#[tokio::test]
async fn a_bridge_answer_for_a_key_not_waited_on_changes_nothing() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let (id, _) = waiting_on_one(&x, &g).await;
    let before = x.store.record(&id).unwrap();
    let writes = x.store.log().len();
    let mut stale = before.bridge_waits[0].clone();
    stale.key = "not-a-key".into();
    w(x.host.bridge_answered(&id, stale, answer_of(json!({}))))
        .await
        .unwrap();
    x.no_tasks().await;
    assert_eq!(x.store.record(&id).unwrap(), before);
    assert_eq!(x.store.log().len(), writes);
    assert_eq!(x.launcher.launched().len(), 1);
}

#[tokio::test]
async fn two_waits_answered_in_turn_each_run_their_own_turn() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies(), replies()]).await;
    let id = x.start().await;
    let (k1, _) = x.bridge(0, "PROJ-1").await;
    let (k2, _) = x.bridge(0, "PROJ-2").await;
    g.open();
    x.at_rest(&id).await;
    assert_eq!(x.store.record(&id).unwrap().bridge_waits.len(), 2);
    bridge_answered(&x, &id, &k1, json!("one")).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(r.bridge_waits.len(), 1);
    assert_eq!(r.bridge_waits[0].key, k2.as_str());
    bridge_answered(&x, &id, &k2, json!("two")).await.unwrap();
    let r = x.at_rest(&id).await;
    assert!(r.bridge_waits.is_empty());
    let sent = x.sent();
    assert_eq!(sent.len(), 3);
    assert!(sent[1].contains(r#""answer":"one""#), "{}", sent[1]);
    assert!(sent[2].contains(r#""answer":"two""#), "{}", sent[2]);
    assert_eq!(x.launcher.launched().len(), 3);
}

#[tokio::test]
async fn the_ninth_bridge_request_waiting_is_refused() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let id = x.start().await;
    for i in 0..MAX_BRIDGE_WAITS {
        let (_, done) = x.bridge(0, &format!("PROJ-{i}")).await;
        done.unwrap();
    }
    let (_, ninth) = x.bridge(0, "PROJ-9").await;
    match ninth {
        Err(ToolError::Refused(d)) => assert!(d.value().to_string().contains("Eight")),
        r => panic!("{r:?}"),
    }
    // The same request again is no ninth.
    let (_, again) = x.bridge(0, "PROJ-0").await;
    assert_eq!(again.unwrap().words, DoneWords::RequestSent);
    assert_eq!(x.tools.bridge_keys().len(), MAX_BRIDGE_WAITS + 1);
    g.open();
    let r = x.at_rest(&id).await;
    assert_eq!(r.bridge_waits.len(), MAX_BRIDGE_WAITS);
}

#[tokio::test]
async fn a_bridge_answer_while_a_question_waits_goes_with_your_answer() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let id = x.start().await;
    let (key, _) = x.bridge(0, "PROJ-1").await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    g.open();
    runs_ended(&x, 1).await;
    x.no_tasks().await;
    bridge_answered(&x, &id, &key, json!("the ticket"))
        .await
        .unwrap();
    let r = x.store.record(&id).unwrap();
    assert!(matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask));
    assert!(r.bridge_waits.is_empty());
    assert_eq!(x.launcher.launched().len(), 1);
    x.answer_question(&ask, words("Exact")).await.unwrap();
    x.at_rest(&id).await;
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    let (bridge, answer) = sent[1]
        .split_once(&format!("\n\n{QUESTION_ANSWERED}"))
        .unwrap();
    assert!(bridge.starts_with(BRIDGE_ANSWERED));
    assert!(bridge.contains("the ticket"));
    assert!(answer.contains("Exact"));
}

#[tokio::test]
async fn a_bridge_answer_to_a_run_under_way_is_its_next_message() {
    let (g1, g2) = (Gate::default(), Gate::default());
    let x = world(vec![turns(vec![
        vec![Step::Gate(g1.clone())],
        vec![Step::Gate(g2.clone())],
    ])])
    .await;
    let id = x.start().await;
    let (key, _) = x.bridge(0, "PROJ-1").await;
    let answering = {
        let host = x.host.clone();
        let id = id.clone();
        let wait = x
            .store
            .record(&id)
            .unwrap()
            .bridge_waits
            .into_iter()
            .find(|w| w.key == key.as_str())
            .unwrap();
        tokio::spawn(async move {
            host.bridge_answered(&id, wait, Data::from(json!("the ticket")))
                .await
        })
    };
    g1.open();
    w(answering).await.unwrap().unwrap();
    g2.open();
    let r = x.at_rest(&id).await;
    assert!(r.bridge_waits.is_empty());
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].starts_with(BRIDGE_ANSWERED));
    assert_eq!(x.launcher.launched().len(), 1);
}

#[tokio::test]
async fn the_task_serves_stop_and_permissions_while_the_daemon_holds_a_request() {
    let g = Gate::default();
    let x = world(vec![turns(vec![vec![
        Step::Gate(g.clone()),
        bash_call(1, "cargo test"),
        bash("cargo test"),
        Step::Hang,
    ]])])
    .await;
    let id = x.start().await;
    x.launched(0).await;
    let (reached, go) = x.tools.hold_bridge();
    let asking = {
        let (run, tools) = x.run_tools(0);
        tokio::spawn(async move {
            let a = bridge_args("PROJ-1");
            let key = CallKey::of(
                &run,
                McpTool::BridgeRequest,
                &serde_json::to_value(&a).unwrap(),
            )
            .unwrap();
            tools.bridge_request(&run, key, a).await
        })
    };
    w(reached.notified()).await;
    // The daemon holds it: the task still shows a permission request, and stops.
    g.open();
    x.needs_you(&id).await;
    let stopping = {
        let host = x.host.clone();
        let id = id.clone();
        tokio::spawn(async move { host.stop(&id).await })
    };
    w(stopping).await.unwrap().unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Stopped);
    assert!(!asking.is_finished());
    go.notify_one();
    assert_eq!(
        w(asking).await.unwrap().unwrap().words,
        DoneWords::RequestSent
    );
}

#[tokio::test]
async fn a_request_the_daemon_cant_make_leaves_no_wait() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let id = x.start().await;
    x.tools.fail_bridge(1);
    let (_, done) = x.bridge(0, "PROJ-1").await;
    assert_eq!(done, Err(ToolError::Unavailable));
    // The agent hears once the wait is out of the record.
    assert!(x.store.record(&id).unwrap().bridge_waits.is_empty());
    g.open();
    assert!(x.at_rest(&id).await.bridge_waits.is_empty());
}

#[tokio::test]
async fn a_restart_asks_each_wait_again_and_tells_of_one_lost() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let store = TestStore::default();
    let s: &dyn HostStore = &store;
    let at: armageddon_proto::time::Timestamp = "2027-01-10T10:00:00Z".parse().unwrap();
    let id = s.new_id().unwrap();
    let wait = |key: &str| BridgeWait {
        request: "req_00000000000000000000000001".try_into().unwrap(),
        key: key.into(),
        bridge: armageddon_proto::ids::BridgeId::try_from("jira").unwrap(),
        kind: armageddon_proto::vocab::RequestKind::try_from("search").unwrap(),
    };
    let rec = SessionRecord {
        id: id.clone(),
        claude: armageddon_agents::SessionId::random(),
        setup: coder_in(dir.path()),
        model: "claude-x".into(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        },
        started_at: at,
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        claude_started: true,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: None,
        bridge_waits: vec![wait("k1"), wait("k2")],
        question: None,
        open_tools: Vec::new(),
        given_through: None,
        pressed_through: None,
        turn_source: armageddon_agents::mcp::TurnSource::EventDriven,
    };
    s.save(rec.clone(), at).await.unwrap();
    let mut idle = rec;
    idle.state = SessionState::Working { doing: None };
    s.save(idle.clone(), at).await.unwrap();
    idle.state = SessionState::Idle;
    s.save(idle, at).await.unwrap();
    let requests = Arc::new(FakeRequests::new(Reasked::Asked));
    requests.lose("k2");
    let backoff = Backoff {
        first: Duration::from_millis(20),
        most: Duration::from_millis(100),
    };
    let x = world_at(vec![replies()], store, HOUR, backoff, dir, requests)
        .await
        .unwrap();
    let asked: Vec<String> = x.requests.asked().into_iter().map(|(_, w)| w.key).collect();
    assert_eq!(asked, ["k1", "k2"]);
    let r = x.at_rest(&id).await;
    assert_eq!(r.bridge_waits, vec![wait("k1")]);
    assert_eq!(x.sent(), [armageddon_agents::host::ANSWER_LOST]);
}

// ---- what a waiting session holds ----

/// A session at rest needing you for a question, with `n` bridge requests waiting.
async fn question_and_waits(x: &World, g: &Gate, n: usize) -> (HostSessionId, AskId, Vec<CallKey>) {
    let id = x.start().await;
    let mut keys = Vec::new();
    for i in 0..n {
        keys.push(x.bridge(0, &format!("PROJ-{i}")).await.0);
    }
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    g.open();
    runs_ended(x, 1).await;
    x.no_tasks().await;
    (id, ask, keys)
}

fn big(kib: usize) -> serde_json::Value {
    json!("x".repeat(kib * 1024))
}

#[tokio::test]
async fn a_held_bridge_answer_over_its_bound_is_our_line_and_the_wait_ends() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let (id, _, keys) = question_and_waits(&x, &g, 1).await;
    bridge_answered(&x, &id, &keys[0], big(MAX_HELD_ANSWER_BYTES / 1024 + 1))
        .await
        .unwrap();
    let r = x.store.record(&id).unwrap();
    assert!(r.bridge_waits.is_empty());
    let held = r.queued_turn.unwrap();
    assert!(
        held.text.starts_with(ANSWER_TOO_LARGE),
        "{}",
        held.text.len()
    );
    assert!(held.text.len() < 2048);
}

#[tokio::test]
async fn bridge_answers_past_the_held_turns_bound_are_our_line() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let (id, _, keys) = question_and_waits(&x, &g, 5).await;
    for k in &keys {
        bridge_answered(&x, &id, k, big(450)).await.unwrap();
    }
    let r = x.store.record(&id).unwrap();
    assert!(r.bridge_waits.is_empty());
    let held = r.queued_turn.unwrap().text;
    assert!(held.len() <= MAX_QUEUED_TURN_BYTES);
    assert_eq!(held.matches(BRIDGE_ANSWERED).count(), 4);
    assert_eq!(held.matches(ANSWER_TOO_LARGE).count(), 1);
}

#[tokio::test]
async fn a_drafters_events_past_the_held_turns_bound_are_not_taken() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let (id, _, keys) = question_and_waits(&x, &g, 4).await;
    for k in &keys {
        bridge_answered(&x, &id, k, big(450)).await.unwrap();
    }
    let before = x.store.record(&id).unwrap();
    let more = Turn::more("y".repeat(300 * 1024));
    assert_eq!(w(x.host.more(&id, more, 42)).await, Err(HostError::Full));
    let after = x.store.record(&id).unwrap();
    assert_eq!(after, before);
    assert_eq!(after.given_through, None);
    // What fits is taken.
    w(x.host.more(&id, Turn::more("new events"), 43))
        .await
        .unwrap();
    let r = x.store.record(&id).unwrap();
    assert_eq!(r.given_through, Some(43));
    assert!(r.queued_turn.unwrap().text.ends_with("new events"));
}

#[tokio::test]
async fn a_drafters_events_while_a_question_waits_in_the_run_are_held_for_your_answer() {
    let (g1, g2) = (Gate::default(), Gate::default());
    let x = world(vec![
        turns(vec![
            vec![Step::Gate(g1.clone())],
            vec![Step::Gate(g2.clone())],
        ]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    w(x.host.more(&id, Turn::more("new events"), 7))
        .await
        .unwrap();
    g1.open();
    runs_ended(&x, 1).await;
    x.no_tasks().await;
    // Never sent to the process: held.
    assert_eq!(x.sent().len(), 1);
    let r = x.store.record(&id).unwrap();
    assert_eq!(r.given_through, Some(7));
    x.answer_question(&ask, words("Exact")).await.unwrap();
    x.at_rest(&id).await;
    let sent = x.sent();
    let (events, answer) = sent[1].split_once("\n\n").unwrap();
    assert_eq!(events, "new events");
    assert!(answer.starts_with(QUESTION_ANSWERED));
    g2.open();
}

// ---- the store refusing each write ----

#[tokio::test]
async fn a_question_the_store_refuses_fails_the_tool_and_nothing_waits() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(vec![asking(&g)], store.clone(), HOUR).await;
    let id = x.start().await;
    x.launched(0).await;
    store.refuse_next("ask", 1);
    assert_eq!(
        x.ask_user(0, "Which total?", &[]).await,
        Err(ToolError::Unavailable)
    );
    assert!(store.asks().is_empty());
    assert!(matches!(x.state(&id), SessionState::Working { .. }));
    g.open();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
}

#[tokio::test]
async fn an_answer_the_store_refuses_fails_and_nothing_runs() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(vec![asking(&g), replies()], store.clone(), HOUR).await;
    let (id, ask) = asked(&x, &g).await;
    store.refuse_next("answer_ask", 1);
    assert!(matches!(
        x.answer_question(&ask, words("Exact")).await,
        Err(HostError::Store(_))
    ));
    x.no_tasks().await;
    assert_eq!(x.launcher.launched().len(), 1);
    assert_eq!(x.row(&ask).await.state, AskState::Waiting);
    assert!(matches!(x.state(&id), SessionState::NeedsYou { .. }));
    x.answer_question(&ask, words("Exact")).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
}

#[tokio::test]
async fn a_wait_the_store_refuses_fails_the_tool_and_asks_no_bridge() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(vec![asking(&g)], store.clone(), HOUR).await;
    let id = x.start().await;
    x.launched(0).await;
    store.refuse_next("save", 1);
    let (_, done) = x.bridge(0, "PROJ-1").await;
    assert_eq!(done, Err(ToolError::Unavailable));
    assert!(x.tools.bridge_keys().is_empty());
    g.open();
    assert!(x.at_rest(&id).await.bridge_waits.is_empty());
}

#[tokio::test]
async fn a_failed_requests_wait_the_store_wont_drop_breaks_the_run() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(
        vec![turns(vec![vec![Step::Gate(g.clone()), Step::Hang]])],
        store.clone(),
        HOUR,
    )
    .await;
    let id = x.start().await;
    x.launched(0).await;
    let (reached, go) = x.tools.hold_bridge();
    x.tools.fail_bridge(1);
    let asking = {
        let (run, tools) = x.run_tools(0);
        tokio::spawn(async move {
            let a = bridge_args("PROJ-1");
            let key = CallKey::of(
                &run,
                McpTool::BridgeRequest,
                &serde_json::to_value(&a).unwrap(),
            )
            .unwrap();
            tools.bridge_request(&run, key, a).await
        })
    };
    w(reached.notified()).await;
    store.refuse_next("save", 1);
    go.notify_one();
    assert_eq!(w(asking).await.unwrap(), Err(ToolError::Unavailable));
    g.open();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Failed { .. }), "{r:?}");
    // The run's failure ends the wait, and says so.
    assert!(r.bridge_waits.is_empty());
    assert!(r.queued_turn.unwrap().text.contains(ANSWERS_WITHDRAWN));
}

#[tokio::test]
async fn a_bridge_answer_the_store_refuses_at_rest_fails_and_keeps_the_wait() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(vec![asking(&g)], store.clone(), HOUR).await;
    let (id, _, keys) = question_and_waits(&x, &g, 1).await;
    store.refuse_next("save", 1);
    assert!(matches!(
        bridge_answered(&x, &id, &keys[0], json!("the ticket")).await,
        Err(HostError::Store(_))
    ));
    x.no_tasks().await;
    let r = store.record(&id).unwrap();
    assert_eq!(r.bridge_waits.len(), 1);
    assert_eq!(r.queued_turn, None);
    // The daemon gives it again: taken.
    bridge_answered(&x, &id, &keys[0], json!("the ticket"))
        .await
        .unwrap();
    assert!(store.record(&id).unwrap().bridge_waits.is_empty());
}

#[tokio::test]
async fn a_bridge_answer_the_store_refuses_in_a_run_breaks_it() {
    let g = Gate::default();
    let store = TestStore::default();
    let x = world_with(
        vec![turns(vec![vec![Step::Gate(g.clone()), Step::Hang]])],
        store.clone(),
        HOUR,
    )
    .await;
    let id = x.start().await;
    let (key, _) = x.bridge(0, "PROJ-1").await;
    store.refuse_next("save", 1);
    let answering = {
        let host = x.host.clone();
        let id = id.clone();
        let wait = x
            .store
            .record(&id)
            .unwrap()
            .bridge_waits
            .into_iter()
            .find(|w| w.key == key.as_str())
            .unwrap();
        tokio::spawn(async move {
            host.bridge_answered(&id, wait, Data::from(json!("t")))
                .await
        })
    };
    let answered = w(answering).await.unwrap();
    assert!(matches!(answered, Err(HostError::Store(_))), "{answered:?}");
    g.open();
    let r = x.at_rest(&id).await;
    assert!(matches!(r.state, SessionState::Failed { .. }), "{r:?}");
}

#[tokio::test]
async fn a_restart_whose_move_the_store_refuses_fails_to_open() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let (store, _, _) = seeded(dir.path(), false, false).await;
    store.refuse_next("save", 1);
    let requests = Arc::new(FakeRequests::new(Reasked::Lost));
    let backoff = Backoff {
        first: Duration::from_millis(20),
        most: Duration::from_millis(100),
    };
    let opened = world_at(vec![], store, HOUR, backoff, dir, requests).await;
    assert!(matches!(opened, Err(HostError::Store(_))));
}

// ---- the record's question never drifts from its row ----

#[tokio::test]
async fn the_store_refuses_a_record_whose_question_isnt_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let (store, id, ask) = seeded(dir.path(), true, false).await;
    let s: &dyn HostStore = &store;
    let at: armageddon_proto::time::Timestamp = "2027-01-10T10:05:00Z".parse().unwrap();
    let rec = store.record(&id).unwrap();
    // Off NeedsYou with the question still named: refused, and nothing is withdrawn.
    let mut off = rec.clone();
    off.state = SessionState::Stopped;
    off.ended_at = Some(at);
    assert!(matches!(
        s.save(off.clone(), at).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(x_row(&store, &ask).await.state, AskState::Waiting);
    // A copy naming an ask that isn't one: refused.
    let mut other = rec.clone();
    if let Some(q) = other.question.as_mut() {
        q.id = "ask_00000000000000000000000009".try_into().unwrap();
    }
    assert!(matches!(
        s.save(other, at).await,
        Err(StoreError::Conflict(_))
    ));
    // Withdrawn without the session's next record: refused, the copy would name it ended.
    assert!(matches!(
        s.withdraw_ask(ask.clone(), at, None).await,
        Err(StoreError::Conflict(_))
    ));
    // Through the host's way in, the record is sealed: the move withdraws it.
    let host_store = armageddon_agents::host::sealed(Arc::new(store.clone()));
    let changes = host_store.save(off, at).await.unwrap();
    assert_eq!(changes.removed.len(), 1);
    assert_eq!(store.record(&id).unwrap().question, None);
}

async fn x_row(store: &TestStore, ask: &AskId) -> AskRow {
    HostStore::ask_row(store, ask.clone())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn your_answer_during_the_run_carries_what_was_held_for_it() {
    let (g1, g2) = (Gate::default(), Gate::default());
    let x = world(vec![turns(vec![
        vec![Step::Gate(g1.clone())],
        vec![Step::Gate(g2.clone())],
    ])])
    .await;
    let id = x.start().await;
    let (key, _) = x.bridge(0, "PROJ-1").await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    // Neither goes to the process before your answer.
    w(x.host.more(&id, Turn::more("new events"), 7))
        .await
        .unwrap();
    bridge_answered(&x, &id, &key, json!("the ticket"))
        .await
        .unwrap();
    assert_eq!(x.sent().len(), 1);
    let r = x.store.record(&id).unwrap();
    assert!(r.bridge_waits.is_empty());
    assert!(matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask));
    let answering = {
        let host = x.host.clone();
        let ask = ask.clone();
        let at = x.wall_now();
        tokio::spawn(async move { host.answer_question(&ask, words("Exact"), at).await })
    };
    x.answer_kept(&ask).await;
    g1.open();
    w(answering).await.unwrap().unwrap();
    g2.open();
    let r = x.at_rest(&id).await;
    assert_eq!(r.queued_turn, None);
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    let parts: Vec<&str> = sent[1].splitn(3, "\n\n").collect();
    assert_eq!(parts[0], "new events");
    assert!(parts[1].starts_with(BRIDGE_ANSWERED));
    assert!(sent[1].contains("the ticket"));
    let answer_at = sent[1].find(QUESTION_ANSWERED).unwrap();
    assert!(answer_at > sent[1].find("the ticket").unwrap());
    assert_eq!(x.launcher.launched().len(), 1);
}

#[tokio::test]
async fn after_an_answered_request_the_oldest_ask_left_is_named() {
    let (g1, g2) = (Gate::default(), Gate::default());
    let x = world(vec![
        turns(vec![vec![
            bash_no_wait("cargo build"),
            Step::Gate(g1.clone()),
            bash_no_wait("cargo test"),
            Step::Gate(g2.clone()),
        ]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    let first = x.needs_you(&id).await;
    // Asked after the first request and before the second.
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let question = x
        .store
        .asks()
        .into_iter()
        .find(|a| a.id != first)
        .unwrap()
        .id;
    g1.open();
    x.waits_for("the second request's row", || x.store.asks().len() == 3)
        .await;
    let from = x.store.states(&id).len();
    x.answer(&first, PermissionChoice::AllowOnce).await.unwrap();
    let next = x.recorded(&id, "the next state", from, |_| true).await;
    assert!(
        matches!(&next, SessionState::NeedsYou { ask } if ask.id == question),
        "{next:?}"
    );
    g2.open();
}

#[tokio::test]
async fn a_request_older_than_the_question_is_named_before_it() {
    let g = Gate::default();
    let x = world(vec![turns(vec![vec![
        bash_no_wait("cargo build"),
        bash_no_wait("cargo test"),
        Step::Gate(g.clone()),
    ]])])
    .await;
    let id = x.start().await;
    let first = x.needs_you(&id).await;
    x.waits_for("the second request's row", || x.store.asks().len() == 2)
        .await;
    let second = x
        .store
        .asks()
        .into_iter()
        .find(|a| a.id != first)
        .unwrap()
        .id;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let from = x.store.states(&id).len();
    x.answer(&first, PermissionChoice::AllowOnce).await.unwrap();
    let next = x.recorded(&id, "the next state", from, |_| true).await;
    assert!(
        matches!(&next, SessionState::NeedsYou { ask } if ask.id == second),
        "{next:?}"
    );
    g.open();
}

#[tokio::test]
async fn the_same_request_again_failing_keeps_the_first_ones_wait() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let id = x.start().await;
    let (key, first) = x.bridge(0, "PROJ-1").await;
    assert_eq!(first.unwrap().words, DoneWords::RequestSent);
    // The daemon kept the first; asked again, it fails: the first's wait stays.
    x.tools.fail_bridge(1);
    let (again, done) = x.bridge(0, "PROJ-1").await;
    assert_eq!(again, key);
    assert_eq!(done, Err(ToolError::Unavailable));
    assert_eq!(x.tools.bridge_keys().len(), 2);
    let r = x.store.record(&id).unwrap();
    assert_eq!(r.bridge_waits.len(), 1);
    assert_eq!(r.bridge_waits[0].key, key.as_str());
    g.open();
    assert_eq!(x.at_rest(&id).await.bridge_waits.len(), 1);
    bridge_answered(&x, &id, &key, json!("the ticket"))
        .await
        .unwrap();
    let r = x.at_rest(&id).await;
    assert!(r.bridge_waits.is_empty());
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].starts_with(BRIDGE_ANSWERED));
    assert!(sent[1].contains("the ticket"));
}

/// The answer fits exactly, even though quoting its JSON again for the host record would
/// double it. At one byte more only our line is sent. Both end the wait.
#[tokio::test]
async fn at_rest_the_largest_bridge_answer_survives_the_store_and_one_more_byte_does_not() {
    const LIMIT: usize = 4 * 1024 * 1024;
    for extra in [false, true] {
        let g = Gate::default();
        let x = world(vec![asking(&g), replies()]).await;
        let (id, key) = waiting_on_one(&x, &g).await;
        let mut answer = "\\".repeat((LIMIT - 2) / 2);
        if extra {
            answer.push('x');
        }
        bridge_answered(&x, &id, &key, json!(answer)).await.unwrap();
        let r = x.at_rest(&id).await;
        assert!(r.bridge_waits.is_empty());
        let sent = x.sent();
        assert_eq!(sent.len(), 2);
        if extra {
            assert!(sent[1].starts_with(ANSWER_TOO_LARGE));
            assert!(sent[1].len() < 1024);
        } else {
            assert!(sent[1].starts_with(BRIDGE_ANSWERED));
            assert!(sent[1].contains(&serde_json::to_string(&answer).unwrap()));
        }
    }
}

#[tokio::test]
async fn at_rest_the_answer_must_fit_beside_the_first_turn() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let mut setup = x.coder();
    setup.first.text = "x".repeat(2 * 1024 * 1024);
    let id = w(x.host.start(setup)).await.unwrap();
    let (key, done) = x.bridge(0, "PROJ-1").await;
    done.unwrap();
    g.open();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    bridge_answered(&x, &id, &key, json!("x".repeat(4 * 1024 * 1024 - 2)))
        .await
        .unwrap();
    assert!(x.at_rest(&id).await.bridge_waits.is_empty());
    assert!(x.sent()[1].starts_with(ANSWER_TOO_LARGE));
}

async fn two_answers_on_exit(lost_input: bool) {
    const INPUT_LOST: &str = "input lost";
    let g = Gate::new();
    let steps = if lost_input {
        vec![
            Step::LoseInput,
            Step::Emit(AgentEvent::Text {
                text: INPUT_LOST.into(),
            }),
            Step::Gate(g.clone()),
        ]
    } else {
        vec![Step::HoldExit(g.clone())]
    };
    let x = world(vec![turns(vec![steps]), replies()]).await;
    let id = x.start().await;
    let mut keys = Vec::new();
    for i in 0..MAX_BRIDGE_WAITS {
        let (key, done) = x.bridge(0, &format!("PROJ-{i}")).await;
        done.unwrap();
        keys.push(key);
    }
    if lost_input {
        // A launched run can take bridge requests before the fake has closed its input.
        x.waits_for(INPUT_LOST, || {
            x.entries(&id)
                .iter()
                .any(|e| matches!(e, EntryWhat::Words { text } if text == INPUT_LOST))
        })
        .await;
    } else {
        x.waits_for("input closed", || {
            x.actions().contains(&HostAction::ClosedInput)
        })
        .await;
    }
    for (i, k) in keys.iter().enumerate() {
        let answer = match i {
            0 => json!("a".repeat(4 * 1024 * 1024 - 2)),
            1 => json!("b".repeat(4 * 1024 * 1024 - 2)),
            _ => big(64),
        };
        let before = count(&x.store.calls(), "save");
        bridge_answered(&x, &id, k, answer).await.unwrap();
        if !lost_input || i > 0 {
            // Once known to be unsent, keep the answer and remove its wait together.
            assert_eq!(count(&x.store.calls(), "save"), before + 1);
        }
    }
    g.open();
    x.no_tasks().await;
    let r = x.store.session(id).await.unwrap().unwrap();
    assert_eq!(r.state, SessionState::Idle);
    assert!(r.bridge_waits.is_empty());
    assert_eq!(x.launcher.launched().len(), 2);
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].contains(&"a".repeat(4 * 1024 * 1024 - 2)));
    assert_eq!(
        sent[1].matches(ANSWER_TOO_LARGE).count(),
        MAX_BRIDGE_WAITS - 1
    );
    assert!(sent[1].len() <= armageddon_agents::host::MAX_BRIDGE_TURN_BYTES);
}

#[tokio::test]
async fn wire_closing_answers_fit_in_the_next_run() {
    two_answers_on_exit(false).await;
}

#[tokio::test]
async fn wire_unsent_answers_fit_in_the_next_run() {
    two_answers_on_exit(true).await;
}

#[tokio::test]
async fn wire_held_turn_leaves_space_for_every_remaining_notice() {
    let g = Gate::new();
    let x = world(vec![asking(&g)]).await;
    let (id, _, keys) = question_and_waits(&x, &g, MAX_BRIDGE_WAITS).await;
    let full = Turn::more("x".repeat(MAX_QUEUED_TURN_BYTES));
    assert_eq!(w(x.host.more(&id, full, 1)).await, Err(HostError::Full));
    w(x.host.more(
        &id,
        Turn::more("x".repeat(MAX_QUEUED_TURN_BYTES - 32 * 1024)),
        2,
    ))
    .await
    .unwrap();
    // The first would fit on its own but would leave no room for seven notices.
    for k in keys {
        bridge_answered(&x, &id, &k, big(31)).await.unwrap();
    }
    let r = x.store.session(id).await.unwrap().unwrap();
    assert!(r.bridge_waits.is_empty());
    let held = r.queued_turn.unwrap();
    assert!(held.text.len() <= MAX_QUEUED_TURN_BYTES);
    assert_eq!(
        held.text.matches(ANSWER_TOO_LARGE).count(),
        MAX_BRIDGE_WAITS
    );
}

#[tokio::test]
async fn wire_a_full_held_turn_refuses_a_new_wait_before_asking_the_bridge() {
    let g = Gate::new();
    let x = world(vec![asking(&g)]).await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let full = Turn::more("x".repeat(MAX_QUEUED_TURN_BYTES));
    w(x.host.more(&id, full, 1)).await.unwrap();
    let (_, reply) = x.bridge(0, "PROJ-1").await;
    assert!(matches!(reply, Err(ToolError::Refused(d)) if d.value().to_string().contains("full")));
    assert!(x.tools.bridge_keys().is_empty());
    g.open();
    x.no_tasks().await;
    assert!(
        x.store
            .session(id)
            .await
            .unwrap()
            .unwrap()
            .bridge_waits
            .is_empty()
    );
}

async fn refused_submission(
    x: &World,
) -> (
    Arc<tokio::sync::Notify>,
    tokio::task::JoinHandle<Result<Done, ToolError>>,
) {
    x.launched(0).await;
    let (reached, go) = x.tools.hold_bridge();
    x.tools.fail_bridge(1);
    let (run, tools) = x.run_tools(0);
    let asking = tokio::spawn(async move {
        let a = bridge_args("PROJ-1");
        let key = CallKey::of(
            &run,
            McpTool::BridgeRequest,
            &serde_json::to_value(&a).unwrap(),
        )
        .unwrap();
        tools.bridge_request(&run, key, a).await
    });
    w(reached.notified()).await;
    (go, asking)
}

#[tokio::test]
async fn a_submission_refused_after_exit_withdraws_the_idle_wait() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let id = x.start().await;
    let (go, asking) = refused_submission(&x).await;
    g.open();
    assert_eq!(x.at_rest(&id).await.bridge_waits.len(), 1);
    go.notify_one();
    assert_eq!(w(asking).await.unwrap(), Err(ToolError::Unavailable));
    assert!(x.at_rest(&id).await.bridge_waits.is_empty());
    assert_eq!(x.launcher.launched().len(), 1);
}

#[tokio::test]
async fn a_retry_accepted_before_the_first_refusal_keeps_the_wait() {
    let g = Gate::default();
    let x = world(vec![asking(&g), replies()]).await;
    let id = x.start().await;
    let (go, asking) = refused_submission(&x).await;
    let first = x.store.record(&id).unwrap().bridge_waits.remove(0);
    let (key, done) = x.bridge(0, "PROJ-1").await;
    done.unwrap();
    go.notify_one();
    assert_eq!(w(asking).await.unwrap(), Err(ToolError::Unavailable));
    g.open();
    assert_eq!(x.at_rest(&id).await.bridge_waits, [first]);
    bridge_answered(&x, &id, &key, json!("once")).await.unwrap();
    assert!(x.at_rest(&id).await.bridge_waits.is_empty());
}

#[tokio::test]
async fn a_stale_resolution_cannot_take_a_new_wait_with_the_same_key() {
    let g = Gate::default();
    let x = world(vec![asking(&g)]).await;
    let id = x.start().await;
    let (_, done) = x.bridge(0, "PROJ-1").await;
    done.unwrap();
    let first = x.store.record(&id).unwrap().bridge_waits.remove(0);
    let mut stale = first.clone();
    stale.request = "req_00000000000000000099999999".try_into().unwrap();
    w(x.host.bridge_answered(&id, stale, answer_of(json!("old"))))
        .await
        .unwrap();
    g.open();
    assert_eq!(x.at_rest(&id).await.bridge_waits, [first]);
}

#[tokio::test]
async fn settings_a_message_on_closed_input_is_saved_before_ack_and_survives_restart_once() {
    let gate = Gate::new();
    let x = world(vec![
        turns(vec![vec![Step::HoldExit(gate.clone())]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.waits_for("input closed", || {
        x.actions().contains(&HostAction::ClosedInput)
    })
    .await;
    let (reached, go) = x.store.hold_next("save");
    let message = {
        let host = x.host.clone();
        let id = id.clone();
        tokio::spawn(async move { host.message_entry(&id, "keep this").await })
    };
    w(reached.notified()).await;
    assert!(!message.is_finished());
    go.notify_one();
    let entry = w(message).await.unwrap().unwrap();
    assert!(x.store.entries(&id).contains(&entry));
    let pending = x.store.record(&id).unwrap().queued_turn.unwrap();
    assert_eq!(pending.text, "keep this");
    assert_eq!(x.sent().len(), 1);
    // The host goes away before Exited. Its interrupted run is resumed once.
    let copy = x.store.copy();
    x.store.refuse_next("save", 1);
    assert!(matches!(
        w(x.host.message_entry(&id, "not saved")).await,
        Err(HostError::Store(_))
    ));
    assert_eq!(
        x.store.record(&id).unwrap().queued_turn.unwrap().text,
        "keep this"
    );
    gate.open();
    x.at_rest(&id).await;
    assert_eq!(x.sent(), ["FIRST", "keep this"]);
    let y = world_in(vec![replies()], copy, HOUR, x.dir.clone()).await;
    assert!(y.at_rest(&id).await.queued_turn.is_none());
    assert_eq!(y.sent(), [format!("{RESTARTED}\n\nkeep this")]);
    assert_eq!(
        y.entries(&id)
            .iter()
            .filter(|e| matches!(e, EntryWhat::You { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn settings_lost_input_recovers_in_order_and_a_full_next_turn_refuses_before_append() {
    let gate = Gate::new();
    let x = world(vec![
        turns(vec![vec![
            Step::LoseInput,
            Step::Emit(AgentEvent::Text {
                text: "ready".into(),
            }),
            Step::Gate(gate.clone()),
        ]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.waits_for("input lost", || {
        x.entries(&id)
            .iter()
            .any(|e| matches!(e, EntryWhat::Words { .. }))
    })
    .await;
    let entry = w(x.host.message_entry(&id, "first")).await.unwrap();
    assert!(x.store.entries(&id).contains(&entry));
    let y = world_in(vec![replies()], x.store.copy(), HOUR, x.dir.clone()).await;
    assert_eq!(y.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(y.sent(), [format!("{RESTARTED}\n\nfirst")]);
    let text = "🦀".repeat(20_000);
    let n = MAX_QUEUED_TURN_BYTES / (text.len() + 2);
    for _ in 0..n {
        w(x.host.message(&id, &text)).await.unwrap();
    }
    assert_eq!(w(x.host.message(&id, &text)).await, Err(HostError::Full));
    assert_eq!(
        x.entries(&id)
            .iter()
            .filter(|e| matches!(e, EntryWhat::You { .. }))
            .count(),
        n + 1
    );
    gate.open();
    let rec = x.at_rest(&id).await;
    assert_eq!(rec.state, SessionState::Idle);
    assert!(rec.queued_turn.is_none());
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    let mut lines = sent[1].split("\n\n");
    assert_eq!(lines.next(), Some("first"));
    assert_eq!(lines.collect::<Vec<_>>(), vec![text.as_str(); n]);
}

#[tokio::test]
async fn identical_live_messages_return_their_own_entries_and_do_not_replay() {
    let x = world(vec![turns(vec![vec![Step::Hang]]), replies(), replies()]).await;
    let id = x.start().await;
    x.waits_for("first turn", || x.sent().len() == 1).await;
    for invalid in ["   ".to_owned(), "x".repeat(20_001)] {
        assert!(matches!(
            w(x.host.message_entry(&id, &invalid)).await,
            Err(HostError::Invalid(_))
        ));
    }
    let (a, b) = w(async {
        tokio::join!(biased; x.host.message_entry(&id,"same"),x.host.message_entry(&id,"same"))
    })
    .await;
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a.n < b.n);
    let rows = x
        .store
        .entries(&id)
        .into_iter()
        .filter(|e| matches!(e.what, EntryWhat::You { .. }))
        .collect::<Vec<_>>();
    assert_eq!(rows, [a, b]);
    assert_eq!(x.sent(), ["FIRST", "same", "same"]);
    let copy = x.store.copy();
    w(x.host.stop(&id)).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Stopped);
    let y = world_in(vec![replies()], copy, HOUR, x.dir.clone()).await;
    y.at_rest(&id).await;
    assert_eq!(y.sent(), [RESTARTED]);

    for text in ["after stop", "at rest"] {
        let (reached, go) = x.store.hold_next("save");
        let sent = {
            let host = x.host.clone();
            let id = id.clone();
            tokio::spawn(async move { host.message_entry(&id, text).await })
        };
        w(reached.notified()).await;
        assert!(!sent.is_finished());
        go.notify_one();
        let entry = w(sent).await.unwrap().unwrap();
        assert_eq!(entry.what, EntryWhat::You { text: text.into() });
        assert!(x.store.entries(&id).contains(&entry));
        assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    }
    assert_eq!(x.sent(), ["FIRST", "same", "same", "after stop", "at rest"]);
}

#[tokio::test]
async fn retry_sends_the_acknowledged_message_if_the_new_run_never_took_it() {
    let x = world(vec![
        replies(),
        Script {
            on_start: vec![Step::LoseInput, Step::Exit(1)],
            turns: vec![],
        },
        replies(),
    ])
    .await;
    let id = x.start().await;
    x.at_rest(&id).await;
    let entry = w(x.host.message_entry(&id, "resume")).await.unwrap();
    assert!(x.store.entries(&id).contains(&entry));
    let failed = x.at_rest(&id).await;
    assert!(matches!(
        failed.state,
        SessionState::Failed { retry: true, .. }
    ));
    assert_eq!(failed.queued_turn.unwrap().text, "resume");
    w(x.host.retry(&id)).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(x.sent(), ["FIRST", "resume"]);
}

// seeded asks at 10:00, and the host opens at 11:00. The entry belongs
// to the earlier time even though only the completed ask is appended.
fn check_ask_time(x: &World, id: &HostSessionId) {
    let entries = x.store.entries(id);
    let (at, ask) = entries
        .iter()
        .find_map(|entry| match &entry.what {
            EntryWhat::Ask { ask } => Some((entry.at, ask)),
            _ => None,
        })
        .unwrap();
    assert_ne!(ask.asked_at, x.wall.now().into());
    assert_eq!(at, ask.asked_at);
}

#[tokio::test]
async fn ask_time_on_a_question_answered_after_its_run() {
    let (x, id, ask) = restarted(true, false).await;
    x.answer_question(&ask, words("Rounded")).await.unwrap();
    x.at_rest(&id).await;
    check_ask_time(&x, &id);
}

#[tokio::test]
async fn ask_time_on_a_permission_withdrawn_by_restart() {
    let (x, id, _) = restarted(false, false).await;
    check_ask_time(&x, &id);
}

#[tokio::test]
async fn a_restart_cuts_a_running_question_once_even_if_the_question_is_in_front() {
    use armageddon_proto::local_api::agents::transcript::OutcomeStatus;

    let gate = Gate::new();
    let x = world(vec![turns(vec![vec![
        Step::Emit(AgentEvent::ToolCall {
            id: "t1".into(),
            name: "mcp__armageddon__ask_user".into(),
            input: json!({"question": "Which total?"}),
        }),
        Step::Gate(gate.clone()),
    ]])])
    .await;
    let id = x.start().await;
    x.until(&id, |s| {
        matches!(s, SessionState::Working { doing: Some(_) })
    })
    .await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    let before = x.store.record(&id).unwrap();
    assert!(before.running_since.is_some());
    assert_eq!(before.open_tools.len(), 1);
    let interrupted = x.store.copy();
    gate.open();
    x.no_tasks().await;

    let y = world_in(vec![], interrupted, HOUR, x.dir.clone()).await;
    let z = world_in(vec![replies()], y.store.copy(), HOUR, x.dir.clone()).await;
    for host in [&y, &z] {
        let r = host.store.record(&id).unwrap();
        assert_eq!(r.running_since, None);
        assert!(r.cut_mid_turn && r.resumed_after_restart);
        assert!(r.open_tools.is_empty());
        assert_eq!(r.question, before.question);
        assert!(matches!(r.state, SessionState::NeedsYou{ask: a} if a.id==ask));
        assert_eq!(r.queued_turn.unwrap().text, RESTARTED);
        assert!(host.launcher.launched().is_empty());
        assert!(
            matches!(&host.entries(&id)[..], [EntryWhat::Tool{outcome:Some(o),took_ms:None,..}] if o.status==OutcomeStatus::Cut)
        );
    }
    assert_eq!(count(&y.store.calls(), "update"), 1);
    assert_eq!(count(&z.store.calls(), "update"), 0);
    z.answer_question(&ask, words("Rounded")).await.unwrap();
    assert_eq!(z.at_rest(&id).await.state, SessionState::Idle);
    let sent = z.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with(&format!("{RESTARTED}\n\n{QUESTION_ANSWERED}")));
    assert_eq!(sent[0].matches(RESTARTED).count(), 1);
}
