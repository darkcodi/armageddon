//! M9-rules-learn (V54): counting dismissed / *Don't bring me this* findings within seven days,
//! suggesting `rule.add` cards (rule 4), accepting them with `RuleOrigin::Learned` and immediate
//! re-evaluation (rule 3), withdrawing superseded cards, and V54 migration invariants.

use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Cause, Defer, DeferProposal, DismissProposal, RestoreProposal, SendFeedback,
    Suggestion,
};
use armageddon_proto::local_api::rules::{
    AddRule, Change, FindingCategory, GetRuleHistory, MAX_RULES, NewRule, RemoveRule, RuleOrigin,
    RulePart, SetRuleEnabled,
};
use armageddon_proto::local_api::{ApiErrorCode, ProposalState, What};
use jiff::SignedDuration;

use super::*;

fn comment(key: &str, finding: Option<FindingCategory>) -> DevPropose {
    let mut params = dev(&previews()[2], key);
    params.packet.finding = finding;
    params
}

fn propose_at(
    store: &mut Store,
    params: &DevPropose,
    at: jiff::Timestamp,
) -> (ProposalId, crate::effects::Executed) {
    let mut params = params.clone();
    if matches!(params.workstream, Target::None) {
        params.workstream = Target::Existing {
            id: default_ws(store),
        };
    }
    let (proposed, out) = store.propose(&params, &Author::Dev, &Accept, at).unwrap();
    (proposed.proposal, out)
}

fn dismiss_at(store: &mut Store, id: &ProposalId, at: jiff::Timestamp) {
    store
        .dismiss(&DismissProposal { id: id.clone() }, at)
        .unwrap();
}

fn not_like_this_at(store: &mut Store, id: &ProposalId, at: jiff::Timestamp) {
    store
        .feedback(
            &SendFeedback {
                id: id.clone(),
                not_like_this: true,
                text: None,
            },
            at,
        )
        .unwrap();
}

