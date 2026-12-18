//! `edit_and_approve`: revision n+1 keeps n's preconditions, and any refusal writes nothing.

use armageddon_proto::local_api::proposals::SaveDraft;
use armageddon_proto::local_api::{ApiErrorCode, ProposalState};

use super::*;

fn preconditions_text(store: &Store, id: &ProposalId, n: u32) -> String {
    store
        .connection()
        .query_row(
            "SELECT preconditions FROM revisions WHERE proposal_id = ?1 AND n = ?2",
            rusqlite::params![id.as_str(), n],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn an_edit_keeps_its_base_revisions_preconditions() {
    let mut store = world();
    let id = reply(&mut store, "edit");
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(json!({"text": "half"})),
            },
            t("11:20"),
        )
        .unwrap();
    let mut edited = get(&store, &id).action.unwrap().payload;
    edited["text"] = json!("On it now.");
    let params = edit_params(&store, &id, edited.clone());
    let approved = store
        .edit_and_approve(&params, &Accept, t("11:24"))
        .unwrap();
    let ProposalState::Sending { approval, .. } = &approved.answer.state else {
        panic!("{:?}", approved.answer.state)
    };
    assert_eq!(approval.revision, 2);
    assert_eq!(
        preconditions_text(&store, &id, 2),
        preconditions_text(&store, &id, 1)
    );
    let proposal = get(&store, &id);
    let detail = proposal.action.unwrap();
    assert_eq!(detail.payload, edited);
    assert_eq!(detail.payload_hash, params.payload_hash);
    assert!(detail.draft.is_none(), "the draft is gone");
    assert_eq!(detail.revisions.len(), 2);
    assert_eq!(detail.revisions[0].by, Author::You);
    assert_eq!(detail.revisions[1].by, Author::Dev);
    assert_eq!(
        detail.packet.why_now,
        "Dana asked 2 h ago, and the release is Thursday"
    );
    assert_eq!(
        detail.context.events.len(),
        2,
        "the base's context, not copied"
    );
}

#[test]
fn an_edit_with_the_wrong_hash_writes_nothing() {
    let mut store = world();
    let id = reply(&mut store, "edit");
    let mut edited = get(&store, &id).action.unwrap().payload;
    edited["text"] = json!("a");
    let mut params = edit_params(&store, &id, edited);
    // The hash of the payload without the preconditions: what an app that forgot them sends.
    params.payload_hash =
        PayloadHash::of("message.reply", &params.payload, &Default::default()).unwrap();
    let before = dump(&store);
    let error = refused(store.edit_and_approve(&params, &Accept, t("11:24")));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    assert_eq!(dump(&store), before);
    params.base_revision = 2;
    params.payload_hash = edit_params(&store, &id, params.payload.clone()).payload_hash;
    let error = refused(store.edit_and_approve(&params, &Accept, t("11:24")));
    assert_eq!(
        error.code,
        ApiErrorCode::Conflict,
        "a base that isn't current"
    );
    assert_eq!(dump(&store), before);
}

#[test]
fn an_edit_the_check_refuses_writes_nothing() {
    let mut store = world();
    let id = reply(&mut store, "edit");
    let mut edited = get(&store, &id).action.unwrap().payload;
    edited["text"] = json!("a");
    let params = edit_params(&store, &id, edited);
    let before = dump(&store);
    assert_invalid_at(
        store.edit_and_approve(&params, &Refuse, t("11:24")),
        "payload.text",
    );
    let big = edit_params(
        &store,
        &id,
        json!({"text": "x".repeat(armageddon_proto::local_api::proposals::MAX_PAYLOAD_BYTES)}),
    );
    assert_invalid_at(store.edit_and_approve(&big, &Accept, t("11:24")), "payload");
    let huge = EditAndApprove {
        payload: json!({"text": 9_007_199_254_740_993_u64}),
        ..params.clone()
    };
    assert_invalid_at(
        store.edit_and_approve(&huge, &Accept, t("11:24")),
        "payload",
    );
    assert_eq!(dump(&store), before);
}

#[test]
fn an_edit_cannot_retarget_any_targeted_action() {
    let mut store = world();
    // 1) message.reply (no change_head_sha)
    let id = reply(&mut store, "retarget-reply");
    let before = dump(&store);
    let moved = edit_params(
        &store,
        &id,
        json!({"in": "slack:msg:C0123:1734259000.000050", "text": "redirected"}),
    );
    assert_eq!(
        refused(store.edit_and_approve(&moved, &Accept, t("11:24"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(dump(&store), before);

    // 2) ticket action (clone base payload, change only `ticket`)
    let ticket_id = store
        .propose(
            &dev(&previews()[1], "retarget-ticket"),
            &Author::Dev,
            &Accept,
            t("11:18"),
        )
        .unwrap()
        .0
        .proposal;
    let before = dump(&store);
    let mut payload = get(&store, &ticket_id).action.unwrap().payload;
    payload["ticket"] = json!("jira:issue:PAY-999");
    let moved = edit_params(&store, &ticket_id, payload);
    assert_eq!(
        refused(store.edit_and_approve(&moved, &Accept, t("11:24"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(dump(&store), before);

    // 3) message.send (non-incident)
    let mut send = dev(&previews()[0], "retarget-send");
    send.kind = "message.send".parse().unwrap();
    send.payload = json!({"to": "slack:channel:C0123", "text": "hello"});
    send.context.events.clear();
    let send_id = store
        .propose(&send, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let before = dump(&store);
    let moved = edit_params(
        &store,
        &send_id,
        json!({"to": "slack:channel:C9999", "text": "redirected"}),
    );
    assert_eq!(
        refused(store.edit_and_approve(&moved, &Accept, t("11:24"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(dump(&store), before);
}
