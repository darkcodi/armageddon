//! M9-rules-reeval (V53): rule changes re-evaluate stored proposals both ways, write one
//! `Happened::Rule` Activity item per change with its counts (none for a no-op), and tally
//! each agent run's arrival-hides in `agent_rule_hides` for `end_run` and `interrupt_runs`.

use armageddon_proto::local_api::activity::{ActivityFilter, ActivityItem, Happened, ListActivity};
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{
    AgentRole, Defer, DeferProposal, DismissProposal, RuleTitle,
};
use armageddon_proto::local_api::rules::{
    AddRule, EditRule, FindingCategory, RemoveRule, Rule, RuleBook, RulePart, SetRuleEnabled,
    UndoRule,
};
use armageddon_proto::local_api::{ProposalState, StateName};

use super::agent::session;
use super::autonomy::{declare_scopes, set, to_exec};
use super::workstreams_migration::schema;
use super::*;
use crate::effects::{Changed, Executed};
use crate::store::{MayPropose, RunOutcome};

fn part(v: Value) -> RulePart {
    serde_json::from_value(v).unwrap()
}

fn add(store: &mut Store, name: &str, does: Value, enabled: bool) -> (Rule, Executed) {
    store
        .add_rule(
            &AddRule {
                name: name.to_owned(),
                does: part(does),
                enabled,
            },
            t("11:20"),
        )
        .unwrap()
}

fn title(rule: &Rule) -> RuleTitle {
    RuleTitle {
        id: rule.id.clone(),
        name: rule.name.clone(),
    }
}

fn comment(key: &str, finding: Option<FindingCategory>) -> DevPropose {
    let mut params = dev(&previews()[2], key);
    params.packet.finding = finding;
    params
}

