//! Putting away a card never erases the result of its latest attempt.
use armageddon_proto::local_api::activity::{Happened, ListActivity};
use armageddon_proto::local_api::proposals::{
    AnswerUnknown, ApproveGroup, CheckedBy, Defer, DeferProposal, DismissProposal, ListProposals,
    ProposalFilter, RejectProposal, RestoreProposal,
};
use armageddon_proto::local_api::{ApiErrorCode, ProposalConflict};

use super::table::{Setup, set_up};
use super::*;
use crate::store::proposals::tests::{Accept, bridge, count, dump, edit_params, populate, refused};

fn dismiss(store: &mut Store, id: &ProposalId) {
    store
        .dismiss(&DismissProposal { id: id.clone() }, t("11:42"))
        .unwrap();
}

fn restore(store: &mut Store, id: &ProposalId) -> ProposalState {
    let back = store
        .restore(&RestoreProposal { id: id.clone() }, t("11:44"))
        .unwrap();
    assert_eq!(back, get(store, id).brief);
    back.state
}

fn no_approval(store: &mut Store, id: &ProposalId) {
    let before = dump(store);
    let a = approve_params(store, id);
    let edit = edit_params(store, id, get(store, id).action.unwrap().payload);
    let now = t("11:45");
    assert_eq!(refused(store.approve(&a, now)).code, ApiErrorCode::Conflict);
    assert_eq!(
        refused(store.edit_and_approve(&edit, &Accept, now)).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(
        refused(store.approve_group(&ApproveGroup { items: vec![a] }, now)).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(dump(store), before);
}

#[test]
fn a_reply_already_sent_by_you_keeps_the_daemons_finding() {
    let (mut store, id, key, _) = set_up(Setup::NotSent);
    let before = get(&store, &id);
    assert!(matches!(&before.brief.state, ProposalState::NotSent {
        by: CheckedBy::Daemon, found: Some(f), changed_at: Some(_), ..
    } if f == "a reply by zzz"));
    dismiss(&mut store, &id);
    assert_eq!(restore(&mut store, &id), before.brief.state);
    assert_eq!(get(&store, &id), before);
    assert!(calls(&store, &key).is_empty());
    no_approval(&mut store, &id);
}

#[test]
fn a_ticket_keeps_the_bridges_finding_across_restart_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cards.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let id = found::bridge_refusal(&mut store, 1, found::ticket(Some("In Progress")));
    let before = get(&store, &id);
    let ProposalState::NotSent {
        by: CheckedBy::Bridge,
        found: Some(status),
        approval,
        ..
    } = &before.brief.state
    else {
        panic!()
    };
    assert_eq!(status, "In Progress");
    dismiss(&mut store, &id);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.resume(t("11:43")).unwrap(), Executed::default());
    let key = &approval.idempotency_key;
    let history = calls(&store, key);
    assert_eq!(restore(&mut store, &id), before.brief.state);
    assert_eq!(get(&store, &id), before);
    assert_eq!(
        store.action_state(key).unwrap().unwrap(),
        before.brief.state
    );
    let page = store
        .proposal_page(&ListProposals {
            filter: ProposalFilter::NeedsYou,
            workstream: None,
            before: None,
            limit: None,
        })
        .unwrap();
    assert!(page.rows.contains(&before.brief));
    let inbox = store.inbox(t("11:45"), t("00:00").into()).unwrap();
    assert!(inbox.rows.contains(&before.brief));
    assert_eq!(inbox.summary.counts.decided_today, 0);
    let items = store.activity(&ListActivity::default()).unwrap().items;
    assert_eq!(items.len(), 2);
    assert!(
        matches!(&items[0].item, Happened::Disposition { proposal } if proposal == &before.brief)
    );
    assert!(
        matches!(&items[1].item, Happened::Action { proposal, .. } if proposal == &before.brief)
    );
    assert_eq!(store.next_wake().unwrap(), None);
    assert_eq!(store.wake(t("12:00")).unwrap(), Executed::default());
    assert_eq!(calls(&store, key), history);
    no_approval(&mut store, &id);
}

