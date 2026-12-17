//! V43. A Slack outage withholds only the post. The search and the
//! local report never need Slack. Route changes still end the work.
use super::*;
use armageddon_proto::local_api::agents::incident::IncidentProblem;

fn slack_ok(s: &mut Store, ok: bool) {
    let mut h = slack();
    if !ok {
        h["state"] = json!("error");
        h["message"] = json!("unavailable");
    }
    declare(s, "slack", h);
}

fn settings(s: &Store) -> IncidentSettings {
    super::super::super::super::super::read(s)
}

fn problem(s: &Store) -> Option<IncidentProblem> {
    settings(s).saved.unwrap().problem
}

const UNAVAILABLE: &str = "The on-call channel was unavailable.";

#[test]
fn a_slack_blip_at_any_stage_never_stops_the_investigation() {
    for stage in ["waiting", "claimed", "flight", "finish"] {
        let mut s = ready();
        let mut blip = |s: &mut Store, at: &str| {
            if at == stage {
                slack_ok(s, false);
                assert_eq!(problem(s), Some(IncidentProblem::DestinationUnavailable));
                slack_ok(s, true);
            }
        };
        let f = searched_with(&mut s, &["11:20", "11:21"], &mut blip);
        charge(&mut s, false);
        blip(&mut s, "finish");
        assert_eq!(problem(&s), None, "{stage}");
        let out = s
            .finish_incident(&f, &Accept, at("11:31"), |r, d| {
                assert!(d.is_some(), "{stage}");
                projected(r, d)
            })
            .unwrap();
        assert_eq!(out.result, IncidentResult::Published, "{stage}");
        assert_eq!(count(&s, "proposals"), 1, "{stage}");
    }
}

#[test]
fn an_unavailable_channel_keeps_the_report_and_never_posts_late() {
    let mut s = ready();
    let f = paid(&mut s);
    slack_ok(&mut s, false);
    assert_eq!(problem(&s), Some(IncidentProblem::DestinationUnavailable));
    let out = s
        .finish_incident(&f, &Accept, at("11:31"), |r, d| {
            assert!(d.is_none());
            projected(r, d)
        })
        .unwrap();
    assert_eq!(out.result, IncidentResult::Reported);
    assert!(out.proposal.is_none() && out.executed.effects.is_empty());
    assert!(matches!(
        &out.entries[1].what,
        EntryWhat::Words { text } if text.contains("Current status is unknown.")
            && text.ends_with(UNAVAILABLE)
    ));
    assert_eq!(
        s.agent_session(&f.claim.session)
            .unwrap()
            .unwrap()
            .head
            .state,
        f.record.state
    );
    assert_eq!(count(&s, "proposals") + count(&s, "incident_posts"), 0);
    slack_ok(&mut s, true);
    assert_eq!(problem(&s), None);
    let replay = s
        .finish_incident(&f, &Accept, at("11:32"), |_, _| panic!("replayed"))
        .unwrap();
    assert_eq!(replay.result, IncidentResult::Replay);
    assert!(s.pending_incidents(None, 8).unwrap().is_empty());
    assert!(s.wake(t("11:33")).unwrap().stale.is_empty());
    assert_eq!(count(&s, "proposals"), 0);
}

#[test]
fn a_reachable_channel_never_mentions_an_outage() {
    let mut s = ready();
    let f = paid(&mut s);
    let out = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap();
    assert_eq!(out.result, IncidentResult::Published);
    assert!(!json!(out.entries).to_string().contains(UNAVAILABLE));
}

#[test]
fn a_post_for_an_unavailable_channel_is_refused() {
    let mut s = ready();
    let f = paid(&mut s);
    slack_ok(&mut s, false);
    let out = s
        .finish_incident(&f, &Accept, at("11:31"), |r, d| {
            assert!(d.is_none());
            // A misbehaving adapter supplies a post from a remembered route.
            let mut p = projected(r, None)?;
            let dest = IncidentDestination {
                bridge: bridge("slack"),
                registration: r.grant.evidence.mapping.as_ref()?.channel_registration?,
                enabled: true,
                hello: serde_json::from_value(slack()).unwrap(),
            };
            let chart = p.report.chart.clone()?;
            let rows = p
                .report
                .samples
                .iter()
                .map(|x| IncidentSample {
                    event: x.event.clone(),
                    revision: x.revision,
                    point: x.point.clone(),
                })
                .collect();
            p.draft = Some(card(r, &dest, chart, rows));
            Some(p)
        })
        .unwrap();
    assert_eq!(out.result, IncidentResult::Stale);
    assert_eq!(count(&s, "proposals"), 0);
}

#[test]
fn a_route_change_still_stops_the_investigation() {
    for case in ["account", "scope", "send", "disable"] {
        let mut s = ready();
        let f = paid(&mut s);
        let mut h = slack();
        match case {
            "account" => h["account"]["id"] = json!("U2"),
            "scope" => only_g88(&mut h),
            "send" => h["action_kinds"] = json!([]),
            _ => {}
        }
        if case == "disable" {
            s.set_bridge_enabled(&bridge("slack"), false, t("11:30"))
                .unwrap();
            s.set_bridge_enabled(&bridge("slack"), true, t("11:30"))
                .unwrap();
        } else {
            declare(&mut s, "slack", h);
            declare(&mut s, "slack", slack());
        }
        let out = s
            .finish_incident(&f, &Accept, at("11:31"), |_, _| panic!("{case}"))
            .unwrap();
        assert_eq!(out.result, IncidentResult::Stale, "{case}");
        assert_eq!(count(&s, "proposals"), 0, "{case}");
        assert_eq!(
            s.agent_session(&f.claim.session)
                .unwrap()
                .unwrap()
                .head
                .state,
            f.failed.state,
            "{case}"
        );
    }
}

#[test]
fn a_pending_post_outlives_a_slack_blip() {
    let mut s = ready();
    let f = paid(&mut s);
    let id = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap()
        .proposal
        .unwrap();
    slack_ok(&mut s, false);
    slack_ok(&mut s, true);
    assert!(s.wake(t("11:32")).unwrap().stale.is_empty());
    assert!(matches!(get(&s, &id).brief.state, ProposalState::Pending));
}

#[test]
fn v42_upgrades_and_downgrades_with_only_the_availability_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v43.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let f = paid(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V43)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 42);
    let previous = schema(s.connection());
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(s.connection()), schema(blank().connection()));
    slack_ok(&mut s, false);
    assert_eq!(stage(&s, "a"), "ready");
    assert!(
        s.incident_claim(&f.claim.session)
            .unwrap()
            .is_some_and(|c| c == f.claim)
    );
    s.connection()
        .execute_batch(wire_migration::UNDO_V43)
        .unwrap();
    assert_eq!(schema(s.connection()), previous);
}
