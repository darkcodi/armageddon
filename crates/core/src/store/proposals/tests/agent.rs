//! An agent's proposals: a new card, or a revision of the one its session has open.

use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::ids::{ModelName, SessionId};
use armageddon_proto::local_api::proposals::Defer;
use armageddon_proto::local_api::proposals::{
    AgentRole, DeferProposal, Provenance, RejectProposal, SaveDraft,
};
use armageddon_proto::local_api::{ApiErrorCode, Approver, ProposalState, StateName};

use super::autonomy::set;
use super::*;
use crate::effects::Executed;
use crate::store::{AgentProposed, MayPropose, SessionRecord};

const DANA: &str = "slack:msg:C0123:1734259200.000100";

/// A drafter of Dana's thread, working since `at`, in `workstream`.
pub(super) fn drafter(store: &mut Store, at: &str, workstream: Option<&str>) -> SessionRecord {
    let proposes = MayPropose::Reply {
        bridge: bridge("slack"),
        r#in: DANA.parse().unwrap(),
    };
    session(
        store,
        at,
        AgentRole::Drafter,
        Some(DANA),
        proposes,
        workstream,
    )
}

/// A session of `role`, working since `at`.
pub(super) fn session(
    store: &mut Store,
    at: &str,
    role: AgentRole,
    thread: Option<&str>,
    proposes: MayPropose,
    workstream: Option<&str>,
) -> SessionRecord {
    let mut r = unsaved(at, role, thread, proposes, workstream);
    store.save_session(&r, t(at).into()).unwrap();
    r.state = SessionState::Working { doing: None };
    r.running_since = Some(t(at).into());
    store.save_session(&r, t(at).into()).unwrap();
    r
}

