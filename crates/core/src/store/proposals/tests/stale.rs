//! Stale: a card's target event edited or deleted after its current revision was made, at
//! ingest and whenever it comes back; never approved until redrafted.

use armageddon_proto::local_api::StateName;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{DeferProposal, DismissProposal, RestoreProposal};
use armageddon_proto::{Ref, Timestamp};

use super::autonomy::set;
use super::results::{DANA, THREAD, at, message, push};
use super::*;
use crate::effects::Changed;
use crate::store::WATCH_LIFE;

/// Dana's mention as the world holds it, with `text`.
pub(super) fn dana(text: &str) -> Value {
    let card = &previews()[0];
    let found = card
        .action
        .as_ref()
        .unwrap()
        .context
        .events
        .iter()
        .find(|e| e.event.id.as_str() == DANA)
        .unwrap();
    let mut event = serde_json::to_value(&found.event).unwrap();
    event["text"] = json!(text);
    event
}

fn state(store: &Store, id: &ProposalId) -> ProposalState {
    get(store, id).brief.state
}

#[track_caller]
fn assert_stale(store: &Store, id: &ProposalId, since: jiff::Timestamp) {
    assert_eq!(
        state(store, id),
        ProposalState::Stale {
            since: Timestamp::from(since),
            changed: Ref::try_from(DANA).unwrap(),
        }
    );
    assert!(get(store, id).brief.needs_you);
}

fn defer(store: &mut Store, id: &ProposalId, until: Value, now: jiff::Timestamp) {
    let params: DeferProposal = serde_json::from_value(json!({"id": id, "until": until})).unwrap();
    store.defer(&params, now).unwrap();
}

fn until_dana_replies() -> Value {
    json!({"on": "event", "subject": THREAD, "kinds": ["message.thread_reply"],
        "by": {"id": "U0DANA", "name": "dana"}})
}

