//! A removed bridge's proposals (M4-removed): each that waits for you or for a time is
//! withdrawn, a send nothing may have reached stops, and what may have reached the bridge keeps
//! its state (I3). Approving on a bridge being removed is refused, writing nothing.

use std::collections::BTreeSet;

use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{
    ApproveGroup, CancelCountdown, Defer, DeferProposal, DismissProposal, RestoreProposal, WatchFor,
};
use armageddon_proto::local_api::{
    ApiErrorCode, ProposalConflict, ProposalId, ProposalState, StateName, WorkstreamId,
};
use armageddon_proto::{IdempotencyKey, Ref};

use super::autonomy::set;
use super::*;
use crate::effects::{Effect, Executed, GetAnswer, PostAnswer};

/// `id`'s state.
fn state(store: &Store, id: &ProposalId) -> ProposalState {
    get(store, id).brief.state
}

/// Dana's reply under `name`, approved at `at`: its proposal, key and Post call.
fn sending(
    store: &mut Store,
    name: &str,
    at: jiff::Timestamp,
) -> (ProposalId, IdempotencyKey, u32) {
    let id = reply(store, name);
    let done = store.approve(&approve_params(store, &id), at).unwrap();
    let Some(Effect::Post { key, call, .. }) = done.effects.first().cloned() else {
        panic!("no Post: {:?}", done.effects)
    };
    (id, key, call)
}

/// A fixture's state named `name`, for a proposal the test only needs in it.
fn fixture(name: &str) -> ProposalState {
    fixture_states()
        .into_iter()
        .map(|b| b.state)
        .find(|s| super::super::state_str(s.name()) == name)
        .unwrap()
}

