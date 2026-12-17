//! Activity, each item as it now stands, and a bridge's Recent; every new lookup on its index.

use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{
    AgentRole, DismissProposal, MAX_PAGE, RestoreProposal, page_limit,
};
use armageddon_proto::local_api::recent::{
    ActionState, Asker, GetRecent, RecentCall, RecentItem, RequestState,
};
use armageddon_proto::local_api::workstreams::{SetWorkstreamState, WorkstreamState};
use armageddon_proto::local_api::{Cursor, StateName, WorkstreamId};
use armageddon_proto::{
    ActionStatus, ErrorCode, ErrorDetail, IdempotencyKey, RequestId, vocab::RequestKind,
};
use rusqlite::types::Value as Sql;

use super::autonomy::set;
use super::results::{RECEIPT, activity, approved, at, item_of, my_reply, outcome, push, succeed};
use super::*;
use crate::effects::{PostAnswer, Pushed};
use crate::store::NewRequest;

fn list(store: &Store, params: ListActivity) -> Vec<(String, StateName)> {
    store
        .activity(&params)
        .unwrap()
        .items
        .into_iter()
        .map(|i| {
            let (kind, brief) = match i.item {
                Happened::Action { proposal, .. } => ("action", proposal),
                Happened::Disposition { proposal } => ("disposition", proposal),
                other => panic!("{other:?}"),
            };
            (format!("{kind} {}", brief.id), brief.state.name())
        })
        .collect()
}

fn filtered(store: &Store, filter: ActivityFilter) -> Vec<(String, StateName)> {
    list(
        store,
        ListActivity {
            filter,
            ..ListActivity::default()
        },
    )
}

/// One item, read twice: sending when approved, then sent, at the time it was approved; a
/// disposition shows its proposal as it now stands.
#[test]
fn an_item_shows_its_state_as_it_now_stands() {
    let mut store = world();
    let (id, key, call) = approved(&mut store, "twice");
    let items = activity(&store);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, item_of(&store, &key));
    assert_eq!(items[0].at, armageddon_proto::Timestamp::from(t("11:24")));
    let Happened::Action { proposal, answered } = &items[0].item else {
        panic!("{:?}", items[0])
    };
    assert_eq!(proposal.id, id);
    assert_eq!(proposal.state.name(), StateName::Sending);
    assert_eq!(answered, &None);

    succeed(&mut store, &key, call);
    push(&mut store, "slack", vec![my_reply()], t("11:30"));
    let items = activity(&store);
    let Happened::Action { proposal, .. } = &items[0].item else {
        panic!("{:?}", items[0])
    };
    assert_eq!(proposal.state.name(), StateName::Sent);
    assert!(!proposal.needs_you);

    let dismissed = reply(&mut store, "dismissed");
    store
        .dismiss(
            &DismissProposal {
                id: dismissed.clone(),
            },
            t("11:40"),
        )
        .unwrap();
    assert_eq!(
        list(&store, ListActivity::default())[0],
        (format!("disposition {dismissed}"), StateName::Dismissed)
    );
    store
        .restore(
            &RestoreProposal {
                id: dismissed.clone(),
            },
            t("11:41"),
        )
        .unwrap();
    assert_eq!(
        list(&store, ListActivity::default())[0],
        (format!("disposition {dismissed}"), StateName::Pending)
    );
}

/// A retry is a new approval: the first's item keeps its own action's state, failed, while the
/// proposal sends again.
#[test]
fn an_earlier_approval_keeps_its_own_state() {
    let mut store = world();
    let (id, key, call) = approved(&mut store, "retry");
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(armageddon_proto::ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let (pushed, _) = store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&key, ActionStatus::Failed, at("11:24", 2)),
            at("11:24", 2),
        )
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    store
        .approve(&approve_params(&store, &id), t("11:30"))
        .unwrap();
    assert_eq!(
        list(&store, ListActivity::default()),
        [
            (format!("action {id}"), StateName::Sending),
            (format!("action {id}"), StateName::Failed),
        ]
    );
}

