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
