use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{
    Answer, AskRow, AskState, PermissionChoice, QuestionAnswer,
};
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::workstreams::GetWorkstream;

use super::super::sessions::Name;
use super::super::{AgentsError, AskChanges, RunEnded, RunOutcome, SessionRecord};
use super::*;
use crate::store::Store;

/// Session `n` of `role`, working in `ws` since 09:00 with a run under way.
fn working(store: &mut Store, n: u32, role: AgentRole, ws: Option<&WorkstreamId>) -> SessionRecord {
    let mut r = record(n, role, "09:00");
    r.workstream = ws.cloned();
    store.save_session(&r, t("09:00")).unwrap();
    go(store, &mut r, Name::Working, "09:00").unwrap();
    store
        .start_run(&r.id, &format!("run-{n}"), t("09:00"))
        .unwrap();
    r
}

/// `r` working again at `at`, as the host writes it after an answer.
fn back(r: &SessionRecord, at: &str) -> SessionRecord {
    moved(r, Name::Working, at)
}

fn choice(index: u32) -> Answer {
    Answer::Question(QuestionAnswer::Choice { index })
}

fn allow(choice: PermissionChoice) -> Answer {
    Answer::Permission(choice)
}

/// The waiting asks the Inbox shows, by id, and its needs-you count.
fn inbox(store: &Store) -> (Vec<String>, u32, u32) {
    let inbox = store.inbox(j("12:00"), t("00:00")).unwrap();
    (
        inbox.asks.iter().map(|a| a.id.to_string()).collect(),
        inbox.asks_more,
        inbox.summary.needs_you,
    )
}

fn ids(rows: &[AskRow]) -> Vec<String> {
    rows.iter().map(|a| a.id.to_string()).collect()
}

fn session_state(store: &Store, r: &SessionRecord) -> SessionState {
    store.session_brief(&r.id).unwrap().unwrap().state
}

fn refused<T: std::fmt::Debug>(out: Result<T, AgentsError>) -> String {
    match out {
        Err(AgentsError::Conflict(words)) => words,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

fn invalid_at<T: std::fmt::Debug>(out: Result<T, AgentsError>) -> &'static str {
    match out {
        Err(AgentsError::Invalid { path, .. }) => path,
        other => panic!("expected invalid_params, got {other:?}"),
    }
}

/// Asked, it waits in the Inbox in its session's workstream and the session needs you for
/// it; answered, it leaves and the session works on, in one call each. Answered once: a
/// second answer is `AskEnded` with when, and the same key again answers the first ask and
/// writes nothing.
#[test]
fn an_ask_is_answered_once() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Billing: move to minor units", "doing");
    let r = working(&mut store, 1, AgentRole::Coder, Some(&ws));
    let ask = new_ask(&r, 1, question(), "09:05");
    let needs = needing(&r, &ask);
    let asked = store.ask(&ask, Some(&needs)).unwrap();
    assert_eq!(asked.ask.state, AskState::Waiting);
    assert!(asked.ask.needs_you);
    assert_eq!(asked.ask.role, AgentRole::Coder);
    assert_eq!(asked.ask.workstream.as_ref().unwrap().id, ws);
    assert_eq!(asked.ask.asked_at, t("09:05"));
    assert_eq!(asked.session.unwrap().state, needs.state);
    assert_eq!(asked.changes.asked, vec![asked.ask.clone()]);
    assert!(asked.changes.removed.is_empty());
    assert_eq!(store.ask_row(&ask.id).unwrap(), Some(asked.ask.clone()));
    assert_eq!(inbox(&store), (vec![ask.id.to_string()], 0, 1));
    assert_eq!(session_state(&store, &r), needs.state);

    let next = back(&r, "09:07");
    let answered = store
        .answer_ask(&ask.id, &choice(1), t("09:07"), &next)
        .unwrap();
    let done = AskState::Answered {
        answer: choice(1),
        at: t("09:07"),
    };
    assert_eq!(answered.ask.state, done);
    assert!(!answered.ask.needs_you);
    assert_eq!(answered.session.unwrap().state, next.state);
    assert_eq!(answered.changes.removed, vec![answered.ask.clone()]);
    assert!(answered.changes.asked.is_empty());
    assert_eq!(inbox(&store), (vec![], 0, 0));
    assert_eq!(session_state(&store, &r), next.state);

    match store.answer_ask(&ask.id, &choice(0), t("09:08"), &next) {
        Err(AgentsError::AskEnded { state }) => assert_eq!(state, done),
        other => panic!("{other:?}"),
    }
    assert_eq!(store.ask_row(&ask.id).unwrap().unwrap().state, done);

    // The host asks again after a crash: the first ask, as it is, and nothing written.
    let again = store.ask(&ask, Some(&needs)).unwrap();
    assert_eq!(again.ask, answered.ask);
    assert_eq!(again.session, None);
    assert!(again.changes.is_empty());
    assert_eq!(session_state(&store, &r), next.state);
    // The same key for something else is refused.
    let mut other = ask.clone();
    other.what = permission("ls", false);
    assert!(refused(store.ask(&other, None)).contains("something else"));

    let unknown = ask_id(&r.id, 9);
    assert!(matches!(
        store.answer_ask(&unknown, &choice(0), t("09:09"), &next),
        Err(AgentsError::NotFound("ask"))
    ));
}