/// Each filter: what was sent as you, on what an agent drafted, and none yet for bridges and
/// rules.
#[test]
fn each_filter_keeps_its_items() {
    let mut store = world();
    let (sent, _, _) = approved(&mut store, "sent");
    let dismissed = reply(&mut store, "dismissed");
    store
        .dismiss(
            &DismissProposal {
                id: dismissed.clone(),
            },
            t("11:30"),
        )
        .unwrap();
    let params = dev(&previews()[0], "drafted");
    let drafted = store
        .propose(
            &params,
            &Author::Agent {
                role: AgentRole::Drafter,
            },
            &Accept,
            t("11:31"),
        )
        .unwrap()
        .0
        .proposal;
    store
        .dismiss(
            &DismissProposal {
                id: drafted.clone(),
            },
            t("11:32"),
        )
        .unwrap();

    let all = [
        (format!("disposition {drafted}"), StateName::Dismissed),
        (format!("disposition {dismissed}"), StateName::Dismissed),
        (format!("action {sent}"), StateName::Sending),
    ];
    assert_eq!(filtered(&store, ActivityFilter::All), all);
    assert_eq!(filtered(&store, ActivityFilter::AsYou), [all[2].clone()]);
    assert_eq!(filtered(&store, ActivityFilter::Agents), [all[0].clone()]);
    assert_eq!(filtered(&store, ActivityFilter::Bridges), []);
    assert_eq!(filtered(&store, ActivityFilter::Rules), []);
}

/// An archived workstream's items are left out unless asked for.
#[test]
fn an_archived_workstreams_items_only_when_asked() {
    let mut store = world();
    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'PAY-42', 'doing', 0, 0)",
            [ws.as_str()],
        )
        .unwrap();
    let mut params = dev(&previews()[0], "in-ws");
    params.workstream = Target::Existing { id: ws.clone() };
    let inside = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    store
        .dismiss(&DismissProposal { id: inside.clone() }, t("11:20"))
        .unwrap();
    let loose = reply(&mut store, "loose");
    store
        .dismiss(&DismissProposal { id: loose.clone() }, t("11:21"))
        .unwrap();
    assert_eq!(list(&store, ListActivity::default()).len(), 2);
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws.clone(),
                state: WorkstreamState::Archived,
            },
            t("11:22"),
        )
        .unwrap();
    assert_eq!(
        list(&store, ListActivity::default()),
        [(format!("disposition {loose}"), StateName::Dismissed)]
    );
    let with = list(
        &store,
        ListActivity {
            archived: true,
            ..ListActivity::default()
        },
    );
    assert_eq!(with.len(), 2);
    let items = store
        .activity(&ListActivity {
            archived: true,
            ..ListActivity::default()
        })
        .unwrap()
        .items;
    assert_eq!(items[1].workstream.as_ref().map(|w| &w.id), Some(&ws));
}

/// Paging by the cursor gives every item once, in order; the page is held to its bound; a
/// cursor this store didn't give is refused at `before`.
#[test]
fn activity_pages_by_its_cursor_and_its_bound() {
    let mut store = world();
    let n = MAX_PAGE + 1;
    for i in 0..n {
        let id = reply(&mut store, &format!("p{i}"));
        store.dismiss(&DismissProposal { id }, t("11:30")).unwrap();
    }
    let all = list(
        &store,
        ListActivity {
            limit: Some(u32::MAX),
            ..ListActivity::default()
        },
    );
    assert_eq!(all.len(), MAX_PAGE as usize, "held to {MAX_PAGE}");
    let first = store
        .activity(&ListActivity {
            limit: Some(u32::MAX),
            ..ListActivity::default()
        })
        .unwrap();
    assert!(first.next.is_some());
    assert_eq!(page_limit(None), 50);

    let mut paged = Vec::new();
    let mut before = None;
    for _ in 0..=n {
        let page = store
            .activity(&ListActivity {
                before: before.clone(),
                limit: Some(7),
                ..ListActivity::default()
            })
            .unwrap();
        assert!(page.items.len() <= 7);
        paged.extend(page.items.into_iter().map(|i| i.id));
        match page.next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert_eq!(paged.len(), n as usize);
    let mut seen = paged.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), paged.len(), "each once");
    assert_invalid_at(
        store.activity(&ListActivity {
            before: Some(Cursor::try_from("nope").unwrap()),
            ..ListActivity::default()
        }),
        "before",
    );
}

