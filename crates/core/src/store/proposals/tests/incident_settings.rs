//! Private registrations and literal settings. No live query or channel.
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;

const SCOPE: &str = "saved:checkout-p95";
const SUBJECT: &str = "splunk:search:search/checkout-p95";
const QUERY: &str = "index=checkout sourcetype=nginx | timechart span=1m p95(latency_ms)";

fn source() -> Value {
    let mut h = json!(hello_with(
        "splunk",
        world_kinds("splunk"),
        &[(SCOPE, "Checkout"), ("saved:5xx", "Errors")]
    ));
    h["account"] = json!({"id":"ops","name":"Ops"});
    h["event_kinds"] = json!(["alert.fired", "query.threshold_breached", "alert.resolved"]);
    h["request_kinds"] = json!([{"kind":"search"}]);
    for scope in h["scopes"].as_array_mut().unwrap() {
        scope["kind"] = json!("saved search");
    }
    h
}

fn slack() -> Value {
    let mut h = json!(hello_with(
        "slack",
        world_kinds("slack"),
        &[("channel:G88", "On call"), ("channel:C7", "Main")]
    ));
    h["account"] = json!({"id":"U1","name":"Me"});
    h
}

fn declare(s: &mut Store, id: &str, h: Value) {
    s.set_hello(&bridge(id), &serde_json::from_value(h).unwrap(), t("11:18"))
        .unwrap();
}

fn setup(s: &mut Store) {
    populate(s);
    declare(s, "splunk", source());
    declare(s, "slack", slack());
}

#[test]
fn v37_keeps_every_row_and_never_turns_an_alert_into_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    reply(&mut s, "unrelated");
    results::push(
        &mut s,
        "splunk",
        vec![json!({
           "id":"splunk:fired:test","kind":"alert.fired","scope":SCOPE,"subject":SUBJECT,
           "occurred_at":"2026-12-15T11:18:00Z","fields":{"severity":"high","query":QUERY}
        })],
        t("11:18"),
    );
    s.connection()
        .execute_batch(wire_migration::UNDO_V38)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 37);
    let old_schema = schema(s.connection());
    let old = tables(s.connection())
        .into_iter()
        .map(|name| {
            let cols = columns(s.connection(), &name, "main");
            let before = rows(s.connection(), &name, &cols);
            (name, cols, before)
        })
        .collect::<Vec<_>>();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(s.connection()), schema(blank().connection()));
    assert_eq!(count(&s, "incident_searches"), 0);
    for (name, cols, before) in old {
        assert_eq!(rows(s.connection(), &name, &cols), before, "{name}");
    }
    s.connection()
        .execute_batch(wire_migration::UNDO_V38)
        .unwrap();
    assert_eq!(schema(s.connection()), old_schema);
}