/// An answer is the ask's own: a question's choice it has, a permission's choice. Refused,
/// it changes nothing.
#[test]
fn an_answer_must_be_the_asks_own() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let q = new_ask(&r, 1, question(), "09:05");
    store.ask(&q, Some(&needing(&r, &q))).unwrap();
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
            invalid_at(store.answer_ask(&q.id, &answer, t("09:06"), &next)),
            path
        );
    }
    // The session isn't the ask's.
    let other = record(2, AgentRole::Assistant, "09:00");
    assert_eq!(
        invalid_at(store.answer_ask(&q.id, &choice(0), t("09:06"), &other)),
        "session"
    );
    assert_eq!(
        store.ask_row(&q.id).unwrap().unwrap().state,
        AskState::Waiting
    );
    assert_eq!(session_state(&store, &r), needing(&r, &q).state);

    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let p = new_ask(&r, 1, permission("ls", false), "09:05");
    store.ask(&p, Some(&needing(&r, &p))).unwrap();
    assert_eq!(
        invalid_at(store.answer_ask(&p.id, &choice(0), t("09:06"), &back(&r, "09:06"))),
        "answer"
    );
    let empty = allow(PermissionChoice::DenyAndExplain {
        words: String::new(),
    });
    assert_eq!(
        invalid_at(store.answer_ask(&p.id, &empty, t("09:06"), &back(&r, "09:06"))),
        "choice.words"
    );
    // "Always allow" on an ask that offers no rule.
    assert!(
        refused(store.answer_ask(
            &p.id,
            &allow(PermissionChoice::AlwaysAllow),
            t("09:06"),
            &back(&r, "09:06")
        ))
        .contains("no rule")
    );
    assert_eq!(
        store.ask_row(&p.id).unwrap().unwrap().state,
        AskState::Waiting
    );
}

/// "Always allow" makes the ask's rule, for its workstream and its session's role, in the
/// answer's transaction: an answer that fails leaves no rule and the ask waiting.
#[test]
fn always_allow_makes_its_rule_with_the_answer() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Billing", "doing");
    let r = working(&mut store, 1, AgentRole::Coder, Some(&ws));
    let p = new_ask(&r, 1, permission("cargo test -p billing", true), "09:05");
    store.ask(&p, Some(&needing(&r, &p))).unwrap();
    let always = allow(PermissionChoice::AlwaysAllow);

    // The session's next record is refused (needing you is not idle's to become): nothing.
    let refused_next = moved(&r, Name::Idle, "09:06");
    assert!(
        store
            .answer_ask(&p.id, &always, t("09:06"), &refused_next)
            .is_err()
    );
    assert_eq!(
        store.agent_rules(&ws, AgentRole::Coder).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        store.ask_row(&p.id).unwrap().unwrap().state,
        AskState::Waiting
    );

    store
        .answer_ask(&p.id, &always, t("09:06"), &back(&r, "09:06"))
        .unwrap();
    assert_eq!(
        store.agent_rules(&ws, AgentRole::Coder).unwrap(),
        vec![RULE.to_owned()]
    );
    assert_eq!(
        store.agent_rules(&ws, AgentRole::Reviewer).unwrap(),
        Vec::<String>::new()
    );
    let other = workstream(&store, 2, "Other", "doing");
    assert_eq!(
        store.agent_rules(&other, AgentRole::Coder).unwrap(),
        Vec::<String>::new()
    );
    let made_at: i64 = store
        .connection()
        .query_row("SELECT made_at FROM agent_rules", [], |r| r.get(0))
        .unwrap();
    assert_eq!(made_at, crate::store::time::to_ns(t("09:06")).unwrap());
}

/// What an ask carries is checked before it is kept: its key, what it asks whole, a rule
/// exactly when it offers one and only in a workstream, a run under way, an id not given
/// before, and a session needing you when it waits.
#[test]
fn an_ask_is_checked_before_it_is_kept() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let good = new_ask(&r, 1, question(), "09:05");

    let mut a = good.clone();
    a.key = String::new();
    assert_eq!(invalid_at(store.ask(&a, None)), "key");
    a.key = "k".repeat(257);
    assert_eq!(invalid_at(store.ask(&a, None)), "key");

    let mut a = good.clone();
    a.what = serde_json::from_value(serde_json::json!({"ask": "question",
        "question": "x".repeat(2_001)}))
    .unwrap();
    assert_eq!(invalid_at(store.ask(&a, None)), "what");
    a.what =
        serde_json::from_value(serde_json::json!({"ask": "question", "question": ""})).unwrap();
    assert_eq!(invalid_at(store.ask(&a, None)), "what");
    // A reason past its bound: proto's fit would cut it.
    a.what = serde_json::from_value(serde_json::json!({"ask": "permission",
        "tool": {"text": "Bash", "chars": 4},
        "call": {"call": "bash", "command": "ls",
                 "reason": {"text": "x".repeat(201), "chars": 201}}}))
    .unwrap();
    assert_eq!(invalid_at(store.ask(&a, None)), "what");

    // The rule's checks, on a session in a workstream.
    let ws = workstream(&store, 1, "Billing", "doing");
    let w = working(&mut store, 3, AgentRole::Coder, Some(&ws));
    let mut a = new_ask(&w, 1, question(), "09:05");
    a.rule = Some(RULE.into());
    assert_eq!(invalid_at(store.ask(&a, Some(&needing(&w, &a)))), "rule");
    let mut a = new_ask(&w, 1, permission("cargo test", true), "09:05");
    let needs = needing(&w, &a);
    a.rule = None;
    assert_eq!(invalid_at(store.ask(&a, None)), "rule");
    assert_eq!(invalid_at(store.ask(&a, Some(&needs))), "rule");
    a.rule = Some("not json".into());
    assert_eq!(invalid_at(store.ask(&a, Some(&needs))), "rule");
    a.rule = Some(format!(
        "\"{}\"",
        "x".repeat(crate::store::MAX_RULE_BYTES - 1)
    ));
    assert_eq!(invalid_at(store.ask(&a, Some(&needs))), "rule");
    // A rule needs the session's workstream: this one has none.
    let a = new_ask(&r, 1, permission("cargo test", true), "09:05");
    assert_eq!(invalid_at(store.ask(&a, Some(&needing(&r, &a)))), "rule");

    let mut a = good.clone();
    a.by_rule = true;
    assert_eq!(invalid_at(store.ask(&a, None)), "by_rule");

    // A waiting ask on a session that doesn't need you, with no record moving it.
    assert!(refused(store.ask(&good, None)).contains("needs you"));
    // The record isn't this session's.
    let other = record(2, AgentRole::Assistant, "09:00");
    assert_eq!(
        invalid_at(store.ask(&good, Some(&needing(&other, &good)))),
        "session"
    );
    // No such session.
    let mut lost = good.clone();
    lost.session = sid(7);
    assert!(matches!(
        store.ask(&lost, None),
        Err(AgentsError::NotFound("session"))
    ));
    assert_eq!(inbox(&store), (vec![], 0, 0));

    // No run under way.
    store
        .end_run(&r.id, RunOutcome::Rested, t("09:04"), None)
        .unwrap();
    assert!(refused(store.ask(&good, Some(&needing(&r, &good)))).contains("no run"));
    store.start_run(&r.id, "run-1b", t("09:04")).unwrap();

    store.ask(&good, Some(&needing(&r, &good))).unwrap();
    // The same id under another key.
    let mut a = new_ask(&r, 1, question(), "09:06");
    a.key = "k9".into();
    assert!(refused(store.ask(&a, None)).contains("given before"));
}

