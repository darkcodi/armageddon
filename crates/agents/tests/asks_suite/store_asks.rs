//! The store under test keeps core's rules for asks, runs and sessions: core's own cases
//! (crates/core's `store/agents/tests/asks.rs`), ported, run over the MemoryStore and over
//! core's store itself. Not ported: the Inbox's counts and the table's own checks, which the
//! MemoryStore has no counterpart for.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::store_under_test::TestStore;
use armageddon_agents::host::memory::Base;
use armageddon_agents::host::{
    Ends, HostSessionId, HostStore, NewAsk, RunOutcome, SessionRecord, SessionSetup, StoreError,
    Turn, TurnKind,
};
use armageddon_agents::mcp::{Proposes, RunRef};
use armageddon_agents::{AgentKind, SessionId, SubagentCapability};
use armageddon_proto::local_api::agents::asks::{
    Answer, AskBrief, AskRow, AskState, AskWhat, PermissionChoice, QuestionAnswer,
};
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::agents::{Failure, Held, SessionState};
use armageddon_proto::local_api::ids::{AskId, LiveId, WorkstreamId};
use armageddon_proto::local_api::proposals::AgentKind as ProtoAgentKind;
use armageddon_proto::time::Timestamp;
use serde_json::json;

const RULE: &str = r#"{"tool":"Bash","prefix":["cargo","test"]}"#;

fn t(hm: &str) -> Timestamp {
    format!("2027-01-10T{hm}:00Z").parse().unwrap()
}

fn sid(n: u32) -> HostSessionId {
    HostSessionId::try_from(format!("ses_{n:026}")).unwrap()
}

fn ws(n: u32) -> WorkstreamId {
    WorkstreamId::try_from(format!("ws_{n:026}")).unwrap()
}

/// Session `n`'s number, from its id.
fn number(r: &SessionRecord) -> u32 {
    r.id.as_str().split_once('_').unwrap().1.parse().unwrap()
}

fn record(n: u32, kind: AgentKind, workstream: Option<&WorkstreamId>) -> SessionRecord {
    SessionRecord {
        id: sid(n),
        claude: SessionId::random(),
        setup: SessionSetup {
            kind,
            capability: if kind == AgentKind::Subagent {
                SubagentCapability::WriteFolders
            } else {
                SubagentCapability::ReadOnly
            },
            cwd: format!("/data/runs/r{n}").into(),
            write_dirs: Vec::new(),
            deny_read: Vec::new(),
            sandbox_dir: None,
            model: None,
            prompt: None,
            budget_usd: None,
            workstream: workstream.cloned(),
            parent_session: None,
            label: None,
            playbook_id: None,
            first: Turn {
                text: "FIRST".into(),
                kind: TurnKind::First,
            },
            ends: Ends::Idle,
            proposes: Proposes::Any,
            nonce: None,
            tool_policy: Default::default(),
            active_mcps: Vec::new(),
        },
        model: "claude-haiku-5-5".into(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: t("09:00"),
        },
        started_at: t("09:00"),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        claude_started: false,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: None,
        bridge_waits: Vec::new(),
        question: None,
        open_tools: Vec::new(),
        given_through: None,
        pressed_through: None,
        turn_source: armageddon_agents::mcp::TurnSource::EventDriven,
    }
}

/// Session `n` of `role`, working in `ws` since 09:00 with a run under way.
async fn working(
    store: &TestStore,
    n: u32,
    role: AgentKind,
    ws: Option<&WorkstreamId>,
) -> SessionRecord {
    let r = record(n, role, ws);
    store.save(r.clone(), t("09:00")).await.unwrap();
    let r = back(&r, "09:00");
    store.save(r.clone(), t("09:00")).await.unwrap();
    store
        .start_run(r.id.clone(), RunRef(format!("run-{n}")), t("09:00"))
        .await
        .unwrap();
    r
}

/// `r` working again at `at`, as the host writes it after an answer.
fn back(r: &SessionRecord, at: &str) -> SessionRecord {
    moved(r, SessionState::Working { doing: None }, at)
}

fn moved(r: &SessionRecord, state: SessionState, at: &str) -> SessionRecord {
    let mut r = r.clone();
    r.ended_at = state.ended().then(|| t(at));
    r.running_since = matches!(state, SessionState::Working { .. }).then(|| t(at));
    r.state = state;
    r
}

fn queued(at: &str) -> SessionState {
    SessionState::Queued {
        why: Held::AtOnce,
        since: t(at),
    }
}

fn failed() -> SessionState {
    SessionState::Failed {
        why: Failure::Interrupted,
        retry: true,
    }
}

fn question() -> AskWhat {
    serde_json::from_value(json!({"ask": "question",
        "question": "Round once on the total?",
        "choices": [{"title": "Round once"}, {"title": "Add a line"}]}))
    .unwrap()
}

fn permission(command: &str, rule: bool) -> AskWhat {
    let mut what = json!({"ask": "permission", "tool": {"text": "Bash", "chars": 4},
        "call": {"call": "bash", "command": command}});
    if rule {
        what["always_allow"] = json!({"rule": "bash", "prefix": ["cargo", "test"]});
    }
    serde_json::from_value(what).unwrap()
}

fn ask_id(r: &SessionRecord, n: u32) -> AskId {
    AskId::try_from(format!("ask_{:016}{n:010}", number(r))).unwrap()
}

