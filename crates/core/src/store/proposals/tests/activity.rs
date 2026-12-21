//! Workstream-scoped Activity tests (v0.3.0) and bridge Recent tests.

use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{AgentKind, DismissProposal, SubagentCapability};
use armageddon_proto::local_api::recent::{GetRecent, RecentCall, RequestState};
use armageddon_proto::local_api::workstreams::{
    CreateWorkstream, Priority, SetWorkstreamState, WorkstreamState,
};
use armageddon_proto::local_api::{Cursor, StateName, WorkstreamId};
use armageddon_proto::{OpaqueId, RequestId, vocab::RequestKind};

use super::results::at;
use super::*;
use crate::store::NewRequest;
use crate::store::agents::SessionRecord;

fn make_ws(store: &mut Store, key: &str, title: &str) -> WorkstreamId {
    store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from(key).unwrap(),
                title: title.into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            t("09:00"),
        )
        .unwrap()
        .0
        .id
}

fn propose_in_ws(store: &mut Store, ws: &WorkstreamId, key: &str, author: &Author) -> ProposalId {
    let mut params = dev(&previews()[0], key);
    params.workstream = Target::Existing { id: ws.clone() };
    store
        .propose(&params, author, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal
}

fn list_ws(store: &Store, ws: &WorkstreamId, filter: ActivityFilter) -> Vec<(String, StateName)> {
    store
        .activity(&ListActivity {
            workstream_id: ws.clone(),
            filter,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap()
        .items
        .into_iter()
        .map(|i| {
            let (kind, brief) = match i.item {
                Happened::Action { proposal, .. } => ("action", proposal),
                Happened::Disposition { proposal } => ("disposition", proposal),
                other => panic!("unexpected activity item: {other:?}"),
            };
            (format!("{kind} {}", brief.id), brief.state.name())
        })
        .collect()
}

#[test]
fn workstream_activity_filters_and_scoping() {
    let mut store = world();
    let ws1 = make_ws(&mut store, "ws-act-1", "Checkout");
    let ws2 = make_ws(&mut store, "ws-act-2", "Billing");

    let sent = propose_in_ws(&mut store, &ws1, "sent", &Author::You);
    store
        .approve(&approve_params(&store, &sent), t("11:20"))
        .unwrap();
    let dismissed = propose_in_ws(&mut store, &ws1, "dismissed", &Author::You);
    store
        .dismiss(
            &DismissProposal {
                id: dismissed.clone(),
            },
            t("11:21"),
        )
        .unwrap();

    let ses = SessionId::try_from("ses_01JFAQ00000000000000000001").unwrap();
    let mut rec = SessionRecord {
        id: ses.clone(),
        kind: AgentKind::Subagent,
        capability: SubagentCapability::ReadOnly,
        workstream: Some(ws1.clone()),
        parent_session: None,
        playbook: None,
        label: Some("Investigator".into()),
        cwd: "/tmp/run".into(),
        claude_session_id: "0193f000-0000-7000-8000-000000000001".into(),
        model: "sonnet".parse().unwrap(),
        state: serde_json::from_value(
            json!({"state": "queued", "why": "at_once", "since": t("11:00")}),
        )
        .unwrap(),
        queued_turn: None,
        given_through: 0,
        pressed_through: 0,
        started_at: t("11:00").into(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    };
    store.save_session(&rec, t("11:00").into()).unwrap();
    rec.state = serde_json::from_value(json!({"state": "working"})).unwrap();
    rec.running_since = Some(t("11:00").into());
    store.save_session(&rec, t("11:00").into()).unwrap();
    let drafted = propose_in_ws(
        &mut store,
        &ws1,
        "drafted",
        &Author::Subagent {
            session: ses.clone(),
            label: "Investigator".into(),
        },
    );
    store
        .dismiss(
            &DismissProposal {
                id: drafted.clone(),
            },
            t("11:22"),
        )
        .unwrap();

    // ws2 has no activity at all.
    assert!(list_ws(&store, &ws2, ActivityFilter::All).is_empty());

    let all = [
        (format!("disposition {drafted}"), StateName::Dismissed),
        (format!("disposition {dismissed}"), StateName::Dismissed),
        (format!("action {sent}"), StateName::Sending),
    ];
    assert_eq!(list_ws(&store, &ws1, ActivityFilter::All), all);
    assert_eq!(
        list_ws(&store, &ws1, ActivityFilter::AsYou),
        [all[2].clone()]
    );
    assert_eq!(
        list_ws(&store, &ws1, ActivityFilter::Agents),
        [all[0].clone()]
    );
    assert_eq!(list_ws(&store, &ws1, ActivityFilter::Rules), []);
}

#[test]
fn archived_workstream_activity_is_hidden() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-arch", "Archived");
    let id = propose_in_ws(&mut store, &ws, "arch-p", &Author::You);
    store.dismiss(&DismissProposal { id }, t("11:20")).unwrap();
    assert_eq!(list_ws(&store, &ws, ActivityFilter::All).len(), 1);
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws.clone(),
                state: WorkstreamState::Archived,
            },
            t("11:25"),
        )
        .unwrap();
    assert!(list_ws(&store, &ws, ActivityFilter::All).is_empty());
}

#[test]
fn activity_pages_by_cursor_and_rejects_bad_cursor() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-page", "Paged");
    for i in 0..3 {
        let id = propose_in_ws(&mut store, &ws, &format!("p{i}"), &Author::You);
        store.dismiss(&DismissProposal { id }, t("11:30")).unwrap();
    }
    let page = |before: Option<Cursor>| {
        store.activity(&ListActivity {
            workstream_id: ws.clone(),
            filter: ActivityFilter::All,
            archived: false,
            before,
            limit: Some(1),
        })
    };
    for bad in ["0", "-1", "999999"] {
        assert_invalid_at(page(Some(Cursor::try_from(bad).unwrap())), "before");
    }
    let first = page(None).unwrap();
    assert_eq!(first.items.len(), 1);
    let second = page(first.next.clone()).unwrap();
    assert_eq!(second.items.len(), 1);
    assert_ne!(second.items[0].id, first.items[0].id);
}

