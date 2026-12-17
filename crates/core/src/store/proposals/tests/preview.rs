//! Only fields the card understands can reach a new approval, even through a proposal
//! stored before the field check. Accept stands in for a permissive payload checker.

use armageddon_proto::jcs;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{ApproveGroup, SaveDraft};
use armageddon_proto::local_api::{Approver, StateName};
use rusqlite::params;

use super::autonomy::set;
use super::*;
use crate::effects::{Effect, Executed};

#[test]
fn preview_fields_are_checked_before_any_level_can_act() {
    for level in [Level::Ask, Level::Countdown { seconds: 60 }, Level::Auto] {
        let mut store = world();
        set(&mut store, "slack", "message.reply", None, level).unwrap();
        let mut p = dev(&previews()[0], "hidden");
        p.payload["recipient"] = json!("someone else");
        let before = dump(&store);
        assert_invalid_at(
            store.propose(&p, &Author::Dev, &Accept, t("11:18")),
            "payload.recipient",
        );
        assert_eq!(dump(&store), before);
    }
}

#[test]
fn preview_fields_apply_to_position_and_to_the_edit_that_approves_a_draft() {
    let mut store = world();
    let mut p = dev(&previews()[2], "comment");
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    p.payload["position"]["extra"] = Value::Null;
    let edit = edit_params(&store, &id, p.payload.clone());
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(p.payload.clone()),
            },
            t("11:19"),
        )
        .unwrap();
    let before = dump(&store);
    let mut stale = edit.clone();
    stale.base_revision += 1;
    assert_eq!(
        refused(store.edit_and_approve(&stale, &Accept, t("11:20"))).code,
        ApiErrorCode::Conflict
    );
    assert_invalid_at(
        store.edit_and_approve(&edit, &Accept, t("11:20")),
        "payload.position.extra",
    );
    assert_eq!(dump(&store), before);
    p.key = "another".try_into().unwrap();
    assert_invalid_at(
        store.propose(&p, &Author::Dev, &Accept, t("11:21")),
        "payload.position.extra",
    );
    assert_eq!(dump(&store), before);
}

/// Add an immutable old revision just as the previous version could have written it.
/// Its hash really covers the extra field.
fn legacy(store: &mut Store) -> ProposalId {
    let id = reply(store, "legacy");
    let mut payload = get(store, &id).action.unwrap().payload;
    payload["hidden"] = json!(true);
    let edit = edit_params(store, &id, payload);
    store
        .connection()
        .execute(
            "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, author,
             created_at)
         SELECT proposal_id, 2, ?2, preconditions, ?3, author, created_at
         FROM revisions WHERE proposal_id = ?1 AND n = 1",
            params![
                id.as_str(),
                jcs::to_string(&edit.payload).unwrap(),
                edit.payload_hash.to_string()
            ],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE proposals SET revision = 2 WHERE id = ?1",
            [id.as_str()],
        )
        .unwrap();
    id
}

#[test]
fn preview_fields_block_an_old_revision_but_allow_an_explicit_clean_edit() {
    let mut store = world();
    let id = legacy(&mut store);
    let old = get(&store, &id).action.unwrap();
    let before = dump(&store);
    let approve = approve_params(&store, &id);
    let mut wrong = approve.clone();
    wrong.payload_hash = edit_params(&store, &id, json!({})).payload_hash;
    assert_eq!(
        refused(store.approve(&wrong, t("11:20"))).code,
        ApiErrorCode::Conflict
    );
    assert_invalid_at(store.approve(&approve, t("11:20")), "payload.hidden");
    assert_eq!(dump(&store), before);
    let payload =
        json!({"in": old.payload["in"], "text": "Yes", "text_format": null, "broadcast": false});
    let edit = edit_params(&store, &id, payload.clone());
    let approved = store.edit_and_approve(&edit, &Accept, t("11:21")).unwrap();
    let new = get(&store, &id).action.unwrap();
    assert_eq!(new.payload, payload);
    assert_eq!(new.preconditions, old.preconditions);
    assert_eq!(new.payload_hash, edit.payload_hash);
    let body = approved
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Post { body, .. } => Some(serde_json::from_slice::<Value>(body).unwrap()),
            _ => None,
        })
        .unwrap();
    assert_eq!(body["payload"], payload);
    assert_eq!(body["preconditions"], json!(old.preconditions));
}