/// An ask one of your rules answered is kept answered (allow once, by a rule) and never
/// waits: never in the Inbox, never counted, and its session isn't moved.
#[test]
fn an_ask_answered_by_rule_is_never_in_the_inbox() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Billing", "doing");
    let r = working(&mut store, 1, AgentRole::Coder, Some(&ws));
    let mut a = new_ask(&r, 1, permission("cargo test -p billing", true), "09:05");
    a.by_rule = true;
    let saved = store.ask(&a, None).unwrap();
    assert_eq!(
        saved.ask.state,
        AskState::Answered {
            answer: allow(PermissionChoice::AllowOnce),
            at: t("09:05"),
        }
    );
    assert!(!saved.ask.needs_you);
    assert!(saved.changes.is_empty());
    assert_eq!(saved.session, None);
    assert_eq!(inbox(&store), (vec![], 0, 0));
    assert_eq!(
        store
            .workstream(&GetWorkstream { id: ws.clone() })
            .unwrap()
            .head
            .needs_you,
        0
    );
    assert_eq!(session_state(&store, &r), r.state);
    let by: String = store
        .connection()
        .query_row("SELECT answered_by FROM agent_asks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(by, "rule");
    // It can't be answered again.
    assert!(matches!(
        store.answer_ask(&a.id, &allow(PermissionChoice::Deny), t("09:06"), &r),
        Err(AgentsError::AskEnded { .. })
    ));
}

/// Needs-you counts each waiting ask: the Inbox's summary with the proposals that need you,
/// its workstream's head, and its session's state.
#[test]
fn needs_you_counts_waiting_asks() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Billing", "doing");
    let a = working(&mut store, 1, AgentRole::Coder, Some(&ws));
    let b = working(&mut store, 2, AgentRole::Assistant, None);
    let head = |store: &Store| {
        store
            .workstream(&GetWorkstream { id: ws.clone() })
            .unwrap()
            .head
            .needs_you
    };
    assert_eq!(head(&store), 0);
    let qa = new_ask(&a, 1, question(), "09:05");
    store.ask(&qa, Some(&needing(&a, &qa))).unwrap();
    let pa = new_ask(&a, 2, permission("ls", false), "09:06");
    store.ask(&pa, Some(&needing(&a, &qa))).unwrap();
    let qb = new_ask(&b, 1, question(), "09:07");
    store.ask(&qb, Some(&needing(&b, &qb))).unwrap();
    assert_eq!(head(&store), 2);
    let (shown, more, count) = inbox(&store);
    assert_eq!(
        shown,
        [qb.id.to_string(), pa.id.to_string(), qa.id.to_string()]
    );
    assert_eq!((more, count), (0, 3));
    assert!(session_state(&store, &a).needs_you());
    assert!(session_state(&store, &b).needs_you());
    // With the proposals that need you: the migration's test (proposals' world).
}

