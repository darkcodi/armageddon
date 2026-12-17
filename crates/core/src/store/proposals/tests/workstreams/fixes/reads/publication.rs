use super::*;

fn ready() -> (Store, FixId) {
    let (mut s, id) = start();
    assert!(s.fix_bridges(id).unwrap().is_none());
    let mr = reserve(&mut s, id, "gitlab", CHANGE);
    finish(&mut s, &mr, change());
    let ticket = reserve(&mut s, id, "jira", TICKET);
    finish(&mut s, &ticket, issue());
    assert_eq!(step(&mut s, id), FixStep::Ready);
    assert_eq!(
        s.fix_bridges(id).unwrap(),
        Some((bridge("gitlab"), bridge("jira")))
    );
    (s, id)
}
fn publish(s: &mut Store, id: FixId) -> (ProposalId, Executed) {
    let (proposal, out) = s.publish_fix(id, &Accept, t("09:01")).unwrap();
    (
        proposal.expect("one proposed move on the selected workstream"),
        out,
    )
}

#[test]
fn only_the_reviewed_ticket_can_move_once_from_its_two_checked_sources() {
    let (mut s, id) = ready();
    let (card, out) = publish(&mut s, id);
    let detail = get(&s, &card);
    assert_eq!(out.workstreams, [detail.brief.workstream.unwrap().id]);
    assert!(out.effects.is_empty());
    assert_eq!(detail.brief.state, ProposalState::Pending);
    let action = detail.action.unwrap();
    assert_eq!(
        action.payload,
        json!({"ticket":TICKET,"to_status":"In Review","comment":"Fix in pay/api!123."})
    );
    assert_eq!(
        json!(action.preconditions),
        json!({"exists":true,"ticket_status":"In Progress"})
    );
    assert_eq!(
        json!(action.packet.provenance),
        json!({"by":"playbook","name":"move-on-fix"})
    );
    assert_eq!(action.packet.sources.len(), 3);
    assert_eq!(action.context.objects.len(), 2);
    assert!(action.context.events.is_empty());
    assert_eq!(count(&s, "actions"), 0);
    assert_eq!(count(&s, "approvals"), 0);
    assert!(s.fix_bridges(id).unwrap().is_none());
    assert!(s.ready_fixes(None, 10).unwrap().is_empty());
    assert!(s.publish_fix(id, &Accept, t("09:02")).unwrap().0.is_none());
    let a = approve_params(&s, &card);
    let approved = s.approve(&a, t("09:03")).unwrap();
    assert!(
        matches!(approved.effects.as_slice(),[Effect::Post{bridge, ..}] if bridge.as_str()=="jira")
    );
    assert!(s.approve(&a, t("09:03")).is_err());
    assert_eq!(count(&s, "actions"), 1);
}
fn new_pipeline(s: &mut Store) -> Executed {
    let mut failed = pipeline();
    failed["kind"] = json!("pipeline.failed");
    failed["id"] = json!("gitlab:pipeline:pay/api#5532");
    failed["subject"] = failed["id"].clone();
    failed["occurred_at"] = json!(ts("09:02"));
    failed["fields"]["status"] = json!("failed");
    push(s, "gitlab", vec![failed], t("09:02"))
}
fn policy(s: &mut Store, level: Level) {
    set(s, "jira", "ticket.transition", None, level).unwrap();
}

#[test]
fn stale_after_publication_blocks_both_approval_paths_before_and_after_a_wake() {
    for pipeline in [true, false] {
        let (mut s, id) = ready();
        let (card, _) = publish(&mut s, id);
        let p = approve_params(&s, &card);
        let mut edit = get(&s, &card).action.unwrap().payload;
        edit["comment"] = json!("See pay/api!123.");
        let edit = edit_params(&s, &card, edit);
        let mut out = if pipeline {
            new_pipeline(&mut s)
        } else {
            s.set_bridge_enabled(&bridge("gitlab"), false, t("09:02"))
                .unwrap()
                .unwrap();
            Executed::default()
        };
        assert!(s.approve(&p, t("09:02")).is_err());
        assert!(s.edit_and_approve(&edit, &Accept, t("09:02")).is_err());
        if !pipeline {
            assert!(s.next_wake().unwrap().is_some_and(|at| at <= ts("09:02")));
            out = s.wake(t("09:02")).unwrap();
        }
        assert_eq!(out.stale, std::slice::from_ref(&card));
        assert!(matches!(
            get(&s, &card).brief.state,
            ProposalState::Stale { .. }
        ));
        assert!(s.wake(t("09:05")).unwrap().stale.is_empty());
        assert_eq!(count(&s, "approvals"), 0);
        assert_eq!(count(&s, "actions"), 0);
    }
}

#[test]
fn an_edit_cannot_redirect_the_move_or_select_another_transition() {
    for (name, value) in [("ticket", "jira:issue:PAY-43"), ("to_status", "Done")] {
        let (mut s, id) = ready();
        let (card, _) = publish(&mut s, id);
        let mut payload = get(&s, &card).action.unwrap().payload;
        payload[name] = json!(value);
        assert!(
            s.edit_and_approve(&edit_params(&s, &card, payload), &Accept, t("09:02"))
                .is_err(),
            "{name}"
        );
        assert_eq!(count(&s, "approvals"), 0);
        let mut original = get(&s, &card).action.unwrap().payload;
        original["comment"] = json!("See pay/api!123.");
        let approved = s
            .edit_and_approve(
                &edit_params(&s, &card, original.clone()),
                &Accept,
                t("09:03"),
            )
            .unwrap();
        let [Effect::Post { body, .. }] = approved.effects.as_slice() else {
            panic!("missing edited action")
        };
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap()["payload"],
            original
        );
    }
}

