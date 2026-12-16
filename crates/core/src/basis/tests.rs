use armageddon_proto::local_api::Proposal;
use serde_json::json;

use super::*;

/// The Inbox's cards as `proposals.get` answers them (fixtures/local_api).
fn previews() -> Vec<Proposal> {
    serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/objects/previews.json"
    ))
    .unwrap()
}

fn bridge(id: &str) -> BridgeId {
    BridgeId::try_from(id).unwrap()
}

fn names(names: &[&str]) -> Vec<PreconditionName> {
    names
        .iter()
        .map(|n| PreconditionName::try_from(*n).unwrap())
        .collect()
}

/// What the fixtures' bridges declare for each card's kind (SPEC §15.2's table, as their hellos
/// have it).
fn declared(kind: &str) -> Vec<PreconditionName> {
    match kind {
        "message.reply" => names(&["exists", "not_replied_since"]),
        "message.react" | "message.send" => names(&["exists"]),
        "ticket.transition" => names(&["ticket_status"]),
        "change.comment" => names(&["change_head_sha", "exists"]),
        other => panic!("no card of kind {other}"),
    }
}

/// Every card's preconditions, fixed from its context, are the fixture's byte for byte, and
/// so is its hash. The post in #checkout-oncall has none: its bridge declares `exists` for
/// `message.send`, so the fixture's empty set means that bridge's hello declares nothing; the
/// test checks that case with an empty declaration.
#[test]
fn each_cards_preconditions_come_from_its_context() {
    let mut seen = 0;
    for proposal in previews() {
        let armageddon_proto::local_api::What::Action(brief) = &proposal.brief.what else {
            continue;
        };
        let detail = proposal.action.as_ref().unwrap();
        let declared = if detail.preconditions.is_empty() {
            Vec::new()
        } else {
            declared(brief.kind.as_str())
        };
        let fixed = preconditions(
            &brief.bridge,
            &brief.kind,
            &detail.payload,
            &declared,
            &detail.context,
        )
        .unwrap_or_else(|p| panic!("{}: {p:?}", brief.kind));
        assert_eq!(
            serde_json::to_string(&fixed).unwrap(),
            serde_json::to_string(&detail.preconditions).unwrap(),
            "{}",
            brief.kind
        );
        assert_eq!(
            proposal.payload_hash().unwrap().unwrap(),
            detail.payload_hash,
            "{}",
            brief.kind
        );
        seen += 1;
    }
    assert_eq!(seen, 5);
}

/// The ticket's and the change's "where" are their targets, labelled by key, linked as their
/// objects are; the review is about the change's author.
#[test]
fn a_targets_place_is_its_key_and_its_objects_link() {
    let cards = previews();
    for (kind, label) in [
        ("ticket.transition", "PAY-42"),
        ("change.comment", "pay/api!118"),
    ] {
        let card = cards
            .iter()
            .find(|p| matches!(&p.brief.what, armageddon_proto::local_api::What::Action(a) if a.kind.as_str() == kind))
            .unwrap();
        let armageddon_proto::local_api::What::Action(brief) = &card.brief.what else {
            panic!("unexpected")
        };
        let detail = card.action.as_ref().unwrap();
        let target = target(&brief.kind, &detail.payload).unwrap();
        let place = target_place(&brief.bridge, &target, &detail.context);
        assert_eq!(place.label, label);
        assert_eq!(Some(&place), card.brief.place.as_ref(), "{kind}");
    }
    let change = &cards[2];
    let detail = change.action.as_ref().unwrap();
    let target = Ref::try_from("gitlab:mr:pay/api!118").unwrap();
    assert_eq!(
        author(&bridge("gitlab"), &target, &detail.context).as_deref(),
        Some("sam")
    );
    // With nothing about it in the context, the place is the bare key.
    assert_eq!(
        author(&bridge("gitlab-2"), &target, &detail.context),
        None,
        "another bridge's object says nothing of the target"
    );
    let place = target_place(
        &bridge("slack"),
        &Ref::try_from("slack:channel:C0456").unwrap(),
        &Context::default(),
    );
    assert_eq!(place.label, "C0456");
    assert_eq!(place.url, None);
}