/// The Inbox carries the newest hundred asks; the rest are counted in `asks_more` and in
/// needs-you.
#[test]
fn the_inbox_carries_the_newest_hundred_asks() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let mut first = None;
    let mut all = Vec::new();
    for i in 0..103u32 {
        let at = format!("{:02}:{:02}", 10 + i / 60, i % 60);
        let mut a = new_ask(&r, 1, permission(&format!("ls {i}"), false), "09:00");
        a.id = crate::ids::ask_id(j("09:00")).unwrap();
        a.key = format!("k{i}");
        a.asked_at = t(&at);
        let named = first.get_or_insert_with(|| a.clone()).clone();
        store.ask(&a, Some(&needing(&r, &named))).unwrap();
        all.push(a.id.to_string());
    }
    let (shown, more, count) = inbox(&store);
    assert_eq!(shown.len(), 100);
    assert_eq!((more, count), (3, 103));
    all.reverse();
    assert_eq!(shown, all[..100]);
    let zone = jiff::tz::TimeZone::UTC;
    let focus = store
        .start_focus(&Default::default(), j("12:00"), &zone)
        .unwrap();
    assert_eq!(focus.held, 103);
    let focused = store.inbox_in(j("12:00"), &zone).unwrap();
    assert_eq!(focused.summary.focus, Some(focus));
    assert_eq!(focused.summary.needs_you, 103);
    assert_eq!(focused.asks_more, 3);
    assert_eq!(ids(&focused.asks), shown);

    // The briefing has a single cap across both kinds, with proposals first on ties.
    use armageddon_proto::local_api::briefings::{BriefingKind, GetBriefing, NeedsYou};
    store.finish_first_run(j("08:00")).unwrap();
    store
        .connection()
        .execute(
            r#"INSERT INTO proposals (id,created_at,suggestion,state,state_name,state_at,needs_you)
        VALUES ('prop_01JFS000000000000000000001',?1,?2,'{"state":"pending"}','pending',?1,1)"#,
            params![
                crate::store::now_ns(j("11:42")).unwrap(),
                json!({"suggestion":"workstream.start","title":"Checkout","state":"next"})
                    .to_string()
            ],
        )
        .unwrap();
    let page = store
        .briefing(
            &GetBriefing {
                kind: BriefingKind::Morning,
            },
            j("12:00"),
            &zone,
        )
        .unwrap()
        .needs_you;
    assert_eq!((page.rows.len(), page.more, page.total()), (100, 4, 104));
    assert!(matches!(page.rows[0], NeedsYou::Proposal { .. }));
    for (row, id) in page.rows[1..].iter().zip(shown) {
        assert!(matches!(row,NeedsYou::Ask{ask} if ask.id.as_str()==id));
    }
}

/// A run's end withdraws its waiting permission requests, whose process is gone, and writes
/// the session's next record in the same transaction; its question waits on, and a request
/// already answered isn't touched.
#[test]
fn a_runs_end_withdraws_its_permission_requests() {
    let mut store = Store::open_in_memory().unwrap();
    let a = working(&mut store, 1, AgentRole::Assistant, None);
    let b = working(&mut store, 2, AgentRole::Assistant, None);
    let p = new_ask(&a, 1, permission("ls", false), "09:05");
    store.ask(&p, Some(&needing(&a, &p))).unwrap();
    let q = new_ask(&b, 1, question(), "09:06");
    store.ask(&q, Some(&needing(&b, &q))).unwrap();

    // Another session's record is refused.
    assert_eq!(
        invalid_at(store.end_run(
            &a.id,
            RunOutcome::Rested,
            t("09:10"),
            Some(&moved(&b, Name::Queued, "09:10"))
        )),
        "session"
    );
    // With the session's next record: run, ask and session in one write.
    let next = moved(&a, Name::Queued, "09:10");
    let ended = store
        .end_run(&a.id, RunOutcome::Rested, t("09:10"), Some(&next))
        .unwrap();
    assert_eq!(ids(&ended.asks.removed), [p.id.to_string()]);
    assert_eq!(
        ended.asks.removed[0].state,
        AskState::Withdrawn { at: t("09:10") }
    );
    assert_eq!(ended.session.unwrap().state, next.state);
    assert_eq!(session_state(&store, &a), next.state);
    assert!(!store.run_of("run-1").unwrap().unwrap().open);

    // The question waits on, and its session still names it: no record needed.
    let ended = store
        .end_run(&b.id, RunOutcome::Parked, t("09:10"), None)
        .unwrap();
    assert_eq!(ended, RunEnded::default());
    assert_eq!(inbox(&store), (vec![q.id.to_string()], 0, 1));
    assert_eq!(session_state(&store, &b), needing(&b, &q).state);

    // The run's request and, as the session moves on, its question too.
    let d = working(&mut store, 4, AgentRole::Assistant, None);
    let pd = new_ask(&d, 1, permission("ls", false), "09:05");
    store.ask(&pd, Some(&needing(&d, &pd))).unwrap();
    let qd = new_ask(&d, 2, question(), "09:06");
    store.ask(&qd, None).unwrap();
    let ended = store
        .end_run(
            &d.id,
            RunOutcome::Stopped,
            t("09:10"),
            Some(&moved(&d, Name::Stopped, "09:10")),
        )
        .unwrap();
    assert_eq!(
        ids(&ended.asks.removed),
        [pd.id.to_string(), qd.id.to_string()]
    );

    // A permission request answered in its run isn't withdrawn at the run's end.
    let c = working(&mut store, 3, AgentRole::Assistant, None);
    let pc = new_ask(&c, 1, permission("ls", false), "09:05");
    store.ask(&pc, Some(&needing(&c, &pc))).unwrap();
    let deny = allow(PermissionChoice::Deny);
    store
        .answer_ask(&pc.id, &deny, t("09:06"), &back(&c, "09:06"))
        .unwrap();
    let ended = store
        .end_run(&c.id, RunOutcome::Rested, t("09:10"), None)
        .unwrap();
    assert_eq!(ended, RunEnded::default());
}