fn rule_add_cards(store: &Store) -> Vec<ProposalBrief> {
    let ids: Vec<String> = store
        .connection()
        .prepare("SELECT id FROM proposals WHERE json_extract(suggestion, '$.suggestion') = 'rule.add' ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    ids.into_iter()
        .map(|id| get(store, &id.as_str().try_into().unwrap()).brief)
        .collect()
}

fn days(base: jiff::Timestamp, d: i64, secs: i64) -> jiff::Timestamp {
    base.checked_add(SignedDuration::from_secs(d * 86_400 + secs))
        .unwrap()
}

// ---------------------------------------------------------------------------------------------
// Core flow: 5 dismissals/not_like_this within 7 days -> rule.add card -> accept -> hides next.

#[test]
fn five_dismissals_or_not_like_this_suggest_a_rule_and_accepting_hides_pending_and_next() {
    let mut store = world();
    let t0 = t("10:00");
    let mut still_pending = Vec::new();
    // Mix of dismiss and feedback(not_like_this): 4 produce no card.
    for i in 1..=4 {
        let at = days(t0, 0, i * 60);
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("f{i}"), Some(FindingCategory::Formatting)),
            at,
        );
        if i % 2 == 0 {
            not_like_this_at(&mut store, &id, at);
            still_pending.push(id);
        } else {
            dismiss_at(&mut store, &id, at);
        }
        assert!(rule_add_cards(&store).is_empty(), "after {i}");
    }
    // Leave one extra formatting finding pending to prove accepting runs reeval::on.
    let (pending_fmt, _) = propose_at(
        &mut store,
        &comment("pending-fmt", Some(FindingCategory::Formatting)),
        days(t0, 0, 250),
    );
    still_pending.push(pending_fmt.clone());
    // 5th within 7 days creates the rule.add card.
    let t5 = days(t0, 0, 300);
    let (id5, _) = propose_at(
        &mut store,
        &comment("f5", Some(FindingCategory::Formatting)),
        t5,
    );
    dismiss_at(&mut store, &id5, t5);

    let cards = rule_add_cards(&store);
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    let first_at = armageddon_proto::Timestamp::from(days(t0, 0, 60));
    let expected_rule = NewRule {
        name: "Hide review findings about formatting".to_owned(),
        does: RulePart::Hide {
            kind: "change.comment".try_into().unwrap(),
            bridge: Some(bridge("gitlab")),
            findings: vec![FindingCategory::Formatting],
        },
    };
    assert_eq!(card.state, ProposalState::Pending);
    assert!(card.needs_you);
    assert_eq!(
        card.cause,
        Some(Cause::DismissedOften {
            count: 5,
            since: first_at,
        })
    );
    assert_eq!(
        card.what,
        What::Suggestion(Suggestion::RuleAdd {
            name: "Formatting review findings".to_owned(),
            dismissed: 5,
            since: first_at,
            rule: Some(expected_rule.clone()),
        })
    );

    // Accepting records exactly NewRule, enabled, RuleOrigin::Learned, Change::Accepted,
    // runs reeval::on on `pending_fmt`, clears finding_dismissals, and hides subsequent arrivals.
    let accept_at = days(t0, 0, 400);
    let (accepted, out) = store
        .accept_suggestion(
            &AcceptSuggestion {
                id: card.id.clone(),
            },
            accept_at,
        )
        .unwrap();
    assert!(matches!(
        accepted.state,
        ProposalState::Accepted { at, .. } if at == accept_at.into()
    ));
    let book = store.rules_book().unwrap();
    assert_eq!(book.rules.len(), 1);
    let rule = &book.rules[0];
    assert_eq!(rule.name, expected_rule.name);
    assert_eq!(rule.does, expected_rule.does);
    assert!(rule.enabled);
    assert_eq!(rule.version, 1);
    assert_eq!(rule.applied, 3, "hid f2, f4, and pending_fmt during accept");
    assert_eq!(
        rule.origin,
        RuleOrigin::Learned {
            proposal: card.id.clone(),
            dismissed: 5,
        }
    );
    let hist = store
        .rule_history(&GetRuleHistory {
            id: rule.id.clone(),
        })
        .unwrap();
    assert_eq!(
        hist.versions[0].change,
        Change::Accepted {
            proposal: card.id.clone()
        }
    );
    assert_eq!(count(&store, "finding_dismissals"), 0);
    let held_key: Option<String> = store
        .connection()
        .query_row(
            "SELECT suggestion_key FROM proposals WHERE id = ?1",
            [card.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(held_key, None, "accepting releases suggestion_key");
    assert_eq!(out.withdrawn, still_pending);
    assert_eq!(out.activity.len(), 1);
    assert!(matches!(
        get(&store, &pending_fmt).brief.state,
        ProposalState::Hidden { ref rule } if rule.id == book.rules[0].id
    ));
    let rule_acts = store
        .activity(&ListActivity {
            workstream_id: store
                .connection()
                .query_row(
                    "SELECT workstream_id FROM activity WHERE type = 'rule' LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap()
                .parse()
                .unwrap(),
            filter: ActivityFilter::Rules,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap()
        .items;
    assert_eq!(rule_acts.len(), 1);
    assert!(matches!(
        rule_acts[0].item,
        Happened::Rule {
            hidden: 3,
            held: 0,
            shown: 0,
            ..
        }
    ));

    // Next matching finding is hidden on arrival.
    let (next, _) = propose_at(
        &mut store,
        &comment("f6", Some(FindingCategory::Formatting)),
        days(t0, 0, 500),
    );
    assert!(matches!(
        get(&store, &next).brief.state,
        ProposalState::Hidden { ref rule } if rule.id == book.rules[0].id
    ));
}

// ---------------------------------------------------------------------------------------------
// Per-proposal dedup & exclusions.

#[test]
fn same_card_counts_once_and_non_hideable_or_other_feedback_never_counts() {
    let mut store = world();
    let t0 = t("10:00");
    // Same card given not_like_this twice, dismissed, restored, dismissed again: counts ONCE.
    let (c1, _) = propose_at(
        &mut store,
        &comment("c1", Some(FindingCategory::Naming)),
        t0,
    );
    not_like_this_at(&mut store, &c1, days(t0, 0, 10));
    not_like_this_at(&mut store, &c1, days(t0, 0, 20));
    dismiss_at(&mut store, &c1, days(t0, 0, 30));
    store
        .restore(&RestoreProposal { id: c1.clone() }, days(t0, 0, 40))
        .unwrap();
    dismiss_at(&mut store, &c1, days(t0, 0, 50));
    assert_eq!(count(&store, "finding_dismissals"), 1);

    // feedback(not_like_this: false) never counts.
    let (c2, _) = propose_at(
        &mut store,
        &comment("c2", Some(FindingCategory::Naming)),
        t0,
    );
    store
        .feedback(
            &SendFeedback {
                id: c2,
                not_like_this: false,
                text: Some("looks wordy".to_owned()),
            },
            days(t0, 0, 60),
        )
        .unwrap();
    assert_eq!(count(&store, "finding_dismissals"), 1);

    // Missing finding, Correctness, and Security never count (even 5 of each).
    for (prefix, cat) in [
        ("none", None),
        ("corr", Some(FindingCategory::Correctness)),
        ("sec", Some(FindingCategory::Security)),
    ] {
        for i in 1..=5 {
            let (id, _) = propose_at(
                &mut store,
                &comment(&format!("{prefix}{i}"), cat.clone()),
                t0,
            );
            dismiss_at(&mut store, &id, days(t0, 0, 100 + i));
        }
    }
    assert_eq!(count(&store, "finding_dismissals"), 1);
    assert!(rule_add_cards(&store).is_empty());

    // Suggestions never count.
    let sug = suggestion(&mut store, 1);
    not_like_this_at(&mut store, &sug, days(t0, 0, 200));
    dismiss_at(&mut store, &sug, days(t0, 0, 201));
    assert_eq!(count(&store, "finding_dismissals"), 1);

    // Different categories do not mix: 4 Docs dismissals beside 1 Naming dismissal make no card.
    for i in 1..=4 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("doc{i}"), Some(FindingCategory::Docs)),
            t0,
        );
        dismiss_at(&mut store, &id, days(t0, 0, 300 + i));
    }
    assert_eq!(count(&store, "finding_dismissals"), 5);
    assert!(rule_add_cards(&store).is_empty());
}

// ---------------------------------------------------------------------------------------------
// Seven-day rolling window, pruning, and index query plan.

#[test]
fn rolling_seven_day_window_prunes_older_dismissals_and_uses_key_index() {
    let mut store = world();
    let t0 = t("10:00");
    // Query plan uses finding_dismissals_by_key.
    let plan: String = store
        .connection()
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            super::super::suggest::FINDING_DISMISSALS_COUNT
        ))
        .unwrap()
        .query_map(
            rusqlite::params!["gitlab", "change.comment", "style", 0i64],
            |r| r.get::<_, String>(3),
        )
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("finding_dismissals_by_key"),
        "expected finding_dismissals_by_key in:\n{plan}"
    );

    // 2 dismissals at day 0.
    for i in 1..=2 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("old{i}"), Some(FindingCategory::Style)),
            t0,
        );
        dismiss_at(&mut store, &id, days(t0, 0, i));
    }
    // 3 dismissals at day 7 + 10s: the 2 from day 0 are > 7 days old and pruned.
    let t_new = days(t0, 7, 10);
    for i in 1..=3 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("new{i}"), Some(FindingCategory::Style)),
            t_new,
        );
        dismiss_at(&mut store, &id, days(t_new, 0, i));
    }
    assert_eq!(count(&store, "finding_dismissals"), 3, "day-0 rows pruned");
    assert!(rule_add_cards(&store).is_empty());

    // 2 more at day 7 + 20s -> now 5 within 7 days, `since` is day 7 + 11s (first of the 5).
    for i in 4..=5 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("new{i}"), Some(FindingCategory::Style)),
            days(t_new, 0, 10),
        );
        dismiss_at(&mut store, &id, days(t_new, 0, 10 + i));
    }
    let cards = rule_add_cards(&store);
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0].cause,
        Some(Cause::DismissedOften {
            count: 5,
            since: days(t_new, 0, 1).into(),
        })
    );
}