#[test]
fn rejection_and_deferral_keep_the_attempt_and_require_a_new_approval_to_retry() {
    for setup in [
        Setup::Failed,
        Setup::Rejected,
        Setup::RejectedByBridge,
        Setup::UnknownBridge,
        Setup::ExpiredNever,
        Setup::ExpiredAfter,
    ] {
        let (mut store, id, key, _) = set_up(setup);
        if setup == Setup::UnknownBridge {
            store
                .answer_unknown(
                    &AnswerUnknown {
                        id: id.clone(),
                        posted: false,
                    },
                    t("11:41"),
                )
                .unwrap();
        }
        let before = card(&store, &id);
        store
            .reject(
                &RejectProposal {
                    id: id.clone(),
                    reason: Some("later".into()),
                },
                t("11:42"),
            )
            .unwrap();
        assert_eq!(restore(&mut store, &id), before, "{setup:?}");
        store
            .defer(
                &DeferProposal {
                    id: id.clone(),
                    until: Defer::Time {
                        at: t("12:00").into(),
                    },
                },
                t("11:46"),
            )
            .unwrap();
        let out = store.wake(t("12:00")).unwrap();
        assert_eq!(out.returned, std::slice::from_ref(&id));
        assert!(out.effects.is_empty() && out.changed.is_empty());
        assert_eq!(card(&store, &id), before);
        assert_eq!(count(&store, "actions"), 1);
        assert_eq!(count(&store, "approvals"), 1);
        assert_eq!(count(&store, "activity"), 3);
        assert_eq!(store.next_wake().unwrap(), None);
        let retry = store
            .approve(&approve_params(&store, &id), t("12:01"))
            .unwrap();
        assert!(matches!(&retry.effects[..], [Effect::Post { key: next, .. }] if *next != key));
        assert_eq!(store.action_state(&key).unwrap(), Some(before));
    }
}

#[test]
fn last_reservation_uses_the_activity_index_in_sequence_order() {
    let store = world();
    let mut stmt = store
        .connection()
        .prepare(&format!("EXPLAIN QUERY PLAN {}", super::super::LAST_ACTION))
        .unwrap();
    let steps = stmt
        .query_map(["id"], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        steps,
        ["SEARCH activity USING INDEX activity_by_proposal (proposal_id=?)"]
    );
}

#[test]
fn the_latest_reservation_wins_even_if_the_first_attempt_settles_later() {
    for when in ["11:24", "11:22"] {
        let (mut store, id, old, _) = set_up(Setup::ExpiredAfter);
        let retry = store
            .approve(&approve_params(&store, &id), t(when))
            .unwrap();
        let [Effect::Post { key, .. }] = &retry.effects[..] else {
            panic!()
        };
        let mut expired = outcome(key, ActionStatus::Rejected, t("11:26"));
        expired.error = Some(ErrorDetail::new(ErrorCode::Expired, "deadline"));
        let slack = bridge("slack");
        store.outcome_pushed(&slack, expired, t("11:27")).unwrap();
        let latest = card(&store, &id);
        assert!(
            matches!(&latest, ProposalState::Expired { approval, at } if approval.idempotency_key == *key && *at == t("11:26").into())
        );
        dismiss(&mut store, &id);
        let late = outcome(&old, ActionStatus::Succeeded, t("11:43"));
        store.outcome_pushed(&slack, late, t("11:43")).unwrap();
        assert_eq!(state(&store, &old), ActionState::Succeeded);
        assert_eq!(restore(&mut store, &id), latest);
    }
}

#[test]
fn a_late_answer_to_the_latest_attempt_is_visible_on_return() {
    for status in [ActionStatus::Succeeded, ActionStatus::Unknown] {
        let (mut store, id, key, _) = set_up(Setup::ExpiredAfter);
        dismiss(&mut store, &id);
        let late = outcome(&key, status, t("11:43"));
        store
            .outcome_pushed(&bridge("slack"), late, t("11:43"))
            .unwrap();
        assert!(matches!(card(&store, &id), ProposalState::Dismissed { .. }));
        let back = restore(&mut store, &id);
        assert_eq!(Some(back.clone()), store.action_state(&key).unwrap());
        assert!(matches!(
            back,
            ProposalState::Sent { .. } | ProposalState::Unknown { .. }
        ));
        no_approval(&mut store, &id);
    }
}