fn new_ask(r: &SessionRecord, n: u32, what: AskWhat, at: &str) -> NewAsk {
    let rule = match &what {
        AskWhat::Permission(p) => p.always_allow.as_ref().map(|_| RULE.to_owned()),
        AskWhat::Question(_) => None,
    };
    NewAsk {
        id: ask_id(r, n),
        session: r.id.clone(),
        key: format!("k{n}"),
        what,
        rule,
        asked_at: t(at),
        by_rule: false,
    }
}

fn needing(r: &SessionRecord, ask: &NewAsk) -> SessionRecord {
    let mut r = r.clone();
    r.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: ask.id.clone(),
            what: ask.what.clone(),
        }),
    };
    r.ended_at = None;
    r.running_since = None;
    r
}

fn choice(index: u32) -> Answer {
    Answer::Question(QuestionAnswer::Choice { index })
}

fn allow(choice: PermissionChoice) -> Answer {
    Answer::Permission(choice)
}

fn ids(rows: &[AskRow]) -> Vec<String> {
    rows.iter().map(|a| a.id.to_string()).collect()
}

fn state(store: &TestStore, r: &SessionRecord) -> SessionState {
    store.record(&r.id).unwrap().state
}

async fn row(store: &TestStore, id: &AskId) -> AskRow {
    store.ask_row(id.clone()).await.unwrap().unwrap()
}

/// The asks that wait, by id.
fn waiting(store: &TestStore) -> Vec<String> {
    store
        .asks()
        .iter()
        .filter(|a| a.needs_you)
        .map(|a| a.id.to_string())
        .collect()
}

fn refused<T: std::fmt::Debug>(out: Result<T, StoreError>) -> String {
    match out {
        Err(StoreError::Conflict(words)) => words,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

fn invalid_at<T: std::fmt::Debug>(out: Result<T, StoreError>) -> String {
    match out {
        Err(StoreError::Failed(words) | StoreError::Conflict(words)) => words
            .split_once(':')
            .map_or(words.as_str(), |(k, _)| k)
            .to_owned(),
        other => panic!("expected invalid/failed, got {other:?}"),
    }
}

/// Asked, it waits in its session's workstream and the session needs you for it; answered,
/// it leaves and the session works on, in one call each. Answered once: a second answer is
/// `AskEnded` with when, and the same key again answers the first ask and writes nothing.
#[tokio::test]
async fn an_ask_is_answered_once() {
    let store = TestStore::default();
    let w = ws(1);
    let r = working(&store, 1, AgentKind::Subagent, Some(&w)).await;
    let ask = new_ask(&r, 1, question(), "09:05");
    let needs = needing(&r, &ask);
    let asked = store.ask(ask.clone(), Some(needs.clone())).await.unwrap();
    assert_eq!(asked.ask.state, AskState::Waiting);
    assert!(asked.ask.needs_you);
    assert_eq!(asked.ask.kind, ProtoAgentKind::Subagent);
    assert_eq!(asked.ask.workstream.as_ref().unwrap().id, w);
    assert_eq!(asked.ask.asked_at, t("09:05"));
    assert_eq!(asked.changes.asked, vec![asked.ask.clone()]);
    assert!(asked.changes.removed.is_empty());
    assert_eq!(row(&store, &ask.id).await, asked.ask);
    assert_eq!(waiting(&store), [ask.id.to_string()]);
    assert_eq!(state(&store, &r), needs.state);

    let next = back(&r, "09:07");
    let answered = store
        .answer_ask(ask.id.clone(), choice(1), t("09:07"), next.clone())
        .await
        .unwrap();
    let done = AskState::Answered {
        answer: choice(1),
        at: t("09:07"),
    };
    assert_eq!(answered.ask.state, done);
    assert!(!answered.ask.needs_you);
    assert_eq!(answered.changes.removed, vec![answered.ask.clone()]);
    assert!(answered.changes.asked.is_empty());
    assert!(waiting(&store).is_empty());
    assert_eq!(state(&store, &r), next.state);

    match store
        .answer_ask(ask.id.clone(), choice(0), t("09:08"), next.clone())
        .await
    {
        Err(StoreError::AskEnded { state }) => assert_eq!(state, done),
        other => panic!("{other:?}"),
    }
    assert_eq!(row(&store, &ask.id).await.state, done);

    // The host asks again after a crash: the first ask, as it is, and nothing written.
    let again = store.ask(ask.clone(), Some(needs)).await.unwrap();
    assert_eq!(again.ask, answered.ask);
    assert!(again.changes.is_empty());
    assert_eq!(state(&store, &r), next.state);
    // The same key for something else is refused.
    let mut other = ask.clone();
    other.what = permission("ls", false);
    assert!(refused(store.ask(other, None).await).contains("something else"));

    let unknown = ask_id(&r, 9);
    assert!(matches!(
        store.answer_ask(unknown, choice(0), t("09:09"), next).await,
        Err(StoreError::NotFound(s)) if s == "ask"
    ));
}

/// An answer is the ask's own: a question's choice it has, a permission's choice. Refused,
/// it changes nothing.
#[tokio::test]
async fn an_answer_must_be_the_asks_own() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let q = new_ask(&r, 1, question(), "09:05");
    store.ask(q.clone(), Some(needing(&r, &q))).await.unwrap();
    let next = back(&r, "09:06");
    for (answer, path) in [
        (allow(PermissionChoice::AllowOnce), "answer"),
        (choice(2), "answer.index"),
        (
            Answer::Question(QuestionAnswer::Words {
                text: String::new(),
            }),
            "answer.text",
        ),
    ] {
        assert_eq!(
            invalid_at(
                store
                    .answer_ask(q.id.clone(), answer, t("09:06"), next.clone())
                    .await
            ),
            path
        );
    }
    // The session isn't the ask's.
    let other = record(2, AgentKind::Lead, None);
    assert_eq!(
        invalid_at(
            store
                .answer_ask(q.id.clone(), choice(0), t("09:06"), other)
                .await
        ),
        "session"
    );
    assert_eq!(row(&store, &q.id).await.state, AskState::Waiting);
    assert_eq!(state(&store, &r), needing(&r, &q).state);

    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let p = new_ask(&r, 1, permission("ls", false), "09:05");
    store.ask(p.clone(), Some(needing(&r, &p))).await.unwrap();
    let next = back(&r, "09:06");
    assert_eq!(
        invalid_at(
            store
                .answer_ask(p.id.clone(), choice(0), t("09:06"), next.clone())
                .await
        ),
        "answer"
    );
    let empty = allow(PermissionChoice::DenyAndExplain {
        words: String::new(),
    });
    assert_eq!(
        invalid_at(
            store
                .answer_ask(p.id.clone(), empty, t("09:06"), next.clone())
                .await
        ),
        "choice.words"
    );
    // "Always allow" on an ask that offers no rule.
    let always = allow(PermissionChoice::AlwaysAllow);
    assert!(
        refused(
            store
                .answer_ask(p.id.clone(), always, t("09:06"), next)
                .await
        )
        .contains("no rule")
    );
    assert_eq!(row(&store, &p.id).await.state, AskState::Waiting);
}

/// "Always allow" makes the ask's rule, for its workstream and its session's role, in the
/// answer's write: an answer that fails leaves no rule and the ask waiting.
#[tokio::test]
async fn always_allow_makes_its_rule_with_the_answer() {
    let store = TestStore::default();
    let w = ws(1);
    let r = working(&store, 1, AgentKind::Subagent, Some(&w)).await;
    let p = new_ask(&r, 1, permission("cargo test -p billing", true), "09:05");
    store.ask(p.clone(), Some(needing(&r, &p))).await.unwrap();
    let always = allow(PermissionChoice::AlwaysAllow);

    // The session's next record is refused (needing you is not idle's to become): nothing.
    let refused_next = moved(&r, SessionState::Idle, "09:06");
    assert!(
        store
            .answer_ask(p.id.clone(), always.clone(), t("09:06"), refused_next)
            .await
            .is_err()
    );
    assert!(
        store
            .agent_rules(w.clone(), AgentKind::Subagent)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&store, &p.id).await.state, AskState::Waiting);

    store
        .answer_ask(p.id.clone(), always, t("09:06"), back(&r, "09:06"))
        .await
        .unwrap();
    assert_eq!(
        store
            .agent_rules(w.clone(), AgentKind::Subagent)
            .await
            .unwrap(),
        vec![RULE.to_owned()]
    );
    assert!(
        store
            .agent_rules(w, AgentKind::Lead)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .agent_rules(ws(2), AgentKind::Subagent)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.inner().rule_origins(), [(p.id, t("09:06"))]);
}

