//! The daemon's own suggestions: a workstream for a ticket assigned to you, a bridge's setup;
//! each once, withdrawn when its facts go away, accepted from pending only, never approved.

use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, ApproveGroup, Cause, DismissProposal, Suggestion,
};
use armageddon_proto::local_api::workstreams::{GetWorkstream, WorkstreamState};
use armageddon_proto::local_api::{ApiErrorCode, ProposalState, StateName, WorkstreamId};
use armageddon_proto::{Hello, PerItem, Ref, Timestamp};
use rusqlite::types::Value as Sql;

use super::*;
use crate::effects::Executed;

const PAY57: &str = "jira:issue:PAY-57";

/// The world, its jira bridge acting as Zed (`557058:zed`, `zed`).
fn jira_as_zed() -> Store {
    let mut store = world();
    let mut hello = serde_json::to_value(hello_every(
        "jira",
        world_kinds("jira"),
        &[("c", "c")],
        None,
    ))
    .unwrap();
    hello["account"] = json!({"id": "557058:zed", "name": "zed", "display_name": "Zed Zed"});
    let hello: Hello = serde_json::from_value(hello).unwrap();
    store
        .set_hello(&bridge("jira"), &hello, t("08:00"))
        .unwrap();
    store
}

/// `ticket` assigned by `by` (`me` is you), as event `n`, with `fields`.
fn assigned(n: u32, ticket: &str, by: &str, fields: Value) -> Value {
    let actor = match by {
        "me" => json!({"id": "557058:zed", "name": "zed", "is_me": true}),
        other => json!({"id": format!("557058:{other}"), "name": other,
            "display_name": format!("{} Kim", other)}),
    };
    let key = ticket.rsplit(':').next().unwrap();
    json!({"id": format!("jira:changelog:{key}:{n}"), "kind": "ticket.assigned",
        "occurred_at": "2026-12-15T11:04:00Z", "scope": "c", "subject": ticket,
        "subject_title": format!("{key} Refund webhook retries"), "text": "Assigned to zed",
        "actor": actor, "fields": fields})
}

fn push(store: &mut Store, on: &str, events: Vec<Value>, now: jiff::Timestamp) -> Executed {
    let batch: Vec<PerItem<armageddon_proto::Event>> = events
        .into_iter()
        .map(|e| serde_json::from_value(e).unwrap())
        .collect();
    let (response, out) = store.ingest_events(&bridge(on), &batch, now).unwrap();
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
    out
}

/// The only suggestion `out` made.
fn made(out: &Executed) -> ProposalId {
    assert_eq!(out.suggested.len(), 1, "{out:?}");
    out.suggested[0].clone()
}

fn suggestions(store: &Store) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT count(*) FROM proposals WHERE suggestion IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn state_of(store: &Store, id: &ProposalId) -> ProposalState {
    get(store, id).brief.state
}

fn accept(store: &mut Store, id: &ProposalId) -> Result<(ProposalBrief, Executed), CallError> {
    store.accept_suggestion(&AcceptSuggestion { id: id.clone() }, t("11:30"))
}

/// Dana assigns PAY-57 to Zed: "Start a workstream for PAY-57?", as the fixture has it, last
/// in the Inbox; by the account's id or name, or with no assignee at all.
#[test]
fn a_ticket_assigned_to_you_suggests_a_workstream() {
    let mut store = jira_as_zed();
    let reply = reply(&mut store, "first");
    let out = push(
        &mut store,
        "jira",
        vec![assigned(1, PAY57, "dana", json!({"assignee": "zed"}))],
        t("11:05"),
    );
    let id = made(&out);
    let brief = get(&store, &id).brief;
    assert_eq!(
        brief.what,
        What::Suggestion(Suggestion::WorkstreamStart {
            title: "PAY-57 Refund webhook retries".into(),
            goal: None,
            links: vec![Ref::try_from(PAY57).unwrap()],
            state: WorkstreamState::Next,
        })
    );
    let Some(Cause::Assigned { by, at }) = &brief.cause else {
        panic!("{:?}", brief.cause)
    };
    assert_eq!(by.id.as_str(), "557058:dana");
    assert_eq!(*at, Timestamp::from(t("11:04")));
    assert_eq!(
        brief.about.as_ref().map(|a| a.id.as_str()),
        Some("557058:dana")
    );
    assert_eq!(brief.state, ProposalState::Pending);
    assert!(brief.needs_you);
    let inbox = store.inbox(t("11:06"), t("00:00").into()).unwrap();
    let rows: Vec<&ProposalId> = inbox.rows.iter().map(|r| &r.id).collect();
    assert_eq!(rows, [&reply, &id], "the suggestion last, though newer");

    for (n, ticket, fields) in [
        (2, "jira:issue:PAY-58", json!({"assignee": "557058:zed"})),
        (3, "jira:issue:PAY-59", json!({})),
    ] {
        let out = push(
            &mut store,
            "jira",
            vec![assigned(n, ticket, "dana", fields)],
            t("11:06"),
        );
        made(&out);
    }
}