/// No call leaves a session needing you for an ask that has ended: a withdrawal, an expiry or
/// a run's end of the ask it names, with no next record, is `conflict` and writes nothing.
/// An ask it doesn't name ends with no record, and the session names its own still.
#[test]
fn a_session_never_needs_you_for_an_ended_ask() {
    let mut store = Store::open_in_memory().unwrap();
    let mut asked = Vec::new();
    for n in 1..=3 {
        let r = working(&mut store, n, AgentRole::Assistant, None);
        let p = new_ask(&r, 1, permission("ls", false), "09:05");
        store.ask(&p, Some(&needing(&r, &p))).unwrap();
        asked.push((r, p));
    }
    let before: Vec<_> = asked
        .iter()
        .map(|(r, _)| store.agent_session_record(&r.id).unwrap())
        .collect();
    let (_, p1) = &asked[0];
    assert!(refused(store.withdraw_ask(&p1.id, t("09:06"), None)).contains("needs you for"));
    let (_, p2) = &asked[1];
    assert!(refused(store.expire_ask(&p2.id, t("09:06"), None)).contains("needs you for"));
    let (r3, _) = &asked[2];
    assert!(
        refused(store.end_run(&r3.id, RunOutcome::Rested, t("09:06"), None))
            .contains("needs you for")
    );
    for ((r, p), before) in asked.iter().zip(&before) {
        assert_eq!(&store.agent_session_record(&r.id).unwrap(), before);
        assert_eq!(
            store.ask_row(&p.id).unwrap().unwrap().state,
            AskState::Waiting
        );
    }
    assert!(store.run_of("run-3").unwrap().unwrap().open);
    assert_eq!(inbox(&store).2, 3);

    // An ask the session doesn't name: withdrawn, or expired, with no record.
    let (r, p) = &asked[0];
    let second = new_ask(r, 2, permission("ls -l", false), "09:06");
    let third = new_ask(r, 3, permission("ls -a", false), "09:06");
    store.ask(&second, None).unwrap();
    store.ask(&third, None).unwrap();
    let out = store.withdraw_ask(&second.id, t("09:07"), None).unwrap();
    assert_eq!(ids(&out.changes.removed), [second.id.to_string()]);
    let out = store.expire_ask(&third.id, t("09:07"), None).unwrap();
    assert_eq!(ids(&out.changes.removed), [third.id.to_string()]);
    assert_eq!(session_state(&store, r), needing(r, p).state);
    assert_eq!(
        store.ask_row(&p.id).unwrap().unwrap().state,
        AskState::Waiting
    );
}

/// At a restart, the runs under way end and their permission requests are withdrawn in the
/// same transaction, at the run's end (its last entry); a question waits on with no process,
/// and its session still needs you. The session left needing you for a withdrawn request is
/// the host's restart rule's to move: to queued, or failed; naming the request again is
/// refused.
#[test]
fn a_restart_withdraws_permission_requests_and_keeps_questions() {
    for host_moves_to in [Name::Queued, Name::Failed] {
        let mut store = Store::open_in_memory().unwrap();
        let a = working(&mut store, 1, AgentRole::Assistant, None);
        let b = working(&mut store, 2, AgentRole::Assistant, None);
        let p = new_ask(&a, 1, permission("ls", false), "09:05");
        store.ask(&p, Some(&needing(&a, &p))).unwrap();
        store
            .append_entry(
                &a.id,
                t("09:07"),
                &serde_json::from_value(serde_json::json!({"entry": "words", "text": "waiting"}))
                    .unwrap(),
            )
            .unwrap();
        let q = new_ask(&b, 1, question(), "09:06");
        store.ask(&q, Some(&needing(&b, &q))).unwrap();
        // A run with no entry: it ended at its start, before the ask.
        let c = working(&mut store, 3, AgentRole::Assistant, None);
        let pc = new_ask(&c, 1, permission("ls", false), "09:05");
        store.ask(&pc, Some(&needing(&c, &pc))).unwrap();
        assert_eq!(inbox(&store).2, 3);

        let out = store.interrupt_runs().unwrap();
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
        assert_eq!(inbox(&store), (vec![q.id.to_string()], 0, 1));
        assert_eq!(session_state(&store, &b), needing(&b, &q).state);
        assert_eq!(store.interrupt_runs().unwrap().asks, AskChanges::default());

        // The host's restart rule: naming the withdrawn request is refused; moving on isn't.
        assert!(refused(store.save_session(&needing(&a, &p), t("09:30"))).contains("doesn't"));
        let moved_on = moved(&a, host_moves_to, "09:30");
        store.save_session(&moved_on, t("09:30")).unwrap();
        assert_eq!(session_state(&store, &a), moved_on.state);
    }
}

