//! The host's bridge waits, including restart after a public outcome arrived late.
use super::*;
use crate::store::{
    AgentRequestStart, Fetched, Missing, NewRequest, Recorded, RequestChanges, RequestState,
    ResultCheck, RunOutcome,
};
use armageddon_proto::local_api::proposals::ContextObject;
use armageddon_proto::{ErrorCode, ErrorDetail, RequestOutcome};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const REF: &str = "jira:issue:PAY-1";

fn start(store: &mut Store, n: u32) -> SessionId {
    let r = record(n, AgentRole::Investigator, "09:00");
    store.save_session(&r, t("09:00")).unwrap();
    store
        .start_run(&r.id, &format!("run-{n}"), t("09:00"))
        .unwrap();
    r.id
}

fn request(n: u32) -> NewRequest {
    NewRequest {
        id: format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}")
            .parse()
            .unwrap(),
        bridge: "jira".parse().unwrap(),
        kind: "object".parse().unwrap(),
        params: json!({"ref":REF}).as_object().unwrap().clone(),
        deadline: t("09:10"),
    }
}

fn outcome(r: &NewRequest, name: &str) -> RequestOutcome {
    serde_json::from_value(json!({
        "request_id":r.id, "status":"completed", "at":t("09:05"),
        "result":{"ref":name, "title":"Pay"}
    }))
    .unwrap()
}

fn create(store: &mut Store, s: &SessionId, r: &NewRequest) {
    assert_eq!(
        store.new_agent_request(r, s, KEY, j("09:01")).unwrap(),
        AgentRequestStart::Created
    );
}

fn finish(store: &mut Store, r: &NewRequest) -> RequestChanges {
    let (done, changes) = store
        .record_outcome_with_changes(&r.bridge, &outcome(r, REF), &ResultCheck::Valid, j("09:12"))
        .unwrap();
    assert_eq!(done, Recorded::Stored);
    assert_eq!(changes.ids, std::slice::from_ref(&r.id));
    changes
}

#[test]
fn only_one_pending_read_per_session_and_key_then_a_new_id() {
    let mut store = Store::open_in_memory().unwrap();
    let s = start(&mut store, 1);
    let r = request(1);
    assert!(matches!(
        store.new_agent_request(&r, &sid(9), KEY, j("09:00")),
        Err(AgentsError::NotFound(_))
    ));
    for bad in [
        "".to_owned(),
        "a".repeat(63),
        "b".repeat(65),
        "G".repeat(64),
        "A".repeat(64),
    ] {
        assert!(matches!(
            store.new_agent_request(&r, &s, &bad, j("09:00")),
            Err(AgentsError::Invalid { path: "key", .. })
        ));
    }
    create(&mut store, &s, &r);
    let mut next = request(2);
    next.deadline = t("09:20");
    for n in 0..3 {
        let mut different = next.clone();
        match n {
            0 => different.bridge = "gitlab".parse().unwrap(),
            1 => different.kind = "thread".parse().unwrap(),
            _ => different.params.clear(),
        }
        assert!(matches!(
            store.new_agent_request(&different, &s, KEY, j("09:02")),
            Err(AgentsError::Conflict(_))
        ));
    }
    let other = start(&mut store, 2);
    assert!(store.agent_request(&other, KEY).unwrap().is_none());
    create(&mut store, &other, &request(3));
    for sent in [false, true] {
        if sent {
            store.request_sent(&r.id, j("09:03")).unwrap();
        }
        assert_eq!(
            store.new_agent_request(&next, &s, KEY, j("09:04")).unwrap(),
            AgentRequestStart::Pending(r.id.clone())
        );
        assert!(store.request(&next.id).unwrap().is_none());
        assert_eq!(
            store.agent_request(&s, KEY).unwrap(),
            store.request(&r.id).unwrap()
        );
    }
    finish(&mut store, &r);
    create(&mut store, &s, &next);
    assert_eq!(store.agent_request(&s, KEY).unwrap().unwrap().id, next.id);
    assert_eq!(
        store.agent_request(&other, KEY).unwrap().unwrap().id,
        request(3).id
    );
    assert_eq!(
        store
            .record_outcome_with_changes(
                &r.bridge,
                &outcome(&r, REF),
                &ResultCheck::Valid,
                j("09:14")
            )
            .unwrap(),
        (Recorded::Duplicate, RequestChanges::default())
    );
    assert_eq!(store.agent_request(&s, KEY).unwrap().unwrap().id, next.id);
}