/// A session of `role`, queued at `at`, not yet saved.
fn unsaved(
    at: &str,
    role: AgentRole,
    thread: Option<&str>,
    proposes: MayPropose,
    workstream: Option<&str>,
) -> SessionRecord {
    SessionRecord {
        id: crate::ids::session_id(t(at)).unwrap(),
        role,
        workstream: workstream.map(|w| w.parse().unwrap()),
        thread: thread.map(Into::into),
        proposes,
        cwd: "/runs/1".into(),
        claude: "0193f000-0000-7000-8000-000000000001".into(),
        model: ModelName::try_from("sonnet").unwrap(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: t(at).into(),
        },
        started_at: t(at).into(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    }
}

/// Dana's reply as the drafter words it, under `key`.
fn words(key: &str, text: &str) -> DevPropose {
    let mut params = dev(&previews()[0], key);
    params.payload["text"] = text.into();
    params
}

fn propose(
    store: &mut Store,
    session: &SessionId,
    key: &str,
    text: &str,
    at: &str,
) -> (AgentProposed, Executed) {
    store
        .propose_as_agent(session, &words(key, text), &Accept, t(at))
        .unwrap()
}

fn cards(store: &Store) -> i64 {
    count(store, "proposals")
}

fn text_of(store: &Store, id: &ProposalId) -> String {
    let action = get(store, id).action.unwrap();
    action.payload["text"].as_str().unwrap().to_owned()
}

/// A second proposal of the same reply while the first waits is revision 2 of its card: one
/// card, the newer words, by the agent, its preconditions fixed anew from its own context.
#[test]
fn a_sessions_second_proposal_of_the_same_action_revises_its_card() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    assert_eq!(
        (first.revision, first.created, first.revised),
        (1, true, false)
    );
    let mut second = words("k2", "On it, after the release.");
    second.packet.why_now = "Dana wrote again.".into();
    second.cause = Some(Box::new(
        serde_json::from_value(json!({"cause": "asked",
            "by": {"id": "U0DANA", "name": "dana"}, "at": "2026-12-15T11:19:00Z"}))
        .unwrap(),
    ));
    let (revised, _) = store
        .propose_as_agent(&s.id, &second, &Accept, t("11:20"))
        .unwrap();
    assert_eq!(revised.proposal, first.proposal);
    assert_eq!(
        (revised.revision, revised.created, revised.revised),
        (2, false, true)
    );
    assert_eq!(cards(&store), 1);
    let card = get(&store, &first.proposal);
    let What::Action(brief) = &card.brief.what else {
        panic!("a suggestion")
    };
    assert_eq!(brief.revision, 2);
    assert_eq!(card.brief.why_now.as_deref(), Some("Dana wrote again."));
    assert_eq!(card.brief.cause.as_ref(), second.cause.as_deref());
    let action = card.action.unwrap();
    assert_eq!(action.payload["text"], "On it, after the release.");
    assert_eq!(
        action.packet.provenance,
        Provenance::Agent {
            role: AgentRole::Drafter,
            session: s.id.clone()
        }
    );
    let session: i64 = store
        .connection()
        .query_row(
            "SELECT agent_session FROM proposals WHERE id = ?1",
            [first.proposal.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let seq: i64 = store
        .connection()
        .query_row(
            "SELECT seq FROM agent_sessions WHERE id = ?1",
            [s.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(session, seq);
}

/// A revision's preconditions are fixed from its own context, never its base's: PAY-42 has moved
/// to Blocked since revision 1.
#[test]
fn a_revisions_preconditions_are_fixed_from_its_own_context() {
    let mut store = world();
    let s = session(
        &mut store,
        "11:10",
        AgentRole::Assistant,
        None,
        MayPropose::Any,
        None,
    );
    let status = |params: &DevPropose| {
        let mut objects = serde_json::to_value(&params.context.objects).unwrap();
        objects[0]["object"]["fields"]["status"] = "Blocked".into();
        let mut params = params.clone();
        params.context.objects = serde_json::from_value(objects).unwrap();
        params
    };
    let first = dev(&previews()[1], "k1");
    let (made, _) = store
        .propose_as_agent(&s.id, &first, &Accept, t("11:18"))
        .unwrap();
    let second = status(&dev(&previews()[1], "k2"));
    let (revised, _) = store
        .propose_as_agent(&s.id, &second, &Accept, t("11:20"))
        .unwrap();
    assert_eq!(
        (revised.proposal.clone(), revised.revision),
        (made.proposal.clone(), 2)
    );
    let preconditions: Vec<Value> = store
        .connection()
        .prepare("SELECT preconditions FROM revisions WHERE proposal_id = ?1 ORDER BY n")
        .unwrap()
        .query_map([made.proposal.as_str()], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
        .collect();
    assert_eq!(preconditions[0]["ticket_status"], "In Progress");
    assert_eq!(preconditions[1]["ticket_status"], "Blocked");
}

/// Each key answers the proposal it made or revised, as it is now: no revision 3.
#[test]
fn a_repeated_key_answers_its_proposal_as_it_is_now() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    propose(
        &mut store,
        &s.id,
        "k2",
        "On it, after the release.",
        "11:20",
    );
    for key in ["k2", "k1"] {
        let (again, out) = propose(&mut store, &s.id, key, "Something else.", "11:21");
        assert_eq!(
            again,
            AgentProposed {
                proposal: first.proposal.clone(),
                revision: 2,
                created: false,
                revised: false
            }
        );
        assert_eq!(out, Executed::default());
    }
    assert_eq!(count(&store, "revisions"), 2);
    assert_eq!(
        text_of(&store, &first.proposal),
        "On it, after the release."
    );
}

/// A card you decided is closed: the next proposal is a new card. So is one that failed to send.
/// A stale one is revised, and waits on you again.
#[test]
fn a_decided_card_is_closed_and_a_stale_one_is_revised() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    store
        .reject(
            &RejectProposal {
                id: first.proposal.clone(),
                reason: None,
            },
            t("11:19"),
        )
        .unwrap();
    let (second, _) = propose(&mut store, &s.id, "k2", "On it, really.", "11:20");
    assert_ne!(second.proposal, first.proposal);
    assert_eq!((second.revision, second.created), (1, true));

    let failed = fixture_states()
        .into_iter()
        .find(|b| b.state.name() == StateName::Failed)
        .unwrap()
        .state;
    force(&mut store, &second.proposal, &failed, t("11:21"));
    let (third, _) = propose(&mut store, &s.id, "k3", "On it, third.", "11:22");
    assert_ne!(third.proposal, second.proposal);

    force(
        &mut store,
        &third.proposal,
        &ProposalState::Stale {
            since: t("11:23").into(),
            changed: DANA.parse().unwrap(),
        },
        t("11:23"),
    );
    let (fourth, _) = propose(&mut store, &s.id, "k4", "On it, fourth.", "11:24");
    assert_eq!(
        (fourth.proposal.clone(), fourth.revision),
        (third.proposal.clone(), 2)
    );
    assert_eq!(
        get(&store, &third.proposal).brief.state,
        ProposalState::Pending
    );
    assert_eq!(cards(&store), 3);
}

/// Your draft keeps its base: approving it, or the card at revision 1, is `conflict`, and the
/// draft is still yours.
#[test]
fn a_revision_leaves_your_draft_on_its_base() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    let approve = approve_params(&store, &first.proposal);
    let edit = edit_params(
        &store,
        &first.proposal,
        json!({"in": DANA, "text": "Mine."}),
    );
    store
        .save_draft(
            &SaveDraft {
                id: first.proposal.clone(),
                base_revision: 1,
                payload: Some(json!({"in": DANA, "text": "Mine."})),
            },
            t("11:19"),
        )
        .unwrap();
    propose(
        &mut store,
        &s.id,
        "k2",
        "On it, after the release.",
        "11:20",
    );
    let draft = get(&store, &first.proposal).action.unwrap().draft.unwrap();
    assert_eq!(draft.base_revision, 1);
    assert_eq!(draft.payload["text"], "Mine.");
    let conflict = |e: CallError| match e {
        CallError::Refused(e) => assert_eq!(e.code, ApiErrorCode::Conflict),
        other => panic!("{other:?}"),
    };
    conflict(store.approve(&approve, t("11:21")).unwrap_err());
    conflict(
        store
            .edit_and_approve(&edit, &Accept, t("11:21"))
            .unwrap_err(),
    );
    assert_eq!(
        get(&store, &first.proposal).brief.state,
        ProposalState::Pending
    );
}

/// A countdown on revision 1 is withdrawn by revision 2 (I1), which goes at its level: counting
/// down anew at *Countdown*, pending at *Ask*.
#[test]
fn a_revision_withdraws_the_countdown_and_goes_at_its_level() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    let ProposalState::CountingDown { approval: one, .. } =
        get(&store, &first.proposal).brief.state
    else {
        panic!("not counting down")
    };
    let (_, out) = propose(&mut store, &s.id, "k2", "On it, now.", "11:20");
    assert!(out.changed.iter().any(|c| c.key == one.idempotency_key
        && c.from == StateName::CountingDown
        && c.to == StateName::Pending));
    let withdrawn: Option<i64> = store
        .connection()
        .query_row(
            "SELECT withdrawn_at FROM approvals WHERE idempotency_key = ?1",
            [one.idempotency_key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(withdrawn.is_some());
    let ProposalState::CountingDown {
        approval: two,
        sends_at,
    } = get(&store, &first.proposal).brief.state
    else {
        panic!("not counting down")
    };
    assert_eq!((two.by, two.revision), (Approver::Countdown, 2));
    assert_eq!(sends_at, t("11:22").into());
    assert_eq!(count(&store, "countdowns"), 1);

    set(&mut store, "slack", "message.reply", None, Level::Ask).unwrap();
    // Setting *Ask* withdrew it; count down again at *Countdown*, then revise at *Ask*.
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    propose(&mut store, &s.id, "k3", "On it, third.", "11:21");
    assert_eq!(count(&store, "countdowns"), 1);
    set(&mut store, "slack", "message.reply", None, Level::Ask).unwrap();
    propose(&mut store, &s.id, "k4", "On it, fourth.", "11:22");
    assert_eq!(
        get(&store, &first.proposal).brief.state,
        ProposalState::Pending
    );
    assert_eq!(count(&store, "countdowns"), 0);
}

/// A deferred card is revised where you put it: it comes back at its time with the newest
/// words. A hidden one stays hidden. Neither goes at its level.
#[test]
fn a_deferred_or_hidden_card_is_revised_in_place() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    let until = Defer::Time {
        at: t("16:00").into(),
    };
    store
        .defer(
            &DeferProposal {
                id: first.proposal.clone(),
                until: until.clone(),
            },
            t("11:19"),
        )
        .unwrap();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (revised, _) = propose(&mut store, &s.id, "k2", "On it, tomorrow.", "11:20");
    assert_eq!(
        (revised.proposal.clone(), revised.revision),
        (first.proposal.clone(), 2)
    );
    assert_eq!(
        get(&store, &first.proposal).brief.state,
        ProposalState::Deferred { until }
    );
    assert_eq!(count(&store, "countdowns"), 0);
    assert_eq!(cards(&store), 1);
    let back = store.wake(t("16:00")).unwrap();
    assert_eq!(back.returned, vec![first.proposal.clone()]);
    assert_eq!(text_of(&store, &first.proposal), "On it, tomorrow.");

    let hidden = fixture_states()
        .into_iter()
        .find(|b| b.state.name() == StateName::Hidden)
        .unwrap()
        .state;
    force(&mut store, &first.proposal, &hidden, t("16:01"));
    let (again, _) = propose(&mut store, &s.id, "k3", "On it, hidden.", "16:02");
    assert_eq!(
        (again.proposal.clone(), again.revision),
        (first.proposal.clone(), 3)
    );
    assert_eq!(get(&store, &first.proposal).brief.state, hidden);
    assert_eq!(count(&store, "countdowns"), 0);
}

fn touched(store: &Store) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT updated_at FROM workstreams WHERE id = 'ws_01JFN00000000000000000000A'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

/// The card goes in the session's workstream, which it touches; a workstream given is refused. An unknown or
/// ended session, and a bridge the session may not propose on, are refused.
#[test]
fn an_agents_card_is_its_sessions_and_only_where_it_may_propose() {
    let mut store = world();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES ('ws_01JFN00000000000000000000A', 'Dana', 'doing', 0, 0)",
            [],
        )
        .unwrap();
    let mut s = drafter(&mut store, "11:10", Some("ws_01JFN00000000000000000000A"));
    let (made, out) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    assert_eq!(touched(&store), crate::store::now_ns(t("11:18")).unwrap());
    // Named, so the daemon pushes its head: its needs and its line changed.
    let ws: armageddon_proto::local_api::WorkstreamId =
        "ws_01JFN00000000000000000000A".parse().unwrap();
    assert_eq!(out.workstreams, std::slice::from_ref(&ws));
    // A revision touches it too.
    let (_, out) = propose(&mut store, &s.id, "k1b", "On it, again.", "11:19");
    assert_eq!(out.workstreams, [ws]);
    assert_eq!(touched(&store), crate::store::now_ns(t("11:19")).unwrap());
    assert_eq!(
        get(&store, &made.proposal)
            .brief
            .workstream
            .map(|w| w.id.to_string()),
        Some("ws_01JFN00000000000000000000A".to_owned())
    );

    let mut elsewhere = words("k2", "On it.");
    elsewhere.workstream = Target::New {
        title: "Elsewhere".into(),
        links: vec![],
    };
    assert_invalid_at(
        store.propose_as_agent(&s.id, &elsewhere, &Accept, t("11:19")),
        "workstream",
    );
    let jira = dev(&previews()[1], "k3");
    assert_ne!(jira.bridge, bridge("slack"));
    assert_invalid_at(
        store.propose_as_agent(&s.id, &jira, &Accept, t("11:19")),
        "bridge",
    );
    let nobody = crate::ids::session_id(t("11:00")).unwrap();
    match store.propose_as_agent(&nobody, &words("k4", "x"), &Accept, t("11:19")) {
        Err(CallError::Refused(e)) => assert_eq!(e.code, ApiErrorCode::NotFound),
        other => panic!("{other:?}"),
    }
    s.state = serde_json::from_value(json!({"state": "done", "summary": "drafted"})).unwrap();
    s.ended_at = Some(t("11:20").into());
    s.running_since = None;
    store.save_session(&s, t("11:20").into()).unwrap();
    match store.propose_as_agent(&s.id, &words("k5", "x"), &Accept, t("11:21")) {
        Err(CallError::Refused(e)) => assert_eq!(e.code, ApiErrorCode::Conflict),
        other => panic!("{other:?}"),
    }
    assert_eq!(cards(&store), 1);
}

pub(super) fn moved(r: &SessionRecord, state: serde_json::Value, at: &str) -> SessionRecord {
    let mut r = r.clone();
    r.state = serde_json::from_value(state).unwrap();
    let ended = matches!(r.state, SessionState::Done { .. });
    r.ended_at = ended.then(|| t(at).into());
    r.running_since = matches!(r.state, SessionState::Working { .. }).then(|| t(at).into());
    r
}

/// A Done drafter whose card still waits keeps its thread: `drafter_of` answers it, a new drafter
/// is `DrafterBusy` naming it, and it may resume. Once its card is decided, the thread is free.
#[test]
fn a_done_drafter_keeps_its_thread_while_its_card_waits() {
    let mut store = world();
    let a = drafter(&mut store, "11:10", None);
    let (card, _) = propose(&mut store, &a.id, "k1", "On it.", "11:18");
    let done = json!({"state": "done", "summary": "drafted the reply to Dana"});
    let a = moved(&a, done.clone(), "11:19");
    store.save_session(&a, t("11:19").into()).unwrap();
    assert_eq!(store.drafter_of(DANA).unwrap(), Some(a.id.clone()));

    let mut b = unsaved(
        "11:20",
        AgentRole::Drafter,
        Some(DANA),
        MayPropose::Any,
        None,
    );
    match store.save_session(&b, t("11:20").into()) {
        Err(crate::store::AgentsError::DrafterBusy { current }) => assert_eq!(current, a.id),
        other => panic!("{other:?}"),
    }
    // It resumes, revises its card, and is Done again.
    let resumed = moved(
        &a,
        json!({"state": "queued", "why": "at_once", "since": t("11:21")}),
        "11:21",
    );
    store.save_session(&resumed, t("11:21").into()).unwrap();
    let working = moved(&resumed, json!({"state": "working"}), "11:21");
    store.save_session(&working, t("11:21").into()).unwrap();
    let (revised, _) = propose(&mut store, &a.id, "k2", "On it, now.", "11:22");
    assert_eq!(
        (revised.proposal.clone(), revised.revision),
        (card.proposal.clone(), 2)
    );
    let a = moved(&working, done, "11:23");
    store.save_session(&a, t("11:23").into()).unwrap();
    assert_eq!(store.drafter_of(DANA).unwrap(), Some(a.id.clone()));

    store
        .reject(
            &RejectProposal {
                id: card.proposal.clone(),
                reason: None,
            },
            t("11:24"),
        )
        .unwrap();
    assert_eq!(store.drafter_of(DANA).unwrap(), None);
    b.state =
        serde_json::from_value(json!({"state": "queued", "why": "at_once", "since": t("11:25")}))
            .unwrap();
    store.save_session(&b, t("11:25").into()).unwrap();
    assert_eq!(store.drafter_of(DANA).unwrap(), Some(b.id.clone()));
}

/// A Done drafter whose card was decided doesn't hold the thread; a later one whose card waits
/// does.
#[test]
fn the_newest_done_drafter_with_an_open_card_holds_the_thread() {
    let mut store = world();
    let done = json!({"state": "done", "summary": "drafted"});
    let a = drafter(&mut store, "11:10", None);
    let (card, _) = propose(&mut store, &a.id, "k1", "On it.", "11:11");
    store
        .save_session(&moved(&a, done.clone(), "11:12"), t("11:12").into())
        .unwrap();
    store
        .reject(
            &RejectProposal {
                id: card.proposal,
                reason: None,
            },
            t("11:13"),
        )
        .unwrap();
    let b = drafter(&mut store, "11:14", None);
    propose(&mut store, &b.id, "k2", "On it.", "11:15");
    store
        .save_session(&moved(&b, done.clone(), "11:16"), t("11:16").into())
        .unwrap();
    assert_eq!(store.drafter_of(DANA).unwrap(), Some(b.id.clone()));
    let c = unsaved(
        "11:17",
        AgentRole::Drafter,
        Some(DANA),
        MayPropose::Any,
        None,
    );
    match store.save_session(&c, t("11:17").into()) {
        Err(crate::store::AgentsError::DrafterBusy { current }) => assert_eq!(current, b.id),
        other => panic!("{other:?}"),
    }
}

/// V14's own rules: a proposal's session never changes; a key makes one revision; the change
/// counter only grows and is kept.
#[test]
fn the_database_keeps_v14s_rules() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (made, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    let conn = store.connection();
    let refused = |sql: &str| {
        let e = conn.execute(sql, []).unwrap_err().to_string();
        assert!(
            e.contains("never changes")
                || e.contains("UNIQUE")
                || e.contains("only grows")
                || e.contains("is kept")
                || e.contains("CHECK"),
            "{sql}: {e}"
        );
    };
    refused(&format!(
        "UPDATE proposals SET agent_session = NULL WHERE id = '{}'",
        made.proposal
    ));
    refused(&format!(
        "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, author,
           created_at, agent_key)
         SELECT proposal_id, 2, payload, preconditions, payload_hash, author, created_at, agent_key
         FROM revisions WHERE proposal_id = '{}'",
        made.proposal
    ));
    refused(&format!(
        "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, author,
           created_at, agent_key)
         SELECT proposal_id, 2, payload, preconditions, payload_hash, author, created_at, ''
         FROM revisions WHERE proposal_id = '{}'",
        made.proposal
    ));
    refused("UPDATE event_changes SET last = last - 1");
    refused("UPDATE event_changes SET last = last");
    refused("DELETE FROM event_changes");
    conn.execute("UPDATE event_changes SET last = last + 1", [])
        .unwrap();
}

