//! Your rules where proposals arrive (rule 1): `hide` makes it hidden by the rule, `never`
//! refuses it, and `ask` holds it at *Ask*; each counts as applied.

use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{CheckedBy, RestoreProposal, RuleTitle};
use armageddon_proto::local_api::rules::{
    AddRule, FindingCategory, RemoveRule, RuleBook, RulePart, SetRuleEnabled,
};
use armageddon_proto::local_api::{ApiErrorCode, ProposalState};

use super::super::autonomy::level_of;
use super::agent::drafter;
use super::autonomy::{declare_scopes, kind, set, to_exec};
use super::*;
use crate::effects::{Effect, Executed, PostAnswer};

fn add(store: &mut Store, name: &str, does: Value) -> RuleTitle {
    let (rule, _) = store
        .add_rule(
            &AddRule {
                name: name.to_owned(),
                does: serde_json::from_value::<RulePart>(does).unwrap(),
                enabled: true,
            },
            t("10:00"),
        )
        .unwrap();
    RuleTitle {
        id: rule.id,
        name: rule.name,
    }
}

fn applied(store: &Store) -> Vec<(String, u32)> {
    let RuleBook { rules, .. } = store.rules_book().unwrap();
    rules.into_iter().map(|r| (r.name, r.applied)).collect()
}

fn off(store: &mut Store, rule: &RuleTitle) {
    let version = store
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == rule.id)
        .unwrap()
        .version;
    store
        .set_rule_enabled(
            &SetRuleEnabled {
                id: rule.id.clone(),
                version,
                enabled: false,
            },
            t("10:01"),
        )
        .unwrap();
}

/// The comment on pay/api!118, a review finding of `finding`, under `key`.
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

const HIDE: &str = "Hide formatting findings";

#[test]
fn a_hide_rule_hides_the_findings_it_names_as_they_arrive() {
    let mut store = world();
    set(&mut store, "gitlab", "change.comment", None, Level::Auto).unwrap();
    let rule = add(
        &mut store,
        HIDE,
        json!({"does": "hide", "kind": "change.comment", "findings": ["naming", "formatting"]}),
    );
    let (id, out) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    assert_eq!(
        state(&store, &id),
        ProposalState::Hidden { rule: rule.clone() }
    );
    assert_eq!(out, Executed::default(), "nothing is approved or sent");
    assert_eq!(count(&store, "approvals"), 0);
    assert_eq!(applied(&store), [(HIDE.to_owned(), 1)]);
    let (id, _) = propose(&mut store, &comment("f2", Some(FindingCategory::Naming)));
    assert_eq!(state(&store, &id), ProposalState::Hidden { rule });
    assert_eq!(applied(&store), [(HIDE.to_owned(), 2)]);

    // Another finding, or none, goes at its level: approved by auto.
    for (key, finding) in [("f3", Some(FindingCategory::Docs)), ("f4", None)] {
        let (id, _) = propose(&mut store, &comment(key, finding));
        assert!(
            !matches!(state(&store, &id), ProposalState::Hidden { .. }),
            "{key}"
        );
    }
    assert_eq!(count(&store, "approvals"), 2);
    assert_eq!(applied(&store), [(HIDE.to_owned(), 2)]);
}

#[test]
fn a_hide_rule_hides_only_its_kind_and_bridge_while_on() {
    let mut store = world();
    let other_bridge = add(
        &mut store,
        "On Slack",
        json!({"does": "hide", "kind": "change.comment", "bridge": "slack", "findings": ["formatting"]}),
    );
    add(
        &mut store,
        "Approvals",
        json!({"does": "hide", "kind": "change.approve", "findings": ["formatting"]}),
    );
    let (id, _) = propose(
        &mut store,
        &comment("f1", Some(FindingCategory::Formatting)),
    );
    assert_eq!(state(&store, &id), ProposalState::Pending);
    off(&mut store, &other_bridge);
    let gitlab = add(
        &mut store,
        "On GitLab",
        json!({"does": "hide", "kind": "change.comment", "bridge": "gitlab", "findings": ["formatting"]}),
    );
    let later = add(
        &mut store,
        "Later",
        json!({"does": "hide", "kind": "change.comment", "findings": ["formatting"]}),
    );
    let (id, _) = propose(
        &mut store,
        &comment("f2", Some(FindingCategory::Formatting)),
    );
    assert_eq!(
        state(&store, &id),
        ProposalState::Hidden {
            rule: gitlab.clone()
        },
        "the first added"
    );
    off(&mut store, &gitlab);
    let (id, _) = propose(
        &mut store,
        &comment("f3", Some(FindingCategory::Formatting)),
    );
    assert_eq!(
        state(&store, &id),
        ProposalState::Hidden {
            rule: later.clone()
        }
    );
    let version = 1;
    store
        .remove_rule(
            &RemoveRule {
                id: later.id.clone(),
                version,
            },
            t("10:02"),
        )
        .unwrap();
    let (id, _) = propose(
        &mut store,
        &comment("f4", Some(FindingCategory::Formatting)),
    );
    assert_eq!(state(&store, &id), ProposalState::Pending, "removed");
    assert_eq!(
        applied(&store),
        [
            ("On Slack".to_owned(), 0),
            ("Approvals".to_owned(), 0),
            // f1 was hidden when the rule turned on, f2 when it arrived.
            ("On GitLab".to_owned(), 2),
        ]
    );
}