/// None for an assignment to someone else, by you, of a ticket already linked, deleted, of
/// another kind, on a bridge whose account isn't known, with an assignee that isn't text, or
/// an update or a duplicate; and none again for a ticket already suggested.
#[test]
fn nothing_else_suggests_one() {
    let mut store = jira_as_zed();
    let mut cases = vec![
        assigned(1, "jira:issue:PAY-60", "dana", json!({"assignee": "marco"})),
        assigned(2, "jira:issue:PAY-61", "me", json!({"assignee": "zed"})),
        assigned(4, "jira:issue:PAY-63", "dana", json!({"assignee": ["zed"]})),
    ];
    let mut gone = assigned(3, "jira:issue:PAY-62", "dana", json!({"assignee": "zed"}));
    gone["deleted"] = json!(true);
    cases.push(gone);
    let mut commented = assigned(5, "jira:issue:PAY-64", "dana", json!({"assignee": "zed"}));
    commented["kind"] = json!("ticket.commented");
    cases.push(commented);
    for case in cases {
        let out = push(&mut store, "jira", vec![case.clone()], t("11:05"));
        assert!(out.suggested.is_empty(), "{case}: {out:?}");
    }
    // Another bridge, whose hello names no account: an assignee can't be told to be you.
    let mut elsewhere = assigned(
        6,
        "gitlab:issue:pay/api#7",
        "dana",
        json!({"assignee": "zed"}),
    );
    elsewhere["scope"] = json!("c");
    let out = push(&mut store, "gitlab", vec![elsewhere], t("11:05"));
    assert!(out.suggested.is_empty(), "{out:?}");
    // No hello at all.
    store
        .connection()
        .execute("DELETE FROM hellos WHERE bridge_id = 'gitlab'", [])
        .unwrap();
    let mut unknown = assigned(
        13,
        "gitlab:issue:pay/api#8",
        "dana",
        json!({"assignee": "zed"}),
    );
    unknown["scope"] = json!("c");
    let out = push(&mut store, "gitlab", vec![unknown], t("11:05"));
    assert!(out.suggested.is_empty(), "no hello: {out:?}");

    // Already linked.
    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'PAY-65', 'doing', 0, 0)",
            [ws.as_str()],
        )
        .unwrap();
    super::super::workstreams::link(
        store.connection(),
        &ws,
        &[Ref::try_from("jira:issue:PAY-65").unwrap()],
        t("08:00"),
        &mut Executed::default(),
    )
    .unwrap();
    let out = push(
        &mut store,
        "jira",
        vec![assigned(
            7,
            "jira:issue:PAY-65",
            "dana",
            json!({"assignee": "zed"}),
        )],
        t("11:05"),
    );
    assert!(out.suggested.is_empty(), "{out:?}");

    // An update that now names you, of an assignment to someone else: only a new one counts.
    let mut update = assigned(1, "jira:issue:PAY-60", "dana", json!({"assignee": "zed"}));
    update["text"] = json!("Assigned to zed after all");
    let out = push(&mut store, "jira", vec![update.clone()], t("11:06"));
    assert!(out.suggested.is_empty(), "an update: {out:?}");

    // Suggested once; a duplicate, a second assignment, after a dismissal, after an accept.
    let first = assigned(8, PAY57, "dana", json!({"assignee": "zed"}));
    let id = made(&push(&mut store, "jira", vec![first.clone()], t("11:07")));
    let out = push(&mut store, "jira", vec![first], t("11:08"));
    assert!(out.suggested.is_empty(), "a duplicate: {out:?}");
    let again = assigned(9, PAY57, "marco", json!({"assignee": "zed"}));
    assert!(
        push(&mut store, "jira", vec![again], t("11:09"))
            .suggested
            .is_empty()
    );
    store.dismiss(&DismissProposal { id }, t("11:10")).unwrap();
    let later = assigned(10, PAY57, "dana", json!({"assignee": "zed"}));
    assert!(
        push(&mut store, "jira", vec![later], t("11:11"))
            .suggested
            .is_empty()
    );

    let other = assigned(11, "jira:issue:PAY-66", "dana", json!({"assignee": "zed"}));
    let id = made(&push(&mut store, "jira", vec![other], t("11:12")));
    accept(&mut store, &id).unwrap();
    let after = assigned(12, "jira:issue:PAY-66", "dana", json!({"assignee": "zed"}));
    assert!(
        push(&mut store, "jira", vec![after], t("11:13"))
            .suggested
            .is_empty()
    );
    assert_eq!(suggestions(&store), 2);
}

