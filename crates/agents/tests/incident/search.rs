//! Writer snapshots only. No manager, model or bridge.
use super::*;
use armageddon_agents::playbook::incident::{
    Channel, ConfiguredRoute, Destination, DraftError, SavedSearch, SavedSeries, Unit,
    search::{Authorized, Decision, Error as Refusal, Plan, Prepared},
};
use armageddon_proto::local_api::{
    agents::{
        asks::{Answer, AskRow, AskState, AskWhat, Call, PermissionChoice},
        settings::{AgentSettings, RoleSettings, TotalSettings},
    },
    ids::{AskId, WorkstreamId},
    proposals::AgentRole,
    workstreams::WorkstreamTitle,
};
use std::num::NonZeroU64;

struct Case {
    before: Incident,
    after: Incident,
    search: Search,
    source: SavedSearch,
    workstream: WorkstreamId,
    settings: AgentSettings,
}

impl Case {
    fn new() -> Self {
        let mut coverage = coverage();
        coverage.gaps.clear();
        let before = observe(trigger(&checkout()), &[], &coverage, time(END), mask).unwrap();
        Self {
            source: SavedSearch {
                bridge: before.bridge().clone(),
                registration: REG,
                scope: before.scope().clone(),
                subject: before.subject().clone(),
            },
            before,
            after: incident(&checkout()),
            search: Search::new(vec![
                sample(1, AT, 910.),
                sample(2, "2026-12-15T11:03:00Z", 905.25),
            ]),
            workstream: "ws_00000000000000000000000001".try_into().unwrap(),
            settings: AgentSettings {
                revision: 7,
                roles: AgentRole::ALL
                    .into_iter()
                    .map(|role| RoleSettings {
                        role,
                        model: "test".try_into().unwrap(),
                        at_once: 1,
                        per_run_micros: None,
                        per_day_micros: None,
                    })
                    .collect(),
                total: TotalSettings {
                    at_once: 2,
                    per_day_micros: None,
                },
                investigator_ask: vec!["splunk".try_into().unwrap()],
                triage_timing: Default::default(),
            },
        }
    }

    fn plan<'a>(&'a self, i: &'a Incident) -> Plan<'a> {
        Plan {
            workstream: &self.workstream,
            settings: &self.settings,
            deadline: time(NOW),
            series: SavedSeries {
                source: &self.source,
                revision: NonZeroU64::MIN,
                unit: Unit::Milliseconds,
                spec: self.search.spec(i),
            },
            route: None,
        }
    }

    fn prepared(&self) -> Prepared {
        self.plan(&self.before).prepare(Some(ask())).unwrap()
    }

    fn allowed(&self) -> AskRow {
        AskRow {
            id: ask(),
            session: self.search.session.clone(),
            role: AgentRole::Investigator,
            workstream: Some(WorkstreamTitle {
                id: self.workstream.clone(),
                title: "Checkout".into(),
            }),
            asked_at: time(END),
            what: self.prepared().permission().unwrap().clone(),
            state: answered(PermissionChoice::AllowOnce),
            needs_you: false,
        }
    }

    fn authorize(&self) -> Authorized {
        self.prepared()
            .authorize(
                self.plan(&self.before),
                Some(Decision {
                    key: self.prepared().key(),
                    row: &self.allowed(),
                }),
            )
            .unwrap()
    }
}

fn ask() -> AskId {
    "ask_00000000000000000000000001".try_into().unwrap()
}
fn answered(choice: PermissionChoice) -> AskState {
    AskState::Answered {
        answer: Answer::Permission(choice),
        at: time(END),
    }
}