/// What an ask carries is checked before it is kept: its key, what it asks whole, a rule
/// exactly when it offers one and only in a workstream, a run under way, an id not given
/// before, and a session needing you when it waits.
#[tokio::test]
async fn an_ask_is_checked_before_it_is_kept() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let good = new_ask(&r, 1, question(), "09:05");

    let mut a = good.clone();
    a.key = String::new();
    assert_eq!(invalid_at(store.ask(a.clone(), None).await), "key");
    a.key = "k".repeat(armageddon_agents::host::MAX_ASK_KEY_BYTES + 1);
    assert_eq!(invalid_at(store.ask(a, None).await), "key");

    let mut a = good.clone();
    a.what =
        serde_json::from_value(json!({"ask": "question", "question": "x".repeat(2_001)})).unwrap();
    assert_eq!(invalid_at(store.ask(a.clone(), None).await), "what");
    a.what = serde_json::from_value(json!({"ask": "question", "question": ""})).unwrap();
    assert_eq!(invalid_at(store.ask(a.clone(), None).await), "what");
    // A reason past its bound: proto's fit would cut it.
    a.what = serde_json::from_value(json!({"ask": "permission",
        "tool": {"text": "Bash", "chars": 4},
        "call": {"call": "bash", "command": "ls",
                 "reason": {"text": "x".repeat(201), "chars": 201}}}))
    .unwrap();
    assert_eq!(invalid_at(store.ask(a, None).await), "what");

    // The rule's checks, on a session in a workstream.
    let w = ws(1);
    let c = working(&store, 3, AgentKind::Subagent, Some(&w)).await;
    let mut a = new_ask(&c, 1, question(), "09:05");
    a.rule = Some(RULE.into());
    let needs = needing(&c, &a);
    assert_eq!(invalid_at(store.ask(a, Some(needs)).await), "rule");
    let mut a = new_ask(&c, 1, permission("cargo test", true), "09:05");
    let needs = needing(&c, &a);
    a.rule = None;
    assert_eq!(invalid_at(store.ask(a.clone(), None).await), "rule");
    assert_eq!(
        invalid_at(store.ask(a.clone(), Some(needs.clone())).await),
        "rule"
    );
    a.rule = Some("not json".into());
    assert_eq!(
        invalid_at(store.ask(a.clone(), Some(needs.clone())).await),
        "rule"
    );
    a.rule = Some(format!(
        "\"{}\"",
        "x".repeat(armageddon_agents::host::MAX_RULE_BYTES - 1)
    ));
    assert_eq!(invalid_at(store.ask(a, Some(needs)).await), "rule");
    // A rule needs the session's workstream: this one has none.
    let a = new_ask(&r, 1, permission("cargo test", true), "09:05");
    let needs = needing(&r, &a);
    assert_eq!(invalid_at(store.ask(a, Some(needs)).await), "rule");

    let mut a = good.clone();
    a.by_rule = true;
    assert_eq!(invalid_at(store.ask(a, None).await), "by_rule");

    // A waiting ask on a session that doesn't need you, with no record moving it.
    assert!(refused(store.ask(good.clone(), None).await).contains("needs you"));
    // The record isn't this session's.
    let other = record(2, AgentKind::Lead, None);
    assert_eq!(
        invalid_at(store.ask(good.clone(), Some(needing(&other, &good))).await),
        "session"
    );
    // No such session.
    let mut lost = good.clone();
    lost.session = sid(7);
    assert!(matches!(
        store.ask(lost, None).await,
        Err(StoreError::NotFound(s)) if s == "session"
    ));
    assert!(waiting(&store).is_empty());

    // No run under way.
    store
        .end_run(r.id.clone(), RunOutcome::Rested, t("09:04"), None)
        .await
        .unwrap();
    assert!(refused(store.ask(good.clone(), Some(needing(&r, &good))).await).contains("no run"));
    store
        .start_run(r.id.clone(), RunRef("run-1b".into()), t("09:04"))
        .await
        .unwrap();

    store
        .ask(good.clone(), Some(needing(&r, &good)))
        .await
        .unwrap();
    // The same id under another key.
    let mut a = new_ask(&r, 1, question(), "09:06");
    a.key = "k9".into();
    assert!(refused(store.ask(a, None).await).contains("given before"));
}

