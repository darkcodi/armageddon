use super::*;
use armageddon_proto::local_api::proposals::{Defer, DeferProposal, SaveDraft};

fn posted(s: &mut Store) -> ProposalId {
    let f = paid(s);
    s.finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap()
        .proposal
        .unwrap()
}
fn resolve(s: &mut Store) {
    let mut e = alert("resolved", "11:32");
    e["kind"] = json!("alert.resolved");
    results::push(s, "splunk", vec![e], t("11:32"));
}
#[test]
fn neither_edit_nor_approval_can_move_the_card_to_another_channel() {
    let mut s = ready();
    let id = posted(&mut s);
    let mut p = get(&s, &id).action.unwrap().payload;
    let dest = p["to"].clone();
    p["to"] = json!("slack:channel:G88");
    assert!(
        s.edit_and_approve(&edit_params(&s, &id, p.clone()), &Accept, t("11:32"))
            .is_err()
    );
    p["to"] = dest;
    p["text"] = json!("My edit");
    policy(
        &mut s,
        Some("channel:C7"),
        Level::Countdown { seconds: 120 },
    );
    let r = s
        .edit_and_approve(&edit_params(&s, &id, p), &Accept, t("11:32"))
        .unwrap();
    assert!(matches!(r.answer.state, ProposalState::CountingDown { .. }));
    resolve(&mut s);
    assert!(matches!(
        get(&s, &id).brief.state,
        ProposalState::Stale { .. }
    ));
    assert_eq!(count(&s, "actions"), 0);
    assert_eq!(count(&s, "approvals"), 1);
}
#[test]
fn a_clock_boundary_and_a_replaced_mapping_stop_manual_approval() {
    for change in [true, false] {
        let mut s = ready();
        let id = posted(&mut s);
        let p = approve_params(&s, &id);
        if change {
            add(&mut s);
        }
        let now = if change { t("11:32") } else { t("11:51") };
        assert!(s.approve(&p, now).is_err());
        assert_eq!(s.wake(now).unwrap().stale, [id]);
        assert_eq!(count(&s, "actions"), 0);
    }
}
#[test]
fn a_resolution_is_final_for_each_countdown_and_a_deferred_or_edited_card() {
    for case in ["automatic", "manual", "deferred", "draft"] {
        let mut s = ready();
        if case == "automatic" {
            policy(&mut s, None, Level::Countdown { seconds: 120 });
        }
        let id = posted(&mut s);
        match case {
            "manual" => {
                policy(&mut s, None, Level::Countdown { seconds: 120 });
                s.approve(&approve_params(&s, &id), t("11:32")).unwrap();
            }
            "deferred" => {
                s.defer(
                    &DeferProposal {
                        id: id.clone(),
                        until: Defer::Time { at: at("11:35") },
                    },
                    t("11:32"),
                )
                .unwrap();
            }
            "draft" => {
                s.save_draft(
                    &SaveDraft {
                        id: id.clone(),
                        base_revision: 1,
                        payload: Some(json!({"text":"mine"})),
                    },
                    t("11:32"),
                )
                .unwrap();
            }
            _ => {}
        }
        resolve(&mut s);
        s.wake(t("11:36")).unwrap();
        assert!(
            matches!(get(&s, &id).brief.state, ProposalState::Stale { .. }),
            "{case}"
        );
        assert_eq!(count(&s, "actions"), 0);
        assert_eq!(count(&s, "countdowns"), 0);
        assert_eq!(count(&s, "drafts"), i64::from(case == "draft"));
    }
}

use crate::effects::{Effect, PostAnswer};