/// A rule can't name correctness or security, and one written past the check still doesn't
/// hide them.
#[test]
fn correctness_and_security_are_never_hidden() {
    let mut store = world();
    store
        .connection()
        .execute(
            r#"INSERT INTO rules (id, version, name, does, origin, enabled, removed, change,
                 updated_at)
               VALUES ('rule_00000000000000000000000001', 1, 'All', '{"does":"hide",
                 "kind":"change.comment","findings":["correctness","security"]}',
                 '{"origin":"you_said","at":"2026-12-15T10:00:00Z"}', 1, 0,
                 '{"change":"added"}', 0)"#,
            [],
        )
        .unwrap();
    for (key, finding) in [
        ("f1", FindingCategory::Correctness),
        ("f2", FindingCategory::Security),
    ] {
        let (id, _) = propose(&mut store, &comment(key, Some(finding)));
        assert_eq!(state(&store, &id), ProposalState::Pending);
    }
}

const NEVER: &str = "Never post in #checkout-oncall";

#[test]
fn a_never_rule_refuses_what_would_go_to_its_target_naming_the_rule() {
    let mut store = world();
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    add(
        &mut store,
        NEVER,
        json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0456"}),
    );
    let before = count(&store, "proposals");
    let error = refused(store.propose(
        &dev(&previews()[3], "p1"),
        &Author::Dev,
        &Accept,
        t("11:18"),
    ));
    assert_eq!(error.code, ApiErrorCode::InvalidParams);
    assert_eq!(error.details.path.as_deref(), Some("payload.to"));
    assert_eq!(
        error.message,
        "The person's rule \"Never post in #checkout-oncall\" stops this"
    );
    assert_eq!(count(&store, "proposals"), before);
    assert_eq!(
        applied(&store),
        [(NEVER.to_owned(), 1)],
        "kept though refused"
    );
    // Another place goes at its level.
    let (id, _) = propose(&mut store, &to_exec("p2"));
    assert!(matches!(state(&store, &id), ProposalState::Sending { .. }));
    assert_eq!(applied(&store), [(NEVER.to_owned(), 1)]);
}

#[test]
fn a_never_rule_off_or_on_another_bridge_stops_nothing_and_never_wins_first() {
    let mut store = world();
    let rule = add(
        &mut store,
        NEVER,
        json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0456"}),
    );
    add(
        &mut store,
        "Elsewhere",
        json!({"does": "never", "bridge": "gitlab", "target": "slack:channel:C0456"}),
    );
    // The kind at Never refuses as it always did, and the rule isn't what stopped it.
    set(&mut store, "slack", "message.send", None, Level::Never).unwrap();
    let error = refused(store.propose(
        &dev(&previews()[3], "p1"),
        &Author::Dev,
        &Accept,
        t("11:18"),
    ));
    assert_eq!(error.message, "The person set this kind to Never");
    assert_eq!(
        applied(&store),
        [(NEVER.to_owned(), 0), ("Elsewhere".to_owned(), 0)]
    );
    set(&mut store, "slack", "message.send", None, Level::Ask).unwrap();
    off(&mut store, &rule);
    let (id, _) = propose(&mut store, &dev(&previews()[3], "p2"));
    assert_eq!(state(&store, &id), ProposalState::Pending);
}

#[test]
fn an_agents_proposal_a_never_rule_stops_is_counted() {
    let mut store = world();
    let s = drafter(&mut store, "11:10", None);
    add(
        &mut store,
        "Not Dana's thread",
        json!({"does": "never", "bridge": "slack", "target": "slack:msg:C0123:1734259200.000100"}),
    );
    let error =
        refused(store.propose_as_agent(&s.id, &dev(&previews()[0], "k1"), &Accept, t("11:18")));
    assert_eq!(error.details.path.as_deref(), Some("payload.in"));
    assert_eq!(count(&store, "proposals"), 0);
    assert_eq!(applied(&store), [("Not Dana's thread".to_owned(), 1)]);
}