/// The first of an answer, a withdrawal and the driver's expiry wins: after it, an answer is
/// `AskEnded` with when, a withdrawal or an expiry changes nothing. A question never expires.
#[test]
fn the_first_end_of_an_ask_wins() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let p = new_ask(&r, 1, permission("ls", false), "09:05");
    store.ask(&p, Some(&needing(&r, &p))).unwrap();
    store
        .answer_ask(
            &p.id,
            &allow(PermissionChoice::Deny),
            t("09:06"),
            &back(&r, "09:06"),
        )
        .unwrap();
    let answered = store.ask_row(&p.id).unwrap().unwrap();
    for out in [
        store.expire_ask(&p.id, t("09:07"), None).unwrap(),
        store
            .withdraw_ask(&p.id, t("09:07"), Some(&back(&r, "09:07")))
            .unwrap(),
    ] {
        assert_eq!(out.ask, answered);
        assert!(out.changes.is_empty());
        assert_eq!(out.session, None);
    }
    // The session wasn't written by the withdrawal that changed nothing.
    assert_eq!(
        store.agent_session_record(&r.id).unwrap().unwrap().record,
        back(&r, "09:06")
    );

    let p2 = new_ask(&r, 2, permission("ls -l", false), "09:10");
    store.ask(&p2, Some(&needing(&r, &p2))).unwrap();
    let next = back(&r, "09:12");
    let expired = store.expire_ask(&p2.id, t("09:12"), Some(&next)).unwrap();
    assert_eq!(expired.ask.state, AskState::Expired { at: t("09:12") });
    assert_eq!(expired.changes.removed, vec![expired.ask.clone()]);
    assert_eq!(expired.session.unwrap().state, next.state);
    match store.answer_ask(
        &p2.id,
        &allow(PermissionChoice::AllowOnce),
        t("09:13"),
        &next,
    ) {
        Err(AgentsError::AskEnded { state }) => {
            assert_eq!(state, AskState::Expired { at: t("09:12") });
        }
        other => panic!("{other:?}"),
    }

    let q = new_ask(&r, 3, question(), "09:20");
    store.ask(&q, Some(&needing(&r, &q))).unwrap();
    assert!(refused(store.expire_ask(&q.id, t("09:30"), None)).contains("doesn't expire"));
    let withdrawn = store
        .withdraw_ask(&q.id, t("09:31"), Some(&back(&r, "09:31")))
        .unwrap();
    assert_eq!(withdrawn.ask.state, AskState::Withdrawn { at: t("09:31") });
}

/// Two permission requests wait, the session naming one. Answering it with the session
/// naming the other leaves the other waiting and named; moving off needing you withdraws
/// every ask still waiting.
#[test]
fn a_session_may_wait_on_two_asks() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let p1 = new_ask(&r, 1, permission("ls", false), "09:05");
    let p2 = new_ask(&r, 2, permission("ls -l", false), "09:05");
    store.ask(&p1, Some(&needing(&r, &p1))).unwrap();
    // The second asked with the session as it was.
    let second = store.ask(&p2, None).unwrap();
    assert_eq!(second.session, None);
    assert_eq!(ids(&second.changes.asked), [p2.id.to_string()]);
    assert_eq!(session_state(&store, &r), needing(&r, &p1).state);

    let answered = store
        .answer_ask(
            &p1.id,
            &allow(PermissionChoice::AllowOnce),
            t("09:06"),
            &needing(&r, &p2),
        )
        .unwrap();
    assert_eq!(ids(&answered.changes.removed), [p1.id.to_string()]);
    assert_eq!(answered.session.unwrap().state, needing(&r, &p2).state);
    assert_eq!(
        store.ask_row(&p2.id).unwrap().unwrap().state,
        AskState::Waiting
    );

    // Both waiting, one answered or expired with the session working again: the other is
    // withdrawn in that call, and both leave the Inbox.
    for expire in [false, true] {
        let mut store = Store::open_in_memory().unwrap();
        let r = working(&mut store, 1, AgentRole::Assistant, None);
        store.ask(&p1, Some(&needing(&r, &p1))).unwrap();
        store.ask(&p2, None).unwrap();
        let next = back(&r, "09:06");
        let out = if expire {
            store.expire_ask(&p1.id, t("09:06"), Some(&next)).unwrap()
        } else {
            let deny = allow(PermissionChoice::Deny);
            store.answer_ask(&p1.id, &deny, t("09:06"), &next).unwrap()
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
        assert_eq!(inbox(&store), (vec![], 0, 0));
    }

    // Both waiting, then stopped: both withdrawn, with the stop.
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    store.ask(&p1, Some(&needing(&r, &p1))).unwrap();
    store.ask(&p2, Some(&needing(&r, &p2))).unwrap();
    let stopped = moved(&r, Name::Stopped, "09:08");
    let saved = store.save_session(&stopped, t("09:08")).unwrap();
    assert_eq!(
        ids(&saved.asks.removed),
        [p1.id.to_string(), p2.id.to_string()]
    );
    for row in &saved.asks.removed {
        assert_eq!(row.state, AskState::Withdrawn { at: t("09:08") });
    }
    assert_eq!(inbox(&store), (vec![], 0, 0));
}

/// Opening live from a question withdraws it: you answer it in the terminal.
#[test]
fn live_from_a_question_withdraws_it() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let q = new_ask(&r, 1, question(), "09:05");
    store.ask(&q, Some(&needing(&r, &q))).unwrap();
    store
        .end_run(&r.id, RunOutcome::Parked, t("09:06"), None)
        .unwrap();
    assert_eq!(inbox(&store).2, 1);
    let live = moved(&r, Name::Live, "09:07");
    let saved = store.save_session(&live, t("09:07")).unwrap();
    assert_eq!(ids(&saved.asks.removed), [q.id.to_string()]);
    assert_eq!(
        store.ask_row(&q.id).unwrap().unwrap().state,
        AskState::Withdrawn { at: t("09:07") }
    );
    assert_eq!(inbox(&store), (vec![], 0, 0));
}