/// A declared precondition with nothing to fix it from is refused at the path that lacks it,
/// naming it; a vendor kind gets only `exists`.
#[test]
fn a_declared_precondition_without_its_basis_is_refused() {
    let kind = |k: &str| ActionKind::try_from(k).unwrap();
    let reply = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "On it"});
    let problems = preconditions(
        &bridge("slack"),
        &kind("message.reply"),
        &reply,
        &names(&["exists", "not_replied_since"]),
        &Context::default(),
    )
    .unwrap_err();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "context.events");
    assert!(
        problems[0].message.contains("not_replied_since"),
        "{problems:?}"
    );
    assert!(
        problems[0]
            .message
            .contains("slack:msg:C0123:1734259200.000100")
    );

    let transition = json!({"ticket": "jira:issue:PAY-42", "to_status": "In Review"});
    let problems = preconditions(
        &bridge("jira"),
        &kind("ticket.transition"),
        &transition,
        &names(&["ticket_status"]),
        &Context::default(),
    )
    .unwrap_err();
    assert_eq!(problems[0].path, "context.objects");
    assert!(problems[0].message.contains("ticket_status"));

    let approve = json!({"change": "gitlab:mr:pay/api!118"});
    let problems = preconditions(
        &bridge("gitlab"),
        &kind("change.approve"),
        &approve,
        &names(&["change_head_sha"]),
        &Context::default(),
    )
    .unwrap_err();
    assert_eq!(problems[0].path, "context.objects");

    let vendor = preconditions(
        &bridge("slack"),
        &kind("x.slack.pin"),
        &json!({"on": "slack:msg:C0123:1"}),
        &names(&["exists", "ticket_status", "x_own"]),
        &Context::default(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&vendor).unwrap(),
        json!({"exists": true})
    );

    // Declaring nothing fixes nothing.
    let none = preconditions(
        &bridge("slack"),
        &kind("message.reply"),
        &reply,
        &[],
        &Context::default(),
    )
    .unwrap();
    assert!(none.is_empty());
}

#[test]
fn each_standard_kind_names_its_target() {
    let cases = [
        (
            "message.reply",
            json!({"in": "slack:msg:C1:1"}),
            Some("slack:msg:C1:1"),
        ),
        (
            "message.send",
            json!({"to": "slack:channel:C1"}),
            Some("slack:channel:C1"),
        ),
        (
            "message.react",
            json!({"on": "slack:msg:C1:2"}),
            Some("slack:msg:C1:2"),
        ),
        (
            "ticket.assign",
            json!({"ticket": "jira:issue:P-1"}),
            Some("jira:issue:P-1"),
        ),
        (
            "change.open",
            json!({"project": "gitlab:project:pay/api"}),
            Some("gitlab:project:pay/api"),
        ),
        ("test.echo", json!({"text": "hi"}), None),
        ("x.slack.pin", json!({"on": "slack:msg:C1:2"}), None),
        ("message.reply", json!({"in": 3}), None),
    ];
    for (kind, payload, want) in cases {
        let got = target(&ActionKind::try_from(kind).unwrap(), &payload);
        assert_eq!(got.as_ref().map(Ref::as_str), want, "{kind}");
    }
}

/// Only the proposal's own bridge fixes a precondition: the same event, object or diff held by
/// another bridge is context, and the precondition is refused as if it weren't there.
#[test]
fn another_bridges_basis_fixes_nothing() {
    let cards = previews();
    for (n, card) in cards.iter().enumerate().filter(|(_, c)| c.action.is_some()) {
        let armageddon_proto::local_api::What::Action(brief) = &card.brief.what else {
            panic!("unexpected")
        };
        let detail = card.action.as_ref().unwrap();
        if detail.preconditions.names().all(|p| p.as_str() == "exists") {
            continue;
        }
        let mut theirs = detail.context.clone();
        for e in &mut theirs.events {
            e.bridge = bridge("elsewhere");
        }
        for o in &mut theirs.objects {
            o.bridge = bridge("elsewhere");
        }
        if let Some(d) = &mut theirs.diff {
            d.bridge = bridge("elsewhere");
        }
        let declared = declared(brief.kind.as_str());
        let problems = preconditions(
            &brief.bridge,
            &brief.kind,
            &detail.payload,
            &declared,
            &theirs,
        )
        .expect_err(&format!("card {n}: {}", brief.kind));
        assert!(
            problems.iter().all(|p| p.path.starts_with("context.")),
            "{problems:?}"
        );
        assert!(
            preconditions(
                &brief.bridge,
                &brief.kind,
                &detail.payload,
                &declared,
                &detail.context
            )
            .is_ok()
        );
    }
}