/// An ask one of your rules answered is kept answered (allow once, at once) and never waits:
/// its session isn't moved, and it can't be answered again.
#[tokio::test]
async fn an_ask_answered_by_rule_never_waits() {
    let store = TestStore::default();
    let w = ws(1);
    let r = working(&store, 1, AgentKind::Subagent, Some(&w)).await;
    let mut a = new_ask(&r, 1, permission("cargo test -p billing", true), "09:05");
    a.by_rule = true;
    let saved = store.ask(a.clone(), None).await.unwrap();
    assert_eq!(
        saved.ask.state,
        AskState::Answered {
            answer: allow(PermissionChoice::AllowOnce),
            at: t("09:05"),
        }
    );
    assert!(!saved.ask.needs_you);
    assert!(saved.changes.is_empty());
    assert!(waiting(&store).is_empty());
    assert_eq!(state(&store, &r), r.state);
    assert!(matches!(
        store
            .answer_ask(a.id, allow(PermissionChoice::Deny), t("09:06"), r)
            .await,
        Err(StoreError::AskEnded { .. })
    ));
}

/// A run's end withdraws its waiting permission requests, whose process is gone, and writes
/// the session's next record in the same write; its question waits on, and a request
/// already answered isn't touched.
#[tokio::test]
async fn a_runs_end_withdraws_its_permission_requests() {
    let store = TestStore::default();
    let a = working(&store, 1, AgentKind::Lead, None).await;
    let b = working(&store, 2, AgentKind::Lead, None).await;
    let p = new_ask(&a, 1, permission("ls", false), "09:05");
    store.ask(p.clone(), Some(needing(&a, &p))).await.unwrap();
    let q = new_ask(&b, 1, question(), "09:06");
    store.ask(q.clone(), Some(needing(&b, &q))).await.unwrap();

    // Another session's record is refused.
    assert_eq!(
        invalid_at(
            store
                .end_run(
                    a.id.clone(),
                    RunOutcome::Rested,
                    t("09:10"),
                    Some(moved(&b, queued("09:10"), "09:10"))
                )
                .await
        ),
        "session"
    );
    // With the session's next record: run, ask and session in one write.
    let next = moved(&a, queued("09:10"), "09:10");
    let ended = store
        .end_run(
            a.id.clone(),
            RunOutcome::Rested,
            t("09:10"),
            Some(next.clone()),
        )
        .await
        .unwrap();
    assert_eq!(ids(&ended.removed), [p.id.to_string()]);
    assert_eq!(
        ended.removed[0].state,
        AskState::Withdrawn { at: t("09:10") }
    );
    assert_eq!(state(&store, &a), next.state);
    let run = store
        .runs()
        .into_iter()
        .find(|r| r.session == a.id)
        .unwrap();
    assert_eq!(run.ended_at, Some(t("09:10")));
    assert_eq!(run.outcome, Some(RunOutcome::Rested));

    // The question waits on, and its session still names it: no record needed.
    let ended = store
        .end_run(b.id.clone(), RunOutcome::Parked, t("09:10"), None)
        .await
        .unwrap();
    assert!(ended.is_empty());
    assert_eq!(waiting(&store), [q.id.to_string()]);
    assert_eq!(state(&store, &b), needing(&b, &q).state);

    // The run's request and, as the session moves on, its question too.
    let d = working(&store, 4, AgentKind::Lead, None).await;
    let pd = new_ask(&d, 1, permission("ls", false), "09:05");
    store.ask(pd.clone(), Some(needing(&d, &pd))).await.unwrap();
    let qd = new_ask(&d, 2, question(), "09:06");
    store.ask(qd.clone(), None).await.unwrap();
    let ended = store
        .end_run(
            d.id.clone(),
            RunOutcome::Stopped,
            t("09:10"),
            Some(moved(&d, SessionState::Stopped, "09:10")),
        )
        .await
        .unwrap();
    assert_eq!(ids(&ended.removed), [pd.id.to_string(), qd.id.to_string()]);

    // A permission request answered in its run isn't withdrawn at the run's end.
    let c = working(&store, 3, AgentKind::Lead, None).await;
    let pc = new_ask(&c, 1, permission("ls", false), "09:05");
    store.ask(pc.clone(), Some(needing(&c, &pc))).await.unwrap();
    store
        .answer_ask(
            pc.id.clone(),
            allow(PermissionChoice::Deny),
            t("09:06"),
            back(&c, "09:06"),
        )
        .await
        .unwrap();
    let ended = store
        .end_run(c.id.clone(), RunOutcome::Rested, t("09:10"), None)
        .await
        .unwrap();
    assert!(ended.is_empty());
}

