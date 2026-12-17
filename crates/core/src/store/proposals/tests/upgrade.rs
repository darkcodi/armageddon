//! Direct upgrades, with the first wake deliberately before resume.
use super::super::ns;
use super::autonomy::{dana_under, kind, scope, set};
use super::results::{approved, outcome};
use super::wire_migration::{UNDO_V20, UNDO_V21, UNDO_V22, UNDO_V23, UNDO_V24, UNDO_V25};
use super::*;
use crate::effects::{Effect, Executed, PostAnswer, Pushed};
use armageddon_proto::local_api::autonomy::{ApplyAutonomy, AutonomyChange, Level};
use armageddon_proto::local_api::proposals::{
    AnswerUnknown, Defer, DeferProposal, RestoreProposal, SaveDraft,
};
use armageddon_proto::local_api::wire::BridgeChange;
use armageddon_proto::{ActionReply, ActionStatus};

fn quiet(out: Executed) {
    assert!(
        out.effects
            .iter()
            .all(|e| !matches!(e, Effect::Get { .. } | Effect::Post { .. })),
        "{out:?}"
    );
}

fn retired(s: &Store, id: &ProposalId) {
    assert!(matches!(
        get(s, id).brief.state,
        ProposalState::Withdrawn {
            bridge_change: Some(BridgeChange::UpgradeReview),
            ..
        }
    ));
}

fn fresh(s: &mut Store) {
    quiet(
        s.set_hello(
            &bridge("slack"),
            &hello("slack", world_kinds("slack")),
            t("11:26"),
        )
        .unwrap(),
    );
    quiet(s.bridge_hello(&bridge("slack"), t("11:26")).unwrap());
}

fn decide(s: &mut Store, change: AutonomyChange) {
    let request = ApplyAutonomy {
        revision: s.autonomy().unwrap().revision.unwrap(),
        change,
    };
    let (after, out) = s.apply_autonomy(&request, t("11:28")).unwrap();
    assert_eq!(out, Executed::default());
    assert_ne!(request.revision, after.revision);
    assert_eq!(s.autonomy().unwrap(), after.into());
    assert_eq!(
        refused(s.apply_autonomy(&request, t("11:28"))).code,
        ApiErrorCode::Conflict
    );
}

#[test]
fn only_an_explicit_choice_clears_its_exact_reminder() {
    let mut s = world();
    let id = bridge("slack");
    set(&mut s, "slack", "message.reply", None, Level::Auto).unwrap();
    let level = Level::Countdown { seconds: 36 };
    set(&mut s, "slack", "message.reply", Some("c"), level).unwrap();
    set(&mut s, "slack", "message.react", None, Level::Never).unwrap();
    set(&mut s, "slack", "message.react", Some("c"), Level::Auto).unwrap();
    set(&mut s, "slack", "message.send", None, Level::Ask).unwrap();
    let old = s.autonomy().unwrap().revision;
    s.connection().execute_batch(UNDO_V24).unwrap();
    let mut s = Store::init(s.conn).unwrap();
    assert!(!s.has_hello(&id).unwrap());
    assert!(s.has_hello(&bridge("jira")).unwrap());
    assert_ne!(s.autonomy().unwrap().revision, old);
    fresh(&mut s);
    let a = s.autonomy().unwrap();
    let row = |k: &str| a.kinds.iter().find(|r| r.kind.as_str() == k).unwrap();
    let within = |k: &str| a.overrides.iter().find(|r| r.kind.as_str() == k).unwrap();
    assert_eq!(row("message.reply").level, Level::Ask);
    assert_eq!(row("message.reply").previous_level, Some(Level::Auto));
    assert_eq!(within("message.reply").level, Level::Ask);
    assert_eq!(within("message.reply").previous_level, Some(level));
    assert_eq!(row("message.react").level, Level::Never);
    assert_eq!(row("message.react").previous_level, None);
    assert_eq!(within("message.react").level, Level::Never);
    assert_eq!(within("message.react").previous_level, Some(Level::Auto));
    assert_eq!(row("message.send").level, Level::Ask);
    assert_eq!(row("message.send").previous_level, None);
    let change = AutonomyChange::Set {
        bridge: id.clone(),
        kind: kind("message.reply"),
        scope: None,
        level: Level::Ask,
        confirmed: false,
    };
    decide(&mut s, change);
    let a = s.autonomy().unwrap();
    assert!(a.kinds.iter().all(|k| k.previous_level.is_none()));
    assert_eq!(
        a.overrides
            .iter()
            .filter(|r| r.previous_level.is_some())
            .count(),
        2
    );
    decide(
        &mut s,
        AutonomyChange::Remove {
            bridge: id.clone(),
            kind: kind("message.reply"),
            scope: scope("c"),
            confirmed: false,
        },
    );
    fresh(&mut s);
    assert_eq!(count(&s, "autonomy_review WHERE pending=1"), 1);
    let registration = s
        .keyring_basis(&id)
        .unwrap()
        .registration()
        .unwrap()
        .clone();
    s.forget_bridge(&id, t("11:30")).unwrap();
    s.insert_bridge(&registration).unwrap();
    fresh(&mut s);
    set(&mut s, "slack", "message.react", Some("c"), Level::Ask).unwrap();
    assert!(
        s.autonomy()
            .unwrap()
            .overrides
            .iter()
            .all(|r| r.previous_level.is_none())
    );
    assert_eq!(count(&s, "autonomy_review WHERE pending=0"), 3);
}