/// Dana edits her message: the pending reply to it is stale, and can be neither approved nor
/// edited and approved, with a hash that would otherwise pass.
#[test]
fn an_edit_of_the_target_stales_a_pending_card() {
    let mut store = world();
    let id = reply(&mut store, "edited");
    let target: String = store
        .connection()
        .query_row(
            "SELECT target FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(target, DANA);
    let approve = approve_params(&store, &id);
    let payload = get(&store, &id).action.unwrap().payload;
    let edit = edit_params(&store, &id, payload);

    let out = push(
        &mut store,
        "slack",
        vec![dana("edited: PAY-42 or PAY-43?")],
        t("11:30"),
    );
    assert_eq!(out.stale, vec![id.clone()]);
    assert!(out.changed.is_empty(), "nothing was counting down: {out:?}");
    assert_stale(&store, &id, t("11:30"));
    assert_eq!(
        refused(store.approve(&approve, t("11:31"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(
        refused(store.edit_and_approve(&edit, &Accept, t("11:31"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(count(&store, "approvals"), 0);
    assert_eq!(count(&store, "activity"), 0, "nothing was decided");
}

/// Dana deletes it: the same.
#[test]
fn a_delete_of_the_target_stales_a_pending_card() {
    let mut store = world();
    let id = reply(&mut store, "deleted");
    let gone = json!({"id": DANA, "kind": "message.mention", "occurred_at": "2026-12-15T09:21:00Z",
        "subject": THREAD, "deleted": true});
    let out = push(&mut store, "slack", vec![gone], t("11:30"));
    assert_eq!(out.stale, vec![id.clone()]);
    assert_stale(&store, &id, t("11:30"));
}

/// Only an edit or a delete of the target, on its own bridge: a new reply in the thread, an
/// edit of the thread's first message, the same id on another bridge, a duplicate, change
/// nothing.
#[test]
fn nothing_but_a_change_to_the_target_stales_it() {
    let mut store = world();
    let id = reply(&mut store, "kept");
    let reply_in_thread = message(
        "slack:msg:C0123:1734261000.000400",
        "11:29",
        &[],
        "U0DANA",
        "?",
    );
    let mut root = dana("x");
    root["id"] = json!(THREAD);
    let mut elsewhere = dana("edited elsewhere");
    elsewhere["scope"] = json!("c");
    let out = push(
        &mut store,
        "slack",
        vec![
            reply_in_thread,
            root,
            dana("@zzz can you look at PAY-42 before the release?"),
        ],
        t("11:30"),
    );
    assert!(out.stale.is_empty(), "{out:?}");
    let out = push(&mut store, "jira", vec![elsewhere.clone()], t("11:30"));
    assert!(out.stale.is_empty(), "{out:?}");
    // Edited there too: still another bridge's.
    elsewhere["text"] = json!("edited again elsewhere");
    let out = push(&mut store, "jira", vec![elsewhere], t("11:31"));
    assert!(out.stale.is_empty(), "{out:?}");
    assert_eq!(state(&store, &id), ProposalState::Pending);
    // Nor does it make the card come back stale.
    store
        .dismiss(&DismissProposal { id: id.clone() }, t("11:32"))
        .unwrap();
    store
        .restore(&RestoreProposal { id: id.clone() }, t("11:33"))
        .unwrap();
    assert_eq!(state(&store, &id), ProposalState::Pending);
}

/// A card counting down when its target changes: its countdown is withdrawn and it is stale.
#[test]
fn a_change_withdraws_a_countdown_and_stales_it() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    let id = reply(&mut store, "counting");
    let ProposalState::CountingDown { approval, .. } = state(&store, &id) else {
        panic!("{:?}", state(&store, &id))
    };
    let out = push(&mut store, "slack", vec![dana("edited")], at("11:18", 30));
    assert_eq!(
        out.changed,
        [Changed {
            proposal: id.clone(),
            key: approval.idempotency_key.clone(),
            from: StateName::CountingDown,
            to: StateName::Stale,
        }]
    );
    assert_eq!(out.stale, vec![id.clone()]);
    assert_stale(&store, &id, at("11:18", 30));
    assert_eq!(count(&store, "countdowns"), 0);
    let withdrawn: Option<i64> = store
        .connection()
        .query_row(
            "SELECT withdrawn_at FROM approvals WHERE idempotency_key = ?1",
            [approval.idempotency_key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(withdrawn.is_some());
    assert_eq!(count(&store, "actions"), 0);
    assert_eq!(store.next_wake().unwrap(), None);
}

/// Away while Dana edits, a card comes back stale, by each road back: its time, its watch
/// firing, its watch expiring, *Restore*.
#[test]
fn a_card_whose_target_changed_while_away_comes_back_stale() {
    let mut store = world();
    let by_time = reply(&mut store, "by-time");
    defer(
        &mut store,
        &by_time,
        json!({"on": "time", "at": "2026-12-15T12:00:00Z"}),
        t("11:19"),
    );
    let by_watch = reply(&mut store, "by-watch");
    defer(&mut store, &by_watch, until_dana_replies(), t("11:19"));
    let restored = reply(&mut store, "restored");
    store
        .dismiss(
            &DismissProposal {
                id: restored.clone(),
            },
            t("11:19"),
        )
        .unwrap();

    let out = push(&mut store, "slack", vec![dana("edited")], t("11:30"));
    assert!(out.stale.is_empty(), "away, nothing to stale yet: {out:?}");
    assert_eq!(state(&store, &by_time).name(), StateName::Deferred);

    let out = store.wake(t("12:00")).unwrap();
    assert_eq!(out.returned, vec![by_time.clone()]);
    assert_stale(&store, &by_time, t("11:30"));

    let answer = message(
        "slack:msg:C0123:1765800000.000200",
        "12:05",
        &[],
        "U0DANA",
        "ok",
    );
    let out = push(&mut store, "slack", vec![answer], t("12:06"));
    assert_eq!(out.returned, vec![by_watch.clone()]);
    assert_stale(&store, &by_watch, t("11:30"));

    store
        .restore(
            &RestoreProposal {
                id: restored.clone(),
            },
            t("12:10"),
        )
        .unwrap();
    assert_stale(&store, &restored, t("11:30"));

    // A watch that expires.
    let mut store = world();
    let expires = reply(&mut store, "expires");
    defer(&mut store, &expires, until_dana_replies(), t("11:19"));
    push(&mut store, "slack", vec![dana("edited")], t("11:30"));
    let out = store
        .wake(t("11:19").checked_add(WATCH_LIFE).unwrap())
        .unwrap();
    assert_eq!(out.returned, vec![expires.clone()]);
    assert_stale(&store, &expires, t("11:30"));
}

/// A card made after the change rests on what it saw: back from *Restore*, it is pending. One
/// whose target never changed comes back pending too.
#[test]
fn a_revision_made_after_the_change_rests_on_it() {
    let mut store = world();
    push(&mut store, "slack", vec![dana("edited before")], t("11:10"));
    let after = reply(&mut store, "after");
    assert_eq!(state(&store, &after), ProposalState::Pending);
    store
        .dismiss(&DismissProposal { id: after.clone() }, t("11:19"))
        .unwrap();
    store
        .restore(&RestoreProposal { id: after.clone() }, t("11:20"))
        .unwrap();
    assert_eq!(state(&store, &after), ProposalState::Pending);

    let mut store = world();
    let unchanged = reply(&mut store, "unchanged");
    defer(
        &mut store,
        &unchanged,
        json!({"on": "time", "at": "2026-12-15T12:00:00Z"}),
        t("11:19"),
    );
    store.wake(t("12:00")).unwrap();
    assert_eq!(state(&store, &unchanged), ProposalState::Pending);
}

/// An edit that moves the reply to another message moves its target.
#[test]
fn an_edit_moves_the_target() {
    let mut store = world();
    let id = reply(&mut store, "moved");
    let mut payload = get(&store, &id).action.unwrap().payload;
    payload["in"] = json!(THREAD);
    store
        .edit_and_approve(&edit_params(&store, &id, payload), &Accept, t("11:20"))
        .unwrap();
    let target: String = store
        .connection()
        .query_row(
            "SELECT target FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(target, THREAD);
}

/// A visible failure keeps its evidence on an edit or deletion. Putting it away
/// first must give the same result, including its unsent draft.
#[test]
fn a_changed_target_keeps_the_outcome_on_restore_watch_fire_and_expiry() {
    use super::results::{approved, outcome};
    use armageddon_proto::ActionStatus;
    use armageddon_proto::local_api::proposals::SaveDraft;

    for road in ["restore", "dismiss", "fire", "expire"] {
        let mut store = world();
        let (id, key, _) = approved(&mut store, "failure");
        let failure = outcome(&key, ActionStatus::Failed, t("11:25"));
        store
            .outcome_pushed(&bridge("slack"), failure, t("11:26"))
            .unwrap();
        let draft = SaveDraft {
            id: id.clone(),
            base_revision: 1,
            payload: Some(json!({"text":"later"})),
        };
        store.save_draft(&draft, t("11:27")).unwrap();
        let before = get(&store, &id);
        assert!(matches!(before.brief.state, ProposalState::Failed { .. }));
        defer(
            &mut store,
            &id,
            json!({"on":"time","at":"2026-12-15T12:00:00Z"}),
            t("11:28"),
        );
        defer(&mut store, &id, until_dana_replies(), t("11:29"));
        if road == "dismiss" {
            store
                .dismiss(&DismissProposal { id: id.clone() }, t("11:30"))
                .unwrap();
        }
        let mut target = dana("edited");
        if matches!(road, "dismiss" | "expire") {
            target["deleted"] = json!(true);
        }
        let out = push(&mut store, "slack", vec![target], t("11:31"));
        assert!(out.stale.is_empty() && out.returned.is_empty());
        let items = count(&store, "activity");
        let expiry = t("11:29").checked_add(WATCH_LIFE).unwrap();
        let out = match road {
            "fire" => {
                let answer = message(
                    "slack:msg:C0123:1765800000.000200",
                    "12:05",
                    &[],
                    "U0DANA",
                    "ok",
                );
                push(&mut store, "slack", vec![answer], t("12:06"))
            }
            "expire" => store.wake(expiry).unwrap(),
            _ => {
                let back = store
                    .restore(&RestoreProposal { id: id.clone() }, t("11:33"))
                    .unwrap();
                assert_eq!(back, before.brief);
                store.wake(expiry).unwrap()
            }
        };
        if matches!(road, "fire" | "expire") {
            assert_eq!(out.returned, std::slice::from_ref(&id));
            assert_eq!(out.watches.len(), 1);
        } else {
            assert!(out.returned.is_empty() && out.watches.is_empty());
        }
        assert!(out.effects.is_empty() && out.changed.is_empty());
        assert_eq!(get(&store, &id), before, "{road}");
        assert_eq!(count(&store, "activity"), items);
        assert_eq!(store.next_wake().unwrap(), None);
        assert_eq!(
            store.wake(expiry).unwrap(),
            crate::effects::Executed::default()
        );
    }
}