/// Only the same action is revised: a reply to another message, and a reaction to the same
/// one, are cards of their own.
#[test]
fn another_target_or_kind_is_a_card_of_its_own() {
    let mut store = world();
    let s = session(
        &mut store,
        "11:10",
        AgentRole::Assistant,
        None,
        MayPropose::Any,
        None,
    );
    let (dana, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    let marco = "slack:msg:C0456:1765796700.000100";
    let mut other = words("k2", "Looking.");
    other.payload["in"] = marco.into();
    other.context.events = vec![marco.parse().unwrap()];
    let (to_marco, _) = store
        .propose_as_agent(&s.id, &other, &Accept, t("11:19"))
        .unwrap();
    let mut react = dev(&previews()[4], "k3");
    react.payload["on"] = DANA.into();
    react.context.events = vec![DANA.parse().unwrap()];
    let (reaction, _) = store
        .propose_as_agent(&s.id, &react, &Accept, t("11:20"))
        .unwrap();
    for made in [&to_marco, &reaction] {
        assert!(made.created);
        assert_ne!(made.proposal, dana.proposal);
    }
    assert_ne!(to_marco.proposal, reaction.proposal);
    assert_eq!(cards(&store), 3);
}

/// Only a Done drafter holds its thread by its card: one stopped or failed doesn't.
#[test]
fn a_stopped_or_failed_drafter_doesnt_hold_its_thread() {
    for end in [
        json!({"state": "stopped"}),
        json!({"state": "failed", "why": {"failure": "interrupted"}, "retry": true}),
    ] {
        let mut store = world();
        let a = drafter(&mut store, "11:10", None);
        propose(&mut store, &a.id, "k1", "On it.", "11:18");
        let mut ended = a.clone();
        ended.state = serde_json::from_value(end).unwrap();
        ended.ended_at = Some(t("11:19").into());
        ended.running_since = None;
        store.save_session(&ended, t("11:19").into()).unwrap();
        assert_eq!(store.drafter_of(DANA).unwrap(), None);
    }
}

/// A card is revised only by the session that made it: another session's proposal of the same
/// action is a card of its own, and its open card doesn't hold a Done drafter's thread.
#[test]
fn only_its_own_session_revises_a_card_or_holds_a_thread_by_it() {
    let mut store = world();
    let a = drafter(&mut store, "11:10", None);
    let (card, _) = propose(&mut store, &a.id, "k1", "On it.", "11:11");
    store
        .reject(
            &RejectProposal {
                id: card.proposal.clone(),
                reason: None,
            },
            t("11:12"),
        )
        .unwrap();
    let done = json!({"state": "done", "summary": "drafted"});
    store
        .save_session(&moved(&a, done, "11:13"), t("11:13").into())
        .unwrap();
    let b = session(
        &mut store,
        "11:14",
        AgentRole::Assistant,
        None,
        MayPropose::Any,
        None,
    );
    let (theirs, _) = propose(&mut store, &b.id, "k2", "Mine.", "11:15");
    let c = session(
        &mut store,
        "11:16",
        AgentRole::Assistant,
        None,
        MayPropose::Any,
        None,
    );
    let (other, _) = propose(&mut store, &c.id, "k3", "Also mine.", "11:17");
    assert!(other.created);
    assert_ne!(other.proposal, theirs.proposal);
    assert_eq!(store.drafter_of(DANA).unwrap(), None);
}

/// A stale card revised by its session waits on you again, and goes at its level: at
/// *Countdown* it counts down at the new revision.
#[test]
fn a_stale_card_revised_goes_at_its_level() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (card, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    force(
        &mut store,
        &card.proposal,
        &ProposalState::Stale {
            since: t("11:20").into(),
            changed: DANA.parse().unwrap(),
        },
        t("11:20"),
    );
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (revised, _) = propose(&mut store, &s.id, "k2", "On it, now.", "11:24");
    assert_eq!(revised.revision, 2);
    // Proposal §14: once a proposal goes stale and is re-checked, it must wait for explicit
    // human approval (`Pending`), never auto-send or start a countdown.
    let after = get(&store, &card.proposal);
    assert_eq!(after.brief.state, ProposalState::Pending);
    assert_eq!(after.brief.recheck_count, 1);
    let action = after.action.unwrap();
    assert_eq!(action.recheck_count, 1);
    assert!(action.recheck_requires_ask);
    assert_eq!(count(&store, "countdowns"), 0);
}

#[test]
fn preview_fields_are_checked_on_both_agent_creation_and_revision() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    for key in ["first", "second"] {
        let mut p = words(key, "Hello");
        p.payload["hidden"] = Value::Null;
        let before = dump(&store);
        assert_invalid_at(
            store.propose_as_agent(&s.id, &p, &Accept, t("11:18")),
            "payload.hidden",
        );
        assert_eq!(dump(&store), before);
        let (made, _) = propose(&mut store, &s.id, key, "Hello", "11:18");
        assert_eq!(made.created, key == "first");
        assert_eq!(made.revised, key == "second");
    }
}

