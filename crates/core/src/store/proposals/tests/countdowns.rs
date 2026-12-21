//! What each level does at propose, and countdowns: started, ended by a wake, cancelled,
//! withdrawn by a revision, a level or the bridge's removal; and the database's own rules.

use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{ApproveGroup, CancelCountdown, SaveDraft};
use armageddon_proto::local_api::{
    ApiErrorCode, Approver, ProposalConflict, ProposalState, StateName,
};
use armageddon_proto::{IdempotencyKey, Timestamp};

use super::autonomy::{dana_under, declare_scopes, set};
use super::*;
use crate::effects::{Changed, Effect, Executed};

fn at(hm: &str) -> Timestamp {
    t(hm).into()
}

/// `HH:MM:SS` on the story's day.
fn ts(hms: &str) -> jiff::Timestamp {
    format!("2026-12-15T{hms}Z").parse().unwrap()
}

/// Dana's reply, proposed at 11:18 under `key`, with what propose returned.
fn propose_reply(store: &mut Store, key: &str) -> (ProposalId, Executed) {
    let ws = default_ws(store);
    let mut params = dev(&previews()[0], key);
    params.workstream = Target::Existing { id: ws };
    let (proposed, out) = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    (proposed.proposal, out)
}

fn counting(store: &Store, id: &ProposalId) -> (armageddon_proto::local_api::Approval, Timestamp) {
    match get(store, id).brief.state {
        ProposalState::CountingDown { approval, sends_at } => (approval, sends_at),
        other => panic!("not counting down: {other:?}"),
    }
}

fn withdrawn(store: &Store, key: &IdempotencyKey) -> Option<i64> {
    store
        .connection()
        .query_row(
            "SELECT withdrawn_at FROM approvals WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

fn cancel(
    store: &mut Store,
    id: &ProposalId,
    now: jiff::Timestamp,
) -> Result<ProposalBrief, CallError> {
    store.cancel_countdown(&CancelCountdown { id: id.clone() }, now)
}

#[test]
fn never_is_refused_before_anything_is_written() {
    let mut store = world();
    set(&mut store, "slack", "message.reply", None, Level::Never).unwrap();
    let before = dump(&store);
    let error =
        refused(store.propose(&dev(&previews()[0], "n"), &Author::Dev, &Accept, t("11:18")));
    assert_eq!(error.code, ApiErrorCode::InvalidParams);
    assert_eq!(error.details.path.as_deref(), Some("kind"));
    assert_eq!(error.message, "The person set this kind to Never");
    assert_eq!(dump(&store), before);
}

/// An override's Never names its place: the scope's label.
#[test]
fn never_from_an_override_names_the_scope() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.send",
        Some("channel:C0456"),
        Level::Never,
    )
    .unwrap();
    let before = dump(&store);
    let error =
        refused(store.propose(&dev(&previews()[3], "n"), &Author::Dev, &Accept, t("11:18")));
    assert_eq!(
        error.message,
        "The person set this kind to Never in #checkout-oncall"
    );
    assert_eq!(dump(&store), before);
}

#[test]
fn ask_leaves_it_pending() {
    let mut store = world();
    let (id, out) = propose_reply(&mut store, "a");
    assert_eq!(out, Executed::default());
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "approvals"), 0);
}

/// At *Countdown*: approved `by: countdown` at once, sending at `sends_at`, its deadline 15
/// minutes after; nothing reserved, no Activity, and a wake at `sends_at`.
#[test]
fn a_countdown_level_approves_by_countdown_and_waits() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (id, out) = propose_reply(&mut store, "c");
    let (approval, sends_at) = counting(&store, &id);
    assert_eq!(approval.by, Approver::Countdown);
    assert_eq!(approval.at, at("11:18"));
    assert_eq!(approval.revision, 1);
    assert_eq!(sends_at, at("11:20"));
    assert_eq!(approval.deadline, at("11:35"));
    assert_eq!(out.effects, [Effect::WakeAt { at: sends_at }]);
    assert_eq!(count(&store, "actions"), 0);
    assert_eq!(count(&store, "activity"), 0);
    assert_eq!(count(&store, "countdowns"), 1);
    assert_eq!(store.next_wake().unwrap(), Some(sends_at));
}