/// A session needs you only for an ask of its own that waits: one answered, one unknown or
/// another session's is refused, and nothing is written.
#[test]
fn a_session_names_only_its_own_waiting_ask() {
    let mut store = Store::open_in_memory().unwrap();
    let a = working(&mut store, 1, AgentRole::Assistant, None);
    let b = working(&mut store, 2, AgentRole::Assistant, None);
    let pa = new_ask(&a, 1, permission("ls", false), "09:05");
    store.ask(&pa, Some(&needing(&a, &pa))).unwrap();
    let pb = new_ask(&b, 1, permission("ls", false), "09:05");
    store.ask(&pb, Some(&needing(&b, &pb))).unwrap();

    // Another session's ask.
    let before = store.agent_session_record(&a.id).unwrap();
    assert!(refused(store.save_session(&needing(&a, &pb), t("09:06"))).contains("doesn't"));
    // An ask never made.
    let never = new_ask(&a, 5, question(), "09:06");
    assert!(refused(store.save_session(&needing(&a, &never), t("09:06"))).contains("doesn't"));
    assert_eq!(store.agent_session_record(&a.id).unwrap(), before);

    // One answered: the host may not name it again.
    store
        .answer_ask(
            &pa.id,
            &allow(PermissionChoice::AllowOnce),
            t("09:07"),
            &back(&a, "09:07"),
        )
        .unwrap();
    let q = new_ask(&a, 2, question(), "09:08");
    store.ask(&q, Some(&needing(&a, &q))).unwrap();
    assert!(refused(store.save_session(&needing(&a, &pa), t("09:09"))).contains("doesn't"));
    assert!(store.save_session(&needing(&a, &q), t("09:09")).is_ok());
}

/// Asking moves the session in the same transaction: an ask whose session record is refused
/// isn't kept, and the session is as it was.
#[test]
fn an_ask_and_its_session_are_one_write() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = working(&mut store, 1, AgentRole::Assistant, None);
    go(&mut store, &mut r, Name::Idle, "09:04").unwrap();
    let q = new_ask(&r, 1, question(), "09:05");
    let before = store.agent_session_record(&r.id).unwrap();
    // Idle can't become needing you.
    assert!(refused(store.ask(&q, Some(&needing(&r, &q)))).contains("can't become"));
    assert_eq!(store.ask_row(&q.id).unwrap(), None);
    assert_eq!(store.agent_session_record(&r.id).unwrap(), before);
    assert_eq!(inbox(&store), (vec![], 0, 0));
}

/// What was asked never changes, an ended ask never changes again, and an ask is kept.
#[test]
fn an_ask_is_kept_as_asked() {
    let mut store = Store::open_in_memory().unwrap();
    let r = working(&mut store, 1, AgentRole::Assistant, None);
    let p = new_ask(&r, 1, permission("ls", false), "09:05");
    store.ask(&p, Some(&needing(&r, &p))).unwrap();
    let conn = store.connection();
    for sql in [
        "UPDATE agent_asks SET what = what",
        "UPDATE agent_asks SET asked_at = asked_at + 1",
        "DELETE FROM agent_asks",
    ] {
        assert!(conn.execute(sql, []).is_err(), "{sql}");
    }
    store
        .answer_ask(
            &p.id,
            &allow(PermissionChoice::Deny),
            t("09:06"),
            &back(&r, "09:06"),
        )
        .unwrap();
    let conn = store.connection();
    assert!(
        conn.execute(
            "UPDATE agent_asks SET state_name = 'waiting', answer = NULL,
                        answered_by = NULL, ended_at = NULL",
            []
        )
        .is_err()
    );
}