// ---------------------------------------------------------------------------------------------
// One card at a time, none while an enabled rule covers it, and withdrawal on hide turn-on.

#[test]
fn one_card_at_a_time_none_while_covered_and_hide_turn_on_withdraws_undecided_card() {
    let mut store = world();
    let t0 = t("10:00");
    for i in 1..=5 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("t{i}"), Some(FindingCategory::Tests)),
            t0,
        );
        dismiss_at(&mut store, &id, days(t0, 0, i));
    }
    assert_eq!(rule_add_cards(&store).len(), 1);
    let card_id = rule_add_cards(&store)[0].id.clone();

    // 6th dismissal makes no second card.
    let (id6, _) = propose_at(&mut store, &comment("t6", Some(FindingCategory::Tests)), t0);
    dismiss_at(&mut store, &id6, days(t0, 0, 6));
    assert_eq!(rule_add_cards(&store).len(), 1);

    // Defer the card: still undecided -> still blocks a second card, and hide turn-on withdraws it.
    store
        .defer(
            &DeferProposal {
                id: card_id.clone(),
                until: Defer::Time {
                    at: days(t0, 1, 0).into(),
                },
            },
            days(t0, 0, 7),
        )
        .unwrap();
    let (id7, _) = propose_at(&mut store, &comment("t7", Some(FindingCategory::Tests)), t0);
    dismiss_at(&mut store, &id7, days(t0, 0, 8));
    assert_eq!(rule_add_cards(&store).len(), 1);

    // A hide rule for another bridge (`slack`) must NOT withdraw the `gitlab` rule.add card.
    store
        .add_rule(
            &AddRule {
                name: "Hide slack test nits".to_owned(),
                does: RulePart::Hide {
                    kind: "change.comment".try_into().unwrap(),
                    bridge: Some(bridge("slack")),
                    findings: vec![FindingCategory::Tests],
                },
                enabled: true,
            },
            days(t0, 0, 8),
        )
        .unwrap();
    assert!(matches!(
        get(&store, &card_id).brief.state,
        ProposalState::Deferred { .. }
    ));

    // Turning on a hide rule covering Tests (even with bridge: None) withdraws the undecided card.
    let (rule, out) = store
        .add_rule(
            &AddRule {
                name: "Hide test nits".to_owned(),
                does: RulePart::Hide {
                    kind: "change.comment".try_into().unwrap(),
                    bridge: None,
                    findings: vec![FindingCategory::Tests],
                },
                enabled: true,
            },
            days(t0, 0, 9),
        )
        .unwrap();
    assert_eq!(out.withdrawn, vec![card_id.clone()]);
    assert!(matches!(
        get(&store, &card_id).brief.state,
        ProposalState::Withdrawn {
            bridge_change: None,
            ..
        }
    ));
    let held_key: Option<String> = store
        .connection()
        .query_row(
            "SELECT suggestion_key FROM proposals WHERE id = ?1",
            [card_id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(held_key, None, "withdrawing releases suggestion_key");

    // While the rule is enabled, 5 more dismissals of Tests findings produce no card.
    for i in 8..=12 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("t{i}"), Some(FindingCategory::Tests)),
            t0,
        );
        // Card arrived hidden; dismiss is allowed on Hidden.
        dismiss_at(&mut store, &id, days(t0, 0, 10 + i));
    }
    assert_eq!(rule_add_cards(&store).len(), 1);
    // Turning the rule off does not resurrect the withdrawn card; 1 more dismissal (total >=5)
    // can now make a fresh card because withdrawing released suggestion_key.
    store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: rule.id,
                version: rule.version,
                enabled: false,
            },
            days(t0, 0, 30),
        )
        .unwrap();
    let (id13, _) = propose_at(
        &mut store,
        &comment("t13", Some(FindingCategory::Tests)),
        days(t0, 0, 31),
    );
    dismiss_at(&mut store, &id13, days(t0, 0, 32));
    let cards = rule_add_cards(&store);
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[1].state, ProposalState::Pending);
}

