//! A board card's line and agent (M9): the first of [`Line`]'s order that holds, read from the
//! rows the frame's cards stand for, and each read on an index.

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{AskBrief, AskWhat};
use armageddon_proto::local_api::proposals::{AcceptSuggestion, AgentRole, Cause, RejectProposal};
use armageddon_proto::local_api::workstreams::{
    AgentNow, AgentState, AskOf, Line, ListWorkstreams, WorkstreamHead,
};
use armageddon_proto::local_api::{AskId, dev::Target};

use super::super::super::workstreams::line::{
    CURRENT_AGENT, FIRST_DECISION, OLDEST_ASK, OLDEST_WATCH, STARTED,
};
use super::super::agent::session;
use super::*;
use crate::store::{MayPropose, NewAsk, SessionRecord};

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/local_api")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn head_of(store: &Store, id: &WorkstreamId) -> WorkstreamHead {
    page(store, id).head
}

/// A session of `role` in `ws`, working since `at`.
fn working(store: &mut Store, role: AgentRole, ws: &WorkstreamId, at: &str) -> SessionRecord {
    session(store, at, role, None, MayPropose::Any, Some(ws.as_str()))
}

/// The `n`th ask of `s`, asking `what` at `at`: `s` now needs you for it.
fn ask(store: &mut Store, s: &mut SessionRecord, n: u32, what: AskWhat, at: &str) -> AskId {
    if n == 1 {
        store
            .start_run(&s.id, &format!("run-{}", s.id), t(at).into())
            .unwrap();
    }
    let new = NewAsk {
        id: crate::ids::ask_id(t(at)).unwrap(),
        session: s.id.clone(),
        key: format!("k{n}"),
        what: what.clone(),
        rule: None,
        asked_at: t(at).into(),
        by_rule: false,
    };
    s.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: new.id.clone(),
            what,
        }),
    };
    s.running_since = Some(t(at).into());
    store.ask(&new, Some(s)).unwrap();
    new.id
}

/// The investigator's Splunk search, as the agents' fixture asks it, without "Always allow"
/// (offered only with its rule).
fn splunk_search() -> AskWhat {
    let mut what = fixture("objects/asks.json")[0]["what"].clone();
    what.as_object_mut().unwrap().remove("always_allow");
    serde_json::from_value(what).unwrap()
}

fn question() -> AskWhat {
    serde_json::from_value(json!({"ask": "question", "question": "Thursday or Friday?",
        "choices": [{"title": "Thursday"}, {"title": "Friday"}]}))
    .unwrap()
}

/// The preview card `n` (its cause, its action) proposed into `ws` under `key`.
fn decision(store: &mut Store, n: usize, ws: &WorkstreamId, key: &str) -> ProposalId {
    let mut params = dev(&previews()[n], key);
    params.workstream = Target::Existing { id: ws.clone() };
    let (made, _) = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    made.proposal
}

/// Priya's reply on OPS-7, as the briefing waits on it.
fn priyas_reply() -> WatchFor {
    serde_json::from_value(fixture("methods/briefings.get.json")["response"]["result"]
        ["waiting_on"]["rows"][0]["watch"]["watch"]
        .clone())
    .unwrap()
}

/// Dana assigns PAY-57 to you, and you accept "Start a workstream for PAY-57?": the
/// workstream it made.
fn started_by_dana(store: &mut Store) -> (WorkstreamId, Cause) {
    let mut hello = serde_json::to_value(hello_every(
        "jira",
        world_kinds("jira"),
        &[("c", "c")],
        None,
    ))
    .unwrap();
    hello["account"] = json!({"id": "557058:zed", "name": "zed", "display_name": "Zed Zed"});
    store
        .set_hello(
            &bridge("jira"),
            &serde_json::from_value(hello).unwrap(),
            t("08:00"),
        )
        .unwrap();
    let assigned = json!({"id": "jira:changelog:PAY-57:1", "kind": "ticket.assigned",
        "occurred_at": "2026-12-15T11:04:00Z", "scope": "c", "subject": "jira:issue:PAY-57",
        "subject_title": "PAY-57 Refund webhook retries", "text": "Assigned to zed",
        "actor": {"id": "557058:dana", "name": "dana", "display_name": "Dana Kim"},
        "fields": {"assignee": "zed"}});
    let out = push(store, "jira", vec![assigned], t("11:05"));
    let suggestion = out.suggested[0].clone();
    let cause = get(store, &suggestion).brief.cause.unwrap();
    let (brief, _) = store
        .accept_suggestion(&AcceptSuggestion { id: suggestion }, t("11:24"))
        .unwrap();
    let ProposalState::Accepted {
        workstream: Some(id),
        ..
    } = brief.state
    else {
        panic!("{:?}", brief.state)
    };
    (id, cause)
}