/// The title is the source's words: `subject_title`, else the `summary` field, else the ref; a
/// long one cut to its bound.
#[test]
fn the_title_is_the_sources() {
    let mut store = jira_as_zed();
    let title = |store: &Store, out: &Executed| match get(store, &made(out)).brief.what {
        What::Suggestion(Suggestion::WorkstreamStart { title, .. }) => title,
        other => panic!("{other:?}"),
    };
    let mut no_title = assigned(
        1,
        "jira:issue:PAY-70",
        "dana",
        json!({"summary": "Retries"}),
    );
    no_title["subject_title"] = json!("  ");
    let out = push(&mut store, "jira", vec![no_title], t("11:05"));
    assert_eq!(title(&store, &out), "Retries");
    let mut bare = assigned(2, "jira:issue:PAY-71", "dana", json!({}));
    bare.as_object_mut().unwrap().remove("subject_title");
    let out = push(&mut store, "jira", vec![bare], t("11:05"));
    assert_eq!(title(&store, &out), "jira:issue:PAY-71");
    let mut long = assigned(3, "jira:issue:PAY-72", "dana", json!({}));
    long["subject_title"] = json!("x".repeat(500));
    let out = push(&mut store, "jira", vec![long], t("11:05"));
    let id = made(&out);
    let stored: String = store
        .connection()
        .query_row(
            "SELECT json_extract(suggestion, '$.title') FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored.chars().count(),
        200,
        "cut as stored, not only as read"
    );
}

/// Accept makes the workstream as suggested, linking the events already stored on the ticket,
/// once: a second accept is a conflict and makes none.
#[test]
fn accept_makes_the_workstream_once() {
    let mut store = jira_as_zed();
    let mut comment = assigned(2, PAY57, "dana", json!({}));
    comment["kind"] = json!("ticket.commented");
    comment["id"] = json!("jira:comment:PAY-57:9001");
    let id = made(&push(
        &mut store,
        "jira",
        vec![
            assigned(1, PAY57, "dana", json!({"assignee": "zed"})),
            comment,
        ],
        t("11:05"),
    ));
    let activity = count(&store, "activity");
    let (brief, out) = accept(&mut store, &id).unwrap();
    let ProposalState::Accepted {
        at,
        workstream: Some(ws),
    } = &brief.state
    else {
        panic!("{:?}", brief.state)
    };
    assert_eq!(*at, Timestamp::from(t("11:30")));
    assert_eq!(out.workstreams, vec![ws.clone()]);
    assert!(out.withdrawn.is_empty(), "its own link withdraws nothing");
    let page = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert_eq!(page.head.title, "PAY-57 Refund webhook retries");
    assert_eq!(page.head.state, WorkstreamState::Next);
    let linked: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM workstream_events WHERE workstream_id = ?1",
            [ws.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, 2, "the assignment and the comment");
    assert_eq!(count(&store, "activity"), activity + 1);

    let error = refused(accept(&mut store, &id));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    assert_eq!(count(&store, "workstreams"), 1);
}