#[test]
fn direct_upgrades_stop_both_timers_before_first_wake_without_touching_a_draft() {
    for undo in [UNDO_V20, UNDO_V21, UNDO_V22, UNDO_V23, UNDO_V24] {
        let mut s = world();
        let pending = reply(&mut s, "pending");
        let draft = SaveDraft {
            id: pending.clone(),
            base_revision: 1,
            payload: Some(json!({"text":"Kept"})),
        };
        s.save_draft(&draft, t("11:18")).unwrap();
        let kept = get(&s, &pending);
        let yours = reply(&mut s, "yours");
        set(
            &mut s,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 30 },
        )
        .unwrap();
        s.approve(&approve_params(&s, &yours), t("11:18")).unwrap();
        let policy = reply(&mut s, "policy");
        assert_eq!(count(&s, "countdowns"), 2);
        s.connection().execute_batch(undo).unwrap();
        let mut s = Store::init(s.conn).unwrap();
        quiet(s.wake(t("11:20")).unwrap());
        quiet(s.resume(t("11:20")).unwrap());
        assert_eq!(count(&s, "actions"), 0);
        assert_eq!(count(&s, "approvals WHERE withdrawn_at IS NOT NULL"), 2);
        assert_eq!(count(&s, "countdowns"), 0);
        retired(&s, &yours);
        retired(&s, &policy);
        assert_eq!(get(&s, &pending), kept);
        assert_eq!(
            refused(s.approve(&approve_params(&s, &pending), t("11:20"))).code,
            ApiErrorCode::Unavailable
        );
        fresh(&mut s);
        assert_eq!(get(&s, &pending), kept);
        assert_eq!(
            refused(s.approve(&approve_params(&s, &yours), t("11:30"))).code,
            ApiErrorCode::Conflict
        );
        assert_eq!(count(&s, "actions"), 0);
        let decided = s
            .approve(&approve_params(&s, &pending), t("11:30"))
            .unwrap();
        assert!(matches!(&decided.effects[..], [Effect::Post { .. }]));
    }
}

