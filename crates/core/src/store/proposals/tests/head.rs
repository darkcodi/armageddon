use crate::store::MayPropose;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{
    AgentRole, Defer, DeferProposal, DismissProposal, RestoreProposal, SaveDraft,
};

use super::results::push;
use super::*;

const MR: &str = "gitlab:mr:pay/api!118";
const A: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
const B: &str = "b52d0f3a1c7e4d2f8b6a9c0e1d3f5a7b9c2e4f60";

fn update(id: &str, at: &str, sha: &str) -> Value {
    json!({"id":format!("gitlab:update:{id}"),"kind":"change.updated",
           "subject":MR,"scope":"reviews","occurred_at":format!("2026-12-15T{at}:00Z"),
           "fields":{"head_sha":sha}})
}

fn comment(store: &mut Store, key: &str) -> ProposalId {
    store
        .propose(&dev(&previews()[2], key), &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal
}

fn stale(store: &Store, id: &ProposalId, since: &str) {
    assert_eq!(
        get(store, id).brief.state,
        ProposalState::Stale {
            since: t(since).into(),
            changed: MR.parse().unwrap()
        }
    );
}

#[test]
fn another_id_stales_all_comments_on_its_own_change_only() {
    let mut s = world();
    let a = comment(&mut s, "a");
    let b = comment(&mut s, "b");
    let mut other = update("other", "11:21", B);
    other["subject"] = json!("gitlab:mr:pay/api!119");
    let mut deleted = update("deleted", "11:30", B);
    deleted["deleted"] = json!(true);
    let mut missing = update("nohead", "11:30", B);
    missing["fields"] = json!({});
    assert!(
        push(
            &mut s,
            "gitlab",
            vec![
                other,
                missing,
                deleted,
                update("invalid", "11:30", "bogus"),
                update("old", "10:43", B),
                update("same", "11:19", A)
            ],
            t("11:22")
        )
        .stale
        .is_empty()
    );
    let mut foreign = update("elsewhere", "11:30", B);
    foreign["scope"] = json!("c");
    assert!(
        push(&mut s, "jira", vec![foreign], t("11:22"))
            .stale
            .is_empty()
    );
    let out = push(
        &mut s,
        "gitlab",
        vec![update("new", "11:20", B)],
        t("11:23"),
    );
    assert_eq!(out.stale, [a.clone(), b.clone()]);
    stale(&s, &a, "11:23");
    stale(&s, &b, "11:23");
    assert!(s.approve(&approve_params(&s, &a), t("11:25")).is_err());
}

#[test]
fn a_metadata_only_refresh_at_the_same_source_time_blocks_the_card() {
    let mut s = world();
    push(
        &mut s,
        "gitlab",
        vec![update("one", "11:00", A)],
        t("11:15"),
    );
    let id = comment(&mut s, "a");
    let out = push(
        &mut s,
        "gitlab",
        vec![update("one", "11:00", B)],
        t("11:14"),
    );
    assert_eq!(out.stale, vec![id.clone()]);
    stale(&s, &id, "11:14");
}

#[test]
fn backfill_cannot_displace_a_newer_report_and_conflicting_ties_are_unordered() {
    for (first, second) in [(A, B), (B, A)] {
        let mut s = world();
        push(
            &mut s,
            "gitlab",
            vec![update("newest", "11:16", A), update("backfill", "11:15", B)],
            t("11:17"),
        );
        let id = comment(&mut s, "first");
        assert_eq!(get(&s, &id).brief.state, ProposalState::Pending);
        let out = push(
            &mut s,
            "gitlab",
            vec![
                update("1", "11:18", first),
                update("2", "11:18", second),
                update("1", "11:18", first),
            ],
            t("11:18"),
        );
        assert_eq!(out.stale, vec![id.clone()]);
        stale(&s, &id, "11:18");
        let next = comment(&mut s, "still-ambiguous");
        stale(&s, &next, "11:18");
        push(
            &mut s,
            "gitlab",
            vec![update("advance", "11:19", A)],
            t("11:17"),
        );
        stale(&s, &next, "11:18");
        stale(&s, &id, "11:18");
    }
}

#[test]
fn tied_with_the_fetch_is_not_older_and_neither_timer_can_send() {
    for person in [true, false] {
        let mut s = world();
        if !person {
            autonomy::set(
                &mut s,
                "gitlab",
                "change.comment",
                None,
                Level::Countdown { seconds: 60 },
            )
            .unwrap();
        }
        let id = comment(&mut s, "timer");
        if person {
            autonomy::set(
                &mut s,
                "gitlab",
                "change.comment",
                None,
                Level::Countdown { seconds: 60 },
            )
            .unwrap();
            s.approve(&approve_params(&s, &id), t("11:19")).unwrap();
        }
        assert_eq!(count(&s, "countdowns"), 1);
        let out = push(
            &mut s,
            "gitlab",
            vec![update("tie", "10:44", B)],
            t("11:18"),
        );
        assert_eq!(out.changed.len(), 1);
        stale(&s, &id, "11:18");
        assert!(s.wake(t("12:00")).unwrap().effects.is_empty());
        assert_eq!(count(&s, "actions"), 0);
        assert_eq!(count(&s, "countdowns"), 0);
    }
}

#[test]
fn restore_and_timer_keep_the_first_change_even_if_the_head_returns() {
    let mut s = world();
    let id = comment(&mut s, "away");
    s.dismiss(&DismissProposal { id: id.clone() }, t("11:19"))
        .unwrap();
    let later = comment(&mut s, "later");
    s.defer(
        &DeferProposal {
            id: later.clone(),
            until: Defer::Time {
                at: t("12:00").into(),
            },
        },
        t("11:19"),
    )
    .unwrap();
    let out = push(
        &mut s,
        "gitlab",
        vec![update("new", "11:20", B)],
        t("11:17"),
    );
    assert!(out.stale.is_empty());
    push(
        &mut s,
        "gitlab",
        vec![update("back", "11:21", A)],
        t("11:16"),
    );
    s.restore(&RestoreProposal { id: id.clone() }, t("11:25"))
        .unwrap();
    stale(&s, &id, "11:17");
    s.wake(t("12:00")).unwrap();
    stale(&s, &later, "11:17");
}

#[test]
fn editing_cannot_move_the_head_precondition_or_erase_a_saved_draft() {
    let mut s = world();
    let id = comment(&mut s, "draft");
    let mut payload = get(&s, &id).action.unwrap().payload;
    payload["change"] = json!("gitlab:mr:pay/api!119");
    let moved = edit_params(&s, &id, payload.clone());
    assert!(s.edit_and_approve(&moved, &Accept, t("11:19")).is_err());
    payload["change"] = json!(MR);
    payload["text"] = json!("mine");
    let edit = edit_params(&s, &id, payload.clone());
    s.save_draft(
        &SaveDraft {
            id: id.clone(),
            base_revision: 1,
            payload: Some(payload),
        },
        t("11:19"),
    )
    .unwrap();
    let original = get(&s, &id).action.unwrap();
    assert!(original.draft.is_some());
    push(
        &mut s,
        "gitlab",
        vec![update("next", "11:20", B)],
        t("11:21"),
    );
    assert!(s.edit_and_approve(&edit, &Accept, t("11:22")).is_err());
    assert_eq!(get(&s, &id).action.unwrap(), original);
    assert!(s.prepare_recheck(&id).is_err());
    assert_eq!(count(&s, "actions"), 0);
}

#[test]
fn new_revision_needs_new_evidence_and_does_not_replace_the_persons_draft() {
    let mut s = world();
    let r = agent::session(
        &mut s,
        "11:10",
        AgentRole::Reviewer,
        None,
        MayPropose::Any,
        None,
    );
    let mut p = dev(&previews()[2], "old");
    let id = s
        .propose_as_agent(&r.id, &p, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    s.save_draft(
        &SaveDraft {
            id: id.clone(),
            base_revision: 1,
            payload: Some(json!({"text":"mine"})),
        },
        t("11:19"),
    )
    .unwrap();
    push(
        &mut s,
        "gitlab",
        vec![update("push", "11:20", B)],
        t("11:21"),
    );
    p.key = "again".parse().unwrap();
    let (revision, out) = s.propose_as_agent(&r.id, &p, &Accept, t("11:22")).unwrap();
    assert_eq!(revision.proposal, id);
    assert!(out.effects.is_empty());
    stale(&s, &id, "11:21");
    let mut fresh = serde_json::to_value(&p).unwrap();
    fresh["key"] = json!("fresh");
    fresh["context"]["objects"][0]["object"]["fields"]["head_sha"] = json!(B);
    fresh["context"]["objects"][0]["fetched_at"] = json!("2026-12-15T11:23:00Z");
    fresh["context"]["diff"]["diff"]["head_sha"] = json!(B);
    fresh["context"]["diff"]["fetched_at"] = json!("2026-12-15T11:23:00Z");
    let fresh: DevPropose = serde_json::from_value(fresh).unwrap();
    let (revision, _) = s
        .propose_as_agent(&r.id, &fresh, &Accept, t("11:24"))
        .unwrap();
    assert_eq!(revision.proposal, id);
    assert_eq!(revision.revision, 3);
    let current = get(&s, &id);
    assert_eq!(current.brief.state, ProposalState::Pending);
    assert_eq!(current.action.unwrap().draft.unwrap().base_revision, 1);
}

#[test]
fn v29_repairs_a_due_countdown_and_preserves_its_history_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    autonomy::set(
        &mut s,
        "gitlab",
        "change.comment",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    let id = comment(&mut s, "timer");
    let detail = get(&s, &id).action;
    // Simulate V29: ingest the new head without a binding for this revision.
    s.connection()
        .execute("DELETE FROM proposal_heads", [])
        .unwrap();
    push(
        &mut s,
        "gitlab",
        vec![update("new", "11:19", B)],
        t("11:20"),
    );
    assert_eq!(count(&s, "countdowns"), 1);
    s.connection()
        .execute_batch(wire_migration::UNDO_V30)
        .unwrap();
    drop(s);
    for _ in 0..2 {
        let mut s = Store::open(&path).unwrap();
        stale(&s, &id, "11:20");
        assert_eq!(get(&s, &id).action, detail);
        assert_eq!(count(&s, "approvals"), 1);
        assert_eq!(count(&s, "countdowns"), 0);
        assert!(s.wake(t("12:00")).unwrap().effects.is_empty());
        assert_eq!(count(&s, "actions"), 0);
    }
}

#[test]
fn an_old_packet_cannot_pass_for_a_fresh_review_after_the_head_returns() {
    let mut s = world();
    let r = agent::session(
        &mut s,
        "11:10",
        AgentRole::Reviewer,
        None,
        MayPropose::Any,
        None,
    );
    let id = s
        .propose_as_agent(&r.id, &dev(&previews()[2], "one"), &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    push(
        &mut s,
        "gitlab",
        vec![update("advance", "11:19", B), update("return", "11:20", A)],
        t("11:21"),
    );
    autonomy::set(&mut s, "gitlab", "change.comment", None, Level::Auto).unwrap();
    let (new, out) = s
        .propose_as_agent(&r.id, &dev(&previews()[2], "two"), &Accept, t("11:22"))
        .unwrap();
    assert_eq!(new.proposal, id);
    assert_eq!(count(&s, "actions"), 0);
    assert!(out.effects.is_empty());
    stale(&s, &id, "11:21");
    let mut p = dev(&previews()[2], "three");
    p.context.objects[0].fetched_at = t("11:23").into();
    p.context.diff.as_mut().unwrap().fetched_at = t("11:23").into();
    let (_, out) = s.propose_as_agent(&r.id, &p, &Accept, t("11:24")).unwrap();
    // Fresh review clears staleness, and Proposal §14 keeps a re-checked proposal at Pending
    // (never auto-sending even under Level::Auto).
    assert!(out.effects.is_empty());
    assert_eq!(get(&s, &id).brief.state, ProposalState::Pending);
    assert!(get(&s, &id).action.unwrap().recheck_requires_ask);
}

#[test]
fn sender_change_and_readd_never_transfer_the_previous_head() {
    let mut s = world();
    let gitlab = bridge("gitlab");
    let old = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == gitlab)
        .unwrap();
    let change = update("one", "11:17", B);
    push(&mut s, "gitlab", vec![change.clone()], t("11:17"));
    let mut next = hello("gitlab", world_kinds("gitlab"));
    next.account = Some(serde_json::from_value(json!({"id":"second"})).unwrap());
    s.set_hello(&gitlab, &next, t("11:18")).unwrap();
    let a = comment(&mut s, "after-switch");
    assert_eq!(get(&s, &a).brief.state, ProposalState::Pending);
    push(&mut s, "gitlab", vec![change.clone()], t("11:19"));
    stale(&s, &a, "11:19");
    s.forget_bridge(&gitlab, t("11:19")).unwrap();
    s.insert_bridge(&old).unwrap();
    s.set_hello(&gitlab, &next, t("11:19")).unwrap();
    let b = comment(&mut s, "after-readd");
    assert_eq!(get(&s, &b).brief.state, ProposalState::Pending);
    push(&mut s, "gitlab", vec![change], t("11:20"));
    stale(&s, &b, "11:20");
}

#[test]
fn an_attempted_edit_keeps_its_real_failure_but_cannot_be_retried_on_a_different_head() {
    let mut s = world();
    let id = comment(&mut s, "manual");
    let mut payload = get(&s, &id).action.unwrap().payload;
    payload["text"] = json!("my edit");
    let edit = edit_params(&s, &id, payload.clone());
    let approved = s.edit_and_approve(&edit, &Accept, t("11:24")).unwrap();
    let [crate::effects::Effect::Post { key, bridge, .. }] = approved.effects.as_slice() else {
        panic!()
    };
    let out = push(
        &mut s,
        "gitlab",
        vec![update("late", "11:00", B)],
        t("11:25"),
    );
    assert!(out.stale.is_empty());
    s.outcome_pushed(
        bridge,
        results::outcome(key, armageddon_proto::ActionStatus::Failed, t("11:26")),
        t("11:27"),
    )
    .unwrap();
    let failure = get(&s, &id).brief.state;
    assert!(matches!(failure, ProposalState::Failed { .. }));
    s.dismiss(&DismissProposal { id: id.clone() }, t("11:28"))
        .unwrap();
    s.restore(&RestoreProposal { id: id.clone() }, t("11:29"))
        .unwrap();
    assert_eq!(get(&s, &id).brief.state, failure);
    assert!(s.approve(&approve_params(&s, &id), t("11:30")).is_err());
    assert!(
        s.edit_and_approve(&edit_params(&s, &id, payload), &Accept, t("11:30"))
            .is_err()
    );
    assert_eq!(count(&s, "actions"), 1);
}

#[test]
fn a_diff_only_change_approval_uses_the_exact_sha_and_respects_never() {
    let mut s = world();
    let mut kinds = world_kinds("gitlab");
    kinds
        .as_array_mut()
        .unwrap()
        .push(decl("change.approve", &["change_head_sha", "exists"]));
    s.set_hello(&bridge("gitlab"), &hello("gitlab", kinds), t("11:10"))
        .unwrap();
    let mut approval = dev(&previews()[2], "approve");
    approval.kind = "change.approve".parse().unwrap();
    approval.payload = json!({"change":MR});
    approval.context.objects.clear();
    let id = s
        .propose(&approval, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    autonomy::set(&mut s, "gitlab", "change.approve", None, Level::Never).unwrap();
    push(
        &mut s,
        "gitlab",
        vec![update("short", "11:19", "a41c9e2f")],
        t("11:20"),
    );
    stale(&s, &id, "11:20");
    approval.key = "again".parse().unwrap();
    assert!(
        s.propose(&approval, &Author::Dev, &Accept, t("11:21"))
            .is_err()
    );
    assert_eq!(count(&s, "approvals"), 0);
    assert_eq!(count(&s, "actions"), 0);
}

#[test]
fn a_later_object_without_a_head_cannot_refresh_the_diffs_basis() {
    let mut s = world();
    let mut p = dev(&previews()[2], "diff");
    // The 10:44 diff supplied the SHA. The object read at 11:15
    // did not say what the head was.
    p.context.objects[0].object.fields = Default::default();
    p.context.objects[0].fetched_at = t("11:15").into();
    let id = s
        .propose(&p, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    push(
        &mut s,
        "gitlab",
        vec![update("between", "11:00", B)],
        t("11:19"),
    );
    stale(&s, &id, "11:19");
}