// ---------------------------------------------------------------------------------------------
// Recent.

fn request_id(n: u32) -> RequestId {
    RequestId::try_from(format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}").as_str()).unwrap()
}

fn new_request(store: &mut Store, n: u32, now: jiff::Timestamp) -> RequestId {
    let request = NewRequest {
        id: request_id(n),
        bridge: bridge("slack"),
        kind: RequestKind::try_from("thread").unwrap(),
        params: json!({"ref": "slack:msg:C0123:1734259000.000050"})
            .as_object()
            .unwrap()
            .clone(),
        deadline: armageddon_proto::Timestamp::from(t("23:00")),
    };
    store.new_request(&request, now).unwrap();
    request.id
}

fn recent(
    store: &Store,
    before: Option<Cursor>,
    limit: Option<u32>,
) -> (Vec<RecentItem>, Option<Cursor>) {
    let page = store
        .recent(&GetRecent {
            bridge: bridge("slack"),
            before,
            limit,
        })
        .unwrap();
    (page.items, page.next)
}

/// What each line names: a request or an action's key.
fn names(items: &[RecentItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| match &i.call {
            RecentCall::Request { id, .. } => id.as_str().to_owned(),
            RecentCall::Action {
                idempotency_key, ..
            } => idempotency_key.as_str().to_owned(),
        })
        .collect()
}

fn set_action_state(store: &Store, key: &IdempotencyKey, state: &str) {
    store
        .connection()
        .execute(
            "UPDATE actions SET state = ?2 WHERE idempotency_key = ?1",
            rusqlite::params![key.as_str(), state],
        )
        .unwrap();
}