const ASK: &str = "Ask before posting in #checkout-oncall";

#[test]
fn an_ask_rule_holds_for_you_what_would_count_down_or_go_on_its_own() {
    for level in [Level::Auto, Level::Countdown { seconds: 30 }] {
        let mut store = world();
        declare_scopes(&mut store);
        set(&mut store, "slack", "message.send", None, level).unwrap();
        let rule = add(
            &mut store,
            ASK,
            json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
        );
        let (id, out) = propose(&mut store, &dev(&previews()[3], "p1"));
        assert_eq!(state(&store, &id), ProposalState::Pending, "{level:?}");
        assert_eq!(out, Executed::default());
        assert_eq!(
            (count(&store, "approvals"), count(&store, "countdowns")),
            (0, 0)
        );
        assert_eq!(applied(&store), [(ASK.to_owned(), 1)]);
        let payload = dev(&previews()[3], "x").payload;
        let decided = level_of(
            store.connection(),
            &bridge("slack"),
            &kind("message.send"),
            &payload,
        )
        .unwrap();
        assert_eq!(
            (decided.level, decided.held.map(|h| h.title)),
            (Level::Ask, Some(rule))
        );
    }
}

#[test]
fn an_ask_rule_holds_nothing_already_waiting_for_you_or_out_of_its_scope() {
    let mut store = world();
    declare_scopes(&mut store);
    add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
    );
    // At Ask already, it held nothing.
    let (id, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    assert_eq!(state(&store, &id), ProposalState::Pending);
    assert_eq!(applied(&store), [(ASK.to_owned(), 0)]);
    // Another kind, or another scope the target is known in, goes at its level.
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    set(&mut store, "slack", "message.react", None, Level::Auto).unwrap();
    add(
        &mut store,
        "Ask in #team-payments",
        json!({"does": "ask", "bridge": "slack", "kind": "message.react", "scope": "channel:C0123"}),
    );
    let (id, _) = propose(&mut store, &dev(&previews()[4], "p2"));
    assert!(
        matches!(state(&store, &id), ProposalState::Sending { .. }),
        "{:?}",
        state(&store, &id)
    );
    assert_eq!(
        applied(&store),
        [(ASK.to_owned(), 0), ("Ask in #team-payments".to_owned(), 0)]
    );
}

/// A place no scope has reported may be in the rule's: it waits for you, as with an override.
#[test]
fn an_ask_rule_holds_a_target_no_scope_has_reported() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
    );
    let (id, _) = propose(&mut store, &to_exec("p1"));
    assert_eq!(state(&store, &id), ProposalState::Pending);
    assert_eq!(applied(&store), [(ASK.to_owned(), 1)]);
}

/// A countdown that ends under an ask rule made since goes back to you, the rule applied.
#[test]
fn a_countdown_that_ends_under_an_ask_rule_goes_back_to_you() {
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
    let (id, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    assert!(matches!(
        state(&store, &id),
        ProposalState::CountingDown { .. }
    ));
    add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
    );
    let out = store.wake(t("11:19")).unwrap();
    assert!(out.effects.is_empty(), "{out:?}");
    assert_eq!(state(&store, &id), ProposalState::Pending);
    assert_eq!(count(&store, "countdowns"), 0);
    assert_eq!(applied(&store), [(ASK.to_owned(), 1)]);
}

// ---------------------------------------------------------------------------------------------
// At dispatch: before the first Post.

/// The card a send your rule stopped shows: not sent, by the daemon, the rule's name found.
#[track_caller]
fn stopped_by(store: &Store, id: &ProposalId, rule: &str) {
    match state(store, id) {
        ProposalState::NotSent {
            precondition,
            found,
            by,
            changed_at,
            ..
        } => {
            assert_eq!(precondition.as_str(), armageddon_proto::vocab::RULE);
            assert_eq!(found.as_deref(), Some(rule));
            assert_eq!((by, changed_at), (CheckedBy::Daemon, None));
        }
        other => panic!("{other:?}"),
    }
}