#[test]
fn a_canceled_retry_countdown_was_never_an_attempt() {
    use armageddon_proto::local_api::autonomy::{Level, SetAutonomy};
    use armageddon_proto::local_api::proposals::CancelCountdown;
    let (mut store, id, key, _) = set_up(Setup::Failed);
    let original = card(&store, &id);
    store
        .set_autonomy(
            &SetAutonomy {
                bridge: bridge("slack"),
                kind: "message.reply".parse().unwrap(),
                scope: None,
                level: Level::Countdown { seconds: 120 },
                confirmed: false,
            },
            t("11:29"),
        )
        .unwrap();
    store
        .approve(&approve_params(&store, &id), t("11:30"))
        .unwrap();
    store
        .cancel_countdown(&CancelCountdown { id: id.clone() }, t("11:31"))
        .unwrap();
    dismiss(&mut store, &id);
    assert_eq!(restore(&mut store, &id), original);
    assert_eq!(count(&store, "approvals"), 2);
    assert_eq!(count(&store, "actions"), 1);
    assert_eq!(store.action_state(&key).unwrap(), Some(original));
    assert_eq!(store.next_wake().unwrap(), None);
}

const REMOVED: &str = "This proposal belonged to a removed bridge and can’t be restored.";

#[track_caller]
fn cannot_restore(store: &mut Store, id: &ProposalId, message: &str) {
    let before = dump(store);
    let changes = store.connection().total_changes();
    let error = refused(store.restore(&RestoreProposal { id: id.clone() }, t("11:50")));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    assert_eq!(error.message, message);
    assert_eq!(
        error.details.conflicts,
        [ProposalConflict {
            id: id.clone(),
            state: card(store, id).name(),
            revision: Some(1),
        }]
    );
    assert_eq!(store.connection().total_changes(), changes);
    assert_eq!(dump(store), before);
}

#[test]
fn a_disposition_cannot_reopen_an_old_registrations_attempt() {
    let (mut store, id, _, _) = set_up(Setup::Failed);
    let slack = bridge("slack");
    let registration = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == slack)
        .unwrap();
    dismiss(&mut store, &id);
    store.set_bridge_enabled(&slack, false, t("11:43")).unwrap();
    assert!(matches!(
        restore(&mut store, &id),
        ProposalState::Failed { .. }
    ));
    cannot_restore(&mut store, &id, &format!("{id} is failed at revision 1"));
    dismiss(&mut store, &id);
    let untried = reply(&mut store, "untried");
    dismiss(&mut store, &untried);
    store.mark_bridge_removing(&slack).unwrap();
    cannot_restore(
        &mut store,
        &id,
        "This proposal can’t be restored while its bridge is being removed.",
    );
    store.forget_bridge(&slack, t("11:46")).unwrap();
    cannot_restore(&mut store, &untried, REMOVED);
    cannot_restore(&mut store, &id, REMOVED);
    store.insert_bridge(&registration).unwrap();
    cannot_restore(&mut store, &id, REMOVED);
}

#[test]
fn an_orphaned_attempt_alone_explains_the_refusal() {
    let (mut store, id, _, _) = set_up(Setup::Failed);
    dismiss(&mut store, &id);
    // Older records can retain the removal on the action itself.
    store
        .connection()
        .execute(
            "UPDATE actions SET orphaned_at = 1 WHERE proposal_id = ?1",
            [id.as_str()],
        )
        .unwrap();
    cannot_restore(&mut store, &id, REMOVED);
}

#[test]
fn a_late_failure_deferred_after_removal_is_withdrawn_when_due() {
    let (mut store, id, key, _) = one();
    let slack = bridge("slack");
    store.forget_bridge(&slack, t("11:30")).unwrap();
    let failed = outcome(&key, ActionStatus::Failed, t("11:31"));
    store.outcome_pushed(&slack, failed, t("11:32")).unwrap();
    assert!(matches!(card(&store, &id), ProposalState::Failed { .. }));
    let until = Defer::Time {
        at: t("12:00").into(),
    };
    store
        .defer(
            &DeferProposal {
                id: id.clone(),
                until,
            },
            t("11:34"),
        )
        .unwrap();
    let out = store.wake(t("12:00")).unwrap();
    assert_eq!(out.returned, std::slice::from_ref(&id));
    assert!(out.effects.is_empty() && out.changed.is_empty());
    assert!(matches!(card(&store, &id), ProposalState::Withdrawn { .. }));
    cannot_restore(&mut store, &id, REMOVED);
}