// ---------------------------------------------------------------------------------------------
// Seven-day cooldown after dismissing a rule.add card, and re-suggest after disabling learned rule.

#[test]
fn dismissing_a_rule_add_card_cools_down_for_seven_days_then_allows_resuggestion() {
    let mut store = world();
    let t0 = t("10:00");
    for i in 1..=5 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("p{i}"), Some(FindingCategory::Performance)),
            t0,
        );
        dismiss_at(&mut store, &id, days(t0, 0, i));
    }
    let card1 = rule_add_cards(&store)[0].id.clone();
    let t_dis = days(t0, 0, 100);
    dismiss_at(&mut store, &card1, t_dis);
    assert_eq!(
        count(&store, "finding_dismissals"),
        0,
        "dismissing the rule.add card answers and clears its key's dismissals"
    );

    // 5 fresh dismissals within 7 days (at day 6): still in cooldown -> no card.
    let t_day6 = days(t_dis, 6, 0);
    for i in 6..=10 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("p{i}"), Some(FindingCategory::Performance)),
            t_day6,
        );
        dismiss_at(&mut store, &id, days(t_day6, 0, i));
    }
    assert_eq!(rule_add_cards(&store).len(), 1);

    // Just before 7 days (6d 23h 59m 59s): still in cooldown.
    let (id11, _) = propose_at(
        &mut store,
        &comment("p11", Some(FindingCategory::Performance)),
        days(t_dis, 7, -1),
    );
    dismiss_at(&mut store, &id11, days(t_dis, 7, -1));
    assert_eq!(rule_add_cards(&store).len(), 1);

    // At exactly 7 days after dismissal: cooldown elapsed, fresh card suggested!
    let (id12, _) = propose_at(
        &mut store,
        &comment("p12", Some(FindingCategory::Performance)),
        days(t_dis, 7, 0),
    );
    dismiss_at(&mut store, &id12, days(t_dis, 7, 0));
    let cards = rule_add_cards(&store);
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[1].state, ProposalState::Pending);
}