#[test]
fn allow_once_shows_the_exact_request_and_uses_the_saved_sampling_plan() {
    let c = Case::new();
    let p = c.prepared();
    assert!(p.key().len() <= 256 && !p.key().contains(QUERY));
    let Some(AskWhat::Permission(v)) = p.permission() else {
        panic!()
    };
    assert_eq!(v.tool.text, "mcp__armageddon__bridge_request");
    assert!(v.always_allow.is_none() && v.display_name.is_none());
    let Call::Bridge {
        bridge,
        kind,
        params,
        why,
    } = &v.call
    else {
        panic!()
    };
    assert_eq!(bridge, &c.source.bridge);
    assert_eq!(kind.as_str(), "search");
    assert_eq!(
        params,
        r#"{"limit":50,"query":"private checkout fixture","scope":"saved:checkout-p95"}"#
    );
    assert_eq!(
        why.text,
        format!(
            "Check splunk:search:search/checkout-p95 for Checkout p95 (ms), every 60 seconds from {FROM} up to but excluding {END}. Saved search revision 1."
        )
    );
    assert!(!why.is_cut());
    let a = c.authorize();
    assert_eq!(a.call(), &c.search.call);
    assert!(a.source() == &c.source);
    assert_eq!(a.started_at(), time(END));
    let hits = c.search.hits.iter().map(change).collect::<Vec<_>>();
    let result = a
        .settle(c.plan(&c.after), c.search.checked(&hits), None)
        .unwrap();
    assert_eq!(result.report.samples.len(), 2);
    assert!(result.report.chart.is_some() && result.draft.is_none());
}

#[test]
fn default_access_uses_only_the_configured_route_for_an_optional_draft() {
    let mut c = Case::new();
    c.settings.investigator_ask = vec!["other".try_into().unwrap()];
    let channel = Channel {
        bridge: "slack".try_into().unwrap(),
        registration: [9; 16],
        account: "U0ZZZ".try_into().unwrap(),
        scope: "channel:C0456".try_into().unwrap(),
        to: "slack:channel:C0456".try_into().unwrap(),
    };
    let route = ConfiguredRoute {
        source: &c.source,
        revision: NonZeroU64::MIN,
        channel: &channel,
    };
    let destination = Destination {
        bridge: &channel.bridge,
        registration: &channel.registration,
        enabled: true,
        hello: &serde_json::from_value(super::draft::slack()).unwrap(),
    };
    let plan = Plan {
        route: Some(route),
        ..c.plan(&c.before)
    };
    let fresh = Plan {
        route: Some(route),
        ..c.plan(&c.after)
    };
    let allowed = || {
        let p = plan.prepare(None).unwrap();
        assert!(p.permission().is_none());
        p.authorize(plan, None).unwrap()
    };
    let hits = c.search.hits.iter().map(change).collect::<Vec<_>>();
    let read = c.search.checked(&hits);
    let result = allowed().settle(fresh, read, Some(destination)).unwrap();
    let d = result.draft.unwrap().unwrap();
    assert_eq!(d.payload.to, channel.to);
    assert!(!d.payload.text.as_str().contains(QUERY));
    assert_eq!(d.basis.request, c.search.call.request_id);
    for dest in [
        None,
        Some(Destination {
            registration: &[5; 16],
            ..destination
        }),
    ] {
        let result = allowed().settle(fresh, read, dest).unwrap();
        assert!(matches!(result.draft, Some(Err(DraftError::Destination))));
    }
    let mut short = c.search.outcome.clone();
    short.events = 1;
    let result = allowed()
        .settle(
            fresh,
            CheckedSearch {
                hits: &hits[..1],
                outcome: &short,
                ..read
            },
            Some(destination),
        )
        .unwrap();
    assert!(matches!(result.draft, Some(Err(DraftError::Series))));
    let plain = c.plan(&c.before);
    let a = plain.prepare(None).unwrap().authorize(plain, None).unwrap();
    assert!(
        a.settle(c.plan(&c.after), read, Some(destination))
            .unwrap()
            .draft
            .is_none()
    );
    assert!(allowed().settle(c.plan(&c.after), read, None).is_err());
    let replaced = Channel {
        registration: [2; 16],
        ..channel.clone()
    };
    let mut changed = fresh;
    changed.route = Some(ConfiguredRoute {
        channel: &replaced,
        ..route
    });
    assert!(allowed().settle(changed, read, None).is_err());
    changed.route = Some(ConfiguredRoute {
        revision: NonZeroU64::new(2).unwrap(),
        ..route
    });
    changed.series.spec.trigger = &c.before;
    assert!(matches!(changed.prepare(None), Err(Refusal::Unavailable)));
}