/// No call leaves a session needing you for an ask that has ended: a withdrawal, an expiry or
/// a run's end of the ask it names, with no next record, is `Conflict` and writes nothing.
/// An ask it doesn't name ends with no record, and the session names its own still.
#[tokio::test]
async fn a_session_never_needs_you_for_an_ended_ask() {
    let store = TestStore::default();
    let mut asked = Vec::new();
    for n in 1..=3 {
        let r = working(&store, n, AgentKind::Lead, None).await;
        let p = new_ask(&r, 1, permission("ls", false), "09:05");
        store.ask(p.clone(), Some(needing(&r, &p))).await.unwrap();
        asked.push((r, p));
    }
    let before: Vec<_> = asked.iter().map(|(r, _)| store.record(&r.id)).collect();
    let (_, p1) = &asked[0];
    assert!(
        refused(store.withdraw_ask(p1.id.clone(), t("09:06"), None).await)
            .contains("needs you for")
    );
    let (_, p2) = &asked[1];
    assert!(
        refused(store.expire_ask(p2.id.clone(), t("09:06"), None).await).contains("needs you for")
    );
    let (r3, _) = &asked[2];
    assert!(
        refused(
            store
                .end_run(r3.id.clone(), RunOutcome::Rested, t("09:06"), None)
                .await
        )
        .contains("needs you for")
    );
    for ((r, p), before) in asked.iter().zip(&before) {
        assert_eq!(&store.record(&r.id), before);
        assert_eq!(row(&store, &p.id).await.state, AskState::Waiting);
    }
    assert!(
        store
            .runs()
            .iter()
            .any(|run| run.session == r3.id && run.ended_at.is_none())
    );
    assert_eq!(waiting(&store).len(), 3);

    // An ask the session doesn't name: withdrawn, or expired, with no record.
    let (r, p) = &asked[0];
    let second = new_ask(r, 2, permission("ls -l", false), "09:06");
    let third = new_ask(r, 3, permission("ls -a", false), "09:06");
    store.ask(second.clone(), None).await.unwrap();
    store.ask(third.clone(), None).await.unwrap();
    let out = store
        .withdraw_ask(second.id.clone(), t("09:07"), None)
        .await
        .unwrap();
    assert_eq!(ids(&out.changes.removed), [second.id.to_string()]);
    let out = store
        .expire_ask(third.id.clone(), t("09:07"), None)
        .await
        .unwrap();
    assert_eq!(ids(&out.changes.removed), [third.id.to_string()]);
    assert_eq!(state(&store, r), needing(r, p).state);
    assert_eq!(row(&store, &p.id).await.state, AskState::Waiting);
}