#[test]
fn superseding_the_pipeline_cancels_the_running_policy_timer() {
    let (mut s, id) = ready();
    policy(&mut s, Level::Countdown { seconds: 30 });
    let (card, _) = publish(&mut s, id);
    assert!(matches!(
        get(&s, &card).brief.state,
        ProposalState::CountingDown { .. }
    ));
    let out = new_pipeline(&mut s);
    assert_eq!(out.stale, std::slice::from_ref(&card));
    assert_eq!(out.changed.len(), 1);
    assert_eq!(count(&s, "countdowns"), 0);
    s.wake(t("09:03")).unwrap();
    assert_eq!(count(&s, "actions"), 0);
}

#[test]
fn superseded_while_queued_cannot_post_or_retry_the_old_approval() {
    let (mut s, id) = ready();
    policy(&mut s, Level::Auto);
    let (_, out) = publish(&mut s, id);
    let [
        Effect::Post {
            bridge, key, call, ..
        },
    ] = out.effects.as_slice()
    else {
        panic!("one auto move")
    };
    assert!(s.action_call_current(bridge, key, *call, true).unwrap());
    assert!(new_pipeline(&mut s).stale.is_empty());
    assert!(!s.action_call_current(bridge, key, *call, true).unwrap());
    let refused = s
        .post_answered(
            key,
            *call,
            crate::effects::PostAnswer::NotDelivered("absent".into()),
            t("09:02"),
        )
        .unwrap();
    for out in [
        refused,
        s.wake(t("09:05")).unwrap(),
        s.resume(t("09:06")).unwrap(),
    ] {
        assert!(
            out.effects
                .iter()
                .all(|e| !matches!(e, Effect::Post { .. }))
        );
    }
    assert_eq!(count(&s, "actions"), 1);
}

#[test]
fn a_never_rule_or_schema_refusal_consumes_the_result_without_a_card() {
    for never in [false, true] {
        let (mut s, id) = ready();
        let before = count(&s, "proposals");
        if never {
            policy(&mut s, Level::Never);
        }
        let check: &dyn crate::store::PayloadCheck = if never { &Accept } else { &Refuse };
        let (card, effects) = s.publish_fix(id, check, t("09:01")).unwrap();
        assert!(card.is_none() && effects.effects.is_empty() && effects.workstreams.is_empty());
        policy(&mut s, Level::Auto);
        assert!(s.publish_fix(id, &Accept, t("09:03")).unwrap().0.is_none());
        assert_eq!(count(&s, "proposals"), before);
        assert_eq!(count(&s, "actions"), 0);
    }
}

#[test]
fn a_dead_source_cannot_be_published_or_return_as_a_pending_move() {
    let (mut s, id) = ready();
    let before = count(&s, "proposals");
    new_pipeline(&mut s);
    assert!(s.publish_fix(id, &Accept, t("09:03")).unwrap().0.is_none());
    assert_eq!(count(&s, "proposals"), before);
    let (mut s, id) = ready();
    let before = count(&s, "proposals");
    let (card, _) = publish(&mut s, id);
    assert_eq!(count(&s, "proposals"), before + 1);
    defer_until(
        &mut s,
        &card,
        json!({"on":"time","at":ts("09:04")}),
        t("09:01"),
    );
    assert!(new_pipeline(&mut s).stale.is_empty());
    assert_eq!(count(&s, "fix_invalidations"), 0);
    s.wake(t("09:05")).unwrap();
    assert!(matches!(
        get(&s, &card).brief.state,
        ProposalState::Stale { .. }
    ));
    assert_eq!(count(&s, "actions"), 0);
}

#[test]
fn a_late_sql_failure_rolls_the_card_and_automatic_send_back_together() {
    let (mut s, id) = ready();
    let before = count(&s, "proposals");
    policy(&mut s, Level::Auto);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER refuse_move AFTER INSERT ON actions
         BEGIN SELECT RAISE(ABORT, 'after approval'); END;",
        )
        .unwrap();
    assert!(s.publish_fix(id, &Accept, t("09:01")).is_err());
    assert_eq!(count(&s, "proposals"), before);
    for table in ["actions", "approvals"] {
        assert_eq!(count(&s, table), 0);
    }
    s.connection()
        .execute_batch("DROP TRIGGER refuse_move")
        .unwrap();
    assert_eq!(s.ready_fixes(None, 10).unwrap(), [id]);
    let (_, effects) = publish(&mut s, id);
    assert_eq!(count(&s, "proposals"), before + 1);
    assert!(matches!(effects.effects.as_slice(), [Effect::Post { .. }]));
    assert!(s.publish_fix(id, &Accept, t("09:02")).unwrap().0.is_none());
    for table in ["actions", "approvals"] {
        assert_eq!(count(&s, table), 1);
    }
}