#[test]
fn subagent_and_workstream_change_activity_roundtrip() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sub", "Subagent Activity");
    let ses = SessionId::try_from("ses_01JFAQ00000000000000000002").unwrap();
    let mut rec = SessionRecord {
        id: ses.clone(),
        kind: AgentKind::Subagent,
        capability: SubagentCapability::ReadOnly,
        workstream: Some(ws.clone()),
        parent_session: None,
        playbook: None,
        label: Some("Triage Logs".into()),
        cwd: "/tmp/run".into(),
        claude_session_id: "0193f000-0000-7000-8000-000000000002".into(),
        model: "sonnet".parse().unwrap(),
        state: serde_json::from_value(
            json!({"state": "queued", "why": "at_once", "since": t("11:00")}),
        )
        .unwrap(),
        queued_turn: None,
        given_through: 0,
        pressed_through: 0,
        started_at: t("11:00").into(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    };
    store.save_session(&rec, t("11:00").into()).unwrap();
    rec.state = serde_json::from_value(json!({"state": "working"})).unwrap();
    rec.running_since = Some(t("11:00").into());
    store.save_session(&rec, t("11:00").into()).unwrap();
    let _ = store.record_workstream_change(&ws, "Added folder /repo", t("11:05"));
    let _ = store.record_subagent_activity(&ws, &ses, t("11:06"));
    let page = store
        .activity(&ListActivity {
            workstream_id: ws.clone(),
            filter: ActivityFilter::All,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(matches!(page.items[0].item, Happened::Subagent { .. }));
    assert!(matches!(
        page.items[1].item,
        Happened::WorkstreamChange { .. }
    ));
    let agents_only = store
        .activity(&ListActivity {
            workstream_id: ws,
            filter: ActivityFilter::Agents,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(agents_only.items.len(), 1);
    assert!(matches!(
        agents_only.items[0].item,
        Happened::Subagent { .. }
    ));
}

#[test]
fn recent_records_requests_and_rejects_bad_cursor() {
    let mut store = world();
    let req_id = RequestId::try_from("req_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .new_request(
            &NewRequest {
                id: req_id.clone(),
                bridge: bridge("slack"),
                kind: RequestKind::try_from("test.ping").unwrap(),
                params: Default::default(),
                deadline: at("11:25", 0).into(),
            },
            at("11:20", 0),
        )
        .unwrap();
    let page = store
        .recent(&GetRecent {
            bridge: bridge("slack"),
            before: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(matches!(
        &page.items[0].call,
        RecentCall::Request { id, status: RequestState::Pending, .. } if id == &req_id
    ));
    assert_invalid_at(
        store.recent(&GetRecent {
            bridge: bridge("slack"),
            before: Some(Cursor::try_from("bad").unwrap()),
            limit: None,
        }),
        "before",
    );
}