#[test]
fn only_safe_whole_queries_are_shown_and_they_are_never_rewritten() {
    let c = Case::new();
    for query in [
        "",
        "  ",
        "secret PRIVATE",
        "token=armb_[redacted]",
        "a\nsearch",
        "ab\u{202e}cd",
        "a\u{200b}b",
        &"é".repeat(2049),
    ] {
        let mut plan = c.plan(&c.before);
        plan.series.spec.query = query;
        assert!(matches!(plan.prepare(Some(ask())), Err(Refusal::Display)));
    }
    for query in [
        r#"index="café" | stats count"#,
        &"é".repeat(2048),
        &"\\".repeat(4096),
    ] {
        let mut plan = c.plan(&c.before);
        plan.series.spec.query = query;
        let p = plan.prepare(Some(ask())).unwrap();
        let mut row = c.allowed();
        row.what = p.permission().unwrap().clone();
        let AskWhat::Permission(v) = &row.what else {
            panic!()
        };
        let Call::Bridge { params, .. } = &v.call else {
            panic!()
        };
        assert_eq!(
            serde_json::from_str::<Value>(params).unwrap()["query"],
            query
        );
        let key = p.key().to_owned();
        let a = p
            .authorize(
                plan,
                Some(Decision {
                    key: &key,
                    row: &row,
                }),
            )
            .unwrap();
        assert_eq!(a.call().params["query"], query);
    }
}

#[test]
fn neither_denial_nor_a_mismatched_permission_can_authorize_the_call() {
    let c = Case::new();
    let plan = c.plan(&c.before);
    assert!(plan.prepare(None).is_err());
    assert!(c.prepared().authorize(plan, None).is_err());
    for i in 0..16 {
        let mut row = c.allowed();
        let mut key = c.prepared().key().to_owned();
        match i {
            0 => row.state = answered(PermissionChoice::Deny),
            1 => row.state = answered(PermissionChoice::AlwaysAllow),
            2 => row.state = AskState::Waiting,
            3 => row.state = AskState::Withdrawn { at: time(END) },
            4 => row.state = AskState::Expired { at: time(END) },
            5 => row.id = "ask_00000000000000000000000002".try_into().unwrap(),
            6 => row.session = "ses_00000000000000000000000002".try_into().unwrap(),
            7 => row.workstream = None,
            8 => row.role = AgentRole::Drafter,
            9 => row.asked_at = time(AT),
            10 => row.needs_you = true,
            11 => key.push('x'),
            12 | 13 => {
                row.state = AskState::Answered {
                    answer: Answer::Permission(PermissionChoice::AllowOnce),
                    at: time(if i == 12 { AT } else { RETURNED }),
                }
            }
            14 => row.state = answered(PermissionChoice::DenyAndExplain { words: "No".into() }),
            _ => {
                let AskWhat::Permission(v) = &mut row.what else {
                    panic!()
                };
                let Call::Bridge { params, .. } = &mut v.call else {
                    panic!()
                };
                params.push(' ');
            }
        }
        assert!(
            matches!(
                c.prepared().authorize(
                    plan,
                    Some(Decision {
                        key: &key,
                        row: &row
                    })
                ),
                Err(Refusal::Permission)
            ),
            "{i}"
        );
    }
}

