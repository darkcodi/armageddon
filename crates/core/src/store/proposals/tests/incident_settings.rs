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

#[test]
fn neither_a_replacement_nor_a_restored_sender_inherits_a_search() {
    use IncidentProblem::*;
    for (id, case, expected) in [
        ("splunk", "replace", None),
        ("slack", "replace", Some(DestinationUnavailable)),
        ("splunk", "account", Some(RegistrationChanged)),
        ("slack", "account", Some(SenderChanged)),
        ("splunk", "scope", Some(MissingScope)),
        ("slack", "scope", Some(MissingChannel)),
        ("slack", "kind", Some(MissingChannel)),
        ("slack", "send", Some(MissingChannel)),
        ("splunk", "search", Some(SourceUnavailable)),
        ("splunk", "alert", Some(SourceUnavailable)),
    ] {
        let mut s = ready();
        let first = add(&mut s);
        let b = bridge(id);
        let original = if id == "splunk" { source() } else { slack() };
        let mut changed = original.clone();
        if case == "replace" {
            let before = s
                .bridges()
                .unwrap()
                .into_iter()
                .find(|r| r.id == b)
                .unwrap();
            s.forget_bridge(&b, t("11:18")).unwrap();
            s.insert_bridge(&before).unwrap();
        } else {
            match case {
                "account" => changed["account"]["id"] = json!("other"),
                "scope" => changed["scopes"] = json!([]),
                "kind" => changed["scopes"][1]["kind"] = json!("person"),
                "send" => changed["action_kinds"] = json!([]),
                "search" => changed["request_kinds"] = json!([]),
                _ => changed["event_kinds"] = json!(["alert.resolved"]),
            }
            declare(&mut s, id, changed);
        }
        let interim = read(&s);
        assert_eq!(
            interim.saved.as_ref().and_then(|m| m.problem),
            expected,
            "{id} {case}"
        );
        declare(&mut s, id, original);
        let restored = read(&s);
        assert_ne!(first.revision, restored.revision);
        deny(&mut s, &remove(&first), Conflict);
        if expected.is_some() {
            let stored = restored.saved.as_ref().unwrap();
            assert_eq!(stored.problem, Some(RegistrationChanged), "{id} {case}");
            assert_eq!(stored.config, first.saved.unwrap().config);
            assert!(apply(&mut s, &remove(&restored)).saved.is_none());
        } else {
            assert!(restored.saved.is_none());
        }
    }
}

#[test]
fn a_legacy_registration_uses_its_stable_private_alias() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("older.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V36)
        .unwrap();
    s.connection()
        .execute("UPDATE bridges SET link_source=x''", [])
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let first = add(&mut s);
    assert!(
        s.connection()
            .query_row(
                "SELECT s.registration=a.registration
    AND s.channel_registration=d.registration AND a.registration<>d.registration
    FROM incident_searches s JOIN commitment_alias a ON a.bridge_id=s.bridge_id
    JOIN commitment_alias d ON d.bridge_id='slack'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
    );
    drop(s);
    assert_eq!(first, read(&Store::open(&path).unwrap()));
}

#[test]
fn the_complete_channel_limit_and_one_more_never_leave_a_prefix() {
    let mut s = ready();
    let first = add(&mut s);
    let mut reg = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == bridge("slack"))
        .unwrap();
    let many = |n: usize| {
        let mut h = slack();
        h["scopes"] = json!(
            (0..n)
                .rev()
                .map(|i| json!({
                    "id":format!("channel:C{i:03}"),"kind":"channel","label":"Same label",
                }))
                .collect::<Vec<_>>()
        );
        h
    };
    for i in 0..6 {
        let key = format!("slack-{i}");
        reg.id = bridge(&key);
        s.insert_bridge(&reg).unwrap();
        declare(&mut s, &key, many(if i == 5 { 22 } else { 200 }));
    }
    let full = read(&s);
    assert_eq!(full.channels.len(), 1024);
    assert_eq!(full.source, IncidentSourceState::Ready);
    assert_eq!(full.saved, first.saved);
    declare(&mut s, "slack-5", many(23));
    let blocked = read(&s);
    assert_eq!(blocked.source, IncidentSourceState::TooManyDestinations);
    assert!(blocked.channels.is_empty() && blocked.scopes.is_empty());
    assert_eq!(blocked.saved.as_ref().unwrap().id, first.saved.unwrap().id);
    deny(&mut s, &set(&blocked, config(&full)), Unavailable);
    assert!(apply(&mut s, &remove(&blocked)).saved.is_none());
}