/// Requests and actions newest first, a request before an action of the same time; who asked;
/// how each ended; the calls that never reached the bridge left out; paging by the cursor.
#[test]
fn recent_holds_the_calls_newest_first_with_how_each_ended() {
    let mut store = world();
    // Requests: one waiting, one completed in 180 ms, one failed.
    let waiting = new_request(&mut store, 1, t("11:00"));
    let done = new_request(&mut store, 2, t("11:10"));
    store.request_sent(&done, t("11:10")).unwrap();
    store
        .connection()
        .execute(
            "UPDATE requests SET state = 'completed', finished_at = ?2 WHERE request_id = ?1",
            rusqlite::params![
                done.as_str(),
                crate::store::now_ns(at("11:10", 0)).unwrap() + 180_000_000
            ],
        )
        .unwrap();
    let failed = new_request(&mut store, 3, t("11:24"));
    store
        .request_failed(
            &failed,
            &ErrorDetail::new(ErrorCode::RateLimited, "slow down"),
            t("11:25"),
        )
        .unwrap();

    // Actions: one succeeded, approved by you at 11:24 (the same time as the failed request),
    // one by a countdown, one failed, one unknown, and two that never reached the bridge.
    let (_, ok, call) = approved(&mut store, "ok");
    succeed(&mut store, &ok, call);
    let (_, bad, call) = approved(&mut store, "bad");
    store
        .post_answered(
            &bad,
            call,
            PostAnswer::Reply(armageddon_proto::ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&bad, ActionStatus::Failed, at("11:24", 2)),
            at("11:24", 2),
        )
        .unwrap();
    let (_, unsure, _) = approved(&mut store, "unsure");
    set_action_state(&store, &unsure, "unknown");
    let (_, expired, _) = approved(&mut store, "expired");
    set_action_state(&store, &expired, "expired");
    let (_, unsent, _) = approved(&mut store, "unsent");
    set_action_state(&store, &unsent, "not_sent");
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    reply(&mut store, "counting");
    store.wake(at("11:19", 0)).unwrap();
    let policy: String = store
        .connection()
        .query_row(
            "SELECT idempotency_key FROM approvals WHERE by = 'countdown'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let (items, next) = recent(&store, None, None);
    assert_eq!(next, None);
    let mut keys = [ok.as_str(), bad.as_str(), unsure.as_str()];
    keys.sort_unstable();
    keys.reverse();
    let want: Vec<String> = [failed.as_str()]
        .into_iter()
        .chain(keys)
        .chain([policy.as_str(), done.as_str(), waiting.as_str()])
        .map(str::to_owned)
        .collect();
    assert_eq!(names(&items), want);
    assert!(
        !names(&items)
            .iter()
            .any(|n| n == expired.as_str() || n == unsent.as_str()),
        "never reached the bridge"
    );

    let by: Vec<&Asker> = items.iter().map(|i| &i.by).collect();
    assert!(by.iter().filter(|a| ***a == Asker::Policy).count() == 1);
    let find = |name: &str| {
        items
            .iter()
            .find(|i| names(std::slice::from_ref(i))[0] == name)
            .unwrap()
    };
    assert_eq!(find(&policy).by, Asker::Policy);
    assert_eq!(find(ok.as_str()).by, Asker::You);
    assert_eq!(find(done.as_str()).by, Asker::You);

    let RecentCall::Action {
        status,
        receipt,
        latency_ms,
        place,
        ..
    } = &find(ok.as_str()).call
    else {
        panic!()
    };
    assert_eq!(*status, ActionState::Succeeded);
    assert_eq!(
        receipt
            .as_ref()
            .and_then(|r| r.r#ref.as_ref())
            .map(|r| r.as_str()),
        Some(RECEIPT)
    );
    assert!(latency_ms.is_some());
    assert!(place.is_some());
    let RecentCall::Action { status, error, .. } = &find(bad.as_str()).call else {
        panic!()
    };
    assert_eq!(*status, ActionState::Failed);
    assert!(error.is_some());
    let RecentCall::Action { status, .. } = &find(unsure.as_str()).call else {
        panic!()
    };
    assert_eq!(*status, ActionState::Unknown);
    let RecentCall::Action { status, .. } = &find(&policy).call else {
        panic!()
    };
    assert_eq!(*status, ActionState::Pending);
    let RecentCall::Request {
        status, latency_ms, ..
    } = &find(done.as_str()).call
    else {
        panic!()
    };
    assert_eq!((*status, *latency_ms), (RequestState::Completed, Some(180)));
    let RecentCall::Request { status, error, .. } = &find(failed.as_str()).call else {
        panic!()
    };
    assert_eq!(*status, RequestState::Failed);
    assert_eq!(
        error.as_ref().map(|e| e.code.clone()),
        Some(ErrorCode::RateLimited)
    );
    let RecentCall::Request {
        status, latency_ms, ..
    } = &find(waiting.as_str()).call
    else {
        panic!()
    };
    assert_eq!((*status, *latency_ms), (RequestState::Pending, None));

    // A page at a time, of one, two or three lines: the same lines, a page ending on a request
    // or on an action of the same time.
    for size in 1..=3 {
        let mut paged = Vec::new();
        let mut before = None;
        // Bounded: a cursor that gives the same page again fails here, never spins.
        for _ in 0..=want.len() {
            let (items, next) = recent(&store, before.clone(), Some(size));
            assert!(items.len() <= size as usize);
            paged.extend(names(&items));
            match next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        assert_eq!(paged, want, "pages of {size}");
    }
}

/// Unknown bridge, bad cursor, and the page's bound.
#[test]
fn recent_refuses_and_is_bounded() {
    let mut store = world();
    let error = refused(store.recent(&GetRecent {
        bridge: bridge("nowhere"),
        before: None,
        limit: None,
    }));
    assert_eq!(error.code, ApiErrorCode::NotFound);
    for bad in ["nope", "1.x.req", "x.r.req"] {
        assert_invalid_at(
            store.recent(&GetRecent {
                bridge: bridge("slack"),
                before: Some(Cursor::try_from(bad).unwrap()),
                limit: None,
            }),
            "before",
        );
    }
    for n in 0..=MAX_PAGE {
        new_request(&mut store, 0, t("10:00"));
        store
            .connection()
            .execute(
                "UPDATE requests SET request_id = ?1 WHERE request_id = ?2",
                rusqlite::params![
                    format!("req_01JFAX7Z9Y8X7W6V5U4T3S{n:04}"),
                    request_id(0).as_str()
                ],
            )
            .unwrap();
    }
    let (items, next) = recent(&store, None, Some(u32::MAX));
    assert_eq!(items.len(), MAX_PAGE as usize);
    assert!(next.is_some());
}

// ---------------------------------------------------------------------------------------------
// Indexes.

/// Every new lookup is a SEARCH on an index, never a SCAN.
#[test]
fn each_lookup_uses_its_index() {
    use super::super::activity::{ITEMS, filter};
    use super::super::recent::{ACTIONS, REQUESTS};
    use super::super::results::{
        BY_RECEIPT, FIRST_ANSWER, MINE_BY_ID, MINE_BY_REF, RESULT_OF, RESULTS_BEFORE,
    };
    use super::super::stale::{CHANGED, RESTING_ON};
    let store = world();
    let text = |s: &str| Sql::Text(s.to_owned());
    let int = Sql::Integer;
    let mut cases: Vec<(String, Vec<Sql>)> = vec![
        (BY_RECEIPT.into(), vec![text("slack"), text(RECEIPT)]),
        (MINE_BY_ID.into(), vec![text("slack"), text(RECEIPT)]),
        (MINE_BY_REF.into(), vec![text("slack"), text(RECEIPT)]),
        (RESULT_OF.into(), vec![text("act_x")]),
        (
            FIRST_ANSWER.into(),
            vec![text(RECEIPT), text("slack"), int(0)],
        ),
        (
            RESULTS_BEFORE.into(),
            vec![text(RECEIPT), text("slack"), int(0)],
        ),
        (RESTING_ON.into(), vec![text("slack"), text(RECEIPT)]),
        (CHANGED.into(), vec![text("prop_x")]),
        (
            REQUESTS.into(),
            vec![text("slack"), int(0), text("r"), int(10)],
        ),
        (
            ACTIONS.into(),
            vec![text("slack"), int(0), text("a"), int(10)],
        ),
    ];
    for f in [
        ActivityFilter::All,
        ActivityFilter::AsYou,
        ActivityFilter::Agents,
        ActivityFilter::Bridges,
        ActivityFilter::Rules,
    ] {
        cases.push((
            ITEMS.replace("{filter}", filter(f)),
            vec![int(0), int(0), int(10)],
        ));
    }
    for (sql, params) in cases {
        let conn = store.connection();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!plan.is_empty());
        for step in &plan {
            assert!(!step.contains("SCAN"), "{sql}: {plan:?}");
        }
    }
}

/// One item by its id is the item a page has, for an action (sent, then answered), a
/// disposition and a source; an archived workstream's item and an unknown id are `None`.
#[test]
fn one_item_by_id_is_the_item_on_a_page() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "sent");
    succeed(&mut store, &key, call);
    push(&mut store, "slack", vec![my_reply()], t("11:26"));
    let marco = super::results::message(
        "slack:msg:C0123:1734261120.000420",
        "11:28",
        &[],
        "U0MARCO",
        "thanks",
    );
    push(&mut store, "slack", vec![marco], t("11:26"));
    let gone = reply(&mut store, "gone");
    store
        .dismiss(&DismissProposal { id: gone }, t("11:27"))
        .unwrap();
    store
        .bridge_behind(
            &bridge("gitlab"),
            Some(crate::store::BridgeLag::Degraded),
            t("11:28"),
            t("11:28"),
        )
        .unwrap();
    let page = activity(&store);
    let kinds: Vec<&str> = page
        .iter()
        .map(|i| match &i.item {
            Happened::Action { .. } => "action",
            Happened::Disposition { .. } => "disposition",
            Happened::Source { .. } => "source",
            Happened::Event { .. } => "event",
            Happened::Rule { .. } => "rule",
        })
        .collect();
    assert_eq!(kinds, ["source", "disposition", "action"]);
    assert!(
        matches!(
            &page[2].item,
            Happened::Action {
                answered: Some(_),
                ..
            }
        ),
        "the action as it now stands: answered"
    );
    for item in &page {
        assert_eq!(store.activity_item(&item.id).unwrap().as_ref(), Some(item));
    }
    let unknown =
        armageddon_proto::local_api::ActivityId::try_from("actv_01JFA00000000000000000NONE")
            .unwrap();
    assert_eq!(store.activity_item(&unknown).unwrap(), None);

    // In a workstream, then archived: gone from the topic's snapshot, so never pushed.
    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, ?2, 'doing', 0, 0)",
            [ws.as_str(), &"x".repeat(300)],
        )
        .unwrap();
    let mut params = dev(&previews()[0], "in-ws");
    params.workstream = Target::Existing { id: ws.clone() };
    let inside = store
        .propose(&params, &Author::Dev, &Accept, t("11:30"))
        .unwrap()
        .0
        .proposal;
    store
        .dismiss(&DismissProposal { id: inside }, t("11:31"))
        .unwrap();
    let item = activity(&store).remove(0);
    let title = &item.workstream.as_ref().unwrap().title;
    assert_eq!(title.chars().count(), 200, "fit, as a page fits it");
    assert_eq!(store.activity_item(&item.id).unwrap(), Some(item.clone()));
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws,
                state: WorkstreamState::Archived,
            },
            t("11:32"),
        )
        .unwrap();
    assert_eq!(store.activity_item(&item.id).unwrap(), None);
}

