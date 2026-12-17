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
    // The edit retargets the reply: it keeps revision 1's preconditions, so the bridge fails
    // it closed rather than acting on another thread.
    let edited = json!({"in": "slack:msg:C0123:1734259000.000050", "text": "On it now."});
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
    let mut params = edit_params(&store, &id, json!({"in": "slack:msg:C0123:1", "text": "a"}));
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
    let params = edit_params(&store, &id, json!({"in": "slack:msg:C0123:1", "text": "a"}));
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
