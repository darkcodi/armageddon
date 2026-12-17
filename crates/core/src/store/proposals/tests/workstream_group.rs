//! Only the exact pending group reviewed in the Inbox can go through.
use super::autonomy::set;
use super::*;
use crate::effects::Effect;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::local_api::proposals::{
    ApproveGroup, ApproveWorkstream, DismissProposal, MAX_GROUP, SaveDraft,
};
use armageddon_proto::local_api::{Approver, StateName};

fn propose(store: &mut Store, index: usize, key: &str, target: Target) -> Approve {
    let mut p = dev(&previews()[index], key);
    p.workstream = target;
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    approve_params(store, &id)
}

fn another(store: &mut Store, ws: &WorkstreamId, key: &str) -> Approve {
    propose(store, 0, key, Target::Existing { id: ws.clone() })
}

fn review(store: &mut Store) -> ApproveWorkstream {
    let first = propose(
        store,
        0,
        "first",
        Target::New {
            title: "Refund rounding".into(),
            links: Vec::new(),
        },
    );
    let workstream = get(store, &first.id).brief.workstream.unwrap().id;
    let second = propose(
        store,
        1,
        "second",
        Target::Existing {
            id: workstream.clone(),
        },
    );
    let third = another(store, &workstream, "third");
    ApproveWorkstream {
        workstream,
        revision: store.autonomy().unwrap().revision.unwrap(),
        items: vec![third, first, second],
    }
}

pub(in crate::store) fn reviewed() -> (Store, ApproveWorkstream) {
    let mut store = world();
    let group = review(&mut store);
    (store, group)
}

#[track_caller]
pub(in crate::store) fn blocked(store: &mut Store, group: &ApproveWorkstream) -> Vec<ProposalId> {
    let before = dump(store);
    let error = refused(store.approve_workstream(group, t("11:24")));
    assert_eq!(error.code, ApiErrorCode::Conflict, "{error:?}");
    assert_eq!(dump(store), before);
    error.details.conflicts.into_iter().map(|c| c.id).collect()
}