/// At *Auto*: approved `by: auto` and sent at once, with its first Post and its Activity.
#[test]
fn auto_approves_by_auto_and_sends() {
    let mut store = world();
    set(&mut store, "slack", "message.reply", None, Level::Auto).unwrap();
    let (id, out) = propose_reply(&mut store, "auto");
    let ProposalState::Sending { approval, .. } = get(&store, &id).brief.state else {
        panic!("not sending")
    };
    assert_eq!(approval.by, Approver::Auto);
    assert_eq!(approval.deadline, at("11:33"));
    assert!(
        matches!(&out.effects[0], Effect::Post { key, .. } if *key == approval.idempotency_key)
    );
    assert_eq!(count(&store, "activity"), 1);
    let sends_at: Option<i64> = store
        .connection()
        .query_row("SELECT sends_at FROM approvals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sends_at, None);
}

/// The end is a wake: nothing before `sends_at`; at it, the action is reserved under the
/// countdown's own approval and key, and sent.
#[test]
fn a_wake_ends_a_countdown_at_sends_at() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "c");
    let (approval, _) = counting(&store, &id);
    assert_eq!(store.wake(ts("11:19:59")).unwrap(), Executed::default());
    assert_eq!(get(&store, &id).brief.state.name(), StateName::CountingDown);
    let out = store.wake(t("11:20")).unwrap();
    let ProposalState::Sending { approval: sent, .. } = get(&store, &id).brief.state else {
        panic!("not sending")
    };
    assert_eq!(sent, approval, "the countdown's approval, by countdown");
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::Post { key, .. } if *key == approval.idempotency_key))
    );
    assert_eq!(
        out.changed[0],
        Changed {
            proposal: id.clone(),
            key: approval.idempotency_key.clone(),
            from: StateName::CountingDown,
            to: StateName::Sending,
        }
    );
    assert_eq!(count(&store, "countdowns"), 0);
    let activity: String = store
        .connection()
        .query_row("SELECT idempotency_key FROM activity", [], |r| r.get(0))
        .unwrap();
    assert_eq!(activity, approval.idempotency_key.as_str());
    let reserved: i64 = store
        .connection()
        .query_row("SELECT reserved_at FROM actions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reserved, crate::store::time::to_ns(at("11:20")).unwrap());
    let body: Vec<u8> = store
        .connection()
        .query_row("SELECT body FROM actions", [], |r| r.get(0))
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["context"]["approved_at"],
        json!("2026-12-15T11:18:00Z")
    );
    assert_eq!(body["deadline"], json!("2026-12-15T11:35:00Z"));
}

/// A countdown whose `sends_at` passed while the daemon was down goes at once if before its
/// deadline; otherwise the executor makes it `expired`, with no Post.
#[test]
fn a_countdown_that_ended_while_the_daemon_was_down() {
    for (woken, sent) in [("11:30", true), ("11:35", false), ("12:00", false)] {
        let mut store = world();
        set(
            &mut store,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 120 },
        )
        .unwrap();
        let (id, _) = propose_reply(&mut store, "c");
        let out = store.wake(t(woken)).unwrap();
        let posted = out.effects.iter().any(|e| matches!(e, Effect::Post { .. }));
        assert_eq!(posted, sent, "woken at {woken}");
        let state = get(&store, &id).brief.state.name();
        let want = if sent {
            StateName::Sending
        } else {
            StateName::Expired
        };
        assert_eq!(state, want, "woken at {woken}");
    }
}

/// `next_wake` is the earliest of the actions' wakes and the countdowns' ends.
#[test]
fn next_wake_covers_countdowns() {
    let mut store = world();
    assert_eq!(store.next_wake().unwrap(), None);
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 600 },
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "c");
    assert_eq!(store.next_wake().unwrap(), Some(at("11:28")));
    // An action's wake earlier than it: 15 minutes after an approval's deadline at 11:33.
    set(&mut store, "slack", "message.react", None, Level::Auto).unwrap();
    let (_, out) = store
        .propose(&dev(&previews()[4], "r"), &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    let Effect::Post { key, call, .. } = &out.effects[0] else {
        panic!("no Post")
    };
    store
        .post_answered(
            key,
            *call,
            crate::effects::PostAnswer::NotDelivered("refused".into()),
            t("11:18"),
        )
        .unwrap();
    let action: i64 = store
        .connection()
        .query_row("SELECT wake_at FROM actions", [], |r| r.get(0))
        .unwrap();
    let action = crate::store::time::from_ns(action);
    assert!(action < at("11:28"));
    assert_eq!(store.next_wake().unwrap(), Some(action));
    cancel(&mut store, &id, t("11:19")).unwrap();
    assert_eq!(store.next_wake().unwrap(), Some(action));
}