#[test]
fn identical_visible_permissions_do_not_transfer_to_a_replacement_registration() {
    let c = Case::new();
    let mut other = Case::new();
    other.source.registration = [7; 16];
    let row = checkout();
    let mut change = change(&row);
    change.registration = &other.source.registration;
    let mut spans = coverage();
    spans.gaps.clear();
    let replacement = observe(
        Trigger {
            registration: &other.source.registration,
            change,
            ..trigger(&row)
        },
        &[],
        &spans,
        time(END),
        mask,
    )
    .unwrap();
    let plan = other.plan(&replacement);
    let old = c.prepared();
    let new = plan.prepare(Some(ask())).unwrap();
    assert_eq!(old.permission(), new.permission());
    assert_ne!(old.key(), new.key());
    assert!(
        new.authorize(
            plan,
            Some(Decision {
                key: old.key(),
                row: &c.allowed()
            })
        )
        .is_err()
    );
    assert!(
        c.prepared()
            .authorize(
                plan,
                Some(Decision {
                    key: old.key(),
                    row: &c.allowed()
                })
            )
            .is_err()
    );
}

#[test]
fn drift_invalidates_both_admission_and_resolution() {
    let c = Case::new();
    let hits = c.search.hits.iter().map(change).collect::<Vec<_>>();
    for field in [
        "request",
        "workstream",
        "revision",
        "query",
        "metric",
        "unit",
        "span",
        "window",
        "limit",
        "bridge",
        "registration",
        "scope",
        "subject",
        "deadline",
        "access",
        "settings",
        "disabled",
        "value",
        "episode",
    ] {
        let mut source = c.source.clone();
        let mut settings = c.settings.clone();
        let mut row = checkout();
        let other_request = OTHER.try_into().unwrap();
        let other_workstream = "ws_00000000000000000000000002".try_into().unwrap();
        let mut p = c.plan(&c.before);
        match field {
            "request" => p.series.spec.request = &other_request,
            "workstream" => p.workstream = &other_workstream,
            "revision" => p.series.revision = NonZeroU64::new(2).unwrap(),
            "query" => p.series.spec.query = "another search",
            "metric" => p.series.spec.metric = "Other",
            "unit" => {
                p.series.unit = Unit::Percent;
                p.series.spec.unit = "%";
            }
            "span" => p.series.spec.span_seconds = 30,
            "window" => p.series.spec.window = Window::new(time(AT), time(END)).unwrap(),
            "limit" => p.series.spec.limit = 51,
            "bridge" => source.bridge = "other".try_into().unwrap(),
            "registration" => source.registration = [1; 16],
            "scope" => source.scope = "saved:other".try_into().unwrap(),
            "subject" => source.subject = "splunk:search:another".try_into().unwrap(),
            "deadline" => p.deadline = time("2026-12-15T11:25:00Z"),
            "access" => settings.investigator_ask.clear(),
            "settings" => settings.revision += 1,
            "value" => {
                let mut fields = serde_json::to_value(&row.event.fields).unwrap();
                fields["value"] = json!(811);
                row.event.fields = serde_json::from_value(fields).unwrap();
            }
            "disabled" => {
                settings
                    .roles
                    .iter_mut()
                    .find(|r| r.role == AgentRole::Investigator)
                    .unwrap()
                    .at_once = 0
            }
            "episode" => row.revision += 1,
            _ => panic!(),
        }
        p.series.source = &source;
        p.settings = &settings;
        let mut spans = coverage();
        spans.gaps.clear();
        let before = observe(trigger(&row), &[], &spans, time(END), mask).unwrap();
        p.series.spec.trigger = &before;
        assert!(
            c.prepared()
                .authorize(
                    p,
                    Some(Decision {
                        key: c.prepared().key(),
                        row: &c.allowed()
                    })
                )
                .is_err(),
            "{field}"
        );
        let after = incident(&row);
        p.series.spec.trigger = &after;
        assert!(
            c.authorize()
                .settle(p, c.search.checked(&hits), None)
                .is_err(),
            "{field}"
        );
    }
}

