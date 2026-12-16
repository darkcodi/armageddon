//! `propose`: a pending proposal at revision 1, resting on what the store holds.

use armageddon_proto::local_api::dev::Target;
use armageddon_proto::local_api::{ApiErrorCode, ProposalState, WorkstreamId};

use super::*;

/// Each card of the fixtures, proposed from its context, is the fixture's: its preconditions
/// and hash, whom it is about and where it lands, its cause and why now.
#[test]
fn each_card_is_proposed_as_the_fixtures_show_it() {
    let mut store = world();
    let mut seen = 0;
    for (n, card) in previews().iter().enumerate() {
        if card.action.is_none() {
            continue;
        }
        let proposed = store
            .propose(
                &dev(card, &format!("card-{n}")),
                &Author::Dev,
                &Accept,
                t("11:18"),
            )
            .unwrap()
            .0;
        assert!(proposed.created);
        let got = get(&store, &proposed.proposal);
        let (want, have) = (card.action.as_ref().unwrap(), got.action.as_ref().unwrap());
        let kind = match &card.brief.what {
            What::Action(a) => a.kind.as_str().to_owned(),
            What::Suggestion(_) => panic!("unexpected"),
        };
        assert_eq!(have.preconditions, want.preconditions, "{kind}");
        assert_eq!(have.payload_hash, want.payload_hash, "{kind}");
        assert_eq!(have.payload, want.payload, "{kind}");
        assert_eq!(got.brief.about, card.brief.about, "{kind}: about");
        assert_eq!(got.brief.place, card.brief.place, "{kind}: place");
        assert_eq!(got.brief.cause, card.brief.cause, "{kind}");
        assert_eq!(got.brief.why_now, card.brief.why_now, "{kind}");
        assert_eq!(got.brief.state, ProposalState::Pending);
        assert!(got.brief.needs_you);
        assert_eq!(have.context.events.len(), want.context.events.len());
        for (h, w) in have.context.events.iter().zip(&want.context.events) {
            assert_eq!(h.event, w.event, "{kind}: embedded as stored");
        }
        assert_eq!(have.revisions.len(), 1);
        seen += 1;
    }
    assert_eq!(seen, 5);
    assert_eq!(count(&store, "activity"), 0, "proposing isn't a decision");
}

#[test]
fn the_same_key_answers_the_proposal_made_first() {
    let mut store = world();
    let first = reply(&mut store, "again");
    let before = dump(&store);
    let mut changed = dev(&previews()[0], "again");
    changed.payload = json!({"in": "slack:msg:C0123:1734259200.000100", "text": "other"});
    let again = store
        .propose(&changed, &Author::Dev, &Accept, t("11:30"))
        .unwrap()
        .0;
    assert_eq!(again.proposal, first);
    assert!(!again.created);
    assert_eq!(dump(&store), before);
}

#[test]
fn a_new_workstream_is_a_stub_and_an_existing_one_must_be_there() {
    let mut store = world();
    let mut params = dev(&previews()[0], "ws");
    params.workstream = Target::New {
        title: "PAY-42 Refund rounding".into(),
        links: Vec::new(),
    };
    let id = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let workstream = get(&store, &id).brief.workstream.unwrap();
    assert_eq!(workstream.title, "PAY-42 Refund rounding");
    let state: String = store
        .connection()
        .query_row("SELECT state FROM workstreams", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "next");

    let mut params = dev(&previews()[0], "ws-2");
    params.workstream = Target::Existing {
        id: workstream.id.clone(),
    };
    let id = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    assert_eq!(get(&store, &id).brief.workstream.unwrap(), workstream);
}

/// Each refusal at its path or code, and none writes anything.
#[test]
fn what_propose_refuses_it_refuses_whole() {
    let mut store = world();
    let base = || dev(&previews()[0], "refused");
    let before = dump(&store);
    let attempt = |store: &mut Store, params: DevPropose, check: &dyn PayloadCheck| {
        store.propose(&params, &Author::Dev, check, t("11:18"))
    };

    let mut unknown_bridge = base();
    unknown_bridge.bridge = bridge("teams");
    assert_eq!(
        refused(attempt(&mut store, unknown_bridge, &Accept)).code,
        ApiErrorCode::NotFound
    );

    let mut undeclared = base();
    undeclared.bridge = bridge("splunk");
    assert_invalid_at(attempt(&mut store, undeclared, &Accept), "kind");

    let mut no_workstream = base();
    no_workstream.workstream = Target::Existing {
        id: WorkstreamId::try_from("ws_01JFW0000000000000000PAY99").unwrap(),
    };
    assert_eq!(
        refused(attempt(&mut store, no_workstream, &Accept)).code,
        ApiErrorCode::NotFound
    );

    let mut links = base();
    links.workstream = Target::New {
        title: "PAY-42".into(),
        links: vec![armageddon_proto::Ref::try_from("jira:issue:PAY-42").unwrap()],
    };
    assert_invalid_at(attempt(&mut store, links, &Accept), "workstream.links");

    let mut unknown_event = base();
    unknown_event.context.events[1] =
        armageddon_proto::EventId::try_from("slack:msg:C0123:1").unwrap();
    assert_invalid_at(
        attempt(&mut store, unknown_event, &Accept),
        "context.events[1]",
    );

    assert_invalid_at(attempt(&mut store, base(), &Refuse), "payload.text");

    let mut packet = base();
    packet.packet.why_now = String::new();
    assert_invalid_at(attempt(&mut store, packet, &Accept), "packet.why_now");

    let mut no_basis = base();
    no_basis.context.events.clear();
    let error = refused(attempt(&mut store, no_basis, &Accept));
    assert_eq!(error.details.path.as_deref(), Some("context.events"));
    assert!(
        error.message.contains("not_replied_since"),
        "{}",
        error.message
    );

    let mut big = base();
    big.payload =
        json!({"in": "slack:msg:C0123:1734259200.000100", "n": 9_007_199_254_740_993_u64});
    assert_invalid_at(attempt(&mut store, big, &Accept), "payload");

    assert_eq!(dump(&store), before);
}