#[test]
fn preview_fields_refuse_the_whole_group_after_conflict_checks() {
    let mut store = world();
    let good = reply(&mut store, "good");
    let bad = legacy(&mut store);
    let mut group = ApproveGroup {
        items: vec![approve_params(&store, &good), approve_params(&store, &bad)],
    };
    let before = dump(&store);
    group.items[0].revision += 1;
    assert_eq!(
        refused(store.approve_group(&group, t("11:20"))).code,
        ApiErrorCode::Conflict
    );
    group.items[0].revision -= 1;
    assert_invalid_at(
        store.approve_group(&group, t("11:20")),
        "items[1].payload.hidden",
    );
    assert_eq!(dump(&store), before);
}

#[test]
fn preview_fields_cannot_be_bypassed_by_sending_a_countdown_early() {
    let mut store = world();
    let id = legacy(&mut store);
    let conn = store.connection();
    let row = super::super::load(conn, &id).unwrap().unwrap();
    super::super::countdown::start(
        conn,
        &row,
        Approver::Countdown,
        60,
        t("11:19"),
        &mut Executed::default(),
    )
    .unwrap();
    let before = dump(&store);
    assert_invalid_at(
        store.approve(&approve_params(&store, &id), t("11:19")),
        "payload.hidden",
    );
    assert_eq!(dump(&store), before);
}

#[test]
fn preview_fields_withdraw_an_old_countdown_without_blocking_the_next_on_restart() {
    for by in [Approver::Countdown, Approver::You] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let mut store = Store::open(&path).unwrap();
        populate(&mut store);
        let bad = legacy(&mut store);
        let good = reply(&mut store, "good");
        // Wake checks policy authority as well as the preview. Give
        // both injected policy countdowns authority so only the hidden
        // field can prevent the first send.
        if by == Approver::Countdown {
            set(
                &mut store,
                "slack",
                "message.reply",
                None,
                Level::Countdown { seconds: 120 },
            )
            .unwrap();
        }
        let conn = store.connection();
        for (id, seconds) in [(&bad, 60), (&good, 120)] {
            let row = super::super::load(conn, id).unwrap().unwrap();
            super::super::countdown::start(
                conn,
                &row,
                by,
                seconds,
                t("11:19"),
                &mut Executed::default(),
            )
            .unwrap();
        }
        drop(store);
        let mut store = Store::open(&path).unwrap();
        let out = store.wake(t("11:22")).unwrap();
        assert_eq!(get(&store, &bad).brief.state, ProposalState::Pending);
        assert_eq!(out.changed[0].proposal, bad);
        assert_eq!(out.changed[0].to, StateName::Pending);
        assert_eq!(count(&store, "countdowns"), 0);
        assert_eq!(count(&store, "approvals"), 2);
        let withdrawn: bool = store
            .connection()
            .query_row(
                "SELECT withdrawn_at IS NOT NULL FROM approvals WHERE proposal_id = ?1",
                [bad.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(withdrawn);
        assert_eq!(count(&store, "actions"), 1);
        let ProposalState::Sending { approval, .. } = get(&store, &good).brief.state else {
            panic!("the valid countdown did not send")
        };
        let posts: Vec<_> = out
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::Post { key, .. } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(posts, [&approval.idempotency_key]);
    }
}

#[test]
fn workstream_group_checks_the_last_preview_before_any_approval() {
    let (mut store, mut group) = super::workstream_group::reviewed();
    let id = legacy(&mut store);
    store
        .connection()
        .execute(
            "UPDATE proposals SET workstream_id=?1 WHERE id=?2",
            params![group.workstream.as_str(), id.as_str()],
        )
        .unwrap();
    group.items.push(approve_params(&store, &id));
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER too_soon BEFORE INSERT ON approvals
         BEGIN SELECT RAISE(ABORT, 'approval before validation'); END;",
        )
        .unwrap();
    let before = dump(&store);
    assert_invalid_at(
        store.approve_workstream(&group, t("11:24")),
        "items[3].payload.hidden",
    );
    assert_eq!(dump(&store), before);
}