/// At a restart, the runs under way end and their permission requests are withdrawn in the
/// same write, at the run's end (its last entry); a question waits on with no process, and
/// its session still needs you. The session left needing you for a withdrawn request is the
/// host's restart rule's to move: to queued, or failed; naming the request again is refused.
#[tokio::test]
async fn a_restart_withdraws_permission_requests_and_keeps_questions() {
    for host_moves_to in [queued("09:30"), failed()] {
        let store = TestStore::default();
        let a = working(&store, 1, AgentKind::Lead, None).await;
        let b = working(&store, 2, AgentKind::Lead, None).await;
        let p = new_ask(&a, 1, permission("ls", false), "09:05");
        store.ask(p.clone(), Some(needing(&a, &p))).await.unwrap();
        store
            .append(
                a.id.clone(),
                t("09:07"),
                EntryWhat::Words {
                    text: "waiting".into(),
                },
            )
            .await
            .unwrap();
        let q = new_ask(&b, 1, question(), "09:06");
        store.ask(q.clone(), Some(needing(&b, &q))).await.unwrap();
        // A run with no entry: it ended at its start, before the ask.
        let c = working(&store, 3, AgentKind::Lead, None).await;
        let pc = new_ask(&c, 1, permission("ls", false), "09:05");
        store.ask(pc.clone(), Some(needing(&c, &pc))).await.unwrap();
        assert_eq!(waiting(&store).len(), 3);

        let out = store.interrupt_runs().await.unwrap();
        assert_eq!(out.runs, 3);
        assert_eq!(
            ids(&out.asks.removed),
            [p.id.to_string(), pc.id.to_string()]
        );
        // At the run's end, its last entry after the ask; never before the ask.
        assert_eq!(
            out.asks.removed[0].state,
            AskState::Withdrawn { at: t("09:07") }
        );
        assert_eq!(
            out.asks.removed[1].state,
            AskState::Withdrawn { at: t("09:05") }
        );
        assert_eq!(waiting(&store), [q.id.to_string()]);
        assert_eq!(state(&store, &b), needing(&b, &q).state);
        assert!(store.interrupt_runs().await.unwrap().asks.is_empty());

        // The host's restart rule: naming the withdrawn request is refused; moving on isn't.
        assert!(refused(store.save(needing(&a, &p), t("09:30")).await).contains("doesn't"));
        let moved_on = moved(&a, host_moves_to, "09:30");
        store.save(moved_on.clone(), t("09:30")).await.unwrap();
        assert_eq!(state(&store, &a), moved_on.state);
    }
}

/// The first of an answer, a withdrawal and the driver's expiry wins: after it, an answer is
/// `AskEnded` with when, a withdrawal or an expiry changes nothing. A question never expires.
#[tokio::test]
async fn the_first_end_of_an_ask_wins() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let p = new_ask(&r, 1, permission("ls", false), "09:05");
    store.ask(p.clone(), Some(needing(&r, &p))).await.unwrap();
    store
        .answer_ask(
            p.id.clone(),
            allow(PermissionChoice::Deny),
            t("09:06"),
            back(&r, "09:06"),
        )
        .await
        .unwrap();
    let answered = row(&store, &p.id).await;
    for out in [
        store
            .expire_ask(p.id.clone(), t("09:07"), None)
            .await
            .unwrap(),
        store
            .withdraw_ask(p.id.clone(), t("09:07"), Some(back(&r, "09:07")))
            .await
            .unwrap(),
    ] {
        assert_eq!(out.ask, answered);
        assert!(out.changes.is_empty());
    }
    // The session wasn't written by the withdrawal that changed nothing.
    assert_eq!(store.record(&r.id).unwrap(), back(&r, "09:06"));

    let p2 = new_ask(&r, 2, permission("ls -l", false), "09:10");
    store.ask(p2.clone(), Some(needing(&r, &p2))).await.unwrap();
    let next = back(&r, "09:12");
    let expired = store
        .expire_ask(p2.id.clone(), t("09:12"), Some(next.clone()))
        .await
        .unwrap();
    assert_eq!(expired.ask.state, AskState::Expired { at: t("09:12") });
    assert_eq!(expired.changes.removed, vec![expired.ask.clone()]);
    assert_eq!(state(&store, &r), next.state);
    match store
        .answer_ask(
            p2.id.clone(),
            allow(PermissionChoice::AllowOnce),
            t("09:13"),
            next,
        )
        .await
    {
        Err(StoreError::AskEnded { state }) => {
            assert_eq!(state, AskState::Expired { at: t("09:12") });
        }
        other => panic!("{other:?}"),
    }

    let q = new_ask(&r, 3, question(), "09:20");
    store.ask(q.clone(), Some(needing(&r, &q))).await.unwrap();
    assert!(
        refused(store.expire_ask(q.id.clone(), t("09:30"), None).await).contains("doesn't expire")
    );
    let withdrawn = store
        .withdraw_ask(q.id.clone(), t("09:31"), Some(back(&r, "09:31")))
        .await
        .unwrap();
    assert_eq!(withdrawn.ask.state, AskState::Withdrawn { at: t("09:31") });
}