#[test]
fn a_v24_store_keeps_its_authority_and_a_later_restart_never_repeats_review() {
    let mut s = world();
    set(
        &mut s,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    let card = reply(&mut s, "new");
    let before = dump(&s);
    let policy = s.autonomy().unwrap();
    s.connection().execute_batch(UNDO_V25).unwrap();
    let s = Store::init(s.conn).unwrap();
    assert_eq!(dump(&s), before);
    let mut s = Store::init(s.conn).unwrap();
    assert_eq!(policy, s.autonomy().unwrap());
    assert_eq!(count(&s, "autonomy_review"), 0);
    assert_eq!(dump(&s), before);
    assert!(matches!(
        s.wake(t("11:19")).unwrap().effects.as_slice(),
        [Effect::Post { .. }]
    ));
    assert!(matches!(
        get(&s, &card).brief.state,
        ProposalState::Sending { .. }
    ));
    quiet(s.wake(t("11:19")).unwrap());
    assert_eq!(count(&s, "actions"), 1);
}

#[test]
fn late_finals_and_manual_answers_survive_but_no_legacy_key_can_call() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v23.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    let id = bridge("slack");
    let (miss, key, call) = approved(&mut s, "miss");
    s.post_answered(
        &key,
        call,
        PostAnswer::NotDelivered("offline".into()),
        t("11:24"),
    )
    .unwrap();
    let (open, open_key, post) = approved(&mut s, "open");
    let (accepted, waiting, call) = approved(&mut s, "accepted");
    s.post_answered(
        &waiting,
        call,
        PostAnswer::Reply(ActionReply::Accepted),
        t("11:24"),
    )
    .unwrap();
    let (unknown, unsure, _) = approved(&mut s, "unknown");
    s.outcome_pushed(
        &id,
        outcome(&unsure, ActionStatus::Unknown, t("11:25")),
        t("11:25"),
    )
    .unwrap();
    let prior = get(&s, &unknown);
    let calls = count(&s, "action_calls");
    let activity = count(&s, "activity");
    s.connection().execute_batch(UNDO_V24).unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    retired(&s, &miss);
    assert_eq!(s.activity_of(std::slice::from_ref(&miss)).unwrap().len(), 1);
    assert_eq!(
        s.action_state(&key).unwrap(),
        Some(get(&s, &miss).brief.state)
    );
    let mut expected = json!(prior);
    expected["action"]["bridge_change"] = json!("upgrade_review");
    assert_eq!(json!(get(&s, &unknown)), expected);
    quiet(s.resume(t("11:25")).unwrap());
    fresh(&mut s);
    assert!(!s.action_call_current(&id, &open_key, post, true).unwrap());
    let final_answer = outcome(&open_key, ActionStatus::Succeeded, t("11:25"));
    for expected in [Pushed::Recorded, Pushed::Duplicate] {
        let (actual, out) = s
            .outcome_pushed(&id, final_answer.clone(), t("11:27"))
            .unwrap();
        assert_eq!(actual, expected);
        quiet(out);
    }
    assert!(matches!(
        get(&s, &open).brief.state,
        ProposalState::Sent { .. }
    ));
    quiet(s.wake(t("11:54")).unwrap());
    assert!(matches!(
        get(&s, &accepted).brief.state,
        ProposalState::Unknown { .. }
    ));
    let (_, out) = s
        .answer_unknown(
            &AnswerUnknown {
                id: accepted.clone(),
                posted: false,
            },
            t("11:55"),
        )
        .unwrap();
    quiet(out);
    assert_eq!(
        refused(s.approve(&approve_params(&s, &accepted), t("11:55"))).code,
        ApiErrorCode::Conflict
    );
    let (status, out) = s
        .outcome_pushed(
            &id,
            outcome(&waiting, ActionStatus::Succeeded, t("11:25")),
            t("11:56"),
        )
        .unwrap();
    assert_eq!(status, Pushed::Recorded);
    quiet(out);
    assert!(matches!(
        get(&s, &accepted).brief.state,
        ProposalState::Sent { .. }
    ));
    assert_eq!(count(&s, "activity"), activity);
    assert_eq!(count(&s, "action_calls"), calls);
    let (_, out) = s
        .outcome_pushed(
            &id,
            outcome(&unsure, ActionStatus::Failed, t("11:25")),
            t("11:57"),
        )
        .unwrap();
    quiet(out);
    s.defer(
        &DeferProposal {
            id: unknown.clone(),
            until: Defer::Time {
                at: t("12:00").into(),
            },
        },
        t("11:57"),
    )
    .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    quiet(s.wake(t("12:00")).unwrap());
    retired(&s, &unknown);
    let refusal = refused(s.restore(
        &RestoreProposal {
            id: unknown.clone(),
        },
        t("12:00"),
    ));
    assert_eq!(refusal.code, ApiErrorCode::Conflict);
    assert_eq!(refusal.bridge_change(), Some(&BridgeChange::UpgradeReview));
    assert_eq!(refusal.details.conflicts[0].id, unknown);
    assert_eq!(count(&s, "actions"), 4);
    assert_eq!(count(&s, "action_calls"), calls);
    assert_eq!(count(&s, "approvals"), 4);
}

#[test]
fn a_renewed_override_needs_new_scope_evidence() {
    let mut s = world();
    dana_under(&mut s, "c");
    set(&mut s, "slack", "message.reply", Some("c"), Level::Auto).unwrap();
    s.connection().execute_batch(UNDO_V24).unwrap();
    let mut s = Store::init(s.conn).unwrap();
    fresh(&mut s);
    decide(
        &mut s,
        AutonomyChange::Set {
            bridge: bridge("slack"),
            kind: kind("message.reply"),
            scope: Some(scope("c")),
            level: Level::Auto,
            confirmed: true,
        },
    );
    let mut s = Store::init(s.conn).unwrap();
    let pending = reply(&mut s, "before");
    assert_eq!(get(&s, &pending).brief.state, ProposalState::Pending);
    dana_under(&mut s, "c");
    let new = reply(&mut s, "after");
    assert!(matches!(
        get(&s, &new).brief.state,
        ProposalState::Sending { .. }
    ));
    assert_eq!(count(&s, "actions"), 1);
}