#[test]
fn only_the_first_answer_reaches_the_wait_and_its_latest_ended_run() {
    let mut store = Store::open_in_memory().unwrap();
    let s = start(&mut store, 1);
    let r = request(1);
    create(&mut store, &s, &r);
    store
        .end_run(&s, RunOutcome::Rested, t("09:02"), None)
        .unwrap();
    store.start_run(&s, "latest", t("09:03")).unwrap();
    store
        .end_run(&s, RunOutcome::Rested, t("09:04"), None)
        .unwrap();
    let other = start(&mut store, 2);
    assert_eq!(
        store
            .new_agent_request(&request(2), &s, KEY, j("09:05"))
            .unwrap(),
        AgentRequestStart::Pending(r.id.clone())
    );
    assert!(matches!(
        store.new_agent_request(&request(2), &s, &"0".repeat(64), j("09:05")),
        Err(AgentsError::Conflict(_))
    ));
    assert_eq!(
        store
            .record_outcome_with_changes(
                &"wrong".parse().unwrap(),
                &outcome(&r, REF),
                &ResultCheck::Valid,
                j("09:06")
            )
            .unwrap(),
        (Recorded::Unknown, RequestChanges::default())
    );
    let changes = finish(&mut store, &r);
    assert_eq!(changes.answers.len(), 1);
    let a = &changes.answers[0];
    assert_eq!(a.session, s);
    assert_eq!(a.key, KEY);
    assert_eq!(Some(a.request.clone()), store.request(&r.id).unwrap());
    assert_eq!(
        Some(a.request.clone()),
        store.agent_request(&s, KEY).unwrap()
    );
    assert_eq!(
        store
            .record_outcome_with_changes(
                &r.bridge,
                &outcome(&r, "jira:issue:PAY-2"),
                &ResultCheck::Valid,
                j("09:13")
            )
            .unwrap(),
        (Recorded::Conflict, RequestChanges::default())
    );
    assert_eq!(
        store
            .record_outcome_with_changes(
                &r.bridge,
                &outcome(&r, REF),
                &ResultCheck::Valid,
                j("09:14")
            )
            .unwrap(),
        (Recorded::Duplicate, RequestChanges::default())
    );
    assert_eq!(
        store.expire_requests_with_changes(j("09:15")).unwrap(),
        RequestChanges::default()
    );
    assert_eq!(
        store
            .request_failed_with_changes(
                &r.id,
                &ErrorDetail::new(ErrorCode::Unavailable, "late"),
                j("09:15")
            )
            .unwrap(),
        RequestChanges::default()
    );
    let runs: Vec<(String, i64)> = store
        .conn
        .prepare("SELECT run_id, kept_n FROM agent_runs ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        runs,
        [
            ("run-1".into(), 0),
            ("latest".into(), 1),
            ("run-2".into(), 0)
        ]
    );
    assert_eq!(store.fetched(&other, REF).unwrap(), Err(Missing::Never));
    store.start_run(&s, "next", t("09:16")).unwrap();
    let Fetched::Object(json) = store.fetched(&s, REF).unwrap().unwrap() else {
        panic!()
    };
    let context: ContextObject = serde_json::from_str(&json).unwrap();
    assert_eq!(context.bridge, r.bridge);
    assert_eq!(context.fetched_at, t("09:12"));
    assert_eq!(context.object.r#ref.as_str(), REF);
    assert_eq!(context.object.title.as_deref(), Some("Pay"));
    assert!(matches!(
        store.record_fetched("latest", REF, &Fetched::Object(json), t("09:17")),
        Err(AgentsError::Conflict(_))
    ));
}

#[test]
fn expiry_and_send_failure_survive_a_late_public_answer_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("requests.db");
    let mut store = Store::open(&path).unwrap();
    let a = start(&mut store, 1);
    let b = start(&mut store, 2);
    let mut c = request(3);
    let d = request(4);
    let e = request(5);
    create(&mut store, &a, &request(1));
    create(&mut store, &b, &request(2));
    store.request_sent(&request(2).id, j("09:03")).unwrap();
    c.deadline = t("09:11");
    store.new_request(&c, j("09:01")).unwrap();
    store.new_request(&d, j("09:01")).unwrap();
    let another = start(&mut store, 3);
    create(&mut store, &another, &e);
    let error = ErrorDetail::new(ErrorCode::Unavailable, "connection refused");
    let failed = store
        .request_failed_with_changes(&request(1).id, &error, j("09:04"))
        .unwrap();
    assert_eq!(failed.ids, [request(1).id]);
    assert_eq!(failed.answers.len(), 1);
    assert_eq!(failed.answers[0].request.error, Some(error.clone()));
    assert_eq!(failed.answers[0].session, a);
    assert_eq!(failed.answers[0].key, KEY);
    assert!(
        store
            .request_failed_with_changes(&request(1).id, &error, j("09:05"))
            .unwrap()
            .ids
            .is_empty()
    );
    let mut expired = store.expire_requests_with_changes(j("09:10")).unwrap();
    expired.ids.sort();
    assert_eq!(expired.ids, [request(2).id, d.id, e.id]);
    assert_eq!(expired.answers.len(), 2);
    assert_eq!(store.next_deadline().unwrap(), Some(c.deadline));
    for ans in &expired.answers {
        assert_eq!(ans.key, KEY);
        assert_eq!(ans.request.state, RequestState::Expired);
        assert_eq!(ans.request.finished_at, Some(t("09:10")));
        assert_eq!(
            ans.session,
            if ans.request.id == request(2).id {
                b.clone()
            } else {
                another.clone()
            }
        );
    }
    for n in 1..=2 {
        let r = request(n);
        assert!(finish(&mut store, &r).answers.is_empty());
        assert_eq!(
            store.request(&r.id).unwrap().unwrap().state,
            RequestState::Completed
        );
    }
    drop(store);
    let store = Store::open(&path).unwrap();
    for answer in failed.answers.iter().chain(&expired.answers) {
        assert_eq!(
            store.agent_request(&answer.session, KEY).unwrap().as_ref(),
            Some(&answer.request)
        );
        assert_eq!(
            store.fetched(&answer.session, REF).unwrap(),
            Err(Missing::Never)
        );
    }
}