#[test]
fn queued_posts_need_current_time_and_authority_but_attempted_work_can_be_checked() {
    for case in [
        "time",
        "resolution",
        "autonomy",
        "route",
        "settings",
        "edit",
        "transport",
    ] {
        let mut s = ready();
        let f = paid(&mut s);
        policy(&mut s, None, Level::Auto);
        let r = s
            .finish_incident(&f, &Accept, at("11:31"), projected)
            .unwrap();
        let Effect::Post {
            bridge, key, call, ..
        } = &r.executed.effects[0]
        else {
            panic!()
        };
        assert!(!s.action_call_current(bridge, key, *call, true).unwrap());
        assert!(
            s.action_call_current_at(bridge, key, *call, true, t("11:31"))
                .unwrap()
        );
        match case {
            "resolution" => resolve(&mut s),
            "autonomy" => policy(&mut s, Some("channel:C7"), Level::Ask),
            "route" => {
                add(&mut s);
            }
            "settings" => {
                let mut settings = s.agent_settings().unwrap();
                settings.investigator_ask.clear();
                s.put_agent_settings(&PutAgentSettings { settings })
                    .unwrap();
            }
            "edit" | "transport" => {
                let mut echo = alert("a", "11:21");
                echo["request_id"] = json!(f.request);
                if case == "edit" {
                    echo["fields"]["threshold"] = json!(7);
                }
                results::push(&mut s, f.claim.key.bridge.as_str(), vec![echo], t("11:32"));
            }
            _ => {}
        }
        let now = if case == "time" {
            t("11:51")
        } else {
            t("11:32")
        };
        assert_eq!(
            s.action_call_current_at(bridge, key, *call, true, now)
                .unwrap(),
            case == "transport",
            "{case}"
        );
        let out = s
            .post_answered(key, *call, PostAnswer::NoAnswer("lost".into()), t("11:33"))
            .unwrap();
        let Effect::Get { call: get, .. } = out.effects[0] else {
            panic!("no status check")
        };
        assert!(s.action_call_current(bridge, key, get, false).unwrap());
        assert_eq!(count(&s, "approvals"), 1);
    }
}

#[test]
fn expiry_is_due_even_on_a_restart_with_intake_off() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("post.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let id = posted(&mut s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert!(s.next_wake().unwrap().is_some_and(|w| w <= at("11:51")));
    assert_eq!(s.wake(t("11:51")).unwrap().stale, std::slice::from_ref(&id));
    assert!(s.approve(&approve_params(&s, &id), t("11:32")).is_err());
    assert!(s.wake(t("11:52")).unwrap().stale.is_empty());
}

#[test]
fn v41_upgrades_without_adopting_an_old_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upgrade.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let f = paid(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V42)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 41);
    let previous = schema(s.connection());
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert_eq!(count(&s, "incident_posts"), 0);
    assert_eq!(count(&s, "incident_hits"), 2);
    assert_eq!(s.pending_incidents(None, 1).unwrap().len(), 1);
    assert_eq!(
        s.finish_incident(&f, &Accept, at("11:31"), |_, _| panic!())
            .unwrap()
            .result,
        IncidentResult::Stale
    );
    s.connection()
        .execute_batch(wire_migration::UNDO_V42)
        .unwrap();
    assert_eq!(schema(s.connection()), previous);
}

#[test]
fn a_stale_group_rolls_back_an_earlier_reservation() {
    use armageddon_proto::local_api::proposals::ApproveWorkstream;
    let mut s = ready();
    let id = posted(&mut s);
    let ws = get(&s, &id).brief.workstream.unwrap().id;
    let mut p = dev(&previews()[0], "ordinary");
    p.workstream = Target::Existing { id: ws.clone() };
    let other = s
        .propose(&p, &Author::Dev, &Accept, t("11:31"))
        .unwrap()
        .0
        .proposal;
    let group = ApproveWorkstream {
        workstream: ws,
        revision: s.autonomy().unwrap().revision.unwrap(),
        items: vec![approve_params(&s, &other), approve_params(&s, &id)],
    };
    assert!(s.approve_workstream(&group, t("11:51")).is_err());
    assert_eq!(count(&s, "approvals"), 0);
    assert!(matches!(
        get(&s, &other).brief.state,
        ProposalState::Pending
    ));
}

#[test]
fn exact_scope_countdown_rechecks_and_posts_at_the_deadline() {
    let mut s = ready();
    let f = paid(&mut s);
    policy(
        &mut s,
        Some("channel:C7"),
        Level::Countdown { seconds: 120 },
    );
    let r = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap();
    assert!(matches!(
        get(&s, &r.proposal.unwrap()).brief.state,
        ProposalState::CountingDown { .. }
    ));
    let out = s.wake(t("11:33")).unwrap();
    let Effect::Post {
        bridge, key, call, ..
    } = &out.effects[0]
    else {
        panic!()
    };
    assert!(
        s.action_call_current_at(bridge, key, *call, true, t("11:33"))
            .unwrap()
    );
}
