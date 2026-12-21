//! Every call against every state (the PLAN's table), as proto's `proposals` docs state the
//! rules: the outcome, or the exact refusal, and that a refusal writes nothing. The proposal in
//! `counting_down` is a real countdown, its kind at *Countdown*; every other at *Ask*.

use armageddon_proto::local_api::autonomy::{ApplyAutonomy, AutonomyChange, Level};
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, ApproveGroup, CancelCountdown, CheckedBy, ConfirmedBy, Defer, DeferProposal,
    DismissProposal, RejectProposal, RestoreProposal, RuleTitle, SaveDraft, SendFeedback, SendStep,
};
use armageddon_proto::local_api::{
    ApiErrorCode, Approval, Approver, ProposalConflict, ProposalId, ProposalState, RuleId,
    StateName,
};
use armageddon_proto::{PreconditionName, Ref, Timestamp};
use serde_json::{Value, json};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Approve,
    Edit,
    Group,
    DraftSome,
    DraftNone,
    Defer,
    Reject,
    Dismiss,
    Restore,
    Feedback,
    Cancel,
    Accept,
}

const CALLS: [Call; 12] = [
    Call::Approve,
    Call::Edit,
    Call::Group,
    Call::DraftSome,
    Call::DraftNone,
    Call::Defer,
    Call::Reject,
    Call::Dismiss,
    Call::Restore,
    Call::Feedback,
    Call::Cancel,
    Call::Accept,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    /// Answered, now in this state.
    To(StateName),
    /// Answered; the state stays.
    Same,
    /// `conflict` naming the proposal, its revision and its state.
    Conflict,
    /// `invalid_params` at `id` (`items[0].id` in a group): a suggestion.
    Suggestion,
}

use Expect::{Conflict as C, Same, Suggestion as S, To};

/// An action's row of the table, by its state: approve, edit_and_approve, approve_group,
/// save_draft with a payload, save_draft without, defer, reject, dismiss, restore, feedback,
/// cancel_countdown, and `suggestions.accept`, which an action refuses at `id`.
fn action_row(state: StateName) -> [Expect; 12] {
    let [a, b, c, d, e, f, g, h, i, j] = action_row_10(state);
    let cancel = if state == StateName::CountingDown {
        To(StateName::Pending)
    } else {
        C
    };
    [a, b, c, d, e, f, g, h, i, j, cancel, S]
}

fn action_row_10(state: StateName) -> [Expect; 10] {
    use StateName::*;
    let send = To(Sending);
    match state {
        Pending => [
            send,
            send,
            send,
            Same,
            Same,
            To(Deferred),
            To(Rejected),
            To(Dismissed),
            C,
            Same,
        ],
        Failed | Expired => [
            send,
            send,
            send,
            Same,
            Same,
            To(Deferred),
            To(Rejected),
            To(Dismissed),
            C,
            Same,
        ],
        // Approve sends at once; an edit is approved as from pending, its kind at Countdown; a
        // draft withdraws the countdown.
        CountingDown => [
            send,
            To(CountingDown),
            send,
            To(Pending),
            Same,
            C,
            C,
            C,
            C,
            Same,
        ],
        Sending | Sent | Unknown => [C, C, C, C, Same, C, C, C, C, Same],
        NotSent | Stale => [
            C,
            C,
            C,
            C,
            Same,
            To(Deferred),
            To(Rejected),
            To(Dismissed),
            C,
            Same,
        ],
        Deferred => [
            C,
            C,
            C,
            C,
            Same,
            To(Deferred),
            To(Rejected),
            To(Dismissed),
            To(Pending),
            Same,
        ],
        Hidden => [
            C,
            C,
            C,
            C,
            Same,
            C,
            To(Rejected),
            To(Dismissed),
            To(Pending),
            Same,
        ],
        Rejected | Dismissed => [C, C, C, C, Same, C, C, C, To(Pending), Same],
        Accepted | Withdrawn => panic!("only a suggestion is accepted or withdrawn"),
    }
}