/// Linked another way first (a proposal's new workstream, or a link), the suggestion is
/// withdrawn: out of the Inbox, accept a conflict, one workstream, and never suggested again.
/// One already decided stays as it was.
#[test]
fn a_ticket_linked_another_way_withdraws_its_suggestion() {
    // By a proposal that starts a workstream on it; the suggestion deferred until a time.
    let mut store = jira_as_zed();
    let id = made(&push(
        &mut store,
        "jira",
        vec![assigned(1, PAY57, "dana", json!({"assignee": "zed"}))],
        t("11:05"),
    ));
    let params: armageddon_proto::local_api::proposals::DeferProposal = serde_json::from_value(
        json!({"id": id, "until": {"on": "time", "at": "2026-12-15T15:00:00Z"}}),
    )
    .unwrap();
    store.defer(&params, t("11:06")).unwrap();
    let mut params = dev(&previews()[0], "linked");
    params.workstream = Target::New {
        title: "PAY-57".into(),
        links: vec![Ref::try_from(PAY57).unwrap()],
    };
    let (_, out) = store
        .propose(&params, &Author::Dev, &Accept, t("11:10"))
        .unwrap();
    assert_eq!(out.withdrawn, vec![id.clone()]);
    assert_eq!(
        state_of(&store, &id),
        ProposalState::Withdrawn {
            bridge_change: None,
            at: Timestamp::from(t("11:10"))
        }
    );
    assert_eq!(
        store.next_wake().unwrap(),
        None,
        "its deferral's time is gone"
    );
    let inbox = store.inbox(t("11:11"), t("00:00").into()).unwrap();
    assert!(!inbox.rows.iter().any(|r| r.id == id));
    assert_eq!(inbox.summary.counts.deferred, 0);
    let error = refused(accept(&mut store, &id));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    assert_eq!(count(&store, "workstreams"), 1);
    let again = assigned(2, PAY57, "marco", json!({"assignee": "zed"}));
    assert!(
        push(&mut store, "jira", vec![again], t("11:12"))
            .suggested
            .is_empty()
    );

    // By a link, pending; and a dismissed one stays dismissed.
    let mut store = jira_as_zed();
    let pending = made(&push(
        &mut store,
        "jira",
        vec![assigned(1, PAY57, "dana", json!({"assignee": "zed"}))],
        t("11:05"),
    ));
    let dismissed = made(&push(
        &mut store,
        "jira",
        vec![assigned(
            2,
            "jira:issue:PAY-58",
            "dana",
            json!({"assignee": "zed"}),
        )],
        t("11:05"),
    ));
    store
        .dismiss(
            &DismissProposal {
                id: dismissed.clone(),
            },
            t("11:06"),
        )
        .unwrap();
    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'both', 'doing', 0, 0)",
            [ws.as_str()],
        )
        .unwrap();
    let mut out = Executed::default();
    super::super::workstreams::link(
        store.connection(),
        &ws,
        &[
            Ref::try_from(PAY57).unwrap(),
            Ref::try_from("jira:issue:PAY-58").unwrap(),
        ],
        t("11:10"),
        &mut out,
    )
    .unwrap();
    assert_eq!(out.withdrawn, vec![pending.clone()]);
    assert_eq!(state_of(&store, &pending).name(), StateName::Withdrawn);
    assert_eq!(state_of(&store, &dismissed).name(), StateName::Dismissed);
}

