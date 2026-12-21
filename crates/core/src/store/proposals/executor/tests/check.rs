//! The check before sending: what the store already knows, from the proposal's own bridge.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::proposals::{Author, CheckedBy};
use armageddon_proto::{ActionStatus, Event, PerItem};
use serde_json::{Value, json};

use super::*;
use crate::effects::{GetAnswer, PostAnswer};
use crate::store::proposals::tests::{Accept, bridge, dev, previews};

/// Card `n` of the fixtures, proposed at 11:18 and approved at 11:24.
fn approve_card(store: &mut Store, n: usize) -> (ProposalId, Executed) {
    let id = store
        .propose(
            &dev(&previews()[n], &format!("card{n}")),
            &Author::Dev,
            &Accept,
            t("11:18"),
        )
        .unwrap()
        .0
        .proposal;
    let done = store
        .approve(&approve_params(store, &id), t("11:24"))
        .unwrap();
    (
        id,
        Executed {
            effects: done.effects,
            ..Executed::default()
        },
    )
}

fn ingest(store: &mut Store, on: &str, event: Value) {
    let event: Event = serde_json::from_value(event).unwrap();
    store
        .ingest_events(&bridge(on), &[PerItem::Valid(event)], t("11:22"))
        .unwrap();
}

/// Dana's thread: the subject of the message the reply answers.
fn danas_thread(store: &Store) -> String {
    store
        .connection()
        .query_row(
            "SELECT subject FROM events WHERE bridge_id = 'slack'
             AND id = 'slack:msg:C0123:1734259200.000100'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn mine(id: &str, subject: &str, at: &str) -> Value {
    json!({"id": id, "kind": "message.thread_reply", "occurred_at": at, "scope": "threads",
        "subject": subject, "text": "on it", "actor": {"id": "UZZZ", "name": "zzz", "is_me": true}})
}

#[track_caller]
fn not_sent(store: &Store, id: &ProposalId, out: &Executed) -> (String, Option<String>) {
    assert!(!calls_out(out), "nothing sent: {out:?}");
    let ProposalState::NotSent {
        precondition,
        found,
        by,
        ..
    } = card(store, id)
    else {
        panic!("not sent: {:?}", card(store, id))
    };
    assert_eq!(by, CheckedBy::Daemon);
    (precondition.as_str().to_owned(), found)
}

#[test]
fn your_own_reply_in_the_thread_since_stops_it() {
    let mut store = world();
    let thread = danas_thread(&store);
    ingest(
        &mut store,
        "slack",
        mine(
            "slack:msg:C0123:1765796400.000100",
            &thread,
            "2026-12-15T11:00:00Z",
        ),
    );
    let (id, out) = approve_card(&mut store, 0);
    let (precondition, found) = not_sent(&store, &id, &out);
    assert_eq!(precondition, "not_replied_since");
    assert_eq!(found.as_deref(), Some("a reply by zzz"));
    let changed_at = match card(&store, &id) {
        ProposalState::NotSent { changed_at, .. } => changed_at,
        other => panic!("{other:?}"),
    };
    assert_eq!(changed_at.map(|c| c.as_jiff()), Some(t("11:00")));
}

#[test]
fn what_doesnt_break_not_replied_since_sends() {
    let cases = [
        // Before the message it answers.
        (
            "slack",
            mine(
                "slack:msg:C0123:1765700000.000100",
                "SUBJECT",
                "2026-12-15T09:00:00Z",
            ),
        ),
        // Another bridge's event with the same subject.
        (
            "jira",
            mine(
                "slack:msg:C0123:1765796400.000100",
                "SUBJECT",
                "2026-12-15T11:00:00Z",
            ),
        ),
        // Someone else's reply.
        (
            "slack",
            json!({"id": "slack:msg:C0123:1765796400.000200", "kind": "message.thread_reply",
                "occurred_at": "2026-12-15T11:00:00Z", "scope": "threads", "subject": "SUBJECT",
                "text": "me too", "actor": {"id": "UDANA", "name": "dana", "is_me": false}}),
        ),
        // In another thread.
        (
            "slack",
            mine(
                "slack:msg:C0123:1765796400.000300",
                "slack:msg:C0999:1",
                "2026-12-15T11:00:00Z",
            ),
        ),
    ];
    for (on, mut event) in cases {
        let mut store = world();
        let thread = danas_thread(&store);
        if event["subject"] == "SUBJECT" {
            event["subject"] = json!(thread);
        }
        ingest(&mut store, on, event.clone());
        let (_, out) = approve_card(&mut store, 0);
        post(&out);
    }
    // Your reply, deleted.
    let mut store = world();
    let thread = danas_thread(&store);
    let mut gone = mine(
        "slack:msg:C0123:1765796400.000100",
        &thread,
        "2026-12-15T11:00:00Z",
    );
    ingest(&mut store, "slack", gone.clone());
    gone["deleted"] = json!(true);
    ingest(&mut store, "slack", gone);
    let (_, out) = approve_card(&mut store, 0);
    post(&out);
}

#[test]
fn a_ticket_moved_on_stops_its_transition() {
    let moved = |at: &str, to: &str| {
        json!({"id": format!("jira:transition:PAY-42-{}", at.len() + to.len()), "kind": "ticket.transitioned",
            "occurred_at": at, "scope": "assigned", "subject": "jira:issue:PAY-42",
            "fields": {"from_status": "In Progress", "to_status": to, "status": to}})
    };
    // After the basis (11:17), another status.
    let mut store = world();
    ingest(&mut store, "jira", moved("2026-12-15T11:20:00Z", "Done"));
    let (id, out) = approve_card(&mut store, 1);
    let (precondition, found) = not_sent(&store, &id, &out);
    assert_eq!(precondition, "ticket_status");
    assert_eq!(found.as_deref(), Some("Done"));
    // Before the basis, or the same status, or on another bridge: it sends.
    for (on, event) in [
        ("jira", moved("2026-12-15T11:00:00Z", "Done")),
        ("jira", moved("2026-12-15T11:20:00Z", "In Progress")),
        ("gitlab", moved("2026-12-15T11:20:00Z", "Done")),
    ] {
        let mut store = world();
        ingest(&mut store, on, event);
        let (_, out) = approve_card(&mut store, 1);
        post(&out);
    }
}

#[test]
fn a_change_with_a_new_head_stops_its_comment() {
    let pushed = |at: &str, sha: &str| {
        json!({"id": format!("gitlab:mr:pay/api!118:u:{at}"), "kind": "change.updated",
            "occurred_at": at, "scope": "reviews", "subject": "gitlab:mr:pay/api!118",
            "fields": {"head_sha": sha}})
    };
    let new = "b52d0f3a1c7e4d2f8b6a9c0e1d3f5a7b9c2e4f60";
    let mut store = world();
    // Evidence already known at proposal time must block even reservation.
    ingest(&mut store, "gitlab", pushed("2026-12-15T11:00:00Z", new));
    let id = store
        .propose(
            &dev(&previews()[2], "behind"),
            &Author::Dev,
            &Accept,
            t("11:18"),
        )
        .unwrap()
        .0
        .proposal;
    assert!(matches!(card(&store, &id), ProposalState::Stale { .. }));
    assert!(
        store
            .approve(&approve_params(&store, &id), t("11:24"))
            .is_err()
    );

    // Between reservation and dispatch: suppress this Post and keep
    // the original daemon finding on the next send check.
    let mut store = world();
    let (id, first) = approve_card(&mut store, 2);
    let [
        Effect::Post {
            key, call, bridge, ..
        },
    ] = first.effects.as_slice()
    else {
        panic!()
    };
    assert!(store.action_call_current(bridge, key, *call, true).unwrap());
    ingest(&mut store, "gitlab", pushed("2026-12-15T11:00:00Z", new));
    assert!(!store.action_call_current(bridge, key, *call, true).unwrap());
    store
        .post_answered(
            key,
            *call,
            PostAnswer::NotDelivered("before dispatch".into()),
            at("11:24", 1),
        )
        .unwrap();
    let out = store.bridge_hello(bridge, at("11:24", 2)).unwrap();
    let (precondition, found) = not_sent(&store, &id, &out);
    assert_eq!(precondition, "change_head_sha");
    assert_eq!(found.as_deref(), Some(new));
    // Before the basis (10:44): it sends.
    let mut store = world();
    ingest(&mut store, "gitlab", pushed("2026-12-15T10:30:00Z", new));
    let (_, out) = approve_card(&mut store, 2);
    post(&out);
}

#[test]
fn a_deleted_target_stops_it() {
    let mut store = world();
    let thread = danas_thread(&store);
    ingest(
        &mut store,
        "slack",
        json!({"id": "slack:msg:C0123:1734259200.000100", "kind": "message.mention",
            "occurred_at": "2026-12-15T09:21:00Z", "subject": thread, "deleted": true,
            "scope": "mentions"}),
    );
    let (id, out) = approve_card(&mut store, 0);
    let (precondition, _) = not_sent(&store, &id, &out);
    assert_eq!(precondition, "exists");
}

/// After a Post that may have arrived, a failing check can't say "not sent" yet: no Post, and
/// the Get after the deadline decides.
#[test]
fn a_failing_check_on_a_resend_waits_for_the_deadline() {
    for last in ["404", "final"] {
        let (mut store, id, key, call) = one();
        let out = store
            .post_answered(
                &key,
                call,
                PostAnswer::NoAnswer("reset".into()),
                at("11:24", 1),
            )
            .unwrap();
        let get = get_call(&out);
        let thread = danas_thread(&store);
        ingest(
            &mut store,
            "slack",
            mine(
                "slack:msg:C0123:1765797000.000100",
                &thread,
                "2026-12-15T11:24:30Z",
            ),
        );
        let out = store
            .get_answered(&key, get, GetAnswer::NotFound, at("11:25", 0))
            .unwrap();
        assert!(!calls_out(&out), "no Post: {out:?}");
        assert_eq!(state(&store, &key), ActionState::Sent);
        assert_eq!(
            store.next_wake().unwrap().map(|w| w.as_jiff()),
            Some(t("11:54"))
        );
        let out = store.wake(t("11:54")).unwrap();
        let get = get_call(&out);
        let answer = if last == "404" {
            GetAnswer::NotFound
        } else {
            GetAnswer::Reply(final_reply(outcome(
                &key,
                ActionStatus::Succeeded,
                t("11:24"),
            )))
        };
        store.get_answered(&key, get, answer, t("11:54")).unwrap();
        if last == "404" {
            let (precondition, found) = not_sent(&store, &id, &Executed::default());
            assert_eq!(precondition, "not_replied_since");
            assert_eq!(found.as_deref(), Some("a reply by zzz"));
        } else {
            assert_eq!(state(&store, &key), ActionState::Succeeded);
        }
    }
}

#[test]
fn action_call_current_at_rechecks_deadline_rules_and_preconditions_read_only() {
    use armageddon_proto::local_api::autonomy::{ApplyAutonomy, AutonomyChange, Level};
    use armageddon_proto::local_api::rules::{AddRule, RulePart};

    let slack = bridge("slack");

    // 1) Deadline passed during permit wait -> false (while non-POST checks stay true).
    let (store, _id, key, call) = one();
    assert!(
        store
            .action_call_current_at(&slack, &key, call, true, t("11:38"))
            .unwrap()
    );
    // Approved at 11:24 with 15 min deadline (11:39).
    assert!(
        !store
            .action_call_current_at(&slack, &key, call, true, t("11:39"))
            .unwrap()
    );

    // 2) `never` rule added during permit wait -> false, read-only (`applied` stays 0).
    let (mut store, id, key, call) = one();
    let target = store
        .proposal(&armageddon_proto::local_api::proposals::GetProposal { id: id.clone() })
        .unwrap()
        .action
        .unwrap()
        .payload["in"]
        .as_str()
        .unwrap()
        .to_owned();
    let (rule, _) = store
        .add_rule(
            &AddRule {
                name: "Never reply".into(),
                does: serde_json::from_value::<RulePart>(json!({
                    "does": "never",
                    "bridge": "slack",
                    "target": target,
                }))
                .unwrap(),
                enabled: true,
            },
            t("11:25"),
        )
        .unwrap();
    store
        .connection()
        .pragma_update(None, "query_only", true)
        .unwrap();
    assert!(
        !store
            .action_call_current_at(&slack, &key, call, true, t("11:26"))
            .unwrap()
    );
    store
        .connection()
        .pragma_update(None, "query_only", false)
        .unwrap();
    let after = store
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == rule.id)
        .unwrap();
    assert_eq!(after.applied, 0, "current_call must stay read-only");

    // 3) `ask` rule added during permit wait for an Auto approval -> false, read-only.
    let mut store = world();
    let rev = store.autonomy().unwrap().revision.unwrap();
    store
        .apply_autonomy(
            &ApplyAutonomy {
                revision: rev,
                change: AutonomyChange::Set {
                    bridge: slack.clone(),
                    kind: "message.reply".parse().unwrap(),
                    scope: None,
                    level: Level::Auto,
                    confirmed: true,
                },
            },
            t("11:10"),
        )
        .unwrap();
    let (_, out) = store
        .propose(
            &dev(&previews()[0], "auto-permit"),
            &Author::Dev,
            &Accept,
            t("11:24"),
        )
        .unwrap();
    let [Effect::Post { key, call, .. }] = out.effects.as_slice() else {
        panic!("{out:?}");
    };
    assert!(
        store
            .action_call_current_at(&slack, key, *call, true, t("11:25"))
            .unwrap()
    );
    let (ask_rule, _) = store
        .add_rule(
            &AddRule {
                name: "Ask on reply".into(),
                does: serde_json::from_value::<RulePart>(json!({
                    "does": "ask",
                    "bridge": "slack",
                    "kind": "message.reply",
                    "scope": "mentions",
                }))
                .unwrap(),
                enabled: true,
            },
            t("11:25"),
        )
        .unwrap();
    store
        .connection()
        .pragma_update(None, "query_only", true)
        .unwrap();
    assert!(
        !store
            .action_call_current_at(&slack, key, *call, true, t("11:26"))
            .unwrap()
    );
    store
        .connection()
        .pragma_update(None, "query_only", false)
        .unwrap();
    let after = store
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == ask_rule.id)
        .unwrap();
    assert_eq!(after.applied, 0, "current_call must stay read-only");

    // 4) `not_replied_since` breaks during permit wait -> false.
    let (mut store, _id, key, call) = one();
    let thread = danas_thread(&store);
    ingest(
        &mut store,
        "slack",
        mine(
            "slack:msg:C0123:1765797000.000100",
            &thread,
            "2026-12-15T11:24:30Z",
        ),
    );
    assert!(
        !store
            .action_call_current_at(&slack, &key, call, true, t("11:25"))
            .unwrap()
    );

    // 5) `exists` breaks during permit wait -> false.
    let (mut store, _id, key, call) = one();
    let thread = danas_thread(&store);
    ingest(
        &mut store,
        "slack",
        json!({"id": "slack:msg:C0123:1734259200.000100", "kind": "message.mention",
            "occurred_at": "2026-12-15T09:21:00Z", "subject": thread, "deleted": true,
            "scope": "mentions"}),
    );
    assert!(
        !store
            .action_call_current_at(&slack, &key, call, true, t("11:25"))
            .unwrap()
    );

    // 6) `ticket_status` breaks during permit wait -> false.
    let mut store = world();
    let (_id, out) = approve_card(&mut store, 1);
    let [
        Effect::Post {
            key, call, bridge, ..
        },
    ] = out.effects.as_slice()
    else {
        panic!("{out:?}");
    };
    assert!(
        store
            .action_call_current_at(bridge, key, *call, true, t("11:25"))
            .unwrap()
    );
    ingest(
        &mut store,
        "jira",
        json!({"id": "jira:evt:moved", "kind": "ticket.transitioned",
            "occurred_at": "2026-12-15T11:24:30Z", "subject": "jira:issue:PAY-42",
            "scope": "project:PAY", "fields": {"to_status": "Done"}}),
    );
    assert!(
        !store
            .action_call_current_at(bridge, key, *call, true, t("11:25"))
            .unwrap()
    );
}