/// A suggestion's row: nothing approves it, drafts it or rejects it, it never counts down, and
/// it is accepted from pending only.
fn suggestion_row(state: StateName) -> [Expect; 12] {
    let [a, b, c, d, e, f, g, h, i, j] = suggestion_row_10(state);
    let accept = if state == StateName::Pending {
        To(StateName::Accepted)
    } else {
        C
    };
    [a, b, c, d, e, f, g, h, i, j, C, accept]
}

fn suggestion_row_10(state: StateName) -> [Expect; 10] {
    use StateName::*;
    match state {
        Pending => [S, S, S, S, S, To(Deferred), S, To(Dismissed), C, Same],
        Deferred => [
            S,
            S,
            S,
            S,
            S,
            To(Deferred),
            S,
            To(Dismissed),
            To(Pending),
            Same,
        ],
        Hidden => [S, S, S, S, S, C, S, To(Dismissed), To(Pending), Same],
        Dismissed => [S, S, S, S, S, C, S, C, To(Pending), Same],
        Accepted | Withdrawn => [S, S, S, S, S, C, S, C, C, Same],
        other => panic!("a suggestion is never {other:?}"),
    }
}

const ACTION_STATES: [StateName; 13] = [
    StateName::Pending,
    StateName::CountingDown,
    StateName::Sending,
    StateName::Sent,
    StateName::Failed,
    StateName::NotSent,
    StateName::Unknown,
    StateName::Expired,
    StateName::Stale,
    StateName::Deferred,
    StateName::Hidden,
    StateName::Rejected,
    StateName::Dismissed,
];

const SUGGESTION_STATES: [StateName; 6] = [
    StateName::Pending,
    StateName::Deferred,
    StateName::Hidden,
    StateName::Dismissed,
    StateName::Accepted,
    StateName::Withdrawn,
];

fn at(hm: &str) -> Timestamp {
    t(hm).into()
}

/// `name` as a state, with `approval` where it has one.
fn state(name: StateName, approval: Option<&Approval>) -> ProposalState {
    let approval = || approval.cloned().expect("an approval");
    match name {
        StateName::Pending => ProposalState::Pending,
        StateName::CountingDown => ProposalState::CountingDown {
            approval: approval(),
            sends_at: at("11:21"),
        },
        StateName::Sending => ProposalState::Sending {
            approval: approval(),
            step: SendStep::Sent,
        },
        StateName::Sent => ProposalState::Sent {
            approval: approval(),
            at: at("11:21"),
            receipt: None,
            confirmed: ConfirmedBy::Bridge,
        },
        StateName::Failed => ProposalState::Failed {
            approval: approval(),
            at: at("11:21"),
            error: None,
            confirmed: ConfirmedBy::Bridge,
        },
        StateName::NotSent => ProposalState::NotSent {
            approval: approval(),
            at: at("11:21"),
            precondition: PreconditionName::try_from("not_replied_since").unwrap(),
            found: None,
            by: CheckedBy::Daemon,
            changed_at: None,
        },
        StateName::Unknown => ProposalState::Unknown {
            approval: approval(),
            since: at("11:21"),
            reason: None,
        },
        StateName::Expired => ProposalState::Expired {
            approval: approval(),
            at: at("11:21"),
        },
        StateName::Stale => ProposalState::Stale {
            since: at("11:21"),
            changed: Ref::try_from("slack:msg:C0123:1734259200.000100").unwrap(),
        },
        StateName::Deferred => ProposalState::Deferred {
            until: Defer::Time { at: at("15:00") },
        },
        StateName::Hidden => ProposalState::Hidden {
            rule: RuleTitle {
                id: RuleId::try_from("rule_01JFR000000000000000000001").unwrap(),
                name: "Naming-only review findings".into(),
            },
        },
        StateName::Rejected => ProposalState::Rejected {
            at: at("11:21"),
            reason: None,
        },
        StateName::Dismissed => ProposalState::Dismissed { at: at("11:21") },
        StateName::Accepted => ProposalState::Accepted {
            at: at("11:21"),
            workstream: None,
        },
        StateName::Withdrawn => ProposalState::Withdrawn {
            bridge_change: None,
            at: at("11:21"),
        },
    }
}