/// Approve from pending, for a kind at *Countdown* in its scope, starts a countdown by you; one
/// already counting down sends at once, under a new approval of yours.
#[test]
fn approving_at_a_countdown_counts_down_and_in_one_sends_at_once() {
    let mut store = world();
    let id = reply(&mut store, "p");
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    let draft = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "half"});
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(draft),
            },
            t("11:19"),
        )
        .unwrap();
    let approved = store
        .approve(&approve_params(&store, &id), t("11:20"))
        .unwrap();
    assert!(
        get(&store, &id).action.unwrap().draft.is_none(),
        "approving ends the draft, as when it sends"
    );
    let (mine, sends_at) = counting(&store, &id);
    assert_eq!(mine.by, Approver::You);
    assert_eq!(sends_at, Timestamp::from(ts("11:20:30")));
    assert_eq!(approved.effects, [Effect::WakeAt { at: sends_at }]);
    let again = store
        .approve(&approve_params(&store, &id), t("11:20"))
        .unwrap();
    let ProposalState::Sending { approval, .. } = &again.answer.state else {
        panic!("not sending")
    };
    assert_eq!(approval.by, Approver::You);
    assert_ne!(approval.idempotency_key, mine.idempotency_key);
    assert!(withdrawn(&store, &mine.idempotency_key).is_some());
    assert!(
        matches!(&again.effects[0], Effect::Post { key, .. } if *key == approval.idempotency_key)
    );
    assert_eq!(
        store.wake(t("11:21")).unwrap(),
        Executed::default(),
        "nothing left to end"
    );
}

/// A countdown covers its revision only: a draft withdraws it, an edit withdraws it and
/// approves the new revision as from pending.
#[test]
fn a_new_revision_withdraws_the_countdown() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "c");
    let (first, _) = counting(&store, &id);
    let brief = store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(json!({"in": "slack:msg:C0123:1734259200.000100", "text": "Hm"})),
            },
            t("11:19"),
        )
        .unwrap();
    assert_eq!(brief.state, ProposalState::Pending);
    assert!(withdrawn(&store, &first.idempotency_key).is_some());
    assert!(get(&store, &id).action.unwrap().draft.is_some());
    assert_eq!(store.wake(t("11:25")).unwrap(), Executed::default());
    // Counting down again, from your approval, then an edit.
    store
        .approve(&approve_params(&store, &id), t("11:25"))
        .unwrap();
    let (yours, _) = counting(&store, &id);
    let edited = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "On it now."});
    let approved = store
        .edit_and_approve(&edit_params(&store, &id, edited), &Accept, t("11:26"))
        .unwrap();
    assert!(withdrawn(&store, &yours.idempotency_key).is_some());
    let (new, sends_at) = counting(&store, &id);
    assert_eq!((new.by, new.revision), (Approver::You, 2));
    assert_eq!(sends_at, at("11:28"));
    assert_eq!(approved.effects.len(), 1);
    assert_eq!(count(&store, "countdowns"), 1);
    // Ended, it sends revision 2.
    store.wake(t("11:28")).unwrap();
    let ProposalState::Sending { approval, .. } = get(&store, &id).brief.state else {
        panic!("not sending")
    };
    assert_eq!(approval.revision, 2);
}

/// An edit at a level other than *Countdown* sends at once.
#[test]
fn an_edit_in_a_countdown_at_another_level_now_sends_at_once() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let id = reply(&mut store, "c");
    store
        .connection()
        .execute(
            "UPDATE autonomy_levels SET level = 'ask', seconds = NULL",
            [],
        )
        .unwrap();
    let edited = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "On it now."});
    let approved = store
        .edit_and_approve(&edit_params(&store, &id, edited), &Accept, t("11:19"))
        .unwrap();
    assert_eq!(approved.answer.state.name(), StateName::Sending);
    assert_eq!(count(&store, "countdowns"), 0);
}