#[test]
fn unusable_objects_still_settle_but_never_provide_context() {
    for case in [
        "mismatch",
        "invalid",
        "malformed",
        "failed",
        "vendor",
        "none",
        "no ref",
    ] {
        let mut store = Store::open_in_memory().unwrap();
        let s = start(&mut store, 1);
        let mut r = request(1);
        if case == "vendor" {
            r.kind = "test.ping".parse().unwrap();
        }
        if case == "no ref" {
            r.params.clear();
        }
        create(&mut store, &s, &r);
        let other = "jira:issue:PAY-2";
        let mut answer = outcome(&r, if case == "mismatch" { other } else { REF });
        let check = match case {
            "invalid" => ResultCheck::Invalid("bad object".into()),
            "malformed" => {
                answer.result = Some(serde_json::from_value(json!({"foo":1})).unwrap());
                ResultCheck::Valid
            }
            "failed" => {
                answer.status = armageddon_proto::requests::RequestStatus::Failed;
                answer.error = Some(ErrorDetail::new(ErrorCode::Unavailable, "failed"));
                ResultCheck::Valid
            }
            "none" => {
                answer.result = None;
                ResultCheck::None
            }
            _ => ResultCheck::Valid,
        };
        let (done, changes) = store
            .record_outcome_with_changes(&r.bridge, &answer, &check, j("09:07"))
            .unwrap();
        assert_eq!(done, Recorded::Stored, "{case}");
        assert_eq!(changes.answers.len(), 1, "{case}");
        assert_eq!(store.open_requests(&r.bridge).unwrap(), 0);
        assert_eq!(
            store.fetched(&s, REF).unwrap(),
            Err(Missing::Never),
            "{case}"
        );
        assert_eq!(
            store.fetched(&s, other).unwrap(),
            Err(Missing::Never),
            "{case}"
        );
        if case == "invalid" {
            let end = changes.answers[0].request.outcome.as_ref().unwrap();
            assert_eq!(end.invalid_result.as_deref(), Some("bad object"));
            assert_eq!(end.result, None);
        }
    }
}