/// The by-id read is a SEARCH on the id's index, never a SCAN.
#[test]
fn one_item_by_id_uses_its_index() {
    let store = world();
    let conn = store.connection();
    let mut stmt = conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            super::super::activity::ITEM
        ))
        .unwrap();
    let plan: Vec<String> = stmt
        .query_map([Sql::Text("actv_x".into())], |r| r.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!plan.is_empty());
    for step in &plan {
        assert!(!step.contains("SCAN"), "{plan:?}");
    }
}

/// The items of the proposals asked, newest first, each as a page has it: an action approved
/// then sent, a dismissal, two at once; an archived workstream's left out; a proposal with no
/// item, none.
#[test]
fn the_items_of_proposals_are_the_items_on_a_page() {
    let mut store = world();
    let (sent, key, call) = approved(&mut store, "sent");
    let approved_now = store.activity_of(std::slice::from_ref(&sent)).unwrap();
    assert_eq!(approved_now.len(), 1);
    succeed(&mut store, &key, call);
    let page = activity(&store);
    assert_eq!(
        store.activity_of(std::slice::from_ref(&sent)).unwrap(),
        page
    );
    assert_ne!(approved_now, page, "the item as it now stands: sent");

    let gone = reply(&mut store, "gone");
    let pending = reply(&mut store, "pending");
    assert!(
        store
            .activity_of(std::slice::from_ref(&gone))
            .unwrap()
            .is_empty(),
        "nothing yet"
    );
    store
        .dismiss(&DismissProposal { id: gone.clone() }, t("11:27"))
        .unwrap();
    let page = activity(&store);
    assert_eq!(page.len(), 2);
    assert_eq!(
        store.activity_of(std::slice::from_ref(&gone)).unwrap(),
        vec![page[0].clone()]
    );
    assert_eq!(
        store
            .activity_of(&[sent.clone(), gone.clone(), pending, sent.clone()])
            .unwrap(),
        page,
        "both, newest first, each once"
    );

    // Newest first whatever order the ids sort in: the smaller id dismissed first.
    let mut pair = [reply(&mut store, "one"), reply(&mut store, "two")];
    pair.sort();
    for (id, at) in pair.iter().zip(["11:28", "11:29"]) {
        store
            .dismiss(&DismissProposal { id: id.clone() }, t(at))
            .unwrap();
    }
    let page = activity(&store);
    let newest: Vec<_> = store
        .activity_of(&pair)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(newest, vec![page[0].id.clone(), page[1].id.clone()]);

    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, ?2, 'doing', 0, 0)",
            [ws.as_str(), &"x".repeat(300)],
        )
        .unwrap();
    let mut params = dev(&previews()[0], "in-ws");
    params.workstream = Target::Existing { id: ws.clone() };
    let inside = store
        .propose(&params, &Author::Dev, &Accept, t("11:30"))
        .unwrap()
        .0
        .proposal;
    store
        .dismiss(&DismissProposal { id: inside.clone() }, t("11:31"))
        .unwrap();
    assert_eq!(
        store.activity_of(std::slice::from_ref(&inside)).unwrap(),
        vec![activity(&store).remove(0)],
        "fit, as a page fits it"
    );
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws,
                state: WorkstreamState::Archived,
            },
            t("11:32"),
        )
        .unwrap();
    assert!(store.activity_of(&[inside]).unwrap().is_empty());
}