#[test]
fn non_review_kind_wording_and_resuggest_after_learned_rule_disabled() {
    let mut store = world();
    let t0 = t("10:00");
    // message.reply with Style finding uses non-review wording.
    for i in 1..=5 {
        let mut p = dev(&previews()[0], &format!("m{i}"));
        p.packet.finding = Some(FindingCategory::Style);
        let (id, _) = propose_at(&mut store, &p, t0);
        dismiss_at(&mut store, &id, days(t0, 0, i));
    }
    let cards = rule_add_cards(&store);
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0].what,
        What::Suggestion(Suggestion::RuleAdd {
            name: "Style findings".to_owned(),
            dismissed: 5,
            since: days(t0, 0, 1).into(),
            rule: Some(NewRule {
                name: "Hide style findings".to_owned(),
                does: RulePart::Hide {
                    kind: "message.reply".try_into().unwrap(),
                    bridge: Some(bridge("slack")),
                    findings: vec![FindingCategory::Style],
                },
            }),
        })
    );
    // Accept, then disable the learned rule.
    store
        .accept_suggestion(
            &AcceptSuggestion {
                id: cards[0].id.clone(),
            },
            days(t0, 0, 10),
        )
        .unwrap();
    let rule = store.rules_book().unwrap().rules.remove(0);
    store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: rule.id,
                version: rule.version,
                enabled: false,
            },
            days(t0, 0, 11),
        )
        .unwrap();
    // 4 new dismissals do NOT re-suggest (old 5 were cleared on accept); 5th DOES!
    for i in 6..=9 {
        let mut p = dev(&previews()[0], &format!("m{i}"));
        p.packet.finding = Some(FindingCategory::Style);
        let (id, _) = propose_at(&mut store, &p, t0);
        dismiss_at(&mut store, &id, days(t0, 0, 20 + i));
    }
    assert_eq!(rule_add_cards(&store).len(), 1);
    let mut p = dev(&previews()[0], "m10");
    p.packet.finding = Some(FindingCategory::Style);
    let (id, _) = propose_at(&mut store, &p, t0);
    dismiss_at(&mut store, &id, days(t0, 0, 30));
    assert_eq!(rule_add_cards(&store).len(), 2);
}

// ---------------------------------------------------------------------------------------------
// Accepting invalid / missing / full rule book cards -> invalid_params at `id`.