fn propose(store: &mut Store, params: &DevPropose) -> (ProposalId, Executed) {
    let (proposed, out) = store
        .propose(params, &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    (proposed.proposal, out)
}

fn state(store: &Store, id: &ProposalId) -> ProposalState {
    get(store, id).brief.state
}

fn applied(store: &Store, id: &armageddon_proto::local_api::RuleId) -> u32 {
    let RuleBook { rules, .. } = store.rules_book().unwrap();
    rules.into_iter().find(|r| &r.id == id).unwrap().applied
}

fn rule_items(store: &Store) -> Vec<ActivityItem> {
    store
        .activity(&ListActivity {
            filter: ActivityFilter::Rules,
            ..Default::default()
        })
        .unwrap()
        .items
}

fn activity_counts(item: &ActivityItem) -> (&str, u32, u32, u32) {
    match &item.item {
        Happened::Rule {
            rule,
            hidden,
            held,
            shown,
        } => (rule.name.as_str(), *hidden, *held, *shown),
        other => panic!("expected Happened::Rule, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// On-ways: hide rule.

#[test]
fn turning_a_hide_rule_on_all_three_ways_hides_only_matching_pending_cards() {
    let mut store = world();
    // Matching pending findings on gitlab change.comment.
    let (fmt1, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    let (nam1, _) = propose(&mut store, &comment("f2", Some(FindingCategory::Naming)));
    // Non-matching or non-hideable or non-pending cards.
    let (docs, _) = propose(&mut store, &comment("f3", Some(FindingCategory::Docs)));
    let (none, _) = propose(&mut store, &comment("f4", None));
    let (sec, _) = propose(&mut store, &comment("f5", Some(FindingCategory::Security)));
    let (corr, _) = propose(
        &mut store,
        &comment("f6", Some(FindingCategory::Correctness)),
    );
    let (other_kind, _) = propose(&mut store, &dev(&previews()[0], "p0"));
    // Non-pending matching finding: deferred, dismissed, stale.
    let (def, _) = propose(
        &mut store,
        &comment("f7", Some(FindingCategory::Formatting)),
    );
    store
        .defer(
            &DeferProposal {
                id: def.clone(),
                until: Defer::Time {
                    at: t("12:00").into(),
                },
            },
            t("11:19"),
        )
        .unwrap();
    let (dis, _) = propose(
        &mut store,
        &comment("f8", Some(FindingCategory::Formatting)),
    );
    store
        .dismiss(&DismissProposal { id: dis.clone() }, t("11:19"))
        .unwrap();

    // 1) Added disabled: hides nothing, writes no activity item.
    let (r, out) = add(
        &mut store,
        "Hide nits",
        json!({"does": "hide", "kind": "change.comment", "bridge": "gitlab", "findings": ["formatting", "naming"]}),
        false,
    );
    assert_eq!(out, Executed::default());
    assert_eq!(r.applied, 0);
    assert_eq!(state(&store, &fmt1), ProposalState::Pending);
    assert!(rule_items(&store).is_empty());

    // 2) Enabled via set_rule_enabled: hides fmt1 and nam1, leaves the rest alone.
    let (r, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r.id.clone(),
                version: r.version,
                enabled: true,
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(r.applied, 2);
    assert_eq!(
        state(&store, &fmt1),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(
        state(&store, &nam1),
        ProposalState::Hidden { rule: title(&r) }
    );
    for id in [&docs, &none, &sec, &corr, &other_kind] {
        assert_eq!(state(&store, id), ProposalState::Pending, "{id}");
    }
    assert!(matches!(
        state(&store, &def),
        ProposalState::Deferred { .. }
    ));
    assert!(matches!(
        state(&store, &dis),
        ProposalState::Dismissed { .. }
    ));
    assert_eq!(out.withdrawn, vec![fmt1.clone(), nam1.clone()]);
    assert_eq!(out.activity.len(), 1);
    let act = store.activity_item(&out.activity[0]).unwrap().unwrap();
    assert_eq!(activity_counts(&act), ("Hide nits", 2, 0, 0));

    // Name-only edit while enabled does NOT re-evaluate.
    let (r, out) = store
        .edit_rule(
            &EditRule {
                id: r.id.clone(),
                version: r.version,
                name: Some("Hide style nits".to_owned()),
                does: None,
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &docs), ProposalState::Pending);
    assert_eq!(rule_items(&store).len(), 1);
    let act = store
        .activity_item(&rule_items(&store)[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(activity_counts(&act), ("Hide style nits", 2, 0, 0));

    // Editing `does` while enabled re-evaluates immediately: Docs is hidden, while fmt1/nam1
    // stay hidden without double-counting `applied`.
    let (r, out) = store
        .edit_rule(
            &EditRule {
                id: r.id.clone(),
                version: r.version,
                name: None,
                does: Some(part(
                    json!({"does": "hide", "kind": "change.comment", "bridge": "gitlab", "findings": ["formatting", "naming", "docs"]}),
                )),
            },
            t("11:22"),
        )
        .unwrap();
    assert_eq!(out.withdrawn, vec![docs.clone()]);
    assert!(out.returned.is_empty());
    assert_eq!(
        state(&store, &docs),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(
        state(&store, &fmt1),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(
        state(&store, &nam1),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(r.applied, 3);
    assert_eq!(out.activity.len(), 1);
    let act = store.activity_item(&out.activity[0]).unwrap().unwrap();
    assert_eq!(activity_counts(&act), ("Hide style nits", 1, 0, 0));

    // Undoing the `does` edit while still enabled brings Docs back and keeps fmt1/nam1 hidden.
    let (r, out) = store
        .undo_rule(
            &UndoRule {
                id: r.id.clone(),
                version: r.version,
            },
            t("11:23"),
        )
        .unwrap();
    assert_eq!(out.returned, vec![docs.clone()]);
    assert!(out.withdrawn.is_empty());
    assert_eq!(state(&store, &docs), ProposalState::Pending);
    assert_eq!(
        state(&store, &fmt1),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(
        state(&store, &nam1),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(r.applied, 3);
    assert_eq!(r.name, "Hide style nits");

    // 3) Added enabled directly: hides docs.
    let (r2, out) = add(
        &mut store,
        "Hide docs",
        json!({"does": "hide", "kind": "change.comment", "findings": ["docs"]}),
        true,
    );
    assert_eq!(r2.applied, 1);
    assert_eq!(
        state(&store, &docs),
        ProposalState::Hidden { rule: title(&r2) }
    );
    assert_eq!(out.withdrawn, vec![docs.clone()]);
    assert_eq!(out.activity.len(), 1);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Hide docs", 1, 0, 0)
    );

    // 4) Remove r2 (brings docs back), then undo_rule (crosses off -> on: hides docs again).
    let (r2, out) = store
        .remove_rule(
            &RemoveRule {
                id: r2.id.clone(),
                version: r2.version,
            },
            t("11:24"),
        )
        .unwrap();
    assert_eq!(state(&store, &docs), ProposalState::Pending);
    assert_eq!(out.returned, vec![docs.clone()]);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Hide docs", 0, 0, 1)
    );
    let (r2, out) = store
        .undo_rule(
            &UndoRule {
                id: r2.id.clone(),
                version: r2.version,
            },
            t("11:25"),
        )
        .unwrap();
    assert_eq!(r2.applied, 2);
    assert_eq!(
        state(&store, &docs),
        ProposalState::Hidden { rule: title(&r2) }
    );
    assert_eq!(out.withdrawn, vec![docs]);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Hide docs", 1, 0, 0)
    );
}

#[test]
fn a_hide_rule_for_another_bridge_or_on_orphaned_or_removing_bridge_skips_cards() {
    let mut store = world();
    let (id, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    // Rule targeting slack must not hide a gitlab card.
    let (slack_rule, out) = add(
        &mut store,
        "Hide slack",
        json!({"does": "hide", "kind": "change.comment", "bridge": "slack", "findings": ["formatting"]}),
        true,
    );
    assert_eq!(slack_rule.applied, 0);
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &id), ProposalState::Pending);

    // Mark gitlab as removing: a hide rule must not touch cards on a removing bridge.
    store
        .connection()
        .execute(
            "UPDATE bridges SET removing = 1 WHERE bridge_id = 'gitlab'",
            [],
        )
        .unwrap();
    let (gl_rule, out) = add(
        &mut store,
        "Hide gl",
        json!({"does": "hide", "kind": "change.comment", "bridge": "gitlab", "findings": ["formatting"]}),
        true,
    );
    assert_eq!(gl_rule.applied, 0);
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &id), ProposalState::Pending);

    // Unmark removing, mark card orphaned: still skipped.
    store
        .connection()
        .execute(
            "UPDATE bridges SET removing = 0 WHERE bridge_id = 'gitlab'",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE proposals SET orphaned = 1 WHERE id = ?1",
            [id.as_str()],
        )
        .unwrap();
    let (any_rule, out) = add(
        &mut store,
        "Hide any",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    assert_eq!(any_rule.applied, 0);
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &id), ProposalState::Pending);
}

#[test]
fn correctness_and_security_are_never_hidden_by_reeval_even_past_check() {
    let mut store = world();
    let (corr, _) = propose(
        &mut store,
        &comment("c1", Some(FindingCategory::Correctness)),
    );
    let (sec, _) = propose(&mut store, &comment("s1", Some(FindingCategory::Security)));
    store
        .connection()
        .execute(
            r#"INSERT INTO rules (id, version, name, does, origin, enabled, removed, change,
                 updated_at)
               VALUES ('rule_00000000000000000000000001', 1, 'All', '{"does":"hide",
                 "kind":"change.comment","findings":["correctness","security"]}',
                 '{"origin":"you_said","at":"2026-12-15T10:00:00Z"}', 0, 0,
                 '{"change":"added"}', 0)"#,
            [],
        )
        .unwrap();
    let id: armageddon_proto::local_api::RuleId =
        "rule_00000000000000000000000001".try_into().unwrap();
    let (rule, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id,
                version: 1,
                enabled: true,
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(rule.applied, 0);
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &corr), ProposalState::Pending);
    assert_eq!(state(&store, &sec), ProposalState::Pending);
    assert!(rule_items(&store).is_empty());
}

// ---------------------------------------------------------------------------------------------
// On-ways: never rule (pending + countdowns, both policy and user-approved).

#[test]
fn turning_a_never_rule_on_hides_pending_and_cancels_all_running_countdowns_to_its_target() {
    let mut store = world();
    declare_scopes(&mut store);
    // Pending card on #checkout-oncall (C0456).
    let (pending_hit, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    // User-approved countdown on #checkout-oncall.
    let (you_cd, _) = propose(&mut store, &dev(&previews()[3], "p2"));
    set(
        &mut store,
        "slack",
        "message.send",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    store
        .approve(&approve_params(&store, &you_cd), t("11:19"))
        .unwrap();
    let you_key = match state(&store, &you_cd) {
        ProposalState::CountingDown { approval, .. } => approval.idempotency_key,
        other => panic!("{other:?}"),
    };
    // Policy-started countdown on #checkout-oncall.
    let (pol_cd, _) = propose(&mut store, &dev(&previews()[3], "p3"));
    let pol_key = match state(&store, &pol_cd) {
        ProposalState::CountingDown { approval, .. } => approval.idempotency_key,
        other => panic!("{other:?}"),
    };
    // Countdown to a DIFFERENT target (#exec): must stay counting down.
    let (other_target, _) = propose(&mut store, &to_exec("p4"));
    assert!(matches!(
        state(&store, &other_target),
        ProposalState::CountingDown { .. }
    ));

    // Verify NEVER_CANDIDATES uses proposals_by_target.
    let plan: String = store
        .connection()
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            super::super::reeval::NEVER_CANDIDATES
        ))
        .unwrap()
        .query_map(["slack", "slack:channel:C0456"], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("proposals_by_target"),
        "expected proposals_by_target in plan:\n{plan}"
    );

    let (rule, out) = add(
        &mut store,
        "Never #checkout-oncall",
        json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0456"}),
        true,
    );
    assert_eq!(rule.applied, 3);
    for id in [&pending_hit, &you_cd, &pol_cd] {
        assert_eq!(
            state(&store, id),
            ProposalState::Hidden { rule: title(&rule) },
            "{id}"
        );
    }
    assert!(matches!(
        state(&store, &other_target),
        ProposalState::CountingDown { .. }
    ));
    assert_eq!(count(&store, "countdowns"), 1);
    assert_eq!(out.withdrawn, vec![pending_hit.clone()]);
    assert_eq!(
        out.changed,
        vec![
            Changed {
                proposal: you_cd.clone(),
                key: you_key,
                from: StateName::CountingDown,
                to: StateName::Hidden,
            },
            Changed {
                proposal: pol_cd.clone(),
                key: pol_key,
                from: StateName::CountingDown,
                to: StateName::Hidden,
            },
        ]
    );
    assert_eq!(out.activity.len(), 1);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Never #checkout-oncall", 3, 0, 0)
    );
    // Waking after sends_at must not send the withdrawn countdowns: only `other_target` moves.
    let wake = store.wake(t("11:25")).unwrap();
    assert!(!wake.changed.is_empty());
    assert!(wake.changed.iter().all(|c| c.proposal == other_target));
}

#[test]
fn turning_never_or_ask_on_skips_orphaned_and_removing_bridge_cards_and_off_skips_removing_bridge()
{
    let mut store = world();
    declare_scopes(&mut store);
    let (p_orph, _) = propose(&mut store, &dev(&previews()[3], "p-orph"));
    store
        .connection()
        .execute(
            "UPDATE proposals SET orphaned = 1 WHERE id = ?1",
            [p_orph.as_str()],
        )
        .unwrap();
    let (r_never, out) = add(
        &mut store,
        "Never orphaned",
        json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0456"}),
        true,
    );
    assert_eq!(r_never.applied, 0);
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &p_orph), ProposalState::Pending);

    // A non-orphaned pending card on a removing bridge is also skipped by a `never` rule.
    let (p_rem, _) = propose(&mut store, &to_exec("p-rem"));
    store
        .connection()
        .execute(
            "UPDATE bridges SET removing = 1 WHERE bridge_id = 'slack'",
            [],
        )
        .unwrap();
    let (r_never_rem, out) = add(
        &mut store,
        "Never removing",
        json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0999"}),
        true,
    );
    assert_eq!(r_never_rem.applied, 0);
    assert_eq!(out, Executed::default());
    assert_eq!(state(&store, &p_rem), ProposalState::Pending);
    store
        .connection()
        .execute(
            "UPDATE bridges SET removing = 0 WHERE bridge_id = 'slack'",
            [],
        )
        .unwrap();

    // Hide a card on gitlab, then mark gitlab removing: turning the hide rule off leaves it
    // hidden and writes no activity item.
    let (h_card, _) = propose(
        &mut store,
        &comment("rem-1", Some(FindingCategory::Formatting)),
    );
    let (r_hide, _) = add(
        &mut store,
        "Hide formatting",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    assert_eq!(
        state(&store, &h_card),
        ProposalState::Hidden {
            rule: title(&r_hide)
        }
    );
    store
        .connection()
        .execute(
            "UPDATE bridges SET removing = 1 WHERE bridge_id = 'gitlab'",
            [],
        )
        .unwrap();
    let (r_hide, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r_hide.id.clone(),
                version: r_hide.version,
                enabled: false,
            },
            t("11:25"),
        )
        .unwrap();
    assert_eq!(r_hide.applied, 1);
    assert_eq!(out, Executed::default());
    assert_eq!(
        state(&store, &h_card),
        ProposalState::Hidden {
            rule: title(&r_hide)
        }
    );
}

// ---------------------------------------------------------------------------------------------
// On-ways: ask rule (policy-started countdowns only; pending waits for dispatch).

#[test]
fn turning_an_ask_rule_on_holds_only_covered_policy_countdowns_and_reserves_nothing() {
    let mut store = world();
    declare_scopes(&mut store);
    // Pending proposal on #checkout-oncall (before level changes): must stay pending, not counted.
    let (pending, _) = propose(&mut store, &dev(&previews()[3], "p-pend"));
    // User-approved countdown on #checkout-oncall: stays counting down.
    let (you_cd, _) = propose(&mut store, &dev(&previews()[3], "p-you"));
    set(
        &mut store,
        "slack",
        "message.send",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    store
        .approve(&approve_params(&store, &you_cd), t("11:19"))
        .unwrap();
    // Policy-started countdown on #checkout-oncall (in channel:C0456): MUST be held.
    let (pol_cd, _) = propose(&mut store, &dev(&previews()[3], "p-pol"));
    let pol_key = match state(&store, &pol_cd) {
        ProposalState::CountingDown { approval, .. } => approval.idempotency_key,
        other => panic!("{other:?}"),
    };
    // Policy-started countdown on unknown target (#exec, no scope reported yet): MUST be held.
    // Proposed one minute later so `pol_cd` deterministically sorts first by `sends_at`.
    let (unk_cd, _) = store
        .propose(&to_exec("p-unk"), &Author::Dev, &Accept, t("11:19"))
        .unwrap();
    let unk_cd = unk_cd.proposal;
    let unk_key = match state(&store, &unk_cd) {
        ProposalState::CountingDown { approval, .. } => approval.idempotency_key,
        other => panic!("{other:?}"),
    };
    // Policy-started countdown on a DIFFERENT kind (message.react): stays counting down.
    set(
        &mut store,
        "slack",
        "message.react",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    let (other_kind, _) = propose(&mut store, &dev(&previews()[4], "p-react"));

    let (rule, out) = add(
        &mut store,
        "Ask #checkout-oncall",
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
        true,
    );
    assert_eq!(rule.applied, 2);
    assert_eq!(state(&store, &pending), ProposalState::Pending);
    assert_eq!(state(&store, &pol_cd), ProposalState::Pending);
    assert_eq!(state(&store, &unk_cd), ProposalState::Pending);
    assert!(matches!(
        state(&store, &you_cd),
        ProposalState::CountingDown { .. }
    ));
    assert!(matches!(
        state(&store, &other_kind),
        ProposalState::CountingDown { .. }
    ));
    assert_eq!(count(&store, "actions"), 0, "nothing reserved");
    assert_eq!(
        out.changed,
        vec![
            Changed {
                proposal: pol_cd.clone(),
                key: pol_key,
                from: StateName::CountingDown,
                to: StateName::Pending,
            },
            Changed {
                proposal: unk_cd.clone(),
                key: unk_key,
                from: StateName::CountingDown,
                to: StateName::Pending,
            },
        ]
    );
    assert!(out.withdrawn.is_empty());
    assert_eq!(out.activity.len(), 1);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Ask #checkout-oncall", 0, 2, 0)
    );

    // Turning the ask rule off is a no-op (it hid nothing): no item, applied unchanged.
    let (rule, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: rule.id.clone(),
                version: rule.version,
                enabled: false,
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(rule.applied, 2);
    assert_eq!(out, Executed::default());
    assert_eq!(rule_items(&store).len(), 1);
}

#[test]
fn turning_an_ask_rule_on_leaves_countdown_proven_in_another_scope_alone() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.send",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    // previews()[3] is proven in channel:C0456.
    let (cd, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    let (rule, out) = add(
        &mut store,
        "Ask #team-payments",
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0123"}),
        true,
    );
    assert_eq!(rule.applied, 0);
    assert_eq!(out, Executed::default());
    assert!(matches!(
        state(&store, &cd),
        ProposalState::CountingDown { .. }
    ));
    assert!(rule_items(&store).is_empty());
}

// ---------------------------------------------------------------------------------------------
// Off-ways: restore semantics, stale target, not-current, re-pointing to another enabled rule.

#[test]
fn turning_a_rule_off_restores_as_restore_would_and_never_lowers_applied() {
    let mut store = world();
    // Set Auto to prove restoring never auto-sends.
    set(&mut store, "gitlab", "change.comment", None, Level::Auto).unwrap();
    let (r, _) = add(
        &mut store,
        "Hide formatting",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    let (fresh, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    let (moved, _) = propose(
        &mut store,
        &comment("f2", Some(FindingCategory::Formatting)),
    );
    let (orphaned, _) = propose(
        &mut store,
        &comment("f3", Some(FindingCategory::Formatting)),
    );
    assert_eq!(applied(&store, &r.id), 3);

    // Rename the rule while enabled: off must still find its cards by rule id, not name.
    let (r, _) = store
        .edit_rule(
            &EditRule {
                id: r.id.clone(),
                version: r.version,
                name: Some("Hide format nits".to_owned()),
                does: None,
            },
            t("11:20"),
        )
        .unwrap();

    // Mutate `moved`'s target event (pay/api!118) -> wait: both `fresh` and `moved` target pay/api!118,
    // so give `fresh` a different target or mark `moved` stale via proposal_targets / event_revisions.
    // Let's use Slack reply (`previews()[0]`) for `moved` so only `moved`'s target changes!
    let (r_never, _) = add(
        &mut store,
        "Never Dana",
        json!({"does": "never", "bridge": "slack", "target": "slack:msg:C0123:1734259200.000100"}),
        false,
    );
    let (dana_reply, _) = propose(&mut store, &dev(&previews()[0], "d1"));
    let (r_never, _) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r_never.id.clone(),
                version: r_never.version,
                enabled: true,
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(
        state(&store, &dana_reply),
        ProposalState::Hidden {
            rule: title(&r_never)
        }
    );
    // Update Dana's message event so dana_reply's target moved while hidden.
    super::results::push(
        &mut store,
        "slack",
        vec![super::stale::dana("edited")],
        t("11:22"),
    );
    // Turning r_never off via undo_rule (back to v1 disabled): dana_reply comes back Stale!
    let (r_never, out) = store
        .undo_rule(
            &UndoRule {
                id: r_never.id.clone(),
                version: r_never.version,
            },
            t("11:23"),
        )
        .unwrap();
    assert!(!r_never.enabled);
    assert_eq!(r_never.applied, 1, "applied never lowers");
    assert!(
        matches!(state(&store, &dana_reply), ProposalState::Stale { .. }),
        "{:?}",
        state(&store, &dana_reply)
    );
    assert_eq!(out.returned, vec![dana_reply]);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Never Dana", 0, 0, 1)
    );

    // Orphan `orphaned`; turn `r` off via set_rule_enabled: `fresh` and `moved` come back Pending
    // (NOT sent even though Auto!), `orphaned` stays Hidden and is not counted in `shown`.
    store
        .connection()
        .execute(
            "UPDATE proposals SET orphaned = 1 WHERE id = ?1",
            [orphaned.as_str()],
        )
        .unwrap();
    let (r, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r.id.clone(),
                version: r.version,
                enabled: false,
            },
            t("11:24"),
        )
        .unwrap();
    assert_eq!(r.applied, 3, "applied never lowers");
    assert_eq!(state(&store, &fresh), ProposalState::Pending);
    assert_eq!(state(&store, &moved), ProposalState::Pending);
    assert!(matches!(
        state(&store, &orphaned),
        ProposalState::Hidden { .. }
    ));
    assert_eq!(count(&store, "actions"), 0, "restore never auto-sends");
    assert_eq!(out.returned, vec![fresh, moved]);
    assert_eq!(out.activity.len(), 1);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("Hide format nits", 0, 0, 2)
    );
}

#[test]
fn turning_a_rule_off_repoints_a_still_covered_card_without_showing_it() {
    let mut store = world();
    let (r1, _) = add(
        &mut store,
        "First hide",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting", "naming"]}),
        true,
    );
    let (r2, _) = add(
        &mut store,
        "Second hide",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    // Both cards are hidden by r1 (first added).
    let (both, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    let (only_r1, _) = propose(&mut store, &comment("f2", Some(FindingCategory::Naming)));
    assert_eq!(
        state(&store, &both),
        ProposalState::Hidden { rule: title(&r1) }
    );
    assert_eq!(
        state(&store, &only_r1),
        ProposalState::Hidden { rule: title(&r1) }
    );
    assert_eq!((applied(&store, &r1.id), applied(&store, &r2.id)), (2, 0));

    // Turn r1 off: `both` stays hidden re-pointed to r2 (r2.applied becomes 1),
    // `only_r1` is shown (r1's activity item has shown = 1, not 2, and no item for r2).
    let (r1, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r1.id.clone(),
                version: r1.version,
                enabled: false,
            },
            t("11:25"),
        )
        .unwrap();
    assert_eq!(
        state(&store, &both),
        ProposalState::Hidden { rule: title(&r2) }
    );
    assert_eq!(state(&store, &only_r1), ProposalState::Pending);
    assert_eq!((r1.applied, applied(&store, &r2.id)), (2, 1));
    assert_eq!(out.returned, vec![only_r1]);
    assert_eq!(out.withdrawn, vec![both.clone()]);
    assert_eq!(out.activity.len(), 1);
    assert_eq!(
        activity_counts(&store.activity_item(&out.activity[0]).unwrap().unwrap()),
        ("First hide", 0, 0, 1)
    );

    // Add a `never` rule on pay/api!118 while `both` is hidden by r2.
    let (r3, _) = add(
        &mut store,
        "Never MR 118",
        json!({"does": "never", "bridge": "gitlab", "target": "gitlab:mr:pay/api!118"}),
        true,
    );
    // Turn r2 off: `both` is now covered by r3 (`never` beats `hide`), so shown = 0 -> NO item!
    let (_, out) = store
        .remove_rule(
            &RemoveRule {
                id: r2.id.clone(),
                version: r2.version,
            },
            t("11:26"),
        )
        .unwrap();
    assert_eq!(
        state(&store, &both),
        ProposalState::Hidden { rule: title(&r3) }
    );
    assert!(out.returned.is_empty());
    assert_eq!(out.withdrawn, vec![both.clone()]);
    assert!(
        out.activity.is_empty(),
        "all cards stayed hidden -> no rule item"
    );
    // r3 hid `only_r1` when it turned on, then took over `both` when r2 was removed.
    assert_eq!(applied(&store, &r3.id), 2);

    // Priority check (arrival order: `never` beats `hide`): re-enable r1 (`hide` formatting),
    // add a card hidden by r1 on another MR, wait — here `both` is hidden by r3 (`never`) while
    // r1 (`hide`) is enabled. Add a second `never` rule r4 and a `hide` rule r5, hide a card by
    // r4, then turn r4 off: with both r3 (`never`) and r1 (`hide`) enabled, `never` (r3) wins!
    let (r1, _) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r1.id.clone(),
                version: r1.version,
                enabled: true,
            },
            t("11:27"),
        )
        .unwrap();
    // Turn r3 off: r1 (`hide`) is enabled so `both` re-points to r1.
    let (r3, _) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r3.id.clone(),
                version: r3.version,
                enabled: false,
            },
            t("11:28"),
        )
        .unwrap();
    assert_eq!(
        state(&store, &both),
        ProposalState::Hidden { rule: title(&r1) }
    );
    // Now turn r3 (`never`) back on AND add another `hide` rule r4 (formatting): both r3 and r4
    // are enabled while `both` is still hidden by r1. Turn r1 off -> `never` (r3) must beat `hide` (r4)!
    let (r3, _) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r3.id.clone(),
                version: r3.version,
                enabled: true,
            },
            t("11:29"),
        )
        .unwrap();
    let (_r4, _) = add(
        &mut store,
        "Third hide",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r1.id.clone(),
                version: r1.version,
                enabled: false,
            },
            t("11:30"),
        )
        .unwrap();
    assert_eq!(
        state(&store, &both),
        ProposalState::Hidden { rule: title(&r3) },
        "never beats hide on re-point, matching arrival order"
    );
}