/// Two permission requests wait, the session naming one. Answering it with the session
/// naming the other leaves the other waiting and named; moving off needing you withdraws
/// every ask still waiting.
#[tokio::test]
async fn a_session_may_wait_on_two_asks() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let p1 = new_ask(&r, 1, permission("ls", false), "09:05");
    let p2 = new_ask(&r, 2, permission("ls -l", false), "09:05");
    store.ask(p1.clone(), Some(needing(&r, &p1))).await.unwrap();
    // The second asked with the session as it was.
    let second = store.ask(p2.clone(), None).await.unwrap();
    assert_eq!(ids(&second.changes.asked), [p2.id.to_string()]);
    assert_eq!(state(&store, &r), needing(&r, &p1).state);

    let answered = store
        .answer_ask(
            p1.id.clone(),
            allow(PermissionChoice::AllowOnce),
            t("09:06"),
            needing(&r, &p2),
        )
        .await
        .unwrap();
    assert_eq!(ids(&answered.changes.removed), [p1.id.to_string()]);
    assert_eq!(state(&store, &r), needing(&r, &p2).state);
    assert_eq!(row(&store, &p2.id).await.state, AskState::Waiting);

    // Both waiting, one answered or expired with the session working again: the other is
    // withdrawn in that call.
    for expire in [false, true] {
        let store = TestStore::default();
        let r = working(&store, 1, AgentKind::Lead, None).await;
        store.ask(p1.clone(), Some(needing(&r, &p1))).await.unwrap();
        store.ask(p2.clone(), None).await.unwrap();
        let next = back(&r, "09:06");
        let out = if expire {
            store
                .expire_ask(p1.id.clone(), t("09:06"), Some(next))
                .await
                .unwrap()
        } else {
            let deny = allow(PermissionChoice::Deny);
            store
                .answer_ask(p1.id.clone(), deny, t("09:06"), next)
                .await
                .unwrap()
        };
        assert_eq!(
            ids(&out.changes.removed),
            [p1.id.to_string(), p2.id.to_string()],
            "{expire}"
        );
        assert_eq!(
            out.changes.removed[1].state,
            AskState::Withdrawn { at: t("09:06") }
        );
        assert!(waiting(&store).is_empty());
    }

    // Both waiting, then stopped: both withdrawn, with the stop.
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    store.ask(p1.clone(), Some(needing(&r, &p1))).await.unwrap();
    store.ask(p2.clone(), Some(needing(&r, &p2))).await.unwrap();
    let stopped = moved(&r, SessionState::Stopped, "09:08");
    let saved = store.save(stopped, t("09:08")).await.unwrap();
    assert_eq!(ids(&saved.removed), [p1.id.to_string(), p2.id.to_string()]);
    for row in &saved.removed {
        assert_eq!(row.state, AskState::Withdrawn { at: t("09:08") });
    }
    assert!(waiting(&store).is_empty());
}

/// Opening live from a question withdraws it: you answer it in the terminal.
#[tokio::test]
async fn live_from_a_question_withdraws_it() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let q = new_ask(&r, 1, question(), "09:05");
    store.ask(q.clone(), Some(needing(&r, &q))).await.unwrap();
    store
        .end_run(r.id.clone(), RunOutcome::Parked, t("09:06"), None)
        .await
        .unwrap();
    assert_eq!(waiting(&store).len(), 1);
    let live = moved(
        &r,
        SessionState::Live {
            since: t("09:07"),
            live: LiveId::try_from("live_01JFQ0000000000000000LIVE1").unwrap(),
        },
        "09:07",
    );
    let saved = store.save(live, t("09:07")).await.unwrap();
    assert_eq!(ids(&saved.removed), [q.id.to_string()]);
    assert_eq!(
        row(&store, &q.id).await.state,
        AskState::Withdrawn { at: t("09:07") }
    );
    assert!(waiting(&store).is_empty());
}

/// A session needs you only for an ask of its own that waits: one answered, one unknown or
/// another session's is refused, and nothing is written.
#[tokio::test]
async fn a_session_names_only_its_own_waiting_ask() {
    let store = TestStore::default();
    let a = working(&store, 1, AgentKind::Lead, None).await;
    let b = working(&store, 2, AgentKind::Lead, None).await;
    let pa = new_ask(&a, 1, permission("ls", false), "09:05");
    store.ask(pa.clone(), Some(needing(&a, &pa))).await.unwrap();
    let pb = new_ask(&b, 1, permission("ls", false), "09:05");
    store.ask(pb.clone(), Some(needing(&b, &pb))).await.unwrap();

    // Another session's ask.
    let before = store.record(&a.id);
    assert!(refused(store.save(needing(&a, &pb), t("09:06")).await).contains("doesn't"));
    // An ask never made.
    let never = new_ask(&a, 5, question(), "09:06");
    assert!(refused(store.save(needing(&a, &never), t("09:06")).await).contains("doesn't"));
    assert_eq!(store.record(&a.id), before);

    // One answered: the host may not name it again.
    store
        .answer_ask(
            pa.id.clone(),
            allow(PermissionChoice::AllowOnce),
            t("09:07"),
            back(&a, "09:07"),
        )
        .await
        .unwrap();
    let q = new_ask(&a, 2, question(), "09:08");
    store.ask(q.clone(), Some(needing(&a, &q))).await.unwrap();
    assert!(refused(store.save(needing(&a, &pa), t("09:09")).await).contains("doesn't"));
    assert!(store.save(needing(&a, &q), t("09:09")).await.is_ok());
}

/// Asking moves the session in the same write: an ask whose session record is refused isn't
/// kept, and the session is as it was.
#[tokio::test]
async fn an_ask_and_its_session_are_one_write() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let r = moved(&r, SessionState::Idle, "09:04");
    store.save(r.clone(), t("09:04")).await.unwrap();
    let q = new_ask(&r, 1, question(), "09:05");
    let before = store.record(&r.id);
    // Idle can't become needing you.
    assert!(refused(store.ask(q.clone(), Some(needing(&r, &q))).await).contains("can't become"));
    assert_eq!(store.ask_row(q.id).await.unwrap(), None);
    assert_eq!(store.record(&r.id), before);
    assert!(waiting(&store).is_empty());
}