use armageddon_proto::local_api::ApiErrorCode::{Conflict, InvalidParams, Unavailable};
use armageddon_proto::local_api::agents::incident::{
    ApplyIncidentSettings, GetIncidentSettings, IncidentChange, IncidentConfig, IncidentProblem,
    IncidentSettings, IncidentSourceState, IncidentUnit,
};
use armageddon_proto::local_api::agents::settings::PutAgentSettings;
fn ready() -> Store {
    let mut s = blank();
    setup(&mut s);
    s
}
fn read(s: &Store) -> IncidentSettings {
    let q = GetIncidentSettings {
        bridge: bridge("splunk"),
    };
    let v = s.incident_settings(&q).unwrap();
    q.check_result(&v).unwrap();
    v
}
fn config(v: &IncidentSettings) -> IncidentConfig {
    IncidentConfig {
        subject: SUBJECT.try_into().unwrap(),
        scope: SCOPE.try_into().unwrap(),
        query: format!("  {QUERY} ").try_into().unwrap(),
        metric: "Checkout p95".to_owned().try_into().unwrap(),
        unit: IncidentUnit::Milliseconds,
        channel: v.channels.first().cloned(),
    }
}
fn set(v: &IncidentSettings, config: IncidentConfig) -> ApplyIncidentSettings {
    ApplyIncidentSettings {
        bridge: v.bridge.clone(),
        revision: v.revision.clone(),
        change: IncidentChange::Set {
            config,
            replace: v.saved.as_ref().map(|m| m.id.clone()),
        },
    }
}
fn remove(v: &IncidentSettings) -> ApplyIncidentSettings {
    ApplyIncidentSettings {
        bridge: v.bridge.clone(),
        revision: v.revision.clone(),
        change: IncidentChange::Remove {
            id: v.saved.as_ref().unwrap().id.clone(),
        },
    }
}
fn apply(s: &mut Store, q: &ApplyIncidentSettings) -> IncidentSettings {
    let v = s.apply_incident_settings(q, t("11:18")).unwrap();
    q.check_result(&v).unwrap();
    assert_eq!(v, read(s));
    v
}
fn add(s: &mut Store) -> IncidentSettings {
    let v = read(s);
    apply(s, &set(&v, config(&v)))
}
#[track_caller]
fn deny(s: &mut Store, q: &ApplyIncidentSettings, code: ApiErrorCode) {
    let before = read(s);
    let err = refused(s.apply_incident_settings(q, t("11:18")));
    assert_eq!(err.code, code);
    assert!(
        !serde_json::to_string(&err)
            .unwrap()
            .contains("index=checkout")
    );
    assert_eq!(before, read(s));
}
#[test]
fn one_literal_selection_survives_restart_and_never_launches_or_grants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let old = dump(&s);
    let grants = s.agent_settings().unwrap();
    let initial = read(&s);
    assert_eq!(initial.source, IncidentSourceState::Ready);
    assert!(initial.saved.is_none());
    assert_eq!(
        initial
            .scopes
            .iter()
            .map(|x| x.as_str())
            .collect::<Vec<_>>(),
        ["saved:5xx", SCOPE]
    );
    assert_eq!(
        initial
            .channels
            .iter()
            .map(|c| c.to.as_str())
            .collect::<Vec<_>>(),
        ["slack:channel:C7", "slack:channel:G88"]
    );
    let create = set(&initial, config(&initial));
    let first = apply(&mut s, &create);
    let saved = first.saved.as_ref().unwrap();
    assert_eq!(saved.config.query.as_str(), format!("  {QUERY} "));
    assert!(saved.id.as_str().starts_with("inc_"));
    assert!(!format!("{first:?}").contains("index=checkout"));
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(first, read(&s));
    deny(&mut s, &create, Conflict);
    let mut overwrite = create;
    overwrite.revision = first.revision.clone();
    deny(&mut s, &overwrite, Conflict);
    let next = apply(&mut s, &set(&first, saved.config.clone()));
    assert_ne!(next.saved.as_ref().unwrap().id, saved.id);
    let mut wrong = remove(&first);
    wrong.revision = next.revision.clone();
    deny(&mut s, &wrong, Conflict);
    let mut local = config(&next);
    local.channel = None;
    let no_route = apply(&mut s, &set(&next, local));
    assert!(no_route.saved.as_ref().unwrap().config.channel.is_none());
    assert!(apply(&mut s, &remove(&no_route)).saved.is_none());
    assert_eq!(old, dump(&s));
    assert_eq!(s.agent_settings().unwrap(), grants);
    for table in ["requests", "agent_sessions", "actions", "approvals"] {
        assert_eq!(count(&s, table), 0);
    }
}
#[test]
fn ask_and_declaration_round_trips_invalidate_a_dialog_but_health_messages_do_not() {
    let mut s = ready();
    let v = read(&s);
    let q = set(&v, config(&v));
    let mut h = source();
    h["message"] = json!("Ready");
    declare(&mut s, "splunk", h);
    assert_eq!(v, read(&s));
    for ask in [true, false] {
        let mut settings = s.agent_settings().unwrap();
        settings.investigator_ask = if ask { vec![bridge("splunk")] } else { vec![] };
        s.put_agent_settings(&PutAgentSettings { settings })
            .unwrap();
        assert_eq!(read(&s).ask, ask);
    }
    deny(&mut s, &q, Conflict);
    let view = read(&s);
    let mut h = source();
    h["event_kinds"] = json!(["alert.resolved"]);
    declare(&mut s, "splunk", h);
    assert_eq!(read(&s).source, IncidentSourceState::Unsupported);
    declare(&mut s, "splunk", source());
    deny(&mut s, &set(&view, config(&view)), Conflict);
}

#[test]
fn exact_removal_survives_disable_but_old_consent_cannot_return() {
    for id in ["splunk", "slack"] {
        let mut s = ready();
        let v = add(&mut s);
        let old = remove(&v);
        let b = bridge(id);
        s.set_bridge_enabled(&b, false, t("11:18")).unwrap();
        let off = read(&s);
        assert_eq!(
            off.saved.as_ref().unwrap().problem,
            Some(if id == "slack" {
                IncidentProblem::DestinationUnavailable
            } else {
                IncidentProblem::SourceUnavailable
            })
        );
        deny(&mut s, &old, Conflict);
        if id == "splunk" {
            deny(&mut s, &set(&off, config(&off)), Unavailable);
        } else {
            deny(&mut s, &set(&off, config(&v)), InvalidParams);
        }
        s.set_bridge_enabled(&b, true, t("11:18")).unwrap();
        let back = read(&s);
        assert_eq!(
            back.saved.as_ref().unwrap().problem,
            Some(IncidentProblem::RegistrationChanged)
        );
        deny(&mut s, &old, Conflict);
        let replaced = apply(&mut s, &set(&back, config(&v)));
        assert!(replaced.saved.unwrap().problem.is_none());
        s.set_bridge_enabled(&b, false, t("11:18")).unwrap();
        let op = remove(&read(&s));
        assert!(apply(&mut s, &op).saved.is_none());
    }
}
#[test]
fn an_unlisted_scope_channel_or_sender_is_not_a_selection() {
    let mut s = ready();
    let v = read(&s);
    for case in ["scope", "slack", "sender", "ref", "channel"] {
        let mut cfg = config(&v);
        let c = cfg.channel.as_mut().unwrap();
        match case {
            "scope" => cfg.scope = "saved:elsewhere".try_into().unwrap(),
            "slack" => c.bridge = bridge("other"),
            "sender" => c.account = "U2".try_into().unwrap(),
            "ref" => cfg.subject = "jira:issue:INC-42".try_into().unwrap(),
            _ => {
                c.scope = "channel:C8".try_into().unwrap();
                c.to = "slack:channel:C8".try_into().unwrap();
            }
        }
        deny(&mut s, &set(&v, cfg), InvalidParams);
    }
}