/// A store with Dana's reply in `name`: approved first (so its approval and key exist) when the
/// state carries one.
fn action_in(name: StateName) -> (Store, ProposalId, Option<Approval>) {
    let mut store = world();
    if name == StateName::CountingDown {
        // Proposed at 11:18, it would send at 11:20; the calls come at 11:30, before a wake.
        countdown_level(&mut store, 120);
        let id = reply(&mut store, "table");
        let ProposalState::CountingDown { approval, .. } = get(&store, &id).brief.state else {
            panic!("not counting down")
        };
        return (store, id, Some(approval));
    }
    let id = reply(&mut store, "table");
    let approval = if matches!(
        name,
        StateName::Sending
            | StateName::Sent
            | StateName::Failed
            | StateName::NotSent
            | StateName::Unknown
            | StateName::Expired
    ) {
        let params = approve_params(&store, &id);
        let approved = store.approve(&params, t("11:20")).unwrap();
        let ProposalState::Sending { approval, .. } = approved.answer.state else {
            panic!("{:?}", approved.answer.state)
        };
        Some(approval)
    } else {
        None
    };
    force(&mut store, &id, &state(name, approval.as_ref()), t("11:21"));
    (store, id, approval)
}

/// Slack's `message.reply` at a countdown of `seconds`.
pub(super) fn countdown_level(store: &mut Store, seconds: u32) {
    let rev = store.autonomy().unwrap().revision.unwrap();
    store
        .apply_autonomy(
            &ApplyAutonomy {
                revision: rev,
                change: AutonomyChange::Set {
                    bridge: bridge("slack"),
                    kind: ActionKind::try_from("message.reply").unwrap(),
                    scope: None,
                    level: Level::Countdown { seconds },
                    confirmed: false,
                },
            },
            t("11:00"),
        )
        .unwrap();
}

fn suggestion_in(name: StateName) -> (Store, ProposalId) {
    let mut store = world();
    let id = suggestion(&mut store, 1);
    force(&mut store, &id, &state(name, None), t("11:21"));
    (store, id)
}

/// Makes `call` on `id`, as the app would, with the current revision and its hash.
fn run(store: &mut Store, id: &ProposalId, call: Call) -> Result<Option<StateName>, CallError> {
    let now = t("11:30");
    let current = || {
        let proposal = get(store, id);
        match &proposal.brief.what {
            What::Action(brief) => (brief.revision, proposal.action.unwrap().payload_hash),
            What::Suggestion(_) => (
                1,
                PayloadHash::of("x", &json!({}), &Default::default()).unwrap(),
            ),
        }
    };
    let (revision, payload_hash) = current();
    let approve = Approve {
        id: id.clone(),
        revision,
        payload_hash,
    };
    let edited = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "On it now."});
    let brief = match call {
        Call::Approve => store.approve(&approve, now)?.answer,
        Call::Edit => {
            let params = match &get(store, id).brief.what {
                What::Action(_) => edit_params(store, id, edited),
                What::Suggestion(_) => EditAndApprove {
                    id: id.clone(),
                    base_revision: 1,
                    payload: edited,
                    payload_hash,
                },
            };
            store.edit_and_approve(&params, &Accept, now)?.answer
        }
        Call::Group => {
            let mut rows = store
                .approve_group(
                    &ApproveGroup {
                        items: vec![approve],
                    },
                    now,
                )?
                .answer
                .rows;
            rows.remove(0)
        }
        Call::DraftSome | Call::DraftNone => store.save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: revision,
                payload: (call == Call::DraftSome).then_some(edited),
            },
            now,
        )?,
        Call::Defer => {
            store
                .defer(
                    &DeferProposal {
                        id: id.clone(),
                        until: Defer::Time { at: at("16:00") },
                    },
                    now,
                )?
                .0
        }
        Call::Reject => store.reject(
            &RejectProposal {
                id: id.clone(),
                reason: Some("Already answered in a DM.".into()),
            },
            now,
        )?,
        Call::Dismiss => store.dismiss(&DismissProposal { id: id.clone() }, now)?,
        Call::Restore => store.restore(&RestoreProposal { id: id.clone() }, now)?,
        Call::Feedback => {
            store.feedback(
                &SendFeedback {
                    id: id.clone(),
                    not_like_this: true,
                    text: Some("Too chatty".into()),
                },
                now,
            )?;
            return Ok(None);
        }
        Call::Cancel => store.cancel_countdown(&CancelCountdown { id: id.clone() }, now)?,
        Call::Accept => {
            store
                .accept_suggestion(&AcceptSuggestion { id: id.clone() }, now)?
                .0
        }
    };
    assert_eq!(
        brief.needs_you,
        brief.state.needs_you(),
        "needs_you is the state's"
    );
    Ok(Some(brief.state.name()))
}