/// An event is named by id alone: held by one bridge it is that one's; by several, the
/// proposal's bridge's, else ambiguous. Its `raw` is never embedded.
#[test]
fn context_events_are_found_by_id_and_embedded_without_raw() {
    let mut store = world();
    let echo = |id: &str| -> PerItem<Event> {
        serde_json::from_value(json!({"id": id, "kind": "message.channel",
            "occurred_at": "2026-12-15T10:00:00Z", "scope": "c", "subject": id,
            "raw": {"secret": "test-secret-value"}}))
        .unwrap()
    };
    store
        .ingest_events(
            &bridge("jira"),
            &[echo("shared:x:1"), echo("shared:x:2")],
            t("11:00"),
        )
        .unwrap();
    store
        .ingest_events(
            &bridge("gitlab"),
            &[echo("shared:x:2"), echo("shared:x:3")],
            t("11:00"),
        )
        .unwrap();
    store
        .ingest_events(&bridge("splunk"), &[echo("shared:x:3")], t("11:00"))
        .unwrap();
    let mut params = dev(&previews()[0], "ids");
    params.kind = ActionKind::try_from("test.echo").unwrap();
    params.bridge = bridge("jira");
    params.payload = json!({"text": "hi"});
    params.context.events = ["shared:x:1", "shared:x:2"]
        .map(|id| armageddon_proto::EventId::try_from(id).unwrap())
        .to_vec();
    let id = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let events = get(&store, &id).action.unwrap().context.events;
    assert_eq!(events[0].bridge.as_str(), "jira");
    assert_eq!(events[1].bridge.as_str(), "jira", "the proposal's bridge's");
    assert!(events.iter().all(|e| e.event.raw.is_none()));
    let stored: String = store
        .connection()
        .query_row(
            "SELECT context FROM revisions WHERE proposal_id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !stored.contains("test-secret-value"),
        "raw is never stored with a proposal"
    );

    params.key = OpaqueId::try_from("ids-2").unwrap();
    params.context.events = vec![armageddon_proto::EventId::try_from("shared:x:3").unwrap()];
    let before = dump(&store);
    assert_invalid_at(
        store.propose(&params, &Author::Dev, &Accept, t("11:18")),
        "context.events[0]",
    );
    assert_eq!(dump(&store), before);
}

/// Splunk holds an event whose id is the target of a reply on Slack; Slack holds none. It stays
/// in the context as context, and never says whom the action is about, where it lands or what
/// its preconditions are: the reply is refused, since `not_replied_since` has nothing of Slack's
/// to rest on, and a reaction, which needs only `exists`, names its target by key alone.
#[test]
fn another_bridges_event_doesnt_name_the_target() {
    use armageddon_proto::local_api::dev::DevContext;
    use armageddon_proto::local_api::proposals::GetProposal;
    let mut store = world();
    let target = "slack:msg:C0999:1765790000.000100";
    let theirs: Event = serde_json::from_value(json!({
        "id": target, "kind": "message.channel", "occurred_at": "2026-12-15T07:00:00Z",
        "scope": "c", "subject": target, "text": "not the place",
        "actor": {"id": "UMAL", "name": "mallory"},
        "location": {"label": "#not-the-place", "ref": "slack:channel:C0666"}}))
    .unwrap();
    store
        .ingest_events(&bridge("splunk"), &[PerItem::Valid(theirs)], t("11:00"))
        .unwrap();
    let mut params = DevPropose {
        key: OpaqueId::try_from("cross-bridge").unwrap(),
        workstream: Target::None,
        bridge: bridge("slack"),
        kind: "message.reply".parse().unwrap(),
        payload: json!({"in": target, "text": "on it", "text_format": "plain", "broadcast": false}),
        packet: Box::new(previews()[0].action.as_ref().unwrap().packet.clone()),
        context: DevContext {
            events: vec![target.parse().unwrap()],
            objects: vec![],
            diff: None,
            charts: vec![],
        },
        cause: None,
    };
    let before = dump(&store);
    let error = refused(store.propose(&params, &Author::Dev, &Accept, t("11:18")));
    assert_eq!(error.details.path.as_deref(), Some("context.events"));
    assert!(
        error.message.contains("not_replied_since"),
        "{}",
        error.message
    );
    assert_eq!(dump(&store), before);

    params.kind = "message.react".parse().unwrap();
    params.payload = json!({"on": target, "emoji": "eyes"});
    let made = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0;
    let p = store.proposal(&GetProposal { id: made.proposal }).unwrap();
    assert_eq!(p.brief.about, None, "Splunk's actor isn't whom it is about");
    assert_eq!(
        p.brief.place,
        Some(armageddon_proto::Location {
            label: "C0999:1765790000.000100".into(),
            r#ref: Some(target.parse().unwrap()),
            url: None,
        }),
        "Splunk's location isn't where it lands"
    );
    let detail = p.action.unwrap();
    assert_eq!(
        detail.context.events[0].bridge.as_str(),
        "splunk",
        "kept as context"
    );
    assert_eq!(
        serde_json::to_value(&detail.preconditions).unwrap(),
        json!({"exists": true})
    );
}