#[test]
fn accepting_a_card_whose_rule_is_missing_invalid_or_over_limit_is_refused_at_id() {
    let mut store = world();
    let t0 = t("10:00");
    // 1) Card with rule: None (inserted directly, e.g. legacy).
    let insert_card = |s: &Store, id: &str, sug: Value| {
        s.connection()
            .execute(
                "INSERT INTO proposals (id, created_at, suggestion, state, state_name, state_at, needs_you)
                 VALUES (?1, 0, ?2, '{\"state\":\"pending\"}', 'pending', 0, 1)",
                rusqlite::params![id, sug.to_string()],
            )
            .unwrap();
        ProposalId::try_from(id).unwrap()
    };
    let no_rule = insert_card(
        &store,
        "prop_00000000000000000000000091",
        json!({
            "suggestion": "rule.add",
            "name": "Legacy",
            "dismissed": 5,
            "since": "2026-12-15T10:00:00Z"
        }),
    );
    assert_invalid_at(
        store.accept_suggestion(
            &AcceptSuggestion {
                id: no_rule.clone(),
            },
            t0,
        ),
        "id",
    );
    assert_eq!(get(&store, &no_rule).brief.state, ProposalState::Pending);

    // 2) Card whose rule names a non-hideable category (`security`).
    let bad_cat = insert_card(
        &store,
        "prop_00000000000000000000000092",
        json!({
            "suggestion": "rule.add",
            "name": "Security findings",
            "dismissed": 5,
            "since": "2026-12-15T10:00:00Z",
            "rule": {
                "name": "Hide security findings",
                "does": {
                    "does": "hide",
                    "kind": "change.comment",
                    "bridge": "gitlab",
                    "findings": ["security"]
                }
            }
        }),
    );
    assert_invalid_at(
        store.accept_suggestion(
            &AcceptSuggestion {
                id: bad_cat.clone(),
            },
            t0,
        ),
        "id",
    );
    assert_eq!(get(&store, &bad_cat).brief.state, ProposalState::Pending);
    assert!(store.rules_book().unwrap().rules.is_empty());

    // 3) Valid card refused when MAX_RULES are already listed, then succeeds once room opens.
    for i in 1..=5 {
        let (id, _) = propose_at(
            &mut store,
            &comment(&format!("d{i}"), Some(FindingCategory::Docs)),
            t0,
        );
        dismiss_at(&mut store, &id, days(t0, 0, i));
    }
    let valid_card = rule_add_cards(&store)
        .into_iter()
        .find(|c| c.id != no_rule && c.id != bad_cat)
        .unwrap()
        .id;
    let mut filler = None;
    for n in 0..MAX_RULES {
        let (r, _) = store
            .add_rule(
                &AddRule {
                    name: format!("Filler {n}"),
                    does: RulePart::Guide {
                        bridge: None,
                        kind: None,
                    },
                    enabled: true,
                },
                days(t0, 0, 10),
            )
            .unwrap();
        if filler.is_none() {
            filler = Some(r);
        }
    }
    assert_invalid_at(
        store.accept_suggestion(
            &AcceptSuggestion {
                id: valid_card.clone(),
            },
            days(t0, 0, 20),
        ),
        "id",
    );
    assert_eq!(get(&store, &valid_card).brief.state, ProposalState::Pending);
    assert_eq!(store.rules_book().unwrap().rules.len(), MAX_RULES);

    // Remove one rule -> accept succeeds; accepting a second time is conflict.
    let filler = filler.unwrap();
    store
        .remove_rule(
            &RemoveRule {
                id: filler.id,
                version: filler.version,
            },
            days(t0, 0, 21),
        )
        .unwrap();
    store
        .accept_suggestion(
            &AcceptSuggestion {
                id: valid_card.clone(),
            },
            days(t0, 0, 22),
        )
        .unwrap();
    assert_eq!(store.rules_book().unwrap().rules.len(), MAX_RULES);
    let err =
        refused(store.accept_suggestion(&AcceptSuggestion { id: valid_card }, days(t0, 0, 23)));
    assert_eq!(err.code, ApiErrorCode::Conflict);
}

// ---------------------------------------------------------------------------------------------
// V54 migration: finding_dismissals upgrade, CHECKs and FK.

#[test]
fn v53_upgrades_with_finding_dismissals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("learn.db");
    {
        let mut c = rusqlite::Connection::open(&path).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        crate::store::migrate(&mut c, 53).unwrap();
    }

    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();
    let mut s = Store::open(&copy).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    populate(&mut s);
    let _ = propose_at(
        &mut s,
        &comment("mig-1", Some(FindingCategory::Formatting)),
        t("10:00"),
    );
    let c = s.connection();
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

    // SQL CHECK refuses non-hideable and unknown categories; FK refuses unknown proposal.
    let prop_id: String = c
        .query_row("SELECT id FROM proposals LIMIT 1", [], |r| r.get(0))
        .unwrap();
    for bad in ["correctness", "security", "bogus"] {
        let err = c
            .execute(
                "INSERT INTO finding_dismissals (proposal_id, bridge_id, kind, finding, at)
                 VALUES (?1, 'gitlab', 'change.comment', ?2, 1)",
                rusqlite::params![prop_id, bad],
            )
            .expect_err(bad)
            .to_string();
        assert!(err.contains("CHECK constraint failed"), "{bad}: {err}");
    }
    let err = c
        .execute(
            "INSERT INTO finding_dismissals (proposal_id, bridge_id, kind, finding, at)
             VALUES ('prop_00000000000000000000000000', 'gitlab', 'change.comment', 'formatting', 1)",
            [],
        )
        .expect_err("unknown proposal")
        .to_string();
    assert!(err.contains("FOREIGN KEY constraint failed"), "{err}");
}