/// The JSON's shape: every value replaced by its type, so two states compare by form.
fn shape(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), shape(v))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(shape).collect()),
        Value::String(_) => json!("string"),
        Value::Number(_) => json!("number"),
        Value::Bool(_) => json!("bool"),
        Value::Null => Value::Null,
    }
}

/// A state as stored is exactly proto's form: the fixture's state of that name, same keys and
/// types, and its tag.
fn assert_fixture_form(store: &Store, id: &ProposalId) {
    let stored: String = store
        .connection()
        .query_row(
            "SELECT state FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    let fixture = fixture_states()
        .into_iter()
        .map(|b| serde_json::to_value(b.state).unwrap())
        .find(|s| s["state"] == stored["state"])
        .unwrap();
    assert_eq!(stored["state"], fixture["state"]);
    assert_eq!(
        shape(&stored)
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>()),
        shape(&fixture)
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>()),
        "{stored} against {fixture}"
    );
    for key in ["approval", "until"] {
        assert_eq!(
            shape(&stored[key]),
            shape(&fixture[key]),
            "{key}: {stored} against {fixture}"
        );
    }
}

fn check(
    mut store: Store,
    id: &ProposalId,
    from: StateName,
    call: Call,
    expect: Expect,
    old: Option<&Approval>,
) {
    let case = format!("{from:?} × {call:?}");
    let before = dump(&store);
    let approvals = count(&store, "approvals");
    let actions = count(&store, "actions");
    let activity = count(&store, "activity");
    let revisions = count(&store, "revisions");
    let result = run(&mut store, id, call);
    match expect {
        To(name) => {
            assert_eq!(
                result.as_ref().ok(),
                Some(&Some(name)),
                "{case}: {result:?}"
            );
            assert_fixture_form(&store, id);
            let approving = matches!(call, Call::Approve | Call::Edit | Call::Group);
            let sending = name == StateName::Sending;
            let decided = sending
                || matches!(
                    call,
                    Call::Defer | Call::Reject | Call::Dismiss | Call::Accept
                );
            assert_eq!(
                count(&store, "approvals"),
                approvals + i64::from(approving),
                "{case}"
            );
            assert_eq!(
                count(&store, "actions"),
                actions + i64::from(sending),
                "{case}"
            );
            assert_eq!(
                count(&store, "countdowns"),
                i64::from(name == StateName::CountingDown),
                "{case}: the live countdowns"
            );
            if from == StateName::CountingDown {
                let old = old.expect("the countdown's approval");
                let withdrawn: Option<i64> = store
                    .connection()
                    .query_row(
                        "SELECT withdrawn_at FROM approvals WHERE idempotency_key = ?1",
                        [old.idempotency_key.as_str()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(withdrawn.is_some(), "{case}: the countdown is withdrawn");
            }
            let is_suggestion = matches!(get(&store, id).brief.what, What::Suggestion(_));
            let expected_activity = if is_suggestion && decided {
                activity + if call == Call::Accept { 2 } else { 1 }
            } else {
                activity
            };
            assert_eq!(count(&store, "activity"), expected_activity, "{case}");
            assert_eq!(
                count(&store, "revisions"),
                revisions + i64::from(call == Call::Edit),
                "{case}"
            );
            if name == StateName::CountingDown {
                let ProposalState::CountingDown { approval, .. } = get(&store, id).brief.state
                else {
                    panic!("unexpected")
                };
                assert_eq!(approval.by, Approver::You, "{case}");
                assert_eq!(approval.revision, 2, "{case}: the new revision's");
            }
            if sending {
                let ProposalState::Sending { approval, step } = get(&store, id).brief.state else {
                    panic!("unexpected")
                };
                assert_eq!(step, SendStep::Sent, "{case}: its first Post recorded");
                assert_eq!(approval.by, Approver::You, "{case}");
                if let Some(old) = old {
                    assert_ne!(
                        approval.idempotency_key, old.idempotency_key,
                        "{case}: a new key"
                    );
                }
            }
        }
        Same => {
            let state = get(&store, id).brief.state.name();
            assert!(result.is_ok(), "{case}: {result:?}");
            assert_eq!(state, from, "{case}");
            assert_eq!(count(&store, "activity"), activity, "{case}");
            assert_eq!(count(&store, "approvals"), approvals, "{case}");
        }
        C => {
            let error = refused(result);
            assert_eq!(error.code, ApiErrorCode::Conflict, "{case}: {error:?}");
            let revision = match &get(&store, id).brief.what {
                What::Action(a) => Some(a.revision),
                What::Suggestion(_) => None,
            };
            assert_eq!(
                error.details.conflicts,
                [ProposalConflict {
                    id: id.clone(),
                    revision,
                    state: from
                }],
                "{case}"
            );
            assert_eq!(dump(&store), before, "{case}: a refusal writes nothing");
        }
        S => {
            let path = if call == Call::Group {
                "items[0].id"
            } else {
                "id"
            };
            let error = refused(result);
            assert_eq!(error.code, ApiErrorCode::InvalidParams, "{case}: {error:?}");
            assert_eq!(error.details.path.as_deref(), Some(path), "{case}");
            assert_eq!(dump(&store), before, "{case}: a refusal writes nothing");
        }
    }
}

#[test]
fn every_call_in_every_state_of_an_action() {
    for from in ACTION_STATES {
        for (call, expect) in CALLS.into_iter().zip(action_row(from)) {
            let (store, id, approval) = action_in(from);
            check(store, &id, from, call, expect, approval.as_ref());
        }
    }
}

#[test]
fn every_call_in_every_state_of_a_suggestion() {
    for from in SUGGESTION_STATES {
        for (call, expect) in CALLS.into_iter().zip(suggestion_row(from)) {
            let (store, id) = suggestion_in(from);
            check(store, &id, from, call, expect, None);
        }
    }
}

/// An unknown id is `not_found` for every call.
#[test]
fn every_call_on_an_unknown_id_is_not_found() {
    let mut store = world();
    let id = ProposalId::try_from("prop_01JFP000000000000000000099").unwrap();
    let before = dump(&store);
    for call in CALLS {
        let error = refused(run_unknown(&mut store, &id, call));
        assert_eq!(error.code, ApiErrorCode::NotFound, "{call:?}");
    }
    assert_eq!(dump(&store), before);
}

fn run_unknown(store: &mut Store, id: &ProposalId, call: Call) -> Result<(), CallError> {
    let now = t("11:30");
    let hash = PayloadHash::of("x", &json!({}), &Default::default()).unwrap();
    let approve = Approve {
        id: id.clone(),
        revision: 1,
        payload_hash: hash,
    };
    match call {
        Call::Approve => store.approve(&approve, now).map(drop),
        Call::Edit => store
            .edit_and_approve(
                &EditAndApprove {
                    id: id.clone(),
                    base_revision: 1,
                    payload: json!({}),
                    payload_hash: hash,
                },
                &Accept,
                now,
            )
            .map(drop),
        Call::Group => store
            .approve_group(
                &ApproveGroup {
                    items: vec![approve],
                },
                now,
            )
            .map(drop),
        Call::DraftSome | Call::DraftNone => store
            .save_draft(
                &SaveDraft {
                    id: id.clone(),
                    base_revision: 1,
                    payload: (call == Call::DraftSome).then(|| json!({})),
                },
                now,
            )
            .map(drop),
        Call::Defer => store
            .defer(
                &DeferProposal {
                    id: id.clone(),
                    until: Defer::Time { at: at("16:00") },
                },
                now,
            )
            .map(drop),
        Call::Reject => store
            .reject(
                &RejectProposal {
                    id: id.clone(),
                    reason: None,
                },
                now,
            )
            .map(drop),
        Call::Dismiss => store
            .dismiss(&DismissProposal { id: id.clone() }, now)
            .map(drop),
        Call::Restore => store
            .restore(&RestoreProposal { id: id.clone() }, now)
            .map(drop),
        Call::Feedback => store.feedback(
            &SendFeedback {
                id: id.clone(),
                not_like_this: false,
                text: None,
            },
            now,
        ),
        Call::Cancel => store
            .cancel_countdown(&CancelCountdown { id: id.clone() }, now)
            .map(drop),
        Call::Accept => store
            .accept_suggestion(&AcceptSuggestion { id: id.clone() }, now)
            .map(drop),
    }
}

/// Approve with a stale revision or another hash is `conflict` naming the current revision, in
/// every state that otherwise takes it.
#[test]
fn approving_another_revision_or_hash_is_a_conflict() {
    for from in [
        StateName::Pending,
        StateName::CountingDown,
        StateName::Failed,
        StateName::Expired,
    ] {
        for wrong in ["revision", "hash"] {
            let (mut store, id, _) = action_in(from);
            let mut params = approve_params(&store, &id);
            match wrong {
                "revision" => params.revision += 1,
                _ => {
                    params.payload_hash =
                        PayloadHash::of("x", &json!({}), &Default::default()).unwrap()
                }
            }
            let before = dump(&store);
            let error = refused(store.approve(&params, t("11:30")));
            assert_eq!(error.code, ApiErrorCode::Conflict, "{from:?} {wrong}");
            assert_eq!(
                error.details.conflicts,
                [ProposalConflict {
                    id: id.clone(),
                    revision: Some(1),
                    state: from
                }]
            );
            assert_eq!(dump(&store), before);
        }
    }
}

/// The person's texts over their bounds are refused at their paths, before anything is read.
#[test]
fn the_persons_texts_over_their_bounds_are_refused() {
    let (mut store, id, _) = action_in(StateName::Pending);
    let before = dump(&store);
    assert_invalid_at(
        store.reject(
            &RejectProposal {
                id: id.clone(),
                reason: Some("x".repeat(501)),
            },
            t("11:30"),
        ),
        "reason",
    );
    assert_invalid_at(
        store.feedback(
            &SendFeedback {
                id: id.clone(),
                not_like_this: false,
                text: Some("x".repeat(2001)),
            },
            t("11:30"),
        ),
        "text",
    );
    assert_eq!(dump(&store), before);
}

/// A draft never changes the revision or its hash, a retry's key is new, and the old approval
/// and action stay as they were.
#[test]
fn a_draft_changes_nothing_approved_and_a_retry_keeps_the_old_key() {
    let (mut store, id, old) = action_in(StateName::Failed);
    let old = old.unwrap();
    let hash = approve_params(&store, &id).payload_hash;
    let draft = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "draft"});
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(draft.clone()),
            },
            t("11:25"),
        )
        .unwrap();
    let proposal = get(&store, &id);
    let detail = proposal.action.unwrap();
    assert_eq!(detail.payload_hash, hash);
    assert_eq!(detail.draft.unwrap().payload, draft);
    let approved = store
        .approve(&approve_params(&store, &id), t("11:30"))
        .unwrap();
    let crate::effects::Effect::Post { key, .. } = &approved.effects[0] else {
        panic!("no Post")
    };
    assert_ne!(*key, old.idempotency_key);
    assert!(
        get(&store, &id).action.unwrap().draft.is_none(),
        "approving ends the draft"
    );
    let keys: Vec<String> = {
        let conn = store.connection();
        let mut stmt = conn
            .prepare("SELECT idempotency_key FROM actions ORDER BY reserved_at")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        keys,
        [
            old.idempotency_key.as_str().to_owned(),
            key.as_str().to_owned()
        ]
    );
}