fn posts(effects: &[Effect]) -> Vec<(IdempotencyKey, u32)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Post { key, call, .. } => Some((key.clone(), *call)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_never_rule_stops_even_a_send_you_approved_before_its_first_post() {
    let mut store = world();
    let (id, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    add(
        &mut store,
        NEVER,
        json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0456"}),
    );
    // Turning the rule on hid the pending card; Show anyway brings it back, and the rule still
    // stops the send at dispatch.
    store
        .restore(&RestoreProposal { id: id.clone() }, t("11:19"))
        .unwrap();
    let approved = store
        .approve(&approve_params(&store, &id), t("11:20"))
        .unwrap();
    assert!(
        posts(&approved.effects).is_empty(),
        "{:?}",
        approved.effects
    );
    stopped_by(&store, &id, NEVER);
    assert_eq!(applied(&store), [(NEVER.to_owned(), 2)]);
}

#[test]
fn an_auto_send_retried_under_an_ask_rule_made_since_is_not_sent() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    let (id, out) = propose(&mut store, &dev(&previews()[3], "p1"));
    let [(key, call)] = posts(&out.effects).try_into().unwrap();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("refused".into()),
            t("11:18"),
        )
        .unwrap();
    add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
    );
    let out = store.wake(t("11:25")).unwrap();
    assert!(posts(&out.effects).is_empty(), "{out:?}");
    stopped_by(&store, &id, ASK);
    assert_eq!(applied(&store), [(ASK.to_owned(), 1)]);
}

/// Without the rule, the same retry posts again: what stopped it was the rule.
#[test]
fn an_auto_send_retried_with_no_rule_posts_again() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    let (_, out) = propose(&mut store, &dev(&previews()[3], "p1"));
    let [(key, call)] = posts(&out.effects).try_into().unwrap();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("refused".into()),
            t("11:18"),
        )
        .unwrap();
    let out = store.wake(t("11:25")).unwrap();
    assert_eq!(posts(&out.effects), [(key, call + 1)]);
}

#[test]
fn an_ask_rule_never_takes_back_what_you_approved() {
    let mut store = world();
    declare_scopes(&mut store);
    let (id, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
    );
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    let approved = store
        .approve(&approve_params(&store, &id), t("11:20"))
        .unwrap();
    assert_eq!(posts(&approved.effects).len(), 1, "{:?}", approved.effects);
    assert_eq!(applied(&store), [(ASK.to_owned(), 0)]);
}

/// Only an ask rule that is on, not removed, and on this bridge and kind holds; a rule of another
/// part with the same bridge and kind holds nothing.
#[test]
fn an_ask_rule_holds_only_while_on_and_for_its_own_bridge_and_kind() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    let scope = "channel:C0456";
    add(
        &mut store,
        "Elsewhere",
        json!({"does": "ask", "bridge": "gitlab", "kind": "message.send", "scope": scope}),
    );
    add(
        &mut store,
        "Reactions",
        json!({"does": "ask", "bridge": "slack", "kind": "message.react", "scope": scope}),
    );
    add(
        &mut store,
        "Short",
        json!({"does": "guide", "bridge": "slack", "kind": "message.send"}),
    );
    let mine = add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": scope}),
    );
    off(&mut store, &mine);
    let removed = add(
        &mut store,
        "Removed",
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": scope}),
    );
    store
        .remove_rule(
            &RemoveRule {
                id: removed.id,
                version: 1,
            },
            t("10:02"),
        )
        .unwrap();
    let (id, _) = propose(&mut store, &dev(&previews()[3], "p1"));
    assert!(
        matches!(state(&store, &id), ProposalState::Sending { .. }),
        "{:?}",
        state(&store, &id)
    );
    assert!(
        applied(&store).iter().all(|(_, n)| *n == 0),
        "{:?}",
        applied(&store)
    );
}

/// In an incident route's exact scope, a place no scope has reported is held only by a rule on
/// that scope: the exact scope is known.
#[test]
fn in_an_exact_scope_only_its_own_ask_rule_holds() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    let exec = to_exec("x").payload;
    let decide = |store: &Store, exact: &str| {
        super::super::autonomy::scoped_level(
            store.connection(),
            &bridge("slack"),
            &kind("message.send"),
            &exec,
            Some(&armageddon_proto::ScopeId::try_from(exact).unwrap()),
        )
        .unwrap()
    };
    add(
        &mut store,
        ASK,
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0456"}),
    );
    let decided = decide(&store, "channel:C0999");
    assert_eq!((decided.level, decided.held), (Level::Auto, None));
    let exec_rule = add(
        &mut store,
        "Ask in #exec",
        json!({"does": "ask", "bridge": "slack", "kind": "message.send", "scope": "channel:C0999"}),
    );
    let decided = decide(&store, "channel:C0999");
    assert_eq!(
        (decided.level, decided.held.map(|h| h.title)),
        (Level::Ask, Some(exec_rule))
    );
}