#[test]
fn mixed_group_uses_the_reviewed_order_and_each_items_ordinary_effects() {
    let (mut store, mut group) = reviewed();
    set(
        &mut store,
        "jira",
        "ticket.transition",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    // Never stops new proposals. An existing pending action still
    // takes an explicit approval after review of the updated settings.
    set(&mut store, "slack", "message.reply", None, Level::Never).unwrap();
    group.revision = store.autonomy().unwrap().revision.unwrap();
    let before = dump(&store);
    assert_eq!(
        store.approval_bridges(&group).unwrap(),
        [bridge("jira"), bridge("slack")]
    );
    assert_eq!(dump(&store), before);
    let result = store.approve_workstream(&group, t("11:24")).unwrap();
    assert_eq!(result.answer.rows.len(), 3);
    assert_eq!(result.effects.len(), 3);
    for (i, item) in group.items.iter().enumerate() {
        let row = &result.answer.rows[i];
        assert_eq!(row.id, item.id);
        match (&row.state, &result.effects[i]) {
            (
                ProposalState::Sending { approval, .. },
                Effect::Post {
                    key, bridge: sent, ..
                },
            ) if i < 2 => {
                assert_eq!(*sent, bridge("slack"));
                assert_eq!(*key, approval.idempotency_key);
                assert_eq!(approval.by, Approver::You);
            }
            (ProposalState::CountingDown { approval, .. }, Effect::WakeAt { at }) if i == 2 => {
                assert_eq!(approval.by, Approver::You);
                assert_eq!(at.as_jiff(), t("11:25"));
            }
            _ => panic!("{result:?}"),
        }
    }
    assert_eq!(count(&store, "approvals"), 3);
    assert_eq!(count(&store, "countdowns"), 1);
    assert_eq!(count(&store, "actions"), 2);
    assert_eq!(count(&store, "activity"), 2);
    blocked(&mut store, &group);
}

#[test]
fn draft_or_changed_hash_or_revision_blocks_every_item_in_review_order() {
    let (mut store, mut group) = reviewed();
    store.approval_bridges(&group).unwrap();
    store
        .save_draft(
            &SaveDraft {
                id: group.items[1].id.clone(),
                base_revision: 1,
                payload: Some(json!({"text":"unfinished"})),
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(
        blocked(&mut store, &group),
        std::slice::from_ref(&group.items[1].id)
    );
    group.items[0].revision += 1;
    group.items[2].payload_hash = group.items[1].payload_hash;
    assert_eq!(
        blocked(&mut store, &group),
        group.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn a_member_that_arrives_or_leaves_after_preflight_is_never_silently_ignored() {
    let (mut store, group) = reviewed();
    store.approval_bridges(&group).unwrap();
    let more = another(&mut store, &group.workstream, "after");
    blocked(&mut store, &group);
    store
        .dismiss(&DismissProposal { id: more.id }, t("11:19"))
        .unwrap();
    let id = group.items[0].id.clone();
    store
        .dismiss(&DismissProposal { id: id.clone() }, t("11:20"))
        .unwrap();
    another(&mut store, &group.workstream, "replacement");
    assert_eq!(blocked(&mut store, &group), [id]);
}

#[test]
fn a_review_does_not_cross_workstreams_or_accept_an_unknown_member() {
    let (mut store, mut group) = reviewed();
    group.items[1] = propose(
        &mut store,
        0,
        "elsewhere",
        Target::New {
            title: "Other".into(),
            links: vec![],
        },
    );
    for id in [
        group.items[1].id.clone(),
        crate::ids::proposal_id(t("11:20")).unwrap(),
    ] {
        group.items[1].id = id;
        assert_eq!(
            refused(store.approval_bridges(&group)).code,
            ApiErrorCode::Conflict
        );
        blocked(&mut store, &group);
    }
}

#[test]
fn both_paths_check_group_shape_before_looking_up_any_item() {
    let (mut store, group) = reviewed();
    let mut too_many = group.items.clone();
    for n in too_many.len()..=MAX_GROUP {
        too_many.push(another(&mut store, &group.workstream, &format!("more-{n}")));
    }
    for items in [
        Vec::new(),
        group.items[..1].to_vec(),
        vec![group.items[0].clone(); 2],
        too_many,
    ] {
        let params = ApproveWorkstream {
            items,
            ..group.clone()
        };
        let before = dump(&store);
        assert_invalid_at(store.approval_bridges(&params), "items");
        assert_invalid_at(store.approve_workstream(&params, t("11:24")), "items");
        assert_eq!(dump(&store), before);
    }
}

#[test]
fn a_fault_during_the_final_reservation_rolls_back_every_approval() {
    let (mut store, group) = reviewed();
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_group BEFORE INSERT ON actions
         WHEN (SELECT count(*) FROM actions)=2 BEGIN SELECT RAISE(ABORT,'third reservation'); END;",
        )
        .unwrap();
    let before = dump(&store);
    let err = store.approve_workstream(&group, t("11:24")).unwrap_err();
    assert!(
        matches!(&err, CallError::Store(e) if e.to_string().contains("third reservation")),
        "{err:?}"
    );
    assert_eq!(dump(&store), before);
}

#[test]
fn a_failed_member_can_only_be_retried_through_an_explicit_retry_path() {
    let (mut store, group) = reviewed();
    let item = &group.items[0];
    let approved = store.approve(item, t("11:20")).unwrap();
    let Effect::Post { key, .. } = &approved.effects[0] else {
        panic!()
    };
    let failure = super::results::outcome(key, armageddon_proto::ActionStatus::Failed, t("11:21"));
    store
        .outcome_pushed(&bridge("slack"), failure, t("11:22"))
        .unwrap();
    assert_eq!(get(&store, &item.id).brief.state.name(), StateName::Failed);
    blocked(&mut store, &group);
    let legacy = store
        .approve_group(&ApproveGroup { items: group.items }, t("11:24"))
        .unwrap();
    assert_eq!(legacy.effects.len(), 3);
}

#[test]
fn even_a_suggestion_omitted_from_the_snapshot_is_a_member() {
    use armageddon_proto::local_api::inbox::MAX_INBOX_ROWS;
    let (mut store, group) = reviewed();
    let id = suggestion(&mut store, 1);
    store
        .connection()
        .execute(
            "UPDATE proposals SET workstream_id=?1 WHERE id=?2",
            rusqlite::params![group.workstream.as_str(), id.as_str()],
        )
        .unwrap();
    let mut extra = store
        .connection()
        .prepare(
            "INSERT INTO proposals(id,created_at,suggestion,state,state_name,state_at,needs_you)
         SELECT ?1,created_at,suggestion,state,state_name,state_at,needs_you
         FROM proposals WHERE id=?2",
        )
        .unwrap();
    for i in 0..MAX_INBOX_ROWS {
        extra
            .execute(rusqlite::params![
                format!("prop_01JFP0000000000000000{i:05}"),
                id.as_str()
            ])
            .unwrap();
    }
    drop(extra);
    let inbox = store.inbox(t("11:21"), t("00:00").into()).unwrap();
    assert!(inbox.more > 0);
    assert!(inbox.rows.iter().all(|r| r.id != id));
    blocked(&mut store, &group);
    store.dismiss(&DismissProposal { id }, t("11:22")).unwrap();
    assert_eq!(
        store
            .approve_workstream(&group, t("11:24"))
            .unwrap()
            .effects
            .len(),
        3
    );
}

#[test]
fn a_reverted_edit_or_a_rule_change_invalidates_both_paths() {
    let (mut store, mut group) = reviewed();
    let slack = bridge("slack");
    let url = Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap());
    store.approval_bridges(&group).unwrap();
    store.update_bridge(&slack, "different", &url).unwrap();
    store.update_bridge(&slack, "slack", &url).unwrap();
    assert_eq!(
        refused(store.approval_bridges(&group)).code,
        ApiErrorCode::Conflict
    );
    blocked(&mut store, &group);
    group.revision = store.autonomy().unwrap().revision.unwrap();
    store.approval_bridges(&group).unwrap();
    set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 300 },
    )
    .unwrap();
    assert_eq!(
        refused(store.approval_bridges(&group)).code,
        ApiErrorCode::Conflict
    );
    blocked(&mut store, &group);
}

#[test]
fn a_fresh_token_alone_cannot_authorize_an_unavailable_or_undeclared_member() {
    let id = bridge("slack");
    for case in ["disabled", "removing", "forgotten", "kind", "precondition"] {
        let (mut store, mut group) = reviewed();
        match case {
            "disabled" => {
                store.set_bridge_enabled(&id, false, t("11:19")).unwrap();
            }
            "removing" => {
                store.mark_bridge_removing(&id).unwrap();
            }
            "forgotten" => {
                let original = store
                    .bridges()
                    .unwrap()
                    .into_iter()
                    .find(|b| b.id == id)
                    .unwrap();
                store.forget_bridge(&id, t("11:20")).unwrap();
                store.insert_bridge(&original).unwrap();
                store
                    .set_hello(&id, &hello("slack", world_kinds("slack")), t("08:00"))
                    .unwrap();
                // Even if a pending state survived withdrawal, the old registration
                // cannot supply an action to a group on the new one.
                for item in &group.items[..2] {
                    force(&mut store, &item.id, &ProposalState::Pending, t("11:21"));
                }
            }
            "kind" => {
                store
                    .set_hello(&id, &hello("slack", world_kinds("splunk")), t("11:20"))
                    .unwrap();
            }
            "precondition" => {
                let kinds = json!([decl("message.reply", &["exists"]), decl("test.echo", &[])]);
                store
                    .set_hello(&id, &hello("slack", kinds), t("11:20"))
                    .unwrap();
            }
            _ => panic!(),
        }
        blocked(&mut store, &group);
        group.revision = store.autonomy().unwrap().revision.unwrap();
        blocked(&mut store, &group);
    }
}

#[test]
fn a_target_change_blocks_even_a_pending_row_whose_state_missed_the_edit() {
    let (mut store, group) = reviewed();
    super::results::push(
        &mut store,
        "slack",
        vec![super::stale::dana("new wording")],
        t("11:18"),
    );
    blocked(&mut store, &group);
    for item in &group.items[..2] {
        force(&mut store, &item.id, &ProposalState::Pending, t("11:18"));
    }
    blocked(&mut store, &group);
}

#[test]
fn two_writers_cannot_both_approve_the_same_review() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.db");
    let mut a = Store::open(&path).unwrap();
    populate(&mut a);
    let group = review(&mut a);
    let mut b = Store::open(&path).unwrap();
    let start = std::sync::Barrier::new(2);
    let (x, y) = std::thread::scope(|s| {
        let first = s.spawn(|| {
            start.wait();
            a.approve_workstream(&group, t("11:24"))
        });
        start.wait();
        let second = b.approve_workstream(&group, t("11:24"));
        (first.join().unwrap(), second)
    });
    let (winner, loser) = if x.is_ok() { (x, y) } else { (y, x) };
    assert_eq!(winner.unwrap().effects.len(), 3);
    assert_eq!(refused(loser).code, ApiErrorCode::Conflict);
    assert_eq!(count(&a, "approvals"), 3);
    assert_eq!(count(&b, "actions"), 3);
}