/// A bridge that needs settings is suggested once, held through a dismissal and the daemon
/// saying so again, withdrawn when it no longer does (a dismissed one stays dismissed), and
/// suggested again when it needs them later.
#[test]
fn a_bridge_that_needs_settings_is_suggested_until_it_doesnt() {
    let mut store = world();
    let slack = bridge("slack");
    let out = store
        .bridge_needs_settings(&slack, true, t("11:00"))
        .unwrap();
    let id = made(&out);
    let brief = get(&store, &id).brief;
    assert_eq!(
        brief.what,
        What::Suggestion(Suggestion::BridgeSetup {
            bridge: slack.clone()
        })
    );
    assert_eq!(
        brief.cause,
        Some(Cause::NeedsSettings {
            bridge: slack.clone()
        })
    );
    assert!(brief.needs_you);
    let out = store
        .bridge_needs_settings(&slack, true, t("11:01"))
        .unwrap();
    assert!(out.suggested.is_empty(), "held: {out:?}");
    store
        .dismiss(&DismissProposal { id: id.clone() }, t("11:02"))
        .unwrap();
    let out = store
        .bridge_needs_settings(&slack, true, t("11:03"))
        .unwrap();
    assert!(out.suggested.is_empty(), "a restart: {out:?}");

    let out = store
        .bridge_needs_settings(&slack, false, t("11:04"))
        .unwrap();
    assert!(out.withdrawn.is_empty(), "dismissed stays: {out:?}");
    assert_eq!(state_of(&store, &id).name(), StateName::Dismissed);
    let out = store
        .bridge_needs_settings(&slack, true, t("11:05"))
        .unwrap();
    let again = made(&out);
    assert_ne!(again, id);

    let out = store
        .bridge_needs_settings(&slack, false, t("11:06"))
        .unwrap();
    assert_eq!(out.withdrawn, vec![again.clone()]);
    assert_eq!(
        state_of(&store, &again),
        ProposalState::Withdrawn {
            bridge_change: None,
            at: Timestamp::from(t("11:06"))
        }
    );
    assert!(!get(&store, &again).brief.needs_you);
    let out = store
        .bridge_needs_settings(&slack, false, t("11:07"))
        .unwrap();
    assert!(out.withdrawn.is_empty(), "{out:?}");

    // One no bridge is registered for: nothing.
    let out = store
        .bridge_needs_settings(&bridge("nowhere"), true, t("11:08"))
        .unwrap();
    assert_eq!(out, Executed::default());
}

/// Withdrawn from pending, deferred (its watch ended) and hidden; an accepted one stays; and
/// a removed bridge's is withdrawn too.
#[test]
fn a_setup_is_withdrawn_from_each_undecided_state() {
    for from in [StateName::Pending, StateName::Deferred, StateName::Hidden] {
        let mut store = world();
        let slack = bridge("slack");
        let id = made(
            &store
                .bridge_needs_settings(&slack, true, t("11:00"))
                .unwrap(),
        );
        match from {
            StateName::Deferred => {
                let params: armageddon_proto::local_api::proposals::DeferProposal =
                    serde_json::from_value(json!({"id": id, "until":
                        {"on": "event", "subject": "slack:msg:C0123:1734259000.000050"}}))
                    .unwrap();
                store.defer(&params, t("11:01")).unwrap();
            }
            StateName::Hidden => {
                let hidden: ProposalState = serde_json::from_value(json!({"state": "hidden",
                    "rule": {"id": "rule_01JFR000000000000000000001", "name": "x"}}))
                .unwrap();
                force(&mut store, &id, &hidden, t("11:01"));
            }
            _ => {}
        }
        let out = store
            .bridge_needs_settings(&slack, false, t("11:02"))
            .unwrap();
        assert_eq!(out.withdrawn, vec![id.clone()], "{from:?}");
        assert_eq!(
            state_of(&store, &id).name(),
            StateName::Withdrawn,
            "{from:?}"
        );
        let live: i64 = store
            .connection()
            .query_row(
                "SELECT count(*) FROM watches WHERE ended IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(live, 0, "{from:?}: no watch left");
    }

    let mut store = world();
    let slack = bridge("slack");
    let id = made(
        &store
            .bridge_needs_settings(&slack, true, t("11:00"))
            .unwrap(),
    );
    let (brief, out) = accept(&mut store, &id).unwrap();
    assert_eq!(
        brief.state,
        ProposalState::Accepted {
            at: Timestamp::from(t("11:30")),
            workstream: None
        }
    );
    assert!(out.workstreams.is_empty());
    let out = store
        .bridge_needs_settings(&slack, false, t("11:31"))
        .unwrap();
    assert!(out.withdrawn.is_empty());
    assert_eq!(state_of(&store, &id).name(), StateName::Accepted);

    let mut store = world();
    let id = made(
        &store
            .bridge_needs_settings(&slack, true, t("11:00"))
            .unwrap(),
    );
    let out = store.forget_bridge(&slack, t("11:05")).unwrap();
    assert_eq!(out.withdrawn, vec![id.clone()]);
    assert_eq!(state_of(&store, &id).name(), StateName::Withdrawn);
}

/// Nothing approves a suggestion a playbook made: approve and edit_and_approve at `id`,
/// approve_group at `items[0].id`; and an action isn't accepted.
#[test]
fn a_suggestion_is_never_approved() {
    let mut store = jira_as_zed();
    let start = made(&push(
        &mut store,
        "jira",
        vec![assigned(1, PAY57, "dana", json!({"assignee": "zed"}))],
        t("11:05"),
    ));
    let setup = made(
        &store
            .bridge_needs_settings(&bridge("slack"), true, t("11:05"))
            .unwrap(),
    );
    let hash = PayloadHash::of("x", &json!({}), &Default::default()).unwrap();
    for id in [start, setup] {
        let before = dump(&store);
        let approve = Approve {
            id: id.clone(),
            revision: 1,
            payload_hash: hash,
        };
        assert_invalid_at(store.approve(&approve, t("11:10")), "id");
        assert_invalid_at(
            store.edit_and_approve(
                &EditAndApprove {
                    id: id.clone(),
                    base_revision: 1,
                    payload: json!({}),
                    payload_hash: hash,
                },
                &Accept,
                t("11:10"),
            ),
            "id",
        );
        assert_invalid_at(
            store.approve_group(
                &ApproveGroup {
                    items: vec![approve],
                },
                t("11:10"),
            ),
            "items[0].id",
        );
        assert_eq!(dump(&store), before, "nothing written");
    }
    let action = reply(&mut store, "action");
    assert_invalid_at(accept(&mut store, &action), "id");
}

/// Past the Inbox's bound, a suggestion is the first left out.
#[test]
fn a_suggestion_is_the_first_cut() {
    let mut store = world();
    let suggestion = made(
        &store
            .bridge_needs_settings(&bridge("slack"), true, t("11:00"))
            .unwrap(),
    );
    let conn = store.connection();
    conn.execute_batch("BEGIN").unwrap();
    let payload = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "x"});
    let hash = PayloadHash::of("test.echo", &payload, &Default::default()).unwrap();
    for n in 0..armageddon_proto::local_api::inbox::MAX_INBOX_ROWS {
        let id = format!("prop_01JFP0000000000000000{n:05}");
        conn.execute(
            "INSERT INTO proposals (id, created_at, bridge_id, kind, revision, state, state_name,
               state_at, needs_you)
             VALUES (?1, 0, 'slack', 'test.echo', 1, '{\"state\":\"pending\"}', 'pending', 0, 1)",
            [&id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, packet,
               context, author, created_at)
             VALUES (?1, 1, ?2, '{}', ?3, '{}', '{}', '{\"by\":\"dev\"}', 0)",
            rusqlite::params![id, payload.to_string(), hash.to_string()],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    let inbox = store.inbox(t("11:24"), t("00:00").into()).unwrap();
    assert_eq!(inbox.more, 1);
    assert!(!inbox.rows.iter().any(|r| r.id == suggestion), "cut first");
}