/// Cancel: pending again, the approval withdrawn, nothing reserved or sent, no Activity. A
/// cancel after `sends_at` but before the wake still wins; one after the wake is `conflict`
/// with state `sending`.
#[test]
fn a_cancel_goes_back_to_pending_and_can_lose_the_race() {
    for cancelled in ["11:19", "11:21"] {
        let mut store = world();
        set(
            &mut store,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 120 },
        )
        .unwrap();
        let (id, _) = propose_reply(&mut store, "c");
        let (approval, _) = counting(&store, &id);
        let brief = cancel(&mut store, &id, t(cancelled)).unwrap();
        assert_eq!(brief.state, ProposalState::Pending);
        assert!(withdrawn(&store, &approval.idempotency_key).is_some());
        assert_eq!(
            (
                count(&store, "actions"),
                count(&store, "activity"),
                count(&store, "countdowns")
            ),
            (0, 0, 0)
        );
        assert_eq!(store.wake(t("11:30")).unwrap(), Executed::default());
        assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    }
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "c");
    store.wake(t("11:20")).unwrap();
    let before = dump(&store);
    let error = refused(cancel(&mut store, &id, t("11:21")));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    assert_eq!(
        error.details.conflicts,
        [ProposalConflict {
            id: id.clone(),
            revision: Some(1),
            state: StateName::Sending
        }]
    );
    assert_eq!(dump(&store), before);
}

/// A level that changes: a countdown the level started is withdrawn when its kind and scope are
/// no longer at *Countdown* (to *Auto* too: it doesn't send); one still at *Countdown*, at
/// other seconds, keeps its `sends_at`; yours stay.
#[test]
fn a_new_level_withdraws_only_what_a_level_started() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (by_level, _) = propose_reply(&mut store, "level");
    let (started, _) = counting(&store, &by_level);
    // Yours, on Priya's reaction, at its own Countdown.
    set(
        &mut store,
        "slack",
        "message.react",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (yours, _) = {
        let (p, _) = store
            .propose(
                &dev(&previews()[4], "react"),
                &Author::Dev,
                &Accept,
                t("11:18"),
            )
            .unwrap();
        cancel(&mut store, &p.proposal, t("11:18")).unwrap();
        store
            .approve(&approve_params(&store, &p.proposal), t("11:18"))
            .unwrap();
        (p.proposal, ())
    };
    let (mine, _) = counting(&store, &yours);
    assert_eq!(mine.by, Approver::You);

    // Other seconds: still at Countdown, the same sends_at.
    let (_, out) = set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 600 },
    )
    .unwrap();
    assert_eq!(out, Executed::default());
    assert_eq!(counting(&store, &by_level).1, at("11:20"));

    // An override that applies, at Auto: withdrawn, not sent.
    let (_, out) = set(
        &mut store,
        "slack",
        "message.reply",
        Some("mentions"),
        Level::Auto,
    )
    .unwrap();
    assert_eq!(
        out.changed,
        [Changed {
            proposal: by_level.clone(),
            key: started.idempotency_key.clone(),
            from: StateName::CountingDown,
            to: StateName::Pending,
        }]
    );
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &by_level).brief.state, ProposalState::Pending);
    assert!(withdrawn(&store, &started.idempotency_key).is_some());

    // Yours stays through its kind going to Ask.
    let (_, out) = set(&mut store, "slack", "message.react", None, Level::Ask).unwrap();
    assert_eq!(out, Executed::default());
    assert_eq!(counting(&store, &yours).0, mine);
}

/// Removing an override rechecks as setting does.
#[test]
fn removing_an_override_withdraws_what_it_no_longer_allows() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("mentions"),
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "c");
    counting(&store, &id);
    let rev = store.autonomy().unwrap().revision.unwrap();
    let (_, out) = store
        .apply_autonomy(
            &armageddon_proto::local_api::autonomy::ApplyAutonomy {
                revision: rev,
                change: armageddon_proto::local_api::autonomy::AutonomyChange::Remove {
                    bridge: bridge("slack"),
                    kind: super::autonomy::kind("message.reply"),
                    scope: super::autonomy::scope("mentions"),
                    confirmed: false,
                },
            },
            t("11:19"),
        )
        .unwrap();
    assert_eq!(out.changed.len(), 1);
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
}