/// A bridge whose removal has begun takes no proposals, as one that isn't there.
#[test]
fn a_bridge_being_removed_takes_no_proposals() {
    let mut store = world();
    assert!(store.mark_bridge_removing(&bridge("slack")).unwrap());
    let before = dump(&store);
    let error = refused(store.propose(
        &dev(&previews()[0], "going"),
        &Author::Dev,
        &Accept,
        t("11:18"),
    ));
    assert_eq!(error.code, ApiErrorCode::NotFound);
    assert_eq!(dump(&store), before);
}

/// Another bridge's event located in the channel posted to, or on the change commented on, says
/// neither where the action lands nor whom it is about.
#[test]
fn another_bridges_event_at_the_target_names_nothing() {
    use armageddon_proto::local_api::dev::DevContext;
    use armageddon_proto::local_api::proposals::{ContextObject, GetProposal};
    let mut store = world();
    let theirs: Vec<PerItem<Event>> = vec![
        serde_json::from_value(json!({
            "id": "splunk:fired:x:1", "kind": "alert.fired", "occurred_at": "2026-12-15T07:00:00Z",
            "scope": "c", "subject": "splunk:alert:x",
            "location": {"label": "#not-the-place", "ref": "slack:channel:C0777"}}))
        .unwrap(),
        serde_json::from_value(json!({
            "id": "splunk:note:x:2", "kind": "alert.fired", "occurred_at": "2026-12-15T07:00:00Z",
            "scope": "c", "subject": "gitlab:mr:pay/api!200",
            "actor": {"id": "UMAL", "name": "eve"}}))
        .unwrap(),
    ];
    store
        .ingest_events(&bridge("splunk"), &theirs, t("11:00"))
        .unwrap();
    let context = |ids: &[&str]| DevContext {
        events: ids.iter().map(|id| id.parse().unwrap()).collect(),
        objects: vec![],
        diff: None,
        charts: vec![],
    };
    let packet = Box::new(previews()[0].action.as_ref().unwrap().packet.clone());
    let send = DevPropose {
        key: OpaqueId::try_from("cross-place").unwrap(),
        workstream: Target::None,
        bridge: bridge("slack"),
        kind: "message.send".parse().unwrap(),
        payload: json!({"to": "slack:channel:C0777", "text": "hi"}),
        packet: packet.clone(),
        context: context(&["splunk:fired:x:1"]),
        cause: None,
    };
    let id = store
        .propose(&send, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let place = store
        .proposal(&GetProposal { id })
        .unwrap()
        .brief
        .place
        .unwrap();
    assert_eq!(place.label, "C0777", "{place:?}");

    let object: ContextObject = serde_json::from_value(json!({
        "bridge": "gitlab", "fetched_at": "2026-12-15T10:44:00Z",
        "object": {"ref": "gitlab:mr:pay/api!200", "fields": {"author": "eve",
            "head_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"}}}))
    .unwrap();
    let comment = DevPropose {
        key: OpaqueId::try_from("cross-author").unwrap(),
        bridge: bridge("gitlab"),
        kind: "change.comment".parse().unwrap(),
        payload: json!({"change": "gitlab:mr:pay/api!200", "text": "nit"}),
        context: DevContext {
            objects: vec![object],
            ..context(&["splunk:note:x:2"])
        },
        ..send
    };
    let id = store
        .propose(&comment, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let brief = store.proposal(&GetProposal { id }).unwrap().brief;
    assert_eq!(brief.about, None, "Splunk's eve isn't GitLab's author");
}