fn action_row(store: &Store, key: &IdempotencyKey) -> (String, Option<i64>, Option<String>) {
    store
        .connection()
        .query_row(
            "SELECT state, wake_at, wake_for FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

/// The keys `out` calls out for.
fn called(out: &Executed) -> BTreeSet<String> {
    out.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Post { key, .. } | Effect::Get { key, .. } => Some(key.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

/// The proposals of every state, on slack.
struct Zoo {
    withdrawn: Vec<ProposalId>,
    countdowns: Vec<ProposalId>,
    kept: Vec<ProposalId>,
    in_workstream: (ProposalId, WorkstreamId),
    watched: ProposalId,
    undelivered: IdempotencyKey,
    may_have_gone: Vec<IdempotencyKey>,
}

fn zoo(store: &mut Store) -> Zoo {
    let mut withdrawn = Vec::new();
    let mut kept = Vec::new();
    // Expired: approved at 11:19 (deadline 11:34), its one Post never connected, woken after.
    let (expired, key, call) = sending(store, "expired", t("11:19"));
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("down".into()),
            t("11:19"),
        )
        .unwrap();
    store.wake(t("11:35")).unwrap();
    assert_eq!(state(store, &expired).name(), StateName::Expired);
    withdrawn.push(expired);

    withdrawn.push(reply(store, "pending"));
    // In a workstream.
    let mut card = dev(&previews()[0], "in-ws");
    card.workstream = Target::New {
        title: "Checkout".into(),
        links: Vec::new(),
    };
    let in_ws = store
        .propose(&card, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let ws = get(store, &in_ws).brief.workstream.unwrap().id;
    withdrawn.push(in_ws.clone());
    for name in ["stale", "hidden", "failed", "not_sent"] {
        let id = reply(store, name);
        force(store, &id, &fixture(name), t("11:20"));
        withdrawn.push(id);
    }
    for name in ["unknown", "sent"] {
        let id = reply(store, name);
        force(store, &id, &fixture(name), t("11:20"));
        kept.push(id);
    }
    let by_time = reply(store, "deferred-time");
    store
        .defer(
            &DeferProposal {
                id: by_time.clone(),
                until: Defer::Time {
                    at: t("16:00").into(),
                },
            },
            t("11:20"),
        )
        .unwrap();
    withdrawn.push(by_time);
    let watched = reply(store, "deferred-event");
    store
        .defer(
            &DeferProposal {
                id: watched.clone(),
                until: Defer::Event(WatchFor {
                    subject: Ref::try_from("slack:msg:C0123:1734259200.000100").unwrap(),
                    kinds: vec![],
                    by: None,
                }),
            },
            t("11:20"),
        )
        .unwrap();
    withdrawn.push(watched.clone());

    // Sending, approved at 11:36: one whose Post never connected, one whose Post is in flight,
    // one whose Post had no answer and waits for its Get.
    let (undelivered_id, undelivered, call) = sending(store, "undelivered", t("11:36"));
    store
        .post_answered(
            &undelivered,
            call,
            PostAnswer::NotDelivered("down".into()),
            t("11:36"),
        )
        .unwrap();
    assert_eq!(action_row(store, &undelivered).2.as_deref(), Some("send"));
    withdrawn.push(undelivered_id);
    let (open, open_key, _) = sending(store, "open", t("11:36"));
    kept.push(open);
    // Its Post cut before an answer, and the Get that follows it too: no call open, and the
    // Post may have reached the bridge.
    let (no_answer, no_answer_key, call) = sending(store, "no-answer", t("11:36"));
    let out = store
        .post_answered(
            &no_answer_key,
            call,
            PostAnswer::NoAnswer("cut".into()),
            t("11:36"),
        )
        .unwrap();
    let get = out
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Get { call, .. } => Some(*call),
            _ => None,
        })
        .unwrap();
    store
        .get_answered(
            &no_answer_key,
            get,
            GetAnswer::NoAnswer("cut".into()),
            t("11:36"),
        )
        .unwrap();
    assert_eq!(state(store, &no_answer).name(), StateName::Sending);
    let calling: Option<String> = store
        .connection()
        .query_row(
            "SELECT calling FROM actions WHERE idempotency_key = ?1",
            [no_answer_key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(calling, None, "no call open");
    kept.push(no_answer);

    // Counting down: by the level, and yours.
    set(
        store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let by_level = reply(store, "by-level");
    let yours = reply(store, "yours");
    store
        .cancel_countdown(&CancelCountdown { id: yours.clone() }, t("11:37"))
        .unwrap();
    store
        .approve(&approve_params(store, &yours), t("11:37"))
        .unwrap();
    for id in [&by_level, &yours] {
        assert_eq!(state(store, id).name(), StateName::CountingDown);
    }
    Zoo {
        withdrawn,
        countdowns: vec![by_level, yours],
        kept,
        in_workstream: (in_ws, ws),
        watched,
        undelivered,
        may_have_gone: vec![open_key, no_answer_key],
    }
}

fn watch_ended(store: &Store, id: &ProposalId) -> Option<String> {
    store
        .connection()
        .query_row(
            "SELECT ended FROM watches WHERE proposal_id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_removed_bridges_waiting_proposals_are_withdrawn_and_what_may_have_gone_stays() {
    let mut store = world();
    assert_retired(&mut store, None, |store, now| {
        store.forget_bridge(&bridge("slack"), now).unwrap()
    });
}

fn switch_sender(store: &mut Store, now: jiff::Timestamp) -> Executed {
    let mut next = hello("slack", world_kinds("slack"));
    next.account = Some(serde_json::from_value(json!({"id":"second"})).unwrap());
    store.set_hello(&bridge("slack"), &next, now).unwrap()
}

#[test]
fn a_sender_change_retires_only_its_own_proposals() {
    let mut store = world();
    let other = store
        .propose(
            &dev(&previews()[1], "other"),
            &Author::Dev,
            &Accept,
            t("11:17"),
        )
        .unwrap()
        .0
        .proposal;
    let before = get(&store, &other);
    assert_retired(
        &mut store,
        Some(armageddon_proto::local_api::wire::BridgeChange::SenderChanged),
        switch_sender,
    );
    assert_eq!(get(&store, &other), before);
}

fn assert_retired(
    store: &mut Store,
    bridge_change: Option<armageddon_proto::local_api::wire::BridgeChange>,
    retire: impl Fn(&mut Store, jiff::Timestamp) -> Executed,
) {
    let zoo = zoo(store);
    let before: Vec<ProposalState> = zoo.kept.iter().map(|id| state(store, id)).collect();
    let now = t("11:40");
    let out = retire(store, now);
    assert!(out.effects.is_empty());

    let gone = ProposalState::Withdrawn {
        bridge_change,
        at: now.into(),
    };
    for id in zoo.withdrawn.iter().chain(&zoo.countdowns) {
        assert_eq!(state(store, id), gone, "{id}");
    }
    let after: Vec<ProposalState> = zoo.kept.iter().map(|id| state(store, id)).collect();
    assert_eq!(after, before);

    // Named exactly: the countdowns in `changed`, the rest in `withdrawn`.
    let named: BTreeSet<&ProposalId> = out.withdrawn.iter().collect();
    assert_eq!(named, zoo.withdrawn.iter().collect());
    let changed: BTreeSet<&ProposalId> = out.changed.iter().map(|c| &c.proposal).collect();
    assert_eq!(changed, zoo.countdowns.iter().collect());
    assert!(out.changed.iter().all(|c| c.to == StateName::Withdrawn));
    assert_eq!(out.workstreams, std::slice::from_ref(&zoo.in_workstream.1));
    assert_eq!(count(store, "countdowns"), 0);

    // The send nothing reached stops; the deferral's watch has ended.
    assert_eq!(store.action_state(&zoo.undelivered).unwrap(), Some(gone));
    assert_eq!(
        action_row(store, &zoo.undelivered),
        ("not_sent".to_owned(), None, None)
    );
    assert_eq!(
        watch_ended(store, &zoo.watched).as_deref(),
        Some("withdrawn")
    );

    // Out of the Inbox and of what needs you.
    let inbox = store.inbox(now, t("00:00").into()).unwrap();
    let rows: BTreeSet<&ProposalId> = inbox.rows.iter().map(|r| &r.id).collect();
    for id in zoo.withdrawn.iter().chain(&zoo.countdowns) {
        assert!(!rows.contains(id), "{id} in the Inbox");
    }
    let needs: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM proposals WHERE needs_you = 1 AND state_name = 'withdrawn'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(needs, 0);

    // The executor takes up what may have gone without calling the removed bridge.
    assert!(called(&store.resume(now).unwrap()).is_empty());
    for key in &zoo.may_have_gone {
        assert_eq!(action_row(store, key).2.as_deref(), Some("get"));
    }
    assert!(called(&store.wake(t("11:50")).unwrap()).is_empty());
    for key in &zoo.may_have_gone {
        assert_eq!(action_row(store, key).0, "unknown");
    }

    // Repeating the transition finds nothing to do.
    assert_eq!(retire(store, t("11:41")), Executed::default());
}

#[test]
fn a_bridge_added_again_under_the_id_has_none_of_them() {
    let mut store = world();
    let zoo = zoo(&mut store);
    store.forget_bridge(&bridge("slack"), t("11:40")).unwrap();
    store
        .insert_bridge(&crate::store::Registration {
            id: bridge("slack"),
            name: "Slack".into(),
            created_at: t("11:45").into(),
            enabled: true,
            removing: false,
            mode: crate::store::Mode::Url(
                armageddon_proto::LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap(),
            ),
        })
        .unwrap();
    let inbox = store.inbox(t("11:46"), t("00:00").into()).unwrap();
    for row in &inbox.rows {
        assert!(
            !zoo.withdrawn.contains(&row.id) && !zoo.countdowns.contains(&row.id),
            "{} back",
            row.id
        );
    }
    for id in zoo.withdrawn.iter().chain(&zoo.countdowns) {
        assert_eq!(state(&store, id).name(), StateName::Withdrawn);
    }
}

#[test]
fn proposals_of_a_bridge_whose_row_is_gone_are_withdrawn_at_start() {
    let mut store = world();
    let zoo = zoo(&mut store);
    // As a removal before M4-removed left them: the rows gone, the proposals as they were.
    for table in ["bridges", "hellos", "scopes"] {
        store
            .connection()
            .execute_batch(&format!("DELETE FROM {table} WHERE bridge_id = 'slack'"))
            .unwrap();
    }
    let now = t("11:40");
    assert!(count(&store, "target_scopes WHERE bridge_id='slack'") > 0);
    let out = store.withdraw_orphans(now).unwrap();
    assert_eq!(count(&store, "target_scopes WHERE bridge_id='slack'"), 0);
    let gone = ProposalState::Withdrawn {
        bridge_change: None,
        at: now.into(),
    };
    for id in zoo.withdrawn.iter().chain(&zoo.countdowns) {
        assert_eq!(state(&store, id), gone, "{id}");
    }
    let named: BTreeSet<&ProposalId> = out.withdrawn.iter().collect();
    assert_eq!(named, zoo.withdrawn.iter().collect());
    for id in &zoo.kept {
        assert_ne!(state(&store, id).name(), StateName::Withdrawn, "{id}");
    }
    assert!(called(&store.resume(now).unwrap()).is_empty());
    // Idempotent.
    assert_eq!(
        store.withdraw_orphans(t("11:41")).unwrap(),
        Executed::default()
    );
    // A registered bridge's proposals are none of its business.
    let mut other = world();
    let pending = reply(&mut other, "pending");
    assert_eq!(other.withdraw_orphans(now).unwrap(), Executed::default());
    assert_eq!(state(&other, &pending), ProposalState::Pending);
}

#[test]
fn approving_on_a_bridge_being_removed_is_refused_and_writes_nothing() {
    let mut store = world();
    let one = reply(&mut store, "one");
    // Jira's, on a bridge that stays: the group is refused whole all the same.
    let two = store
        .propose(
            &dev(&previews()[1], "two"),
            &Author::Dev,
            &Accept,
            t("11:18"),
        )
        .unwrap()
        .0
        .proposal;
    assert!(store.mark_bridge_removing(&bridge("slack")).unwrap());
    let before = dump(&store);
    let refusals = [
        refused(store.approve(&approve_params(&store, &one), t("11:24"))),
        refused(store.edit_and_approve(
            &edit_params(&store, &one, json!({"text": "edited"})),
            &Accept,
            t("11:24"),
        )),
        refused(store.approve_group(
            &ApproveGroup {
                items: vec![approve_params(&store, &one), approve_params(&store, &two)],
            },
            t("11:24"),
        )),
    ];
    for error in refusals {
        assert_eq!(error.code, ApiErrorCode::Unavailable, "{error:?}");
        assert_eq!(error.message, "slack is being removed");
        assert_eq!(
            serde_json::to_value(error).unwrap()["bridge_change"],
            "removing"
        );
    }
    assert_eq!(dump(&store), before);
    assert_eq!(state(&store, &one), ProposalState::Pending);
    // Jira's alone: approved as ever.
    store
        .approve(&approve_params(&store, &two), t("11:24"))
        .unwrap();
}

fn replace_slack(store: &mut Store, created: &str) {
    let slack = bridge("slack");
    let mut registration = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == slack)
        .unwrap();
    store.forget_bridge(&slack, t("11:34")).unwrap();
    registration.created_at = t(created).into();
    store.insert_bridge(&registration).unwrap();
    store
        .set_hello(&slack, &hello("slack", world_kinds("slack")), t(created))
        .unwrap();
}

#[track_caller]
fn removed_conflict(store: &mut Store, id: &ProposalId, state: StateName) {
    let changes = store.connection().total_changes();
    let error = refused(store.restore(&RestoreProposal { id: id.clone() }, t("11:42")));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    assert_eq!(
        error.message,
        "This proposal belonged to a removed bridge and can’t be restored."
    );
    assert_eq!(
        serde_json::to_value(&error).unwrap()["bridge_change"],
        "removed"
    );
    assert_eq!(
        error.details.conflicts,
        [ProposalConflict {
            id: id.clone(),
            revision: Some(1),
            state,
        }]
    );
    assert_eq!(store.connection().total_changes(), changes);
}

#[test]
fn show_anyway_explains_a_missing_bridge_before_and_after_startup_withdrawal() {
    let mut store = world();
    let id = reply(&mut store, "hidden");
    force(&mut store, &id, &fixture("hidden"), t("11:20"));
    // A missing registration before startup has marked the card.
    store
        .connection()
        .execute("DELETE FROM bridges WHERE bridge_id = 'slack'", [])
        .unwrap();
    removed_conflict(&mut store, &id, StateName::Hidden);
    store.withdraw_orphans(t("11:42")).unwrap();
    removed_conflict(&mut store, &id, StateName::Withdrawn);
}

#[test]
fn a_dismissed_unattempted_card_stays_with_its_registration() {
    for created in ["11:18", "08:00", "11:40"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("removed.db");
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        let id = reply(&mut store, "put-away");
        store
            .dismiss(&DismissProposal { id: id.clone() }, t("11:30"))
            .unwrap();
        replace_slack(&mut store, created);
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(
            store.withdraw_orphans(t("11:41")).unwrap(),
            Executed::default()
        );
        let before = dump(&store);
        removed_conflict(&mut store, &id, StateName::Dismissed);
        assert_eq!(
            json!(get(&store, &id))["action"]["bridge_change"],
            "removed"
        );
        let attempted = store.approve(&approve_params(&store, &id), t("11:43"));
        assert_eq!(refused(attempted).code, ApiErrorCode::Conflict);
        assert_eq!(dump(&store), before);
        assert_eq!(count(&store, "actions"), 0);
        sending(&mut store, "fresh", t("11:44"));
    }
}

#[test]
fn a_late_failure_cannot_be_retried_on_the_replacement() {
    let mut store = world();
    late_failure(&mut store, |store| replace_slack(store, "08:00"));
}

#[test]
fn a_late_failure_cannot_be_retried_after_a_sender_change() {
    late_failure(&mut world(), |store| {
        switch_sender(store, t("11:19"));
    });
}

fn late_failure(store: &mut Store, change: impl FnOnce(&mut Store)) {
    let (id, key, _) = sending(store, "sending", t("11:20"));
    change(store);
    let outcome = super::results::outcome(&key, armageddon_proto::ActionStatus::Failed, t("11:21"));
    let (_, out) = store
        .outcome_pushed(&bridge("slack"), outcome, t("11:40"))
        .unwrap();
    assert!(called(&out).is_empty());
    let failure = state(store, &id);
    assert!(matches!(failure, ProposalState::Failed { .. }));
    let new = reply(store, "fresh");
    let fresh = approve_params(store, &new);
    let old = approve_params(store, &id);
    let edit = edit_params(store, &id, get(store, &id).action.unwrap().payload);
    let before = dump(store);
    assert_eq!(
        refused(store.approve(&old, t("11:42"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(
        refused(store.edit_and_approve(&edit, &Accept, t("11:42"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(
        refused(store.approve_group(
            &ApproveGroup {
                items: vec![fresh.clone(), old]
            },
            t("11:42")
        ))
        .code,
        ApiErrorCode::Conflict
    );
    assert_eq!(dump(store), before);
    assert_eq!(count(store, "actions"), 1);
    assert_eq!(store.action_state(&key).unwrap(), Some(failure));
    let done = store.approve(&fresh, t("11:43")).unwrap();
    assert!(matches!(&done.effects[..], [Effect::Post { key: next, .. }] if *next != key));
}

#[test]
fn a_removal_in_progress_stops_a_due_countdown_but_disabling_does_not_orphan() {
    let mut store = world();
    let slack = bridge("slack");
    let pending = reply(&mut store, "pending");
    store.set_bridge_enabled(&slack, false, t("11:19")).unwrap();
    store.set_bridge_enabled(&slack, true, t("11:20")).unwrap();
    let approved = store
        .approve(&approve_params(&store, &pending), t("11:21"))
        .unwrap();
    assert!(matches!(approved.effects.as_slice(), [Effect::Post { .. }]));
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let countdown = reply(&mut store, "countdown");
    assert!(matches!(
        state(&store, &countdown),
        ProposalState::CountingDown { .. }
    ));
    store.mark_bridge_removing(&slack).unwrap();
    assert!(called(&store.wake(t("11:22")).unwrap()).is_empty());
    assert!(matches!(
        state(&store, &countdown),
        ProposalState::Withdrawn { .. }
    ));
    assert_eq!(count(&store, "actions"), 1);
    assert_eq!(count(&store, "countdowns"), 0);
}

#[test]
fn removal_and_startup_visit_only_their_index_ranges() {
    use super::super::removed::{CURRENT, MARK, WAITING};
    let store = world();
    for (sql, index) in [
        (CURRENT, "proposals_by_registration"),
        (MARK, "proposals_by_registration"),
        (WAITING, "proposals_orphaned_waiting"),
    ] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let params = vec!["slack"; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(params), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("SEARCH proposals") && plan.contains(index),
            "{plan}"
        );
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
}

#[test]
fn a_marked_deferral_cannot_return_even_before_startup_withdrawal() {
    let mut store = world();
    let id = reply(&mut store, "defer");
    store
        .defer(
            &DeferProposal {
                id: id.clone(),
                until: Defer::Time {
                    at: t("11:55").into(),
                },
            },
            t("11:25"),
        )
        .unwrap();
    store
        .connection()
        .execute("UPDATE proposals SET orphaned=1 WHERE id=?1", [id.as_str()])
        .unwrap();
    let out = store.wake(t("11:55")).unwrap();
    assert!(out.effects.is_empty());
    assert!(matches!(
        state(&store, &id),
        ProposalState::Withdrawn { .. }
    ));
    assert_eq!(count(&store, "actions"), 0);
}