/// The frame's cards, each from the rows it stands for: Checkout's investigator asks for a
/// Splunk search (over its decision) and needs you; PAY-42's is Dana's ask; RV118's Sam's review;
/// OPS-7 waits on Priya's reply; PAY-57 was assigned by Dana; Billing's Coder works, with no
/// line until the Coder's job store gives `fixing`.
#[test]
fn the_board_frames_cards_are_read_from_their_rows() {
    let mut store = world();
    let checkout = new_ws(
        &mut store,
        "Checkout latency after v2.31.0",
        &[],
        t("09:00"),
    );
    decision(&mut store, 3, &checkout, "chk");
    let mut investigator = working(&mut store, AgentRole::Investigator, &checkout, "11:10");
    ask(&mut store, &mut investigator, 1, splunk_search(), "11:15");
    let head = head_of(&store, &checkout);
    assert_eq!(
        head.line,
        Some(Line::Asks {
            role: AgentRole::Investigator,
            of: AskOf::Request {
                bridge: bridge("splunk"),
                kind: "search".parse().unwrap()
            }
        })
    );
    assert_eq!(
        head.agent,
        Some(AgentNow {
            role: AgentRole::Investigator,
            state: AgentState::NeedsYou
        })
    );
    assert_eq!(head.needs_you, 2);

    let pay42 = new_ws(&mut store, "PAY-42 Refund rounding", &[], t("09:00"));
    decision(&mut store, 0, &pay42, "pay42");
    let rv118 = new_ws(&mut store, "Review: pay/api!118", &[], t("09:00"));
    decision(&mut store, 2, &rv118, "rv118");
    for (ws, n) in [(&pay42, 0), (&rv118, 2)] {
        let head = head_of(&store, ws);
        assert_eq!(
            head.line,
            Some(Line::Decision {
                cause: previews()[n].brief.cause.clone().unwrap()
            }),
            "{}",
            head.title
        );
        assert_eq!(head.agent, None);
    }

    let ops7 = new_ws(
        &mut store,
        "OPS-7 Rotate staging certificates",
        &["jira:issue:OPS-7"],
        t("09:00"),
    );
    let (watch, _) = add_watch(&mut store, &ops7, priyas_reply(), day(-1, "17:32"));
    assert_eq!(
        head_of(&store, &ops7).line,
        Some(Line::WaitingOn {
            watch: priyas_reply(),
            since: watch.created_at
        })
    );

    let (pay57, cause) = started_by_dana(&mut store);
    assert!(matches!(&cause, Cause::Assigned { by, .. } if by.name == "dana"));
    assert_eq!(head_of(&store, &pay57).line, Some(Line::Started { cause }));

    let billing = new_ws(&mut store, "Billing: move to minor units", &[], t("09:00"));
    working(&mut store, AgentRole::Coder, &billing, "11:00");
    let head = head_of(&store, &billing);
    assert_eq!(
        (head.line, head.agent),
        (
            None,
            Some(AgentNow {
                role: AgentRole::Coder,
                state: AgentState::Working
            })
        )
    );

    // The list is the page's head, each card the same.
    let list = store.workstreams(&ListWorkstreams::default()).unwrap();
    for head in &list.workstreams {
        assert_eq!(*head, head_of(&store, &head.id), "{}", head.title);
    }
}