#[test]
fn invalid_settings_expiry_and_a_later_transition_close_the_attempt() {
    let c = Case::new();
    for i in 0..7 {
        let mut p = c.plan(&c.before);
        match i {
            0 => p.series.spec.limit = 0,
            1 => p.series.spec.limit = 101,
            2 => p.series.spec.span_seconds = 0,
            3 => p.series.spec.window = Window::new(time(FROM), time(NOW)).unwrap(),
            4 => p.series.spec.unit = "%",
            5 => p.series.spec.metric = "PRIVATE",
            _ => p.deadline = time(END),
        }
        assert!(p.prepare(Some(ask())).is_err(), "{i}");
    }
    assert!(matches!(
        c.prepared().authorize(
            c.plan(&c.after),
            Some(Decision {
                key: c.prepared().key(),
                row: &c.allowed()
            })
        ),
        Err(Refusal::Expired)
    ));
    for kind in ["alert.resolved", "alert.fired"] {
        let later = transition("next", kind, RETURNED);
        let ended = observe(
            trigger(&checkout()),
            &[change(&later)],
            &coverage(),
            time(NOW),
            mask,
        )
        .unwrap();
        let p = Plan {
            deadline: time("2026-12-15T11:25:00Z"),
            ..c.plan(&ended)
        };
        assert!(p.prepare(Some(ask())).is_err());
        let hits = c.search.hits.iter().map(change).collect::<Vec<_>>();
        assert!(
            c.authorize()
                .settle(c.plan(&ended), c.search.checked(&hits), None)
                .is_err()
        );
    }
}

#[test]
fn mismatched_or_failed_settlement_is_terminal_even_if_samples_look_right() {
    let c = Case::new();
    for i in 0..9 {
        let mut search = Search::new(c.search.hits.clone());
        match i {
            0 => search.call.deadline = time("2026-12-15T11:26:00Z"),
            1 => search.call.request_id = OTHER.try_into().unwrap(),
            2 => search.outcome.status = RequestStatus::Failed,
            3 => search.session = "ses_00000000000000000000000002".try_into().unwrap(),
            4 => search.bridge = "other".try_into().unwrap(),
            5 => search.outcome.request_id = OTHER.try_into().unwrap(),
            _ => {}
        }
        let hits = search.hits.iter().map(change).collect::<Vec<_>>();
        let mut read = search.checked(&hits);
        match i {
            6 => read.started_at = time("2026-12-15T11:15:01Z"),
            7 => read.received_at = time(NOW),
            8 => read.registration = &[5; 16],
            _ => {}
        }
        assert!(
            matches!(
                c.authorize().settle(c.plan(&c.after), read, None),
                Err(Refusal::Resolution)
            ),
            "{i}"
        );
    }
}

#[test]
fn a_wait_rechecks_the_display_and_uses_the_actual_reservation_time() {
    let c = Case::new();
    let mut row = c.allowed();
    row.state = AskState::Answered {
        answer: Answer::Permission(PermissionChoice::AllowOnce),
        at: time(RETURNED),
    };
    let mut spans = coverage();
    spans.gaps.clear();
    let at = time(RETURNED);
    let refresh = |mask| observe(trigger(&checkout()), &[], &spans, at, mask).unwrap();
    let pending = c.prepared();
    let allow = || {
        Some(Decision {
            key: pending.key(),
            row: &row,
        })
    };
    let masked = refresh(|s| {
        if s.starts_with("{\"limit\":") {
            Cow::Borrowed("***")
        } else {
            Cow::Borrowed(s)
        }
    });
    assert!(matches!(
        c.prepared().authorize(c.plan(&masked), allow()),
        Err(Refusal::Display)
    ));
    let fresh = refresh(mask);
    let allowed = c.prepared().authorize(c.plan(&fresh), allow()).unwrap();
    assert_eq!(allowed.started_at(), at);
    let hits = c.search.hits.iter().map(change).collect::<Vec<_>>();
    let read = c.search.checked(&hits);
    assert!(matches!(
        allowed.settle(c.plan(&c.after), read, None),
        Err(Refusal::Resolution)
    ));
    let allowed = c.prepared().authorize(c.plan(&fresh), allow()).unwrap();
    allowed
        .settle(
            c.plan(&c.after),
            CheckedSearch {
                started_at: at,
                ..read
            },
            None,
        )
        .unwrap();
}