#[test]
fn a_reserved_key_and_a_deferred_failure_cannot_revive() {
    use armageddon_proto::local_api::proposals::SendStep;
    use armageddon_proto::local_api::{Approval, Approver};
    let mut s = world();
    let id = bridge("slack");
    let (failed, key, _) = approved(&mut s, "late");
    s.outcome_pushed(
        &id,
        outcome(&key, ActionStatus::Failed, t("11:24")),
        t("11:25"),
    )
    .unwrap();
    s.defer(
        &DeferProposal {
            id: failed.clone(),
            until: Defer::Time {
                at: t("12:30").into(),
            },
        },
        t("11:26"),
    )
    .unwrap();
    let reserved = reply(&mut s, "reserved");
    let approval = Approval {
        by: Approver::You,
        revision: 1,
        at: t("11:24").into(),
        deadline: t("11:39").into(),
        idempotency_key: "act_01JFK000000000000000000077".parse().unwrap(),
    };
    let key = approval.idempotency_key.clone();
    s.connection()
        .execute(
            "INSERT INTO approvals (idempotency_key,proposal_id,revision,by,at,deadline)
        VALUES (?1,?2,1,'you',?3,?4)",
            rusqlite::params![
                key.as_str(),
                reserved.as_str(),
                ns(approval.at).unwrap(),
                ns(approval.deadline).unwrap()
            ],
        )
        .unwrap();
    s.connection().execute("INSERT INTO actions (idempotency_key,proposal_id,revision,bridge_id,body,state,reserved_at)
        SELECT idempotency_key,proposal_id,revision,'slack',x'7b7d','reserved',at FROM approvals
        WHERE idempotency_key=?1",[key.as_str()]).unwrap();
    force(
        &mut s,
        &reserved,
        &ProposalState::Sending {
            approval,
            step: SendStep::Reserved,
        },
        t("11:24"),
    );
    s.connection().execute_batch(UNDO_V24).unwrap();
    let mut s = Store::init(s.conn).unwrap();
    fresh(&mut s);
    quiet(s.resume(t("11:27")).unwrap());
    quiet(s.wake(t("12:30")).unwrap());
    for card in [reserved, failed] {
        retired(&s, &card);
        let params = edit_params(&s, &card, get(&s, &card).action.unwrap().payload);
        assert_eq!(
            refused(s.edit_and_approve(&params, &Accept, t("12:30"))).code,
            ApiErrorCode::Conflict
        );
    }
    assert_eq!(count(&s, "actions"), 2);
    assert_eq!(count(&s, "action_calls"), 1);
    assert!(matches!(
        s.action_state(&key).unwrap(),
        Some(ProposalState::Withdrawn {
            bridge_change: Some(BridgeChange::UpgradeReview),
            ..
        })
    ));
}

#[test]
fn interrupted_upgrade_leaves_v23_intact_for_retry() {
    let mut s = world();
    set(
        &mut s,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 20 },
    )
    .unwrap();
    let card = reply(&mut s, "rollback");
    s.connection().execute_batch(UNDO_V24).unwrap();
    let before = dump(&s);
    let declarations = s.hellos().unwrap();
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_review BEFORE DELETE ON countdowns
         BEGIN SELECT RAISE(ABORT, 'review interrupted'); END;",
        )
        .unwrap();
    assert!(crate::store::migrate(&mut s.conn, Store::known_version()).is_err());
    assert_eq!(s.schema_version().unwrap(), 23);
    assert_eq!(s.hellos().unwrap(), declarations);
    assert_eq!(dump(&s), before);
    s.connection()
        .execute_batch("DROP TRIGGER reject_review")
        .unwrap();
    let mut s = Store::init(s.conn).unwrap();
    retired(&s, &card);
    fresh(&mut s);
    assert_eq!(count(&s, "autonomy_review WHERE pending=1"), 1);
    assert_eq!(count(&s, "actions"), 0);
}