/// When every line holds, the first in the order shows; each that stops holding gives the next:
/// the ask answered, the decision rejected, the watch fired, and how it started is left.
#[test]
fn the_first_line_that_holds_shows() {
    let mut store = world();
    let (ws, cause) = started_by_dana(&mut store);
    add_watch(&mut store, &ws, priyas_reply(), t("11:25"));
    let card = decision(&mut store, 0, &ws, "d1");
    let mut coder = working(&mut store, AgentRole::Coder, &ws, "11:26");
    let asked = ask(&mut store, &mut coder, 1, question(), "11:27");
    let kind = |store: &Store| match head_of(store, &ws).line {
        Some(Line::Asks { .. }) => "asks",
        Some(Line::Decision { .. }) => "decision",
        Some(Line::WaitingOn { .. }) => "waiting_on",
        Some(Line::Started { .. }) => "started",
        other => panic!("{other:?}"),
    };
    assert_eq!(kind(&store), "asks");

    coder.state = SessionState::Working { doing: None };
    store
        .answer_ask(
            &asked,
            &serde_json::from_value(json!({"answer": "choice", "index": 0})).unwrap(),
            t("11:28").into(),
            &coder,
        )
        .unwrap();
    assert_eq!(kind(&store), "decision");

    store
        .reject(
            &RejectProposal {
                id: card,
                reason: None,
            },
            t("11:29"),
        )
        .unwrap();
    assert_eq!(kind(&store), "waiting_on");

    let reply = json!({"id": "jira:comment:OPS-7:2", "kind": "ticket.commented",
        "occurred_at": "2026-12-15T11:30:00Z", "scope": "c", "subject": "jira:issue:OPS-7",
        "text": "Done", "actor": {"id": "557058:priya", "name": "priya",
        "display_name": "Priya Nair"}});
    push(&mut store, "jira", vec![reply], t("11:30"));
    assert_eq!(head_of(&store, &ws).line, Some(Line::Started { cause }));
}

/// What an ask asks for, by its call alone: a question, a command, a file, a bridge's request,
/// any other tool. Never its words.
#[test]
fn an_asks_line_names_what_it_asks_for_by_its_call() {
    let permission = |call: Value| -> AskWhat {
        serde_json::from_value(
            json!({"ask": "permission", "tool": {"text": "T", "chars": 1},
            "call": call}),
        )
        .unwrap()
    };
    let cases = [
        (question(), AskOf::Question),
        (
            permission(json!({"call": "bash", "command": "cargo test -p billing"})),
            AskOf::Command,
        ),
        (
            permission(json!({"call": "file", "path": "src/billing/proration.rs",
                "new_chars": 33})),
            AskOf::File,
        ),
        (
            splunk_search(),
            AskOf::Request {
                bridge: bridge("splunk"),
                kind: "search".parse().unwrap(),
            },
        ),
        (
            permission(json!({"call": "other", "input": "{}"})),
            AskOf::Tool,
        ),
    ];
    for (n, (what, of)) in cases.into_iter().enumerate() {
        let mut store = world();
        let ws = new_ws(&mut store, "Asks", &[], t("09:00"));
        let mut coder = working(&mut store, AgentRole::Coder, &ws, "11:00");
        ask(&mut store, &mut coder, 1, what, "11:01");
        assert_eq!(
            head_of(&store, &ws).line,
            Some(Line::Asks {
                role: AgentRole::Coder,
                of
            }),
            "case {n}"
        );
    }
}

/// A decision needs a cause to be a line: without one the next line shows. A card that no
/// longer needs you isn't one.
#[test]
fn a_decision_without_a_cause_is_no_line() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], t("09:00"));
    let mut params = dev(&previews()[1], "no-cause");
    assert!(params.cause.is_none());
    params.workstream = Target::Existing { id: ws.clone() };
    store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    let head = head_of(&store, &ws);
    assert_eq!((head.needs_you, head.line), (1, None));
}