#[test]
fn replacing_is_atomic_and_two_settings_writers_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let mut left = Store::open(&path).unwrap();
    setup(&mut left);
    let initial = add(&mut left);
    let a = set(&initial, config(&initial));
    let b = remove(&initial);
    left.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop AFTER INSERT ON incident_searches
   BEGIN SELECT raise(ABORT,'stop'); END;",
        )
        .unwrap();
    assert!(matches!(
        left.apply_incident_settings(&a, t("11:18")),
        Err(CallError::Store(_))
    ));
    assert_eq!(read(&left), initial);
    left.connection()
        .execute_batch("DROP TRIGGER stop")
        .unwrap();
    let mut right = Store::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let (x, y) = std::thread::scope(|pool| {
        let other = pool.spawn(|| {
            barrier.wait();
            left.apply_incident_settings(&a, t("11:18"))
        });
        barrier.wait();
        let result = right.apply_incident_settings(&b, t("11:18"));
        (other.join().unwrap(), result)
    });
    let (winner, loser) = if x.is_ok() { (x, y) } else { (y, x) };
    assert_eq!(refused(loser).code, Conflict);
    assert_eq!(winner.unwrap(), read(&left));
    assert_eq!(read(&left), read(&right));
}

#[test]
fn a_reply_one_byte_over_budget_keeps_the_original_removal_handle() {
    use armageddon_proto::local_api::bounds::json_len;
    let mut s = ready();
    let v = add(&mut s);
    let q = GetIncidentSettings {
        bridge: v.bridge.clone(),
    };
    let len = json_len(&v);
    assert_eq!(s.incident_settings_with_budget(&q, len).unwrap(), v);
    let short = s.incident_settings_with_budget(&q, len - 1).unwrap();
    q.check_result(&short).unwrap();
    assert_eq!(short.source, IncidentSourceState::Unavailable);
    assert!(short.channels.is_empty() && short.scopes.is_empty());
    assert_eq!(
        short.saved.as_ref().unwrap().config,
        v.saved.as_ref().unwrap().config
    );
    assert_eq!(remove(&short), remove(&v));
    assert_eq!(
        refused(s.incident_settings_with_budget(&q, 1)).code,
        Unavailable
    );
    assert!(apply(&mut s, &remove(&short)).saved.is_none());
}

#[test]
fn scope_ids_and_saved_subjects_are_independent_literals() {
    let mut s = ready();
    let v = read(&s);
    let mut cfg = config(&v);
    cfg.subject = "splunk:search:operations/explicit-name".try_into().unwrap();
    let first = apply(&mut s, &set(&v, cfg.clone()));
    assert_eq!(first.saved.unwrap().config, cfg);
    let mut h = source();
    h["event_kinds"] = json!(["query.threshold_breached"]);
    declare(&mut s, "splunk", h);
    let view = read(&s);
    assert_eq!(view.source, IncidentSourceState::Ready);
    assert_eq!(view.saved.unwrap().problem, None);
}

#[test]
fn a_different_source_cannot_use_the_dialog_or_inherit_its_query() {
    let mut s = ready();
    let v = add(&mut s);
    let mut op = remove(&v);
    op.bridge = bridge("jira");
    deny(&mut s, &op, Conflict);
    let jira = s
        .incident_settings(&GetIncidentSettings {
            bridge: bridge("jira"),
        })
        .unwrap();
    assert_eq!(jira.source, IncidentSourceState::Unsupported);
    assert!(jira.saved.is_none());
    deny(&mut s, &set(&jira, config(&v)), Unavailable);
    s.mark_bridge_removing(&bridge("splunk")).unwrap();
    let off = read(&s);
    deny(&mut s, &set(&off, config(&v)), Unavailable);
    assert!(apply(&mut s, &remove(&off)).saved.is_none());
}
mod intake;