/// approve_group approves each row as Approve does, in order: one pending at *Countdown*
/// counts down, one counting down sends.
#[test]
fn approve_group_approves_each_as_approve_does() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let pending = reply(&mut store, "p");
    cancel(&mut store, &pending, t("11:18")).unwrap();
    let (counting_down, _) = propose_reply(&mut store, "c");
    let approved = store
        .approve_group(
            &ApproveGroup {
                items: vec![
                    approve_params(&store, &pending),
                    approve_params(&store, &counting_down),
                ],
            },
            t("11:19"),
        )
        .unwrap();
    let names: Vec<StateName> = approved
        .answer
        .rows
        .iter()
        .map(|r| r.state.name())
        .collect();
    assert_eq!(names, [StateName::CountingDown, StateName::Sending]);
    assert!(matches!(approved.effects[0], Effect::WakeAt { .. }));
    assert!(matches!(approved.effects[1], Effect::Post { .. }));
}

/// Removing a bridge withdraws every live countdown of its proposals, yours too, since nothing
/// was sent: they can never be, so they are withdrawn, not back to pending.
#[test]
fn removing_a_bridge_withdraws_its_countdowns() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (by_level, _) = propose_reply(&mut store, "level");
    let yours = reply(&mut store, "yours");
    cancel(&mut store, &yours, t("11:18")).unwrap();
    store
        .approve(&approve_params(&store, &yours), t("11:18"))
        .unwrap();
    assert_eq!(counting(&store, &yours).0.by, Approver::You);
    let keys = [
        counting(&store, &by_level).0.idempotency_key,
        counting(&store, &yours).0.idempotency_key,
    ];
    let out = store.forget_bridge(&bridge("slack"), t("11:19")).unwrap();
    assert_eq!(out.changed.len(), 2);
    for (id, key) in [&by_level, &yours].into_iter().zip(&keys) {
        assert_eq!(
            get(&store, id).brief.state,
            ProposalState::Withdrawn {
                bridge_change: None,
                at: t("11:19").into()
            }
        );
        assert!(withdrawn(&store, key).is_some());
    }
    assert_eq!(count(&store, "countdowns"), 0);
    assert_eq!(store.wake(t("11:30")).unwrap(), Executed::default());
}

/// A proposal made after a report under a new scope gets that scope's override.
#[test]
fn a_later_report_brings_its_scopes_override() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("channel:C0123"),
        Level::Auto,
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "before");
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    dana_under(&mut store, "channel:C0123");
    let (id, _) = propose_reply(&mut store, "after");
    assert_eq!(get(&store, &id).brief.state.name(), StateName::Sending);
}

// ---------------------------------------------------------------------------------------------
// The database's rules.

fn refused_by_db(store: &Store, sql: &str, params: impl rusqlite::Params, why: &str) {
    let error = store
        .connection()
        .execute(sql, params)
        .expect_err(why)
        .to_string();
    assert!(
        error.contains("never") || error.contains("once") || error.contains("countdown"),
        "{why}: {error}"
    );
}

const RESERVE: &str = "INSERT INTO actions
    (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at)
    VALUES (?1, ?2, 1, 'slack', x'7b7d', 'reserved', ?3)";

/// A countdown never sends early, whatever became of its live row; a withdrawn approval sends
/// nothing; an approval with its action is never withdrawn.
#[test]
fn the_database_keeps_countdowns_rules() {
    let mut store = world();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (id, _) = propose_reply(&mut store, "c");
    let (approval, _) = counting(&store, &id);
    let key = approval.idempotency_key.as_str();
    let ns = |hm: &str| crate::store::time::to_ns(at(hm)).unwrap();
    refused_by_db(
        &store,
        RESERVE,
        rusqlite::params![key, id.as_str(), ns("11:21")],
        "an action while its countdown is live",
    );
    store
        .connection()
        .execute("DELETE FROM countdowns", [])
        .unwrap();
    refused_by_db(
        &store,
        RESERVE,
        rusqlite::params![key, id.as_str(), ns("11:19")],
        "an action before sends_at, its live row gone",
    );
    refused_by_db(
        &store,
        "UPDATE approvals SET sends_at = sends_at - 1",
        [],
        "sends_at changed",
    );
    store
        .connection()
        .execute("UPDATE approvals SET withdrawn_at = 1", [])
        .unwrap();
    refused_by_db(
        &store,
        "UPDATE approvals SET withdrawn_at = 2",
        [],
        "withdrawn twice",
    );
    refused_by_db(
        &store,
        RESERVE,
        rusqlite::params![key, id.as_str(), ns("11:21")],
        "an action for a withdrawn approval",
    );
    refused_by_db(
        &store,
        "INSERT INTO countdowns (idempotency_key, proposal_id, sends_at)
         SELECT idempotency_key, proposal_id, sends_at FROM approvals",
        [],
        "a countdown for a withdrawn approval",
    );
}