/// The card's agent: the first open session by the sessions' rank (needs you, working, the rest),
/// then the newest; an ended one never.
#[test]
fn the_agent_is_the_first_open_session_by_rank() {
    let mut store = world();
    let ws = new_ws(&mut store, "Agents", &[], t("09:00"));
    let state = |store: &Store| head_of(store, &ws).agent.map(|a| (a.role, a.state));
    let mut idle = working(&mut store, AgentRole::Reviewer, &ws, "11:00");
    idle.state = serde_json::from_value(json!({"state": "idle"})).unwrap();
    idle.running_since = None;
    store.save_session(&idle, t("11:01").into()).unwrap();
    assert_eq!(state(&store), Some((AgentRole::Reviewer, AgentState::Idle)));
    let mut coder = working(&mut store, AgentRole::Coder, &ws, "10:00");
    assert_eq!(state(&store), Some((AgentRole::Coder, AgentState::Working)));
    let mut investigator = working(&mut store, AgentRole::Investigator, &ws, "09:30");
    ask(&mut store, &mut investigator, 1, splunk_search(), "11:05");
    assert_eq!(
        state(&store),
        Some((AgentRole::Investigator, AgentState::NeedsYou))
    );
    // Ended, it is no one's agent; the newest of the rest stays.
    coder.state = serde_json::from_value(json!({"state": "done", "summary": "fixed"})).unwrap();
    coder.ended_at = Some(t("11:06").into());
    coder.running_since = None;
    store.save_session(&coder, t("11:06").into()).unwrap();
    assert_eq!(
        state(&store),
        Some((AgentRole::Investigator, AgentState::NeedsYou))
    );
}

/// The board reads a thousand heads and counts the rest, each card with its line and agent,
/// over workstreams with long histories. Each line's and the agent's read is on an index.
#[test]
fn a_thousand_cards_read_their_lines_on_indexes() {
    let store = world();
    let conn = store.connection();
    let ns = |m: i64| now_ns(t("09:00")).unwrap() + m * 1_000_000_000;
    // 1,100 workstreams, written as rows: the read is what is measured.
    conn.execute_batch("BEGIN").unwrap();
    let mut ids = Vec::new();
    for n in 0..1_100i64 {
        let id = format!("ws_01JFW{n:021}");
        conn.execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, ?2, 'doing', ?3, ?3)",
            params![id, format!("W{n}"), ns(n)],
        )
        .unwrap();
        // Five ended watches and a live one: the line reads the live one alone.
        for k in 0..6i64 {
            conn.execute(
                "INSERT INTO watches (id, workstream_id, subject, watch, created_at, expires_at,
                   ended, ended_at)
                 VALUES (?1, ?2, 'jira:issue:OPS-7', ?3, ?4, ?5, ?6, ?7)",
                params![
                    format!("watch_{n:020}{k:06}"),
                    id,
                    serde_json::to_string(&priyas_reply()).unwrap(),
                    ns(k),
                    ns(k + 100_000),
                    (k < 5).then_some("expired"),
                    (k < 5).then(|| ns(k + 1)),
                ],
            )
            .unwrap();
        }
        ids.push(id);
    }
    conn.execute_batch("COMMIT").unwrap();
    let started = std::time::Instant::now();
    let list = store.workstreams(&ListWorkstreams::default()).unwrap();
    let took = started.elapsed();
    eprintln!("the board's 1,000 heads read in {took:?}");
    assert_eq!((list.workstreams.len(), list.more), (1_000, 100));
    assert!(
        list.workstreams
            .iter()
            .all(|h| matches!(h.line, Some(Line::WaitingOn { .. })))
    );

    let conn = store.connection();
    for (name, sql) in [
        ("asks", OLDEST_ASK),
        ("decision", FIRST_DECISION),
        ("waiting_on", OLDEST_WATCH),
        ("agent", CURRENT_AGENT),
    ] {
        let plan = plan(conn, sql, &ids[0]);
        assert!(!plan.is_empty(), "{name}");
        for step in &plan {
            assert!(!step.starts_with("SCAN"), "{name}: {plan:?}");
        }
    }
}

/// How the started line's read runs: on core's `proposals_started`, not over every accepted
/// proposal.
#[test]
#[ignore = "needs proposals_started (V46)"]
fn the_started_line_reads_on_its_index() {
    let store = world();
    let plan = plan(store.connection(), STARTED, "ws_01JFW000000000000000000001");
    assert!(
        plan.iter().any(|s| s.contains("proposals_started")),
        "{plan:?}"
    );
    assert!(plan.iter().all(|s| !s.starts_with("SCAN")), "{plan:?}");
}

/// Each step of `sql`'s query plan, for `id`.
fn plan(conn: &rusqlite::Connection, sql: &str, id: &str) -> Vec<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    stmt.query_map([id], |r| r.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