#[test]
fn a_database_failure_rolls_back_capture_and_outcome_together() {
    let mut store = Store::open_in_memory().unwrap();
    let s = start(&mut store, 1);
    let r = request(1);
    create(&mut store, &s, &r);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_capture BEFORE INSERT ON agent_fetched
        BEGIN SELECT RAISE(ABORT, 'fail'); END;",
        )
        .unwrap();
    assert!(
        store
            .record_outcome_with_changes(
                &r.bridge,
                &outcome(&r, REF),
                &ResultCheck::Valid,
                j("09:07")
            )
            .is_err()
    );
    assert_eq!(
        store.request(&r.id).unwrap().unwrap().state,
        RequestState::Created
    );
    assert_eq!(store.fetched(&s, REF).unwrap(), Err(Missing::Never));
    store
        .conn
        .execute_batch("DROP TRIGGER fail_capture")
        .unwrap();
    assert_eq!(finish(&mut store, &r).answers.len(), 1);
    assert!(store.fetched(&s, REF).unwrap().is_ok());
}

#[test]
fn sql_keeps_agent_bindings_paired_immutable_and_unique_while_pending() {
    let mut store = Store::open_in_memory().unwrap();
    let s = start(&mut store, 1);
    let other = start(&mut store, 2);
    create(&mut store, &s, &request(1));
    assert!(
        store
            .conn
            .execute("UPDATE requests SET agent_session=?1", [other.as_str()])
            .is_err()
    );
    assert!(
        store
            .conn
            .execute("UPDATE requests SET agent_key=?1", ["a".repeat(64)])
            .is_err()
    );
    let insert = "INSERT INTO requests (request_id, bridge_id, kind, params, deadline, state, created_at, agent_session, agent_key)
        SELECT 'another', bridge_id, kind, params, deadline, state, created_at, ?1, ?2 FROM requests";
    for (session, key) in [
        (Some(s.as_str()), None),
        (None, Some(KEY)),
        (Some(s.as_str()), Some(KEY)),
        (Some(s.as_str()), Some("abcd")),
        (Some(sid(9).as_str()), Some(KEY)),
    ] {
        assert!(
            store.conn.execute(insert, params![session, key]).is_err(),
            "{session:?} {key:?}"
        );
    }
    store.expire_requests(j("10:00")).unwrap();
    assert!(
        store
            .conn
            .execute("UPDATE requests SET agent_ended_at=1", [])
            .is_err()
    );
    assert!(
        store
            .conn
            .execute("UPDATE requests SET agent_error='other'", [])
            .is_err()
    );
}

#[test]
fn a_failed_event_write_advances_neither_the_counter_nor_the_thread() {
    let mut store = Store::open_in_memory().unwrap();
    let bridge: BridgeId = "slack".parse().unwrap();
    let batch: Vec<PerItem<Event>> = [1, 2]
        .into_iter()
        .map(|n| {
            serde_json::from_value(json!({
                "id":format!("slack:msg:c:{n}"),"kind":"message.channel","occurred_at":t("09:00"),
                "subject":"slack:msg:c:1","scope":"c","text":"hi"
            }))
            .unwrap()
        })
        .collect();
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON events
        WHEN NEW.id = 'slack:msg:c:2' BEGIN SELECT RAISE(ABORT,'fail'); END;",
        )
        .unwrap();
    assert!(
        store
            .ingest_events_with_changes(&bridge, &batch, j("09:00"))
            .is_err()
    );
    assert_eq!(store.begin_intake().unwrap(), 0);
    assert!(
        store
            .thread_events(&bridge, &"slack:msg:c:1".parse().unwrap(), 10)
            .unwrap()
            .is_empty()
    );
    store
        .conn
        .execute_batch("DROP TRIGGER fail_second")
        .unwrap();
    assert_eq!(
        store
            .ingest_events_with_changes(&bridge, &batch, j("09:00"))
            .unwrap()
            .through,
        Some(2)
    );
}