#[test]
fn guide_rule_changes_and_disabled_remove_undo_write_no_activity() {
    let mut store = world();
    let (_, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    let (g, out) = add(
        &mut store,
        "Be brief",
        json!({"does": "guide", "kind": "change.comment"}),
        true,
    );
    assert_eq!(out, Executed::default());
    let (g, out) = store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: g.id.clone(),
                version: g.version,
                enabled: false,
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(out, Executed::default());
    // Removing a disabled rule and undoing it crosses nothing.
    let (g, out) = store
        .remove_rule(
            &RemoveRule {
                id: g.id.clone(),
                version: g.version,
            },
            t("11:22"),
        )
        .unwrap();
    assert_eq!(out, Executed::default());
    let (_, out) = store
        .undo_rule(
            &UndoRule {
                id: g.id.clone(),
                version: g.version,
            },
            t("11:23"),
        )
        .unwrap();
    assert_eq!(out, Executed::default());
    assert!(rule_items(&store).is_empty());
}

// ---------------------------------------------------------------------------------------------
// Activity filters: All and Rules include Happened::Rule; AsYou, Agents, Bridges exclude it.

#[test]
fn rule_activity_appears_under_all_and_rules_only() {
    let mut store = world();
    let (_, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    let (_, out) = add(
        &mut store,
        "Hide formatting",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    assert_eq!(out.activity.len(), 1);
    for (filter, expected) in [
        (ActivityFilter::All, 1),
        (ActivityFilter::Rules, 1),
        (ActivityFilter::AsYou, 0),
        (ActivityFilter::Agents, 0),
        (ActivityFilter::Bridges, 0),
    ] {
        let items = store
            .activity(&ListActivity {
                filter,
                ..Default::default()
            })
            .unwrap()
            .items;
        assert_eq!(items.len(), expected, "{filter:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Agent runs' arrival-hides: tallied in agent_rule_hides, written on end_run and interrupt_runs.

#[test]
fn agent_run_arrival_hides_write_one_item_per_rule_on_end_run_and_on_interrupt() {
    let mut store = world();
    let (r_fmt, _) = add(
        &mut store,
        "Hide formatting",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        true,
    );
    let (r_nam, _) = add(
        &mut store,
        "Hide naming",
        json!({"does": "hide", "kind": "change.comment", "findings": ["naming"]}),
        true,
    );

    // An ordinary dev.propose hides without tallying an agent run or writing a rule item.
    let _ = propose(
        &mut store,
        &comment("dev-1", Some(FindingCategory::Formatting)),
    );
    assert_eq!(count(&store, "agent_rule_hides"), 0);
    assert!(rule_items(&store).is_empty());

    // Start an agent session and its first run.
    let s1 = session(
        &mut store,
        "11:10",
        AgentRole::Reviewer,
        None,
        MayPropose::Any,
        None,
    );
    store.start_run(&s1.id, "run-1", t("11:10").into()).unwrap();

    // Two formatting findings (r_fmt), one naming finding (r_nam), one docs finding (not hidden).
    for (key, finding) in [
        ("a1", Some(FindingCategory::Formatting)),
        ("a2", Some(FindingCategory::Naming)),
        ("a3", Some(FindingCategory::Docs)),
        ("a4", Some(FindingCategory::Formatting)),
    ] {
        let mut p = comment(key, finding);
        p.workstream = Target::None;
        let mut params = p;
        // Distinct targets so propose_as_agent creates separate cards rather than revising one.
        params.payload = json!({
            "change": format!("gitlab:mr:pay/api!{key}"),
            "text": format!("Finding {key}"),
        });
        params.context.events.clear();
        store
            .propose_as_agent(&s1.id, &params, &Accept, t("11:11"))
            .unwrap();
    }
    // While the run is open: tallied in agent_rule_hides, no Activity item yet.
    assert_eq!(count(&store, "agent_rule_hides"), 2);
    assert!(rule_items(&store).is_empty());

    // End the run: writes one item per rule (in rule order), clears agent_rule_hides.
    let ended = store
        .end_run(&s1.id, RunOutcome::Rested, t("11:12").into(), None)
        .unwrap();
    assert_eq!(count(&store, "agent_rule_hides"), 0);
    assert_eq!(ended.activity.len(), 2);
    let a0 = store.activity_item(&ended.activity[0]).unwrap().unwrap();
    let a1 = store.activity_item(&ended.activity[1]).unwrap().unwrap();
    assert_eq!(activity_counts(&a0), ("Hide formatting", 2, 0, 0));
    assert_eq!(activity_counts(&a1), ("Hide naming", 1, 0, 0));
    assert_eq!(a0.at, t("11:12").into());
    assert_eq!(a1.at, t("11:12").into());

    // A second run that hides nothing writes no rule item.
    store.start_run(&s1.id, "run-2", t("11:13").into()).unwrap();
    let ended2 = store
        .end_run(&s1.id, RunOutcome::Rested, t("11:14").into(), None)
        .unwrap();
    assert!(ended2.activity.is_empty());
    assert_eq!(rule_items(&store).len(), 2);

    // An interrupted run (after earlier ended runs on the same session!) tallies against the open
    // run only and flushes its arrival-hides via interrupt_runs.
    store.start_run(&s1.id, "run-3", t("11:15").into()).unwrap();
    let mut p = comment("a5", Some(FindingCategory::Formatting));
    p.workstream = Target::None;
    p.payload = json!({"change": "gitlab:mr:pay/api!a5", "text": "Nit"});
    p.context.events.clear();
    store
        .propose_as_agent(&s1.id, &p, &Accept, t("11:16"))
        .unwrap();
    assert_eq!(count(&store, "agent_rule_hides"), 1);

    let interrupted = store.interrupt_runs().unwrap();
    assert_eq!(interrupted.runs, 1);
    assert_eq!(count(&store, "agent_rule_hides"), 0);
    assert_eq!(interrupted.activity.len(), 1);
    let item = store
        .activity_item(&interrupted.activity[0])
        .unwrap()
        .unwrap();
    assert_eq!(activity_counts(&item), ("Hide formatting", 1, 0, 0));
    assert_eq!(applied(&store, &r_fmt.id), 4);
    assert_eq!(applied(&store, &r_nam.id), 1);
}

// ---------------------------------------------------------------------------------------------
// V53 migration: activity rebuilt with rows and seqs kept, lapses FK intact, CHECKs & triggers.

#[track_caller]
fn sql_refused(r: rusqlite::Result<usize>, words: &str) {
    let e = r.expect_err(words).to_string();
    assert!(e.contains(words), "{e} (wanted {words})");
}

#[test]
fn v52_upgrades_and_downgrades_with_activity_and_lapses_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reeval.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    // Add a disposition row and a source lapse so `activity` has multiple types and `lapses`
    // holds a row referencing `activity(id)` across the rebuild.
    let (dis, _) = propose(&mut s, &comment("mig-1", None));
    s.dismiss(&DismissProposal { id: dis }, t("10:02")).unwrap();
    let _ = s
        .bridge_behind(
            &bridge("slack"),
            Some(crate::store::BridgeLag::Degraded),
            t("10:00"),
            t("10:05"),
        )
        .unwrap();
    assert!(count(&s, "activity") >= 2);
    assert_eq!(count(&s, "lapses"), 1);

    s.connection()
        .execute_batch(wire_migration::UNDO_V53)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 52);
    let old_rows: Vec<(i64, String, String)> = s
        .connection()
        .prepare("SELECT seq, id, type FROM activity ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let old = (schema(s.connection()), dump(&s));
    drop(s);

    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();
    let mut s = Store::open(&copy).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    let c = s.connection();
    // foreign_keys is back on after REBUILDS, integrity and FKs are clean.
    let fk: i64 = c
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
    let ok: String = c
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    let broken: i64 = c
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    // Every activity row kept its exact seq, id, type.
    let after_rows: Vec<(i64, String, String)> = c
        .prepare("SELECT seq, id, type FROM activity ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(after_rows, old_rows);

    // Add a rule so we can test the new CHECKs and triggers on activity and agent_rule_hides.
    let (rule, _) = add(
        &mut s,
        "Hide formatting",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
        false,
    );
    let c = s.connection();
    let rule_seq: i64 = c
        .query_row(
            "SELECT seq FROM rules WHERE id = ?1",
            [rule.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    // Valid rule row inserts.
    c.execute(
        "INSERT INTO activity (id, at, type, rule, hidden, held, shown)
         VALUES ('act_00000000000000000000000099', 1, 'rule', ?1, 1, 0, 0)",
        [rule_seq],
    )
    .unwrap();
    // Trigger blocks UPDATE on new columns and DELETE.
    for col in ["rule", "hidden", "held", "shown"] {
        sql_refused(
            c.execute(
                &format!(
                    "UPDATE activity SET {col} = 2 WHERE id = 'act_00000000000000000000000099'"
                ),
                [],
            ),
            "Activity is appended to, never changed",
        );
    }
    sql_refused(
        c.execute(
            "DELETE FROM activity WHERE id = 'act_00000000000000000000000099'",
            [],
        ),
        "Activity is appended to, never changed",
    );
    // CHECKs refuse zero total counts, missing rule/counts, negative counts, non-rule carrying rule,
    // and rule carrying proposal_id or workstream_id.
    sql_refused(
        c.execute(
            "INSERT INTO activity (id, at, type, rule, hidden, held, shown)
             VALUES ('act_00000000000000000000000098', 1, 'rule', ?1, 0, 0, 0)",
            [rule_seq],
        ),
        "CHECK constraint failed",
    );
    sql_refused(
        c.execute(
            "INSERT INTO activity (id, at, type, rule, hidden, held, shown)
             VALUES ('act_00000000000000000000000097', 1, 'rule', NULL, 1, 0, 0)",
            [],
        ),
        "CHECK constraint failed",
    );
    sql_refused(
        c.execute(
            "INSERT INTO activity (id, at, type, rule, hidden, held, shown)
             VALUES ('act_00000000000000000000000096', 1, 'source', ?1, 1, 0, 0)",
            [rule_seq],
        ),
        "CHECK constraint failed",
    );
    sql_refused(
        c.execute(
            "INSERT INTO activity (id, at, type, rule, hidden, held, shown)
             VALUES ('act_00000000000000000000000095', 1, 'rule', ?1, -1, 2, 0)",
            [rule_seq],
        ),
        "CHECK constraint failed",
    );
    let existing_prop: String = c
        .query_row("SELECT id FROM proposals LIMIT 1", [], |r| r.get(0))
        .unwrap();
    sql_refused(
        c.execute(
            "INSERT INTO activity (id, at, type, proposal_id, rule, hidden, held, shown)
             VALUES ('act_00000000000000000000000094', 1, 'rule', ?1, ?2, 1, 0, 0)",
            rusqlite::params![existing_prop, rule_seq],
        ),
        "CHECK constraint failed",
    );
    // activity_by_proposal index survived the rebuild.
    let has_idx: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'activity_by_proposal')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has_idx);
    // agent_rule_hides refuses invalid FK and hidden = 0 on a valid run.
    sql_refused(
        c.execute(
            "INSERT INTO agent_rule_hides (run_seq, rule, hidden) VALUES (999999, ?1, 1)",
            [rule_seq],
        ),
        "FOREIGN KEY constraint failed",
    );
    let sess = session(
        &mut s,
        "10:10",
        AgentRole::Reviewer,
        None,
        MayPropose::Any,
        None,
    );
    s.start_run(&sess.id, "mig-run", t("10:10").into()).unwrap();
    let run_seq: i64 = s
        .connection()
        .query_row(
            "SELECT seq FROM agent_runs WHERE run_id = 'mig-run'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    sql_refused(
        s.connection().execute(
            "INSERT INTO agent_rule_hides (run_seq, rule, hidden) VALUES (?1, ?2, 0)",
            rusqlite::params![run_seq, rule_seq],
        ),
        "CHECK constraint failed",
    );
    // Restore original pre-rule state and downgrade via UNDO_V53 to match V52 identically.
    let copy2 = dir.path().join("copy2.db");
    std::fs::copy(&path, &copy2).unwrap();
    let s2 = Store::open(&copy2).unwrap();
    s2.connection()
        .execute_batch(wire_migration::UNDO_V53)
        .unwrap();
    assert_eq!((schema(s2.connection()), dump(&s2)), old);
}

#[test]
fn editing_or_undoing_an_active_never_or_ask_rule_reevaluates_immediately() {
    let mut store = world();
    // Put slack message.reply on Countdown so we can watch active edits withdraw countdowns.
    store
        .set_autonomy(
            &armageddon_proto::local_api::autonomy::SetAutonomy {
                bridge: bridge("slack"),
                kind: "message.reply".parse().unwrap(),
                scope: None,
                level: armageddon_proto::local_api::autonomy::Level::Countdown { seconds: 120 },
                confirmed: false,
            },
            t("11:10"),
        )
        .unwrap();
    let (cd, _) = propose(&mut store, &dev(&previews()[0], "cd-edit"));
    assert!(matches!(
        state(&store, &cd),
        ProposalState::CountingDown { .. }
    ));
    let target = get(&store, &cd).action.unwrap().payload["in"]
        .as_str()
        .unwrap()
        .to_owned();

    // Active `never` rule starts pointing elsewhere, then is edited to cover `target`.
    let (r, _) = add(
        &mut store,
        "Never target",
        json!({"does": "never", "bridge": "slack", "target": "slack:msg:C9999:1"}),
        true,
    );
    assert!(matches!(
        state(&store, &cd),
        ProposalState::CountingDown { .. }
    ));
    let (r, out) = store
        .edit_rule(
            &EditRule {
                id: r.id.clone(),
                version: r.version,
                name: None,
                does: Some(part(
                    json!({"does": "never", "bridge": "slack", "target": target}),
                )),
            },
            t("11:19"),
        )
        .unwrap();
    assert_eq!(out.changed.len(), 1);
    assert_eq!(out.changed[0].proposal, cd);
    assert_eq!(
        state(&store, &cd),
        ProposalState::Hidden { rule: title(&r) }
    );
    assert_eq!(r.applied, 1);

    // Undoing the active edit brings the card back to Pending.
    let (r, out) = store
        .undo_rule(
            &UndoRule {
                id: r.id.clone(),
                version: r.version,
            },
            t("11:20"),
        )
        .unwrap();
    assert_eq!(out.returned, vec![cd.clone()]);
    assert_eq!(state(&store, &cd), ProposalState::Pending);
    assert_eq!(r.applied, 1);

    // Active `ask` rule edited from another kind to `message.reply` in `mentions` withdraws a
    // live policy countdown.
    let (cd2, _) = propose(&mut store, &dev(&previews()[0], "cd-ask"));
    assert!(matches!(
        state(&store, &cd2),
        ProposalState::CountingDown { .. }
    ));
    let (ask_rule, _) = add(
        &mut store,
        "Ask on reply",
        json!({"does": "ask", "bridge": "slack", "kind": "message.react", "scope": "mentions"}),
        true,
    );
    assert!(matches!(
        state(&store, &cd2),
        ProposalState::CountingDown { .. }
    ));
    let (ask_rule, out) = store
        .edit_rule(
            &EditRule {
                id: ask_rule.id.clone(),
                version: ask_rule.version,
                name: None,
                does: Some(part(
                    json!({"does": "ask", "bridge": "slack", "kind": "message.reply", "scope": "mentions"}),
                )),
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(out.changed.len(), 1);
    assert_eq!(out.changed[0].proposal, cd2);
    assert_eq!(state(&store, &cd2), ProposalState::Pending);
    assert_eq!(ask_rule.applied, 1);
}