/// The table refuses on its own what the code refuses: an ask's rule exactly when it offers
/// one, its answer and who answered exactly when answered, an end exactly when not waiting
/// and never before it was asked, a rule's answer only "allow once", an expiry only a
/// permission's, "Always allow" only with a rule. A rule is never changed.
#[test]
fn the_table_keeps_an_ask_whole() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Billing", "doing");
    let r = working(&mut store, 1, AgentRole::Coder, Some(&ws));
    let p = new_ask(&r, 1, permission("cargo test", true), "09:05");
    store.ask(&p, Some(&needing(&r, &p))).unwrap();
    let q = new_ask(&r, 2, question(), "09:05");
    store.ask(&q, None).unwrap();
    let conn = store.connection();
    let n = std::cell::Cell::new(0);
    let copy = |of: &str, rule: &str, state: &str, answer: &str, by: &str, ended: &str| {
        n.set(n.get() + 1);
        let n = n.get();
        conn.execute(
            &format!(
                "INSERT INTO agent_asks (id, session_seq, run_seq, ask_key, kind, what, rule,
                   asked_at, state_name, answer, answered_by, ended_at)
                 SELECT id || '{n}', session_seq, run_seq, ask_key || '{n}', kind, what, {rule},
                   asked_at, '{state}', {answer}, {by}, {ended}
                 FROM agent_asks WHERE ask_key = '{of}'"
            ),
            [],
        )
        .map(|_| ())
    };
    let allow_once = r#"'{"choice":"allow_once"}'"#;
    let always = r#"'{"choice":"always_allow"}'"#;
    let words = r#"'{"answer":"choice","index":0}'"#;
    // Each copy as it may be, then each way it may not.
    assert_eq!(
        copy("k1", "rule", "answered", allow_once, "'rule'", "asked_at"),
        Ok(())
    );
    assert_eq!(
        copy("k2", "NULL", "withdrawn", "NULL", "NULL", "asked_at"),
        Ok(())
    );
    assert_eq!(
        copy("k1", "rule", "answered", always, "'you'", "asked_at"),
        Ok(())
    );
    // `kind` is what was asked's own.
    match conn.execute(
        "INSERT INTO agent_asks (id, session_seq, run_seq, ask_key, kind, what, rule, asked_at,
           state_name)
         SELECT id || 'k', session_seq, run_seq, ask_key || 'k', 'question', what, rule,
           asked_at, 'waiting'
         FROM agent_asks WHERE ask_key = 'k1'",
        [],
    ) {
        Err(rusqlite::Error::SqliteFailure(_, Some(m))) => assert!(m.contains("CHECK"), "{m}"),
        other => panic!("{other:?}"),
    }
    for (what, of, rule, state, answer, by, ended) in [
        (
            "no rule offered",
            "k2",
            "'{}'",
            "waiting",
            "NULL",
            "NULL",
            "NULL",
        ),
        (
            "a rule offered, none",
            "k1",
            "NULL",
            "waiting",
            "NULL",
            "NULL",
            "NULL",
        ),
        (
            "answered, no answer",
            "k1",
            "rule",
            "answered",
            "NULL",
            "NULL",
            "asked_at",
        ),
        (
            "an answer, waiting",
            "k1",
            "rule",
            "waiting",
            allow_once,
            "'you'",
            "NULL",
        ),
        (
            "an answer, no one",
            "k1",
            "rule",
            "answered",
            allow_once,
            "NULL",
            "asked_at",
        ),
        (
            "waiting, ended",
            "k1",
            "rule",
            "waiting",
            "NULL",
            "NULL",
            "asked_at",
        ),
        (
            "withdrawn, no end",
            "k1",
            "rule",
            "withdrawn",
            "NULL",
            "NULL",
            "NULL",
        ),
        (
            "ended before asked",
            "k1",
            "rule",
            "withdrawn",
            "NULL",
            "NULL",
            "asked_at - 1",
        ),
        (
            "a rule's deny",
            "k1",
            "rule",
            "answered",
            r#"'{"choice":"deny"}'"#,
            "'rule'",
            "asked_at",
        ),
        (
            "a rule answers a question",
            "k2",
            "NULL",
            "answered",
            words,
            "'rule'",
            "asked_at",
        ),
        (
            "a question expired",
            "k2",
            "NULL",
            "expired",
            "NULL",
            "NULL",
            "asked_at",
        ),
        (
            "always with no rule",
            "k2",
            "NULL",
            "answered",
            always,
            "'you'",
            "asked_at",
        ),
    ] {
        match copy(of, rule, state, answer, by, ended) {
            Err(rusqlite::Error::SqliteFailure(_, Some(m))) => {
                assert!(m.contains("CHECK"), "{what}: {m}");
            }
            other => panic!("{what}: {other:?}"),
        }
    }
    let mut store = store;
    store
        .answer_ask(
            &p.id,
            &allow(PermissionChoice::AlwaysAllow),
            t("09:06"),
            &needing(&r, &q),
        )
        .unwrap();
    assert!(
        store
            .connection()
            .execute("UPDATE agent_rules SET rule = rule", [])
            .is_err()
    );
}

#[test]
fn workstream_group_checks_waiting_asks_even_beyond_the_inbox_limit() {
    use crate::store::proposals::tests::workstream_group::{blocked, reviewed};
    use armageddon_proto::local_api::inbox::MAX_INBOX_ASKS;

    let (mut store, group) = reviewed();
    store.approval_bridges(&group).unwrap();
    let here = working(&mut store, 1, AgentRole::Coder, Some(&group.workstream));
    let waiting = new_ask(&here, 1, question(), "11:20");
    store
        .ask(&waiting, Some(&needing(&here, &waiting)))
        .unwrap();
    let other = working(&mut store, 2, AgentRole::Assistant, None);
    let mut first = None;
    for i in 0..MAX_INBOX_ASKS {
        let mut ask = new_ask(&other, 1, question(), "11:21");
        ask.id = crate::ids::ask_id(j("11:21")).unwrap();
        ask.key = format!("other-{i}");
        let named = first.get_or_insert_with(|| ask.clone());
        store.ask(&ask, Some(&needing(&other, named))).unwrap();
    }
    let (shown, more, _) = inbox(&store);
    assert_eq!(more, 1);
    assert!(!shown.contains(&waiting.id.to_string()));
    blocked(&mut store, &group);
    store
        .answer_ask(&waiting.id, &choice(0), t("11:22"), &back(&here, "11:22"))
        .unwrap();
    assert_eq!(
        store
            .approve_workstream(&group, j("11:24"))
            .unwrap()
            .effects
            .len(),
        3
    );
}

/// A card whose session asks you something stays in its column: the ask
/// leaves the workstream's time as it was, so only needs-you refuses it.
#[test]
fn a_card_with_an_ask_waiting_does_not_move() {
    use armageddon_proto::local_api::ApiErrorCode;
    use armageddon_proto::local_api::workstreams::{MoveWorkstream, WorkstreamState};
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Billing", "doing");
    let a = working(&mut store, 1, AgentRole::Coder, Some(&ws));
    let head = |store: &Store| {
        store
            .workstream(&GetWorkstream { id: ws.clone() })
            .unwrap()
            .head
    };
    let before = head(&store);
    let qa = new_ask(&a, 1, question(), "09:05");
    store.ask(&qa, Some(&needing(&a, &qa))).unwrap();
    let seen = head(&store);
    assert_eq!(seen.updated_at, before.updated_at);
    assert_eq!(seen.needs_you, 1);
    let mv = MoveWorkstream {
        id: ws.clone(),
        from: seen.state,
        to: WorkstreamState::Waiting,
        updated_at: seen.updated_at,
    };
    match store.move_workstream(&mv, t("09:10").into()) {
        Err(crate::store::CallError::Refused(e)) => assert_eq!(e.code, ApiErrorCode::Conflict),
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert_eq!(head(&store), seen);
}