/// The read by proposal is a SEARCH on `activity_by_proposal`.
#[test]
fn the_items_of_a_proposal_use_their_index() {
    let store = world();
    let conn = store.connection();
    let mut stmt = conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            super::super::activity::OF_PROPOSAL
        ))
        .unwrap();
    let plan: Vec<String> = stmt
        .query_map([Sql::Text("prop_x".into())], |r| r.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        plan.iter().any(|s| s.contains("activity_by_proposal")),
        "{plan:?}"
    );
    for step in &plan {
        assert!(!step.contains("SCAN"), "{plan:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Cursors that name nothing.

fn cursor(text: &str) -> Option<Cursor> {
    Some(Cursor::try_from(text).unwrap())
}

/// A cursor of `proposals.list` names a proposal, of the workstream asked for: 0, -1 and one
/// past the end are refused, and so is another workstream's. A real one pages, also once the
/// card it names has left the filter.
#[test]
fn a_proposal_cursor_names_a_proposal() {
    use armageddon_proto::local_api::proposals::{ListProposals, ProposalFilter};
    let mut store = world();
    let ids: Vec<ProposalId> = (0..3)
        .map(|i| reply(&mut store, &format!("p{i}")))
        .collect();
    let page = |store: &Store, before: Option<Cursor>, workstream: Option<WorkstreamId>| {
        store.proposal_page(&ListProposals {
            filter: ProposalFilter::NeedsYou,
            workstream,
            before,
            limit: Some(1),
        })
    };
    for bad in ["0", "-1", "999999"] {
        assert_invalid_at(page(&store, cursor(bad), None), "before");
    }
    let first = page(&store, None, None).unwrap();
    assert_eq!(first.rows[0].id, ids[2]);
    let next = first.next.unwrap();
    store
        .dismiss(&DismissProposal { id: ids[2].clone() }, t("11:30"))
        .unwrap();
    let second = page(&store, Some(next.clone()), None).unwrap();
    assert_eq!(second.rows[0].id, ids[1]);
    let other = crate::ids::workstream_id(t("11:00")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'Other', 'doing', 0, 0)",
            [other.as_str()],
        )
        .unwrap();
    assert_invalid_at(page(&store, Some(next), Some(other)), "before");
}

/// A cursor of `activity.list` names an item: 0, -1 and one past the end are refused; a real
/// one pages.
#[test]
fn an_activity_cursor_names_an_item() {
    let mut store = world();
    for i in 0..3 {
        let id = reply(&mut store, &format!("p{i}"));
        store.dismiss(&DismissProposal { id }, t("11:30")).unwrap();
    }
    let page = |before: Option<Cursor>| {
        store.activity(&ListActivity {
            before,
            limit: Some(1),
            ..ListActivity::default()
        })
    };
    for bad in ["0", "-1", "999999"] {
        assert_invalid_at(page(cursor(bad)), "before");
    }
    let first = page(None).unwrap();
    let second = page(first.next.clone()).unwrap();
    assert_eq!(second.items.len(), 1);
    assert_ne!(second.items[0].id, first.items[0].id);
}

/// A cursor of `bridges.recent` names a request or an action of that bridge, at its own time:
/// another time, an id it never had, and another bridge's are refused. A real one pages.
#[test]
fn a_recent_cursor_names_an_item_of_its_bridge() {
    let mut store = world();
    new_request(&mut store, 0, t("10:00"));
    new_request(&mut store, 1, t("10:01"));
    let (_, key, _) = approved(&mut store, "sent");
    let page = |store: &Store, on: &str, before: Option<Cursor>| {
        store.recent(&GetRecent {
            bridge: bridge(on),
            before,
            limit: Some(1),
        })
    };
    let request_at: i64 = store
        .connection()
        .query_row(
            "SELECT created_at FROM requests WHERE request_id = ?1",
            [request_id(1).as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let action_at: i64 = store
        .connection()
        .query_row(
            "SELECT reserved_at FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let request = format!("{request_at}.r.{}", request_id(1));
    let action = format!("{action_at}.a.{key}");
    let older = page(&store, "slack", cursor(&request)).unwrap();
    assert_eq!(older.items.len(), 1);
    page(&store, "slack", cursor(&action)).unwrap();
    for bad in [
        format!("{}.r.{}", request_at + 1, request_id(1)),
        format!("{request_at}.r.{}", request_id(7)),
        format!("{}.a.{key}", action_at - 1),
        format!("{action_at}.a.act_nothing"),
        format!("{request_at}.a.{}", request_id(1)),
        "0.r.x".to_owned(),
    ] {
        assert_invalid_at(page(&store, "slack", cursor(&bad)), "before");
    }
    for good_elsewhere in [&request, &action] {
        assert_invalid_at(page(&store, "jira", cursor(good_elsewhere)), "before");
    }
}

/// The cursors' own lookups, and an agent's proposals', search an index.
#[test]
fn each_cursor_and_agent_lookup_uses_its_index() {
    use super::super::activity::NAMED;
    use super::super::agent::{BY_AGENT_KEY, OPEN, OPEN_OF, SESSION};
    use super::super::read::NAMED as NAMED_PROPOSAL;
    use super::super::recent::{NAMED_ACTION, NAMED_REQUEST};
    use super::super::workstreams::timeline::{NAMED_ACTION as LINE_ACTION, NAMED_EVENT};
    let store = world();
    let text = |s: &str| Sql::Text(s.to_owned());
    let int = Sql::Integer;
    let cases: Vec<(String, Vec<Sql>)> = vec![
        (NAMED.into(), vec![int(1)]),
        (NAMED_PROPOSAL.into(), vec![int(1), text("ws_x")]),
        (NAMED_PROPOSAL.into(), vec![int(1), Sql::Null]),
        (
            NAMED_REQUEST.into(),
            vec![text("slack"), text("req_x"), int(0)],
        ),
        (
            NAMED_ACTION.into(),
            vec![text("slack"), text("act_x"), int(0)],
        ),
        (NAMED_EVENT.into(), vec![text("ws_x"), int(1)]),
        (LINE_ACTION.into(), vec![text("ws_x"), int(1)]),
        (BY_AGENT_KEY.into(), vec![text("k")]),
        (
            OPEN_OF.replace("{OPEN}", OPEN),
            vec![
                int(1),
                text("message.reply"),
                text("slack:msg:x"),
                text("slack"),
            ],
        ),
        (
            OPEN_OF.replace("{OPEN}", OPEN),
            vec![int(1), text("message.send"), Sql::Null, text("slack")],
        ),
        (SESSION.into(), vec![text("ses_x")]),
    ];
    for (sql, params) in cases {
        let conn = store.connection();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!plan.is_empty());
        for step in &plan {
            assert!(!step.contains("SCAN"), "{sql}: {plan:?}");
        }
    }
}
