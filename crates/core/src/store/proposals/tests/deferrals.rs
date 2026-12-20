//! The Ask panel's local command is independent of assistant sessions and approvals.
use super::*;
use crate::effects::{Effect, Executed};
use armageddon_proto::local_api::attention::StartFocus;
use armageddon_proto::local_api::proposals::{
    Defer, DeferProposal, DeferSuggestions, DeferralStatus, DismissProposal, GetSuggestionDeferral,
    MAX_GROUP, RestoreProposal, Suggestion, SuggestionPreview, SuggestionReceipt, UndoDefer,
};
use jiff::tz::TimeZone;
use std::sync::{Arc, Barrier};

const UTC: TimeZone = TimeZone::UTC;

fn at(s: &str) -> jiff::Timestamp {
    s.parse().unwrap()
}

fn monday() -> jiff::Timestamp {
    at("2026-12-21T09:00:00Z")
}

fn preview(store: &Store) -> SuggestionPreview {
    store.preview_defer_suggestions(t("11:20"), &UTC).unwrap()
}

fn apply(p: &SuggestionPreview, key: &str) -> DeferSuggestions {
    DeferSuggestions {
        key: key.try_into().unwrap(),
        revision: p.revision.clone(),
        until: p.until,
    }
}

fn undo(r: &SuggestionReceipt) -> UndoDefer {
    UndoDefer { id: r.id.clone() }
}

fn read(
    store: &Store,
    which: Option<&SuggestionReceipt>,
    now: jiff::Timestamp,
) -> Option<SuggestionReceipt> {
    store
        .suggestion_deferral(
            &GetSuggestionDeferral {
                id: which.map(|r| r.id.clone()),
                key: None,
            },
            now,
        )
        .unwrap()
}

fn assert_private(store: &Store) {
    for table in [
        "approvals",
        "actions",
        "requests",
        "agent_sessions",
        "agent_runs",
        "assistant_panel",
        "assistant_receipts",
        "agent_asks",
        "watches",
        "countdowns",
    ] {
        assert_eq!(count(store, table), 0, "{table}");
    }
}