/// Every new lookup is a SEARCH on an index, never a SCAN.
#[test]
fn each_lookup_uses_its_index() {
    use super::super::read::inbox_rows;
    use super::super::suggest::{ACCOUNT, HOLDING};
    use super::super::workstreams::LINKED_TO;
    let store = world();
    let text = |s: &str| Sql::Text(s.to_owned());
    for (sql, params) in [
        (HOLDING.to_owned(), vec![text("bridge.setup:slack")]),
        (ACCOUNT.to_owned(), vec![text("jira")]),
        (LINKED_TO.to_owned(), vec![text(PAY57)]),
        (inbox_rows(), vec![Sql::Integer(1_000)]),
    ] {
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

/// The key's row, as stored.
fn key_of(store: &Store, id: &ProposalId) -> Option<String> {
    store
        .connection()
        .query_row(
            "SELECT suggestion_key FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

/// V10's trigger: a key is only ever released. Set to another value, or a released one set
/// again, the UPDATE is refused in its words and the row stays as it was.
#[test]
fn a_key_is_only_ever_released() {
    let mut store = world();
    let slack = bridge("slack");
    let held = made(
        &store
            .bridge_needs_settings(&slack, true, t("11:00"))
            .unwrap(),
    );
    assert_eq!(key_of(&store, &held).as_deref(), Some("bridge.setup:slack"));
    let set = |store: &Store, id: &ProposalId, key: &str| {
        store.connection().execute(
            "UPDATE proposals SET suggestion_key = ?2 WHERE id = ?1",
            [id.as_str(), key],
        )
    };
    let error = set(&store, &held, "bridge.setup:elsewhere").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("a suggestion's key is only ever released"),
        "{error}"
    );
    assert_eq!(key_of(&store, &held).as_deref(), Some("bridge.setup:slack"));

    store
        .bridge_needs_settings(&slack, false, t("11:01"))
        .unwrap();
    assert_eq!(key_of(&store, &held), None, "released");
    let error = set(&store, &held, "bridge.setup:slack").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("a suggestion's key is only ever released"),
        "{error}"
    );
    assert_eq!(key_of(&store, &held), None);
}

/// V10's CHECK: only a suggestion holds a key. An action row made with one is refused by the
/// CHECK itself; one given a key later is refused too (by the trigger first), and stays keyless.
#[test]
fn an_action_never_holds_a_key() {
    let mut store = world();
    let error = store
        .connection()
        .execute(
            "INSERT INTO proposals (id, created_at, bridge_id, kind, revision, state, state_name,
               state_at, needs_you, suggestion_key)
             VALUES ('prop_01JFP000000000000000KEYED', 0, 'slack', 'test.echo', 1,
               '{\"state\":\"pending\"}', 'pending', 0, 1, 'workstream.start:jira:issue:PAY-1')",
            [],
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("CHECK constraint failed"),
        "{error}"
    );
    let count: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM proposals WHERE id = 'prop_01JFP000000000000000KEYED'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);

    let action = reply(&mut store, "action");
    store
        .connection()
        .execute(
            "UPDATE proposals SET suggestion_key = 'bridge.setup:slack' WHERE id = ?1",
            [action.as_str()],
        )
        .unwrap_err();
    assert_eq!(key_of(&store, &action), None);
}