#[test]
fn a_revision_during_deferral_does_not_inherit_the_previous_attempt() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &s.id, "k1", "On it.", "11:18");
    let id = first.proposal;
    let done = store
        .approve(&approve_params(&store, &id), t("11:20"))
        .unwrap();
    let ProposalState::Sending { approval, .. } = done.answer.state else {
        panic!()
    };
    let key = approval.idempotency_key;
    let failure = super::results::outcome(&key, armageddon_proto::ActionStatus::Failed, t("11:21"));
    store
        .outcome_pushed(&bridge("slack"), failure, t("11:22"))
        .unwrap();
    assert!(matches!(
        get(&store, &id).brief.state,
        ProposalState::Failed { .. }
    ));
    let until = Defer::Time {
        at: t("12:00").into(),
    };
    store
        .defer(
            &DeferProposal {
                id: id.clone(),
                until,
            },
            t("11:23"),
        )
        .unwrap();
    let (second, _) = propose(&mut store, &s.id, "k2", "On it tomorrow.", "11:24");
    assert_eq!(second.proposal, id);
    assert_eq!(second.revision, 2);
    let out = store.wake(t("12:00")).unwrap();
    assert_eq!(out.returned, std::slice::from_ref(&id));
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(text_of(&store, &id), "On it tomorrow.");
    assert!(matches!(
        store.action_state(&key).unwrap(),
        Some(ProposalState::Failed { .. })
    ));
}