#[test]
fn v28_migration_and_first_command_keep_the_original_group_and_undo_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("suggestions.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    // Seeded before the schema goes back: today's propose/defer read V49+/V59 columns.
    let action = reply(&mut store, "leave-this");
    let untouched = get(&store, &action);
    let a = suggestion(&mut store, 1);
    let b = suggestion(&mut store, 2);
    let old = suggestion(&mut store, 3);
    store
        .defer(
            &DeferProposal {
                id: old.clone(),
                until: Defer::Time {
                    at: monday().into(),
                },
            },
            t("11:00"),
        )
        .unwrap();
    let prior = get(&store, &old);
    store
        .connection()
        .execute_batch(super::wire_migration::UNDO_V29)
        .unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    assert!(read(&store, None, t("11:20")).is_none());
    let p = preview(&store);
    assert_eq!(p.items.iter().map(|i| &i.id).collect::<Vec<_>>(), [&b, &a]);
    assert_eq!(p.until, monday().into());
    let cmd = apply(&p, "one");
    let before = count(&store, "activity");
    let (receipt, out) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
    assert_eq!(receipt.items, p.items);
    assert_eq!(receipt.status, DeferralStatus::Active);
    assert_eq!(receipt.at, t("11:20").into());
    assert_eq!(receipt.until, p.until);
    assert_eq!(out.activity.len(), 2);
    assert_eq!(out.effects, [Effect::WakeAt { at: p.until }]);
    assert!(out.changed.is_empty() && out.watches.is_empty());
    assert_eq!(count(&store, "activity"), before + 2);
    assert_eq!(store.next_wake().unwrap(), Some(p.until));
    assert!(preview(&store).items.is_empty());
    assert_private(&store);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(read(&store, None, t("11:21")).as_ref(), Some(&receipt));
    let later = suggestion(&mut store, 4);
    let later_before = get(&store, &later);
    let changes = store.connection().total_changes();
    assert_eq!(
        store
            .defer_suggestions(&cmd, t("11:21"), &TimeZone::fixed(jiff::tz::offset(9)))
            .unwrap(),
        (receipt.clone(), Executed::default())
    );
    let mut changed = cmd.clone();
    changed.until = t("11:22").into();
    assert_eq!(
        refused(store.defer_suggestions(&changed, t("11:21"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(store.connection().total_changes(), changes);
    let (undone, out) = store.undo_defer(&undo(&receipt), t("11:22")).unwrap();
    assert_eq!(undone.status, DeferralStatus::Undone);
    assert_eq!(out.returned, [b.clone(), a.clone()]);
    assert!(out.effects.is_empty() && out.activity.is_empty());
    for id in [&a, &b] {
        assert_eq!(get(&store, id).brief.state, ProposalState::Pending);
    }
    assert_eq!(get(&store, &action), untouched);
    assert_eq!(get(&store, &later), later_before);
    assert_eq!(get(&store, &old), prior);
    assert_eq!(count(&store, "activity"), before + 2);
    let changes = store.connection().total_changes();
    assert_eq!(
        store.undo_defer(&undo(&receipt), t("11:22")).unwrap(),
        (undone.clone(), Executed::default())
    );
    assert_eq!(
        store.defer_suggestions(&cmd, monday(), &UTC).unwrap(),
        (undone.clone(), Executed::default())
    );
    assert_eq!(read(&store, Some(&receipt), monday()), Some(undone));
    assert_eq!(store.connection().total_changes(), changes);
    assert_private(&store);
}

#[test]
fn the_complete_set_is_bounded_and_the_revision_sees_more_than_the_labels() {
    let mut store = blank();
    let none = preview(&store);
    assert!(none.items.is_empty() && !none.too_many);
    assert!(
        store
            .defer_suggestions(&apply(&none, "zero"), t("11:20"), &UTC)
            .is_err()
    );
    let id = suggestion(&mut store, 1);
    let first = preview(&store);
    store.connection().execute("UPDATE proposals SET suggestion=json_set(suggestion,'$.goal','private goal','$.links',json('[\"jira:issue:PAY-57\"]')) WHERE id=?1",[id.as_str()]).unwrap();
    let changed = preview(&store);
    assert_eq!(first.items, changed.items);
    assert_ne!(first.revision, changed.revision);
    assert!(
        matches!(&changed.items[0].suggestion,Suggestion::WorkstreamStart{goal:None,links,..} if links.is_empty())
    );
    assert_eq!(
        refused(store.defer_suggestions(&apply(&first, "changed"), t("11:20"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    for n in 2..=MAX_GROUP as u32 {
        suggestion(&mut store, n);
    }
    let full = preview(&store);
    assert_eq!(full.items.len(), MAX_GROUP);
    assert!(!full.too_many);
    let extra = suggestion(&mut store, 51);
    let overflow = preview(&store);
    assert!(overflow.too_many && overflow.items.is_empty());
    let changes = store.connection().total_changes();
    for p in [full, overflow] {
        assert!(
            store
                .defer_suggestions(&apply(&p, "cannot"), t("11:20"), &UTC)
                .is_err()
        );
    }
    assert_eq!(store.connection().total_changes(), changes);
    store
        .dismiss(&DismissProposal { id: extra }, t("11:20"))
        .unwrap();
    let cmd = apply(&preview(&store), "fifty");
    let (receipt, out) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
    assert_eq!(receipt.items.len(), MAX_GROUP);
    assert_eq!(out.activity.len(), MAX_GROUP);
    assert_eq!(
        store
            .undo_defer(&undo(&receipt), t("11:20"))
            .unwrap()
            .1
            .returned
            .len(),
        MAX_GROUP
    );
    assert_private(&store);
}

#[test]
fn focus_includes_held_rows_but_invalidates_an_obsolete_review() {
    let mut store = blank();
    let hidden = suggestion(&mut store, 1);
    let visible = suggestion(&mut store, 2);
    store
        .dismiss(&DismissProposal { id: hidden.clone() }, t("11:10"))
        .unwrap();
    let before = preview(&store);
    assert_eq!(before.items.len(), 1);
    assert!(!before.items[0].held);
    store
        .start_focus(&StartFocus { minutes: Some(30) }, t("11:15"), &UTC)
        .unwrap();
    let held = preview(&store);
    assert_eq!(held.items[0].id, visible);
    assert!(held.items[0].held);
    assert_eq!(
        refused(store.defer_suggestions(&apply(&before, "focus"), t("11:20"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    store
        .start_focus(&StartFocus { minutes: Some(60) }, t("11:16"), &UTC)
        .unwrap();
    assert_eq!(
        refused(store.defer_suggestions(&apply(&held, "replaced"), t("11:20"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    let active = preview(&store);
    let (r, _) = store
        .defer_suggestions(&apply(&active, "again"), t("11:20"), &UTC)
        .unwrap();
    assert_eq!(
        store
            .inbox_in(t("11:20"), &UTC)
            .unwrap()
            .summary
            .focus
            .unwrap()
            .held,
        0
    );
    store.undo_defer(&undo(&r), t("11:21")).unwrap();
    assert_eq!(
        store
            .inbox_in(t("11:21"), &UTC)
            .unwrap()
            .summary
            .focus
            .unwrap()
            .held,
        1
    );
    let again = preview(&store);
    store.stop_focus().unwrap();
    assert_eq!(
        refused(store.defer_suggestions(&apply(&again, "ended"), t("11:22"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    assert!(matches!(
        get(&store, &hidden).brief.state,
        ProposalState::Dismissed { .. }
    ));
}

#[test]
fn the_local_monday_is_reviewed_across_dst_then_frozen_even_after_travel() {
    let mut store = blank();
    suggestion(&mut store, 1);
    let ny = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    let start = at("2026-03-07T23:00:00Z");
    let p = store.preview_defer_suggestions(start, &ny).unwrap();
    assert_eq!(p.until, at("2026-03-09T13:00:00Z").into());
    let cmd = apply(&p, "dst");
    assert_eq!(
        refused(store.defer_suggestions(&cmd, start, &UTC)).code,
        ApiErrorCode::Conflict
    );
    let local_monday = at("2026-03-09T05:00:00Z");
    assert_eq!(
        refused(store.defer_suggestions(&cmd, local_monday, &ny)).code,
        ApiErrorCode::Conflict
    );
    let next = store.preview_defer_suggestions(local_monday, &ny).unwrap();
    assert_eq!(next.until, at("2026-03-16T13:00:00Z").into());
    let (r, _) = store.defer_suggestions(&cmd, start, &ny).unwrap();
    assert_eq!(
        store.defer_suggestions(&cmd, local_monday, &UTC).unwrap(),
        (r, Executed::default())
    );
    let edge = jiff::Timestamp::from_nanosecond(i128::from(i64::MAX)).unwrap();
    assert!(store.preview_defer_suggestions(edge, &UTC).is_err());
}

#[test]
fn the_last_member_redeferred_at_the_same_instant_invalidates_the_entire_undo() {
    for case in ["same", "restored", "dismissed", "withdrawn"] {
        let mut store = world();
        let first = store
            .bridge_needs_settings(&bridge("jira"), true, t("11:10"))
            .unwrap()
            .suggested[0]
            .clone();
        let second = suggestion(&mut store, 1);
        let cmd = apply(&preview(&store), "batch");
        let (r, _) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
        let id = first.clone();
        match case {
            "same" => {
                store
                    .defer(
                        &DeferProposal {
                            id,
                            until: Defer::Time { at: r.until },
                        },
                        t("11:20"),
                    )
                    .unwrap();
            }
            "restored" => {
                store.restore(&RestoreProposal { id }, t("11:19")).unwrap();
            }
            "dismissed" => {
                store.dismiss(&DismissProposal { id }, t("11:19")).unwrap();
            }
            _ => {
                store
                    .bridge_needs_settings(&bridge("jira"), false, t("11:19"))
                    .unwrap();
            }
        }
        let before = dump(&store);
        let (after, out) = store.undo_defer(&undo(&r), t("11:21")).unwrap();
        assert_eq!(after.status, DeferralStatus::Changed, "{case}");
        assert_eq!(out, Executed::default());
        assert_eq!(dump(&store), before);
        assert!(matches!(
            get(&store, &second).brief.state,
            ProposalState::Deferred { .. }
        ));
        assert_eq!(read(&store, None, t("11:22")), Some(after));
        assert_private(&store);
    }
}

#[test]
fn observing_expiry_before_wake_is_durable_and_a_stale_wake_never_resends() {
    for wake_first in [true, false] {
        let mut store = blank();
        let a = suggestion(&mut store, 1);
        let cmd = apply(&preview(&store), "due");
        let (r, _) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
        if wake_first {
            let out = store.wake(monday()).unwrap();
            assert_eq!(out.returned, std::slice::from_ref(&a));
            assert!(out.effects.is_empty());
        }
        let before = dump(&store);
        let expired = read(&store, None, monday()).unwrap();
        assert_eq!(expired.status, DeferralStatus::Expired);
        assert_eq!(
            store.undo_defer(&undo(&r), t("11:22")).unwrap(),
            (expired, Executed::default())
        );
        assert_eq!(dump(&store), before);
        let result = store.wake(monday()).unwrap();
        assert_eq!(result.returned.len(), usize::from(!wake_first));
        assert!(result.effects.is_empty());
        assert_eq!(get(&store, &a).brief.state, ProposalState::Pending);
        assert_eq!(store.next_wake().unwrap(), None);
        assert!(store.wake(monday()).unwrap().returned.is_empty());
        assert_private(&store);
    }
}

#[test]
fn latest_uses_commit_order_and_an_old_review_cannot_be_reused_after_undo() {
    let mut store = blank();
    suggestion(&mut store, 1);
    let old = preview(&store);
    let (a, _) = store
        .defer_suggestions(&apply(&old, "older"), t("11:20"), &UTC)
        .unwrap();
    store.undo_defer(&undo(&a), t("11:20")).unwrap();
    assert_eq!(
        refused(store.defer_suggestions(&apply(&old, "other"), t("11:20"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    let fresh = apply(&preview(&store), "latest");
    let (b, _) = store.defer_suggestions(&fresh, t("11:19"), &UTC).unwrap();
    assert_eq!(read(&store, None, t("11:21")), Some(b));
    assert_eq!(
        read(&store, Some(&a), t("11:21")).unwrap().status,
        DeferralStatus::Undone
    );
}

#[test]
fn both_commands_roll_back_on_failure_of_the_last_write() {
    let mut store = blank();
    suggestion(&mut store, 1);
    suggestion(&mut store, 2);
    let cmd = apply(&preview(&store), "atomic");
    let before = dump(&store);
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER last_member BEFORE INSERT ON suggestion_members
        WHEN NEW.position=1 BEGIN SELECT RAISE(ABORT,'last member'); END;",
        )
        .unwrap();
    assert!(store.defer_suggestions(&cmd, t("11:20"), &UTC).is_err());
    assert_eq!(dump(&store), before);
    assert!(read(&store, None, t("11:20")).is_none());
    assert_eq!(count(&store, "suggestion_members"), 0);
    store
        .connection()
        .execute_batch("DROP TRIGGER last_member;")
        .unwrap();
    let (r, _) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
    let before = dump(&store);
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER last_update BEFORE UPDATE ON suggestion_deferrals
        BEGIN SELECT RAISE(ABORT,'last update'); END;",
        )
        .unwrap();
    assert!(store.undo_defer(&undo(&r), t("11:21")).is_err());
    assert_eq!(dump(&store), before);
    assert_eq!(read(&store, None, t("11:21")), Some(r));
    assert_private(&store);
}

#[test]
fn concurrent_apply_and_undo_have_one_winner_each() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let mut first = Store::open(&path).unwrap();
    let mut second = Store::open(&path).unwrap();
    suggestion(&mut first, 1);
    let p = preview(&first);
    let a = apply(&p, "one");
    let b = apply(&p, "two");
    let gate = Arc::new(Barrier::new(2));
    let (one, two) = std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            gate.wait();
            second.defer_suggestions(&b, t("11:20"), &UTC)
        });
        gate.wait();
        (
            first.defer_suggestions(&a, t("11:20"), &UTC),
            other.join().unwrap(),
        )
    });
    let (ok, err) = if one.is_ok() { (one, two) } else { (two, one) };
    assert_eq!(refused(err).code, ApiErrorCode::Conflict);
    let cmd = undo(&ok.unwrap().0);
    let (one, two) = std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            gate.wait();
            second.undo_defer(&cmd, t("11:20")).unwrap()
        });
        gate.wait();
        (
            first.undo_defer(&cmd, t("11:20")).unwrap(),
            other.join().unwrap(),
        )
    });
    assert_eq!(one.0, two.0);
    assert_eq!(one.0.status, DeferralStatus::Undone);
    assert_eq!(one.1.returned.len() + two.1.returned.len(), 1);
    assert_eq!(count(&first, "activity"), 1);
    assert_eq!(count(&first, "suggestion_deferrals"), 1);
    assert_private(&first);
}

#[test]
fn deadline_mismatch_and_unknown_ids_never_touch_an_existing_approval() {
    let mut store = world();
    let action = reply(&mut store, "approved");
    let approved = store
        .approve(&approve_params(&store, &action), t("11:19"))
        .unwrap();
    assert!(matches!(approved.effects.as_slice(), [Effect::Post { .. }]));
    let card = get(&store, &action);
    let id = suggestion(&mut store, 1);
    let p = preview(&store);
    let mut wrong = apply(&p, "same");
    wrong.until = t("11:22").into();
    let before = dump(&store);
    assert_eq!(
        refused(store.defer_suggestions(&wrong, t("11:20"), &UTC)).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(dump(&store), before);
    let (r, out) = store
        .defer_suggestions(&apply(&p, "same"), t("11:20"), &UTC)
        .unwrap();
    assert_eq!(out.effects, [Effect::WakeAt { at: p.until }]);
    let missing = crate::ids::deferral_id(t("11:25")).unwrap();
    assert!(
        store
            .suggestion_deferral(
                &GetSuggestionDeferral {
                    id: Some(missing.clone()),
                    key: None,
                },
                t("11:21")
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(
        refused(store.undo_defer(&UndoDefer { id: missing }, t("11:21"))).code,
        ApiErrorCode::NotFound
    );
    assert!(
        store
            .undo_defer(&undo(&r), t("11:21"))
            .unwrap()
            .1
            .effects
            .is_empty()
    );
    assert_eq!(get(&store, &action), card);
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "actions"), 1);
    assert_eq!(count(&store, "approvals"), 1);
}

#[test]
fn undo_at_the_deadline_is_too_late_even_without_an_observer() {
    let mut store = blank();
    suggestion(&mut store, 1);
    let cmd = apply(&preview(&store), "deadline");
    let (r, _) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
    let (expired, out) = store.undo_defer(&undo(&r), monday()).unwrap();
    assert_eq!(expired.status, DeferralStatus::Expired);
    assert_eq!(out, Executed::default());
    assert_eq!(store.next_wake().unwrap(), Some(r.until));
    assert_eq!(read(&store, None, t("11:21")), Some(expired));
    assert_eq!(store.wake(monday()).unwrap().returned.len(), 1);
    let later = apply(&preview(&store), "separate");
    let (r, _) = store.defer_suggestions(&later, t("11:22"), &UTC).unwrap();
    let just_before = monday()
        .checked_sub(jiff::SignedDuration::from_nanos(1))
        .unwrap();
    let (undone, _) = store.undo_defer(&undo(&r), just_before).unwrap();
    assert_eq!(undone.status, DeferralStatus::Undone);
    assert_eq!(store.wake(monday()).unwrap(), Executed::default());
}

#[test]
fn the_original_key_recovers_a_lost_reply_even_when_the_latest_looks_identical() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lost.db");
    let mut store = Store::open(&path).unwrap();
    suggestion(&mut store, 1);
    let now = t("11:20");
    let first = apply(&preview(&store), "private-lost-reply");
    let (a, _) = store.defer_suggestions(&first, now, &UTC).unwrap();
    let (undone, _) = store.undo_defer(&undo(&a), now).unwrap();
    let next = apply(&preview(&store), "newer-command");
    let (b, _) = store.defer_suggestions(&next, now, &UTC).unwrap();
    assert_eq!(a.items, b.items);
    assert_eq!((a.at, a.until), (b.at, b.until));
    assert_ne!(a.id, b.id);
    drop(store);
    let store = Store::open(&path).unwrap();
    let by_key = |key: &str| GetSuggestionDeferral {
        id: None,
        key: Some(key.try_into().unwrap()),
    };
    let changes = store.connection().total_changes();
    assert_eq!(
        store
            .suggestion_deferral(&by_key(first.key.as_str()), now)
            .unwrap(),
        Some(undone.clone())
    );
    assert_eq!(read(&store, Some(&a), now), Some(undone));
    assert_eq!(
        store
            .suggestion_deferral(&by_key(next.key.as_str()), now)
            .unwrap(),
        Some(b.clone())
    );
    assert_eq!(read(&store, None, now), Some(b.clone()));
    assert_eq!(
        store
            .suggestion_deferral(&by_key("unknown"), monday())
            .unwrap(),
        None
    );
    assert_eq!(store.connection().total_changes(), changes);
    assert!(!json!(b).to_string().contains(next.key.as_str()));
}

#[test]
fn invalid_receipt_selectors_are_refused_before_any_expiry_check() {
    let mut store = blank();
    suggestion(&mut store, 1);
    let cmd = apply(&preview(&store), "private-selector");
    let (r, _) = store.defer_suggestions(&cmd, t("11:20"), &UTC).unwrap();
    let changes = store.connection().total_changes();
    for p in [
        GetSuggestionDeferral {
            id: None,
            key: Some("   ".try_into().unwrap()),
        },
        GetSuggestionDeferral {
            id: Some(r.id.clone()),
            key: Some(cmd.key.clone()),
        },
    ] {
        let error = refused(store.suggestion_deferral(&p, monday()));
        assert_eq!(error.code, ApiErrorCode::InvalidParams);
        assert_eq!(error.details.path.as_deref(), Some("key"));
        let message = json!(error).to_string();
        assert!(!message.contains(cmd.key.as_str()) && !message.contains(r.id.as_str()));
    }
    assert_eq!(read(&store, None, t("11:21")), Some(r));
    assert_eq!(store.connection().total_changes(), changes);
}