#[test]
fn explicit_creation_withdraws_exactly_the_matching_suggestion_only_on_commit() {
    use armageddon_proto::local_api::search::{SearchQuery, Section};
    use armageddon_proto::local_api::workstreams::CreateWorkstream;
    let mut store = jira_as_zed();
    let id = made(&push(
        &mut store,
        "jira",
        vec![assigned(1, PAY57, "dana", json!({"assignee":"zed"}))],
        t("11:05"),
    ));
    let second = made(&push(
        &mut store,
        "jira",
        vec![assigned(
            2,
            "jira:issue:PAY-58",
            "dana",
            json!({"assignee":"zed"}),
        )],
        t("11:06"),
    ));
    let hit = store
        .search_query(&SearchQuery {
            text: PAY57.into(),
            section: Some(Section::Refs),
            ..Default::default()
        })
        .unwrap();
    let mut p: CreateWorkstream =
        serde_json::from_value(json!({"key":"once","title":"Independent title"})).unwrap();
    p.links.push(hit.refs[0].workstream_link().unwrap());
    let before = [
        "activity",
        "actions",
        "agent_sessions",
        "requests",
        "proposals",
    ]
    .map(|table| count(&store, table));
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_history BEFORE INSERT ON workstream_events
         BEGIN SELECT RAISE(ABORT,'private test'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.create_workstream(&p, t("11:07")),
        Err(CallError::Store(_))
    ));
    assert_eq!(count(&store, "workstreams"), 0);
    assert_eq!(count(&store, "workstream_links"), 0);
    assert_eq!(state_of(&store, &id), ProposalState::Pending);
    store
        .connection()
        .execute_batch("DROP TRIGGER reject_history")
        .unwrap();
    let (head, out) = store.create_workstream(&p, t("11:08")).unwrap();
    assert_eq!(
        out,
        Executed {
            workstreams: vec![head.id.clone()],
            withdrawn: vec![id.clone()],
            ..Default::default()
        }
    );
    assert_eq!(
        store.create_workstream(&p, t("11:09")).unwrap(),
        (head, Executed::default())
    );
    assert_eq!(
        state_of(&store, &id),
        ProposalState::Withdrawn {
            at: t("11:08").into(),
            bridge_change: None
        }
    );
    assert_eq!(state_of(&store, &second), ProposalState::Pending);
    assert_eq!(
        before,
        [
            "activity",
            "actions",
            "agent_sessions",
            "requests",
            "proposals"
        ]
        .map(|table| count(&store, table))
    );
    assert_eq!(
        refused(accept(&mut store, &id)).code,
        ApiErrorCode::Conflict
    );
}