/// A session moves only as core lets it: needing you never rests or ends well, an ended one
/// goes only to queued or live, `ended_at` is set exactly when it has ended, and what it was
/// made with never changes.
#[tokio::test]
async fn a_session_moves_only_as_core_allows() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Lead, None).await;
    let p = new_ask(&r, 1, permission("ls", false), "09:05");
    store.ask(p.clone(), Some(needing(&r, &p))).await.unwrap();
    for to in [SessionState::Idle, SessionState::Done { summary: None }] {
        assert!(
            refused(store.save(moved(&r, to, "09:06"), t("09:06")).await).contains("can't become")
        );
    }
    let stopped = moved(&r, SessionState::Stopped, "09:06");
    store.save(stopped.clone(), t("09:06")).await.unwrap();
    assert!(refused(store.save(back(&r, "09:07"), t("09:07")).await).contains("can't become"));
    let mut no_end = stopped.clone();
    no_end.ended_at = None;
    assert_eq!(invalid_at(store.save(no_end, t("09:07")).await), "ended_at");
    let mut elsewhere = moved(&stopped, queued("09:08"), "09:08");
    elsewhere.setup.cwd = "/data/runs/other".into();
    assert!(refused(store.save(elsewhere, t("09:08")).await).contains("cwd never changes"));
    store
        .save(moved(&r, queued("09:08"), "09:08"), t("09:08"))
        .await
        .unwrap();
    let fresh = moved(
        &record(2, AgentKind::Lead, None),
        SessionState::Idle,
        "09:00",
    );
    assert!(refused(store.save(fresh, t("09:00")).await).contains("not yet made"));
}

#[tokio::test]
async fn a_record_cannot_name_a_permission_already_answered_by_rule_as_its_question() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Subagent, Some(&ws(1))).await;
    let q = new_ask(&r, 1, question(), "09:05");
    let mut next = needing(&r, &q);
    store.ask(q.clone(), Some(next.clone())).await.unwrap();
    let mut p = new_ask(&r, 2, permission("cargo test", true), "09:06");
    p.by_rule = true;
    let AskWhat::Question(question) = q.what else {
        panic!("question")
    };
    next.question = Some(armageddon_agents::host::WaitingQuestion {
        id: p.id.clone(),
        key: q.key,
        question,
        asked_at: q.asked_at,
    });
    assert!(matches!(
        store.ask(p.clone(), Some(next)).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(store.ask_row(p.id).await.unwrap().is_none());
}

fn copy_of(a: &NewAsk) -> armageddon_agents::host::WaitingQuestion {
    let AskWhat::Question(question) = a.what.clone() else {
        panic!("question")
    };
    armageddon_agents::host::WaitingQuestion {
        id: a.id.clone(),
        key: a.key.clone(),
        question,
        asked_at: a.asked_at,
    }
}

#[tokio::test]
async fn wire_a_waiting_permission_cannot_be_the_question() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Subagent, Some(&ws(1))).await;
    let q = new_ask(&r, 1, question(), "09:05");
    let mut next = needing(&r, &q);
    next.question = Some(copy_of(&q));
    store.ask(q.clone(), Some(next.clone())).await.unwrap();
    let p = new_ask(&r, 2, permission("cargo test", true), "09:06");
    let mut wrong = copy_of(&q);
    wrong.id = p.id.clone();
    wrong.key = p.key.clone();
    wrong.asked_at = p.asked_at;
    next.question = Some(wrong);
    assert!(matches!(
        store.ask(p.clone(), Some(next.clone())).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(store.ask_row(p.id.clone()).await.unwrap().is_none());
    store.ask(p.clone(), None).await.unwrap();
    assert!(matches!(
        store.save(next.clone(), t("09:07")).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store
            .end_run(r.id.clone(), RunOutcome::Rested, t("09:07"), Some(next))
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(row(&store, &p.id).await.state, AskState::Waiting);
}

#[tokio::test]
async fn wire_question_matches_its_whole_ask_even_behind_a_permission() {
    let store = TestStore::default();
    let r = working(&store, 1, AgentKind::Subagent, None).await;
    let p = new_ask(&r, 1, permission("ls", false), "09:04");
    let mut next = needing(&r, &p);
    store.ask(p.clone(), Some(next.clone())).await.unwrap();
    let mut what = question();
    let AskWhat::Question(text) = &mut what else {
        panic!("question")
    };
    text.question = "界".repeat(1000);
    let q = new_ask(&r, 2, what, "09:05");
    let mut key = copy_of(&q);
    key.key.push('x');
    let mut words = copy_of(&q);
    words.question.question.push('?');
    let mut choice = copy_of(&q);
    choice.question.choices.clear();
    let mut time = copy_of(&q);
    time.asked_at = t("09:06");
    let changes = [key, words, choice, time];
    for bad in &changes {
        next.question = Some(bad.clone());
        assert!(matches!(
            store.ask(q.clone(), Some(next.clone())).await,
            Err(StoreError::Conflict(_))
        ));
        assert!(store.ask_row(q.id.clone()).await.unwrap().is_none());
    }
    next.question = Some(copy_of(&q));
    store.ask(q.clone(), Some(next.clone())).await.unwrap();
    store.save(next.clone(), t("09:06")).await.unwrap();
    for bad in changes {
        next.question = Some(bad);
        assert!(matches!(
            store.save(next.clone(), t("09:07")).await,
            Err(StoreError::Conflict(_))
        ));
    }
    let mut rest = needing(&r, &q);
    rest.question = Some(copy_of(&q));
    store
        .end_run(
            r.id.clone(),
            RunOutcome::Rested,
            t("09:08"),
            Some(rest.clone()),
        )
        .await
        .unwrap();
    assert_eq!(store.session(r.id).await.unwrap(), Some(rest));
    assert!(!row(&store, &p.id).await.needs_you);
}