#[test]
fn an_orphaned_draft_neither_holds_the_thread_nor_accepts_a_revision() {
    let mut store = world();
    let a = drafter(&mut store, "11:10", None);
    let (first, _) = propose(&mut store, &a.id, "k1", "On it.", "11:18");
    let done = moved(&a, json!({"state":"done","summary":"drafted"}), "11:19");
    store.save_session(&done, t("11:19").into()).unwrap();
    // V17 upgrade, before startup has withdrawn the old card.
    store
        .connection()
        .execute(
            "UPDATE proposals SET orphaned=1 WHERE id=?1",
            [first.proposal.as_str()],
        )
        .unwrap();
    assert_eq!(store.drafter_of(DANA).unwrap(), None);
    let resumed = moved(
        &done,
        json!({"state":"queued","why":"at_once","since":t("11:21")}),
        "11:21",
    );
    store.save_session(&resumed, t("11:21").into()).unwrap();
    let working = moved(&resumed, json!({"state":"working"}), "11:21");
    store.save_session(&working, t("11:21").into()).unwrap();
    set(&mut store, "slack", "message.reply", None, Level::Auto).unwrap();
    let before = dump(&store);
    let (replay, out) = propose(&mut store, &a.id, "k1", "On it.", "11:22");
    assert_eq!(replay.proposal, first.proposal);
    assert_eq!(out, Executed::default());
    assert_eq!(dump(&store), before);
    let (new, out) = propose(&mut store, &a.id, "k2", "A new reply.", "11:23");
    assert!(new.created);
    assert_ne!(new.proposal, first.proposal);
    assert_eq!(new.revision, 1);
    assert_eq!(text_of(&store, &first.proposal), "On it.");
    assert!(matches!(
        out.effects.as_slice(),
        [crate::effects::Effect::Post { .. }]
    ));
    assert_eq!(count(&store, "actions"), 1);
}