/// An approval `by: countdown` has `sends_at`, one `by: auto` never, and the deadline is not
/// before it; a live countdown is its approval's, at its `sends_at`.
#[test]
fn the_database_keeps_approvals_sends_at() {
    let mut store = world();
    let id = reply(&mut store, "p");
    let insert = "INSERT INTO approvals
        (idempotency_key, proposal_id, revision, by, at, deadline, sends_at)
        VALUES (?1, ?2, 1, ?3, 0, ?4, ?5)";
    let conn = store.connection();
    for (by, deadline, sends_at) in [
        ("countdown", Some(100), None),
        ("auto", Some(100), Some(50)),
        ("you", Some(100), Some(101)),
        ("countdown", Some(100), Some(101)),
    ] {
        let error = conn
            .execute(
                insert,
                rusqlite::params![
                    "act_01JFK000000000000000000071",
                    id.as_str(),
                    by,
                    deadline,
                    sends_at
                ],
            )
            .expect_err(by);
        assert!(error.to_string().contains("sends_at"), "{by}: {error}");
    }
    conn.execute(
        insert,
        rusqlite::params![
            "act_01JFK000000000000000000072",
            id.as_str(),
            "you",
            100,
            50
        ],
    )
    .unwrap();
    for (sends_at, why) in [(51, "another sends_at"), (50, "")] {
        let result = conn.execute(
            "INSERT INTO countdowns (idempotency_key, proposal_id, sends_at)
             VALUES ('act_01JFK000000000000000000072', ?1, ?2)",
            rusqlite::params![id.as_str(), sends_at],
        );
        if why.is_empty() {
            result.unwrap();
        } else {
            assert!(result.is_err(), "{why}");
        }
    }
    refused_by_db(
        &store,
        "UPDATE countdowns SET sends_at = 49",
        [],
        "a countdown changed",
    );
}

#[test]
fn a_due_countdown_covered_by_a_never_rule_is_withdrawn_without_reserving() {
    for by_you in [false, true] {
        let mut store = world();
        set(
            &mut store,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 120 },
        )
        .unwrap();
        let (id, _) = propose_reply(&mut store, if by_you { "you" } else { "policy" });
        if by_you {
            cancel(&mut store, &id, t("11:18")).unwrap();
            store
                .approve(&approve_params(&store, &id), t("11:18"))
                .unwrap();
        }
        let (approval, _) = counting(&store, &id);
        assert_eq!(
            approval.by,
            if by_you {
                Approver::You
            } else {
                Approver::Countdown
            }
        );

        // Insert an enabled `never` rule directly in SQLite so `reeval::on` didn't already
        // withdraw the countdown — pinning `countdown::due`'s own guard.
        let target = get(&store, &id).action.unwrap().payload["in"]
            .as_str()
            .unwrap()
            .to_owned();
        let does = json!({
            "does": "never",
            "bridge": "slack",
            "target": target,
        })
        .to_string();
        store
            .connection()
            .execute(
                "INSERT INTO rules (id, version, name, does, origin, enabled, removed, change, updated_at)
                 VALUES ('rule_01JFK000000000000000000099', 1, 'Never reply here', ?1,
                         '{\"origin\":\"you_added\"}', 1, 0, '{\"change\":\"added\"}', 1)",
                [does],
            )
            .unwrap();

        let out = store.wake(t("11:20")).unwrap();
        assert!(out.effects.is_empty(), "must never emit Post: {out:?}");
        assert_eq!(count(&store, "actions"), 0, "must never reserve an action");
        assert_eq!(count(&store, "countdowns"), 0);
        assert!(withdrawn(&store, &approval.idempotency_key).is_some());
        assert!(matches!(
            get(&store, &id).brief.state,
            ProposalState::Hidden { ref rule } if rule.name == "Never reply here"
        ));
    }
}

mod continuity;
