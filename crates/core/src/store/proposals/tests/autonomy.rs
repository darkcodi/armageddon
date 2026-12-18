//! Autonomy's levels and overrides, kept and answered (`autonomy.*`), and the level a proposal
//! gets: its target's scopes, by kind, and the most cautious override.

use armageddon_proto::local_api::autonomy::{
    Autonomy, KindLevel, Level, Override, RemoveOverride, SetAutonomy,
};
use armageddon_proto::local_api::{ApiErrorCode, ProposalState};
use armageddon_proto::{ActionKind, PerItem, ScopeId};

use super::super::autonomy::{ANY_OVERRIDE, Decided, KIND_LEVEL, KNOWN, OVERRIDES, level_of};
use super::*;
use crate::effects::Executed;

pub(super) fn kind(name: &str) -> ActionKind {
    ActionKind::try_from(name).unwrap()
}

pub(super) fn scope(id: &str) -> ScopeId {
    ScopeId::try_from(id).unwrap()
}

pub(super) fn set(
    store: &mut Store,
    on: &str,
    what: &str,
    within: Option<&str>,
    level: Level,
) -> Result<(Autonomy, Executed), CallError> {
    store.set_autonomy(
        &SetAutonomy {
            bridge: bridge(on),
            kind: kind(what),
            scope: within.map(scope),
            level,
            confirmed: level == Level::Auto,
        },
        t("11:00"),
    )
}

/// The scopes the story's events were found through, declared with their labels.
pub(super) fn declare_scopes(store: &mut Store) {
    let scopes: [(&str, &[(&str, &str)]); 4] = [
        (
            "slack",
            &[
                ("channel:C0123", "#team-payments"),
                ("mentions", "Mentions"),
                ("channel:C0456", "#checkout-oncall"),
                ("channel:C0789", "#design-review"),
                ("dms", "Direct messages"),
                ("channel:C0999", "#exec"),
            ],
        ),
        ("jira", &[("project:PAY", "PAY")]),
        ("gitlab", &[("project:pay/api", "pay/api")]),
        ("splunk", &[("saved:checkout-p95", "checkout p95")]),
    ];
    for (id, scopes) in scopes {
        store
            .set_hello(
                &bridge(id),
                &hello_with(id, world_kinds(id), scopes),
                t("08:30"),
            )
            .unwrap();
    }
}

/// Reports `event` of `on` again, as given.
pub(super) fn report(store: &mut Store, on: &str, event: Value) {
    let response = store
        .ingest_events(
            &bridge(on),
            &[serde_json::from_value::<PerItem<Event>>(event).unwrap()],
            t("11:10"),
        )
        .unwrap()
        .0;
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
}

/// Dana's message, as the fixtures have it, found again through `scope`.
pub(super) fn dana_under(store: &mut Store, scope: &str) {
    let mut event =
        serde_json::to_value(&previews()[0].action.as_ref().unwrap().context.events[1].event)
            .unwrap();
    event["scope"] = json!(scope);
    report(store, "slack", event);
}

fn kinds(autonomy: &Autonomy) -> Vec<(String, String, Level)> {
    autonomy
        .kinds
        .iter()
        .map(|k| (k.bridge.to_string(), k.kind.to_string(), k.level))
        .collect()
}

fn listing(rows: &[(&str, &str, Level)]) -> Vec<(String, String, Level)> {
    rows.iter()
        .map(|(b, k, l)| ((*b).to_owned(), (*k).to_owned(), *l))
        .collect()
}

#[test]
fn every_declared_kind_starts_at_ask_and_test_echo_is_left_out() {
    let store = world();
    let autonomy = store.autonomy().unwrap();
    assert_eq!(
        kinds(&autonomy),
        listing(&[
            ("gitlab", "change.comment", Level::Ask),
            ("jira", "ticket.transition", Level::Ask),
            ("slack", "message.reply", Level::Ask),
            ("slack", "message.send", Level::Ask),
            ("slack", "message.react", Level::Ask),
        ])
    );
    assert!(autonomy.overrides.is_empty());
}

/// Settings → Autonomy lists bridges as the Bridges tab does: in the order they were added. A
/// bridge being removed, or with no hello yet, isn't listed.
#[test]
fn bridges_are_listed_in_the_order_they_were_added() {
    let mut store = Store::open_in_memory().unwrap();
    for (id, at, removing) in [
        ("zeta", "08:00", false),
        ("alpha", "09:00", false),
        ("going", "07:00", true),
        ("quiet", "06:00", false),
    ] {
        store
            .insert_bridge(&Registration {
                id: bridge(id),
                name: id.into(),
                created_at: t(at).into(),
                enabled: true,
                removing,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
            })
            .unwrap();
        if id != "quiet" {
            store
                .set_hello(&bridge(id), &hello(id, world_kinds("jira")), t("10:00"))
                .unwrap();
        }
    }
    assert_eq!(
        kinds(&store.autonomy().unwrap()),
        listing(&[
            ("zeta", "ticket.transition", Level::Ask),
            ("alpha", "ticket.transition", Level::Ask),
        ])
    );
}

#[test]
fn a_level_and_an_override_are_kept_and_answered_whole() {
    let mut store = world();
    declare_scopes(&mut store);
    let countdown = Level::Countdown { seconds: 30 };
    let (answer, _) = set(&mut store, "slack", "message.react", None, countdown).unwrap();
    assert_eq!(answer, store.autonomy().unwrap(), "the whole Autonomy");
    assert!(answer.kinds.contains(&KindLevel {
        previous_level: None,
        bridge: bridge("slack"),
        kind: kind("message.react"),
        level: countdown,
    }));
    let (answer, _) = set(
        &mut store,
        "slack",
        "message.reply",
        Some("mentions"),
        Level::Auto,
    )
    .unwrap();
    let mut slack_never = set(
        &mut store,
        "slack",
        "message.reply",
        Some("channel:C0123"),
        Level::Never,
    )
    .unwrap()
    .0;
    assert_eq!(
        answer.overrides,
        [Override {
            previous_level: None,
            bridge: bridge("slack"),
            kind: kind("message.reply"),
            scope: scope("mentions"),
            level: Level::Auto,
        }]
    );
    assert_eq!(
        slack_never
            .overrides
            .iter()
            .map(|o| o.scope.to_string())
            .collect::<Vec<_>>(),
        ["channel:C0123", "mentions"],
        "by scope"
    );
    // Back to Ask: a row at ask, listed as Ask.
    slack_never = set(&mut store, "slack", "message.react", None, Level::Ask)
        .unwrap()
        .0;
    assert!(slack_never.kinds.contains(&KindLevel {
        previous_level: None,
        bridge: bridge("slack"),
        kind: kind("message.react"),
        level: Level::Ask,
    }));
    let (answer, _) = store
        .remove_override(
            &RemoveOverride {
                bridge: bridge("slack"),
                kind: kind("message.reply"),
                scope: scope("mentions"),
            },
            t("11:05"),
        )
        .unwrap();
    assert_eq!(answer.overrides.len(), 1);
    assert_eq!(answer, store.autonomy().unwrap());
}

#[test]
fn what_set_refuses_is_refused_at_its_path_and_writes_nothing() {
    let mut store = world();
    declare_scopes(&mut store);
    let before = dump(&store);
    let mut params = SetAutonomy {
        bridge: bridge("slack"),
        kind: kind("message.reply"),
        scope: None,
        level: Level::Auto,
        confirmed: false,
    };
    let cases: Vec<(SetAutonomy, Option<&str>)> = vec![
        (params.clone(), Some("confirmed")),
        (
            SetAutonomy {
                level: Level::Countdown { seconds: 0 },
                ..params.clone()
            },
            Some("seconds"),
        ),
        (
            SetAutonomy {
                level: Level::Countdown { seconds: 3601 },
                ..params.clone()
            },
            Some("seconds"),
        ),
        (
            SetAutonomy {
                kind: kind("ticket.comment"),
                level: Level::Ask,
                ..params.clone()
            },
            Some("kind"),
        ),
        (
            SetAutonomy {
                kind: kind("test.echo"),
                level: Level::Ask,
                ..params.clone()
            },
            Some("kind"),
        ),
        (
            SetAutonomy {
                scope: Some(scope("channel:C9999")),
                level: Level::Ask,
                ..params.clone()
            },
            Some("scope"),
        ),
        (
            SetAutonomy {
                bridge: bridge("confluence"),
                level: Level::Ask,
                ..params.clone()
            },
            None,
        ),
    ];
    for (case, path) in cases {
        let error = refused(store.set_autonomy(&case, t("11:00")));
        match path {
            Some(path) => {
                assert_eq!(error.code, ApiErrorCode::InvalidParams, "{case:?}");
                assert_eq!(error.details.path.as_deref(), Some(path), "{case:?}");
            }
            None => assert_eq!(error.code, ApiErrorCode::NotFound, "{case:?}"),
        }
        assert_eq!(dump(&store), before, "{case:?}: a refusal writes nothing");
    }
    // A bridge being removed is not there.
    store
        .connection()
        .execute(
            "UPDATE bridges SET removing = 1 WHERE bridge_id = 'jira'",
            [],
        )
        .unwrap();
    let error = refused(set(
        &mut store,
        "jira",
        "ticket.transition",
        None,
        Level::Never,
    ));
    assert_eq!(error.code, ApiErrorCode::NotFound);
    // The bounds themselves are taken.
    params.level = Level::Countdown { seconds: 3600 };
    store.set_autonomy(&params, t("11:00")).unwrap();
    params.level = Level::Countdown { seconds: 1 };
    store.set_autonomy(&params, t("11:00")).unwrap();
    params.level = Level::Auto;
    params.confirmed = true;
    store.set_autonomy(&params, t("11:00")).unwrap();
}

/// *Auto* is reached by nothing but a confirmed set: the database refuses it unconfirmed, and a
/// countdown out of its bounds.
#[test]
fn the_database_refuses_auto_unconfirmed_and_a_countdown_out_of_bounds() {
    let store = world();
    for table in ["autonomy_levels", "autonomy_overrides"] {
        let (columns, values) = if table == "autonomy_levels" {
            ("bridge_id, kind", "'slack', 'message.reply'")
        } else {
            ("bridge_id, kind, scope", "'slack', 'message.reply', 'c'")
        };
        for (level, seconds, confirmed) in [
            ("auto", "NULL", 0),
            ("countdown", "0", 0),
            ("countdown", "3601", 0),
            ("countdown", "NULL", 0),
            ("ask", "30", 0),
            ("sometimes", "NULL", 0),
        ] {
            let sql = format!(
                "INSERT INTO {table} ({columns}, level, seconds, confirmed, set_at)
                 VALUES ({values}, '{level}', {seconds}, {confirmed}, 0)"
            );
            let error = store.connection().execute(&sql, []).expect_err(&sql);
            assert!(error.to_string().contains("CHECK"), "{sql}: {error}");
        }
    }
}

/// A kind the bridge no longer declares keeps its level, unlisted, and has it again when
/// declared again.
#[test]
fn a_kind_no_longer_declared_keeps_its_level_unlisted() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Never).unwrap();
    set(
        &mut store,
        "slack",
        "message.send",
        Some("channel:C0456"),
        Level::Ask,
    )
    .unwrap();
    let without = json!([decl("message.reply", &[]), decl("test.echo", &[])]);
    store
        .set_hello(
            &bridge("slack"),
            &hello_with("slack", without, &[("channel:C0456", "#checkout-oncall")]),
            t("11:01"),
        )
        .unwrap();
    let autonomy = store.autonomy().unwrap();
    assert!(
        !autonomy
            .kinds
            .iter()
            .any(|k| k.kind == kind("message.send"))
    );
    assert!(autonomy.overrides.is_empty(), "{:?}", autonomy.overrides);
    declare_scopes(&mut store);
    let autonomy = store.autonomy().unwrap();
    assert!(autonomy.kinds.contains(&KindLevel {
        previous_level: None,
        bridge: bridge("slack"),
        kind: kind("message.send"),
        level: Level::Never,
    }));
    assert_eq!(autonomy.overrides.len(), 1);
}

/// An override whose scope the bridge stopped declaring stays listed, still applies, and is
/// still removed; a Never from it names the scope's id, having no label left.
#[test]
fn an_override_whose_scope_is_no_longer_declared_stays_and_applies() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.react",
        Some("channel:C0789"),
        Level::Never,
    )
    .unwrap();
    store
        .set_hello(
            &bridge("slack"),
            &hello_with("slack", world_kinds("slack"), &[("mentions", "Mentions")]),
            t("11:01"),
        )
        .unwrap();
    assert_eq!(store.autonomy().unwrap().overrides.len(), 1);
    let card = &previews()[4];
    let before = dump(&store);
    let error = refused(store.propose(&dev(card, "react"), &Author::Dev, &Accept, t("11:18")));
    assert_eq!(error.code, ApiErrorCode::InvalidParams);
    assert_eq!(error.details.path.as_deref(), Some("kind"));
    assert_eq!(
        error.message,
        "The person set this kind to Never in channel:C0789"
    );
    assert_eq!(dump(&store), before);
    store
        .remove_override(
            &RemoveOverride {
                bridge: bridge("slack"),
                kind: kind("message.react"),
                scope: scope("channel:C0789"),
            },
            t("11:20"),
        )
        .unwrap();
    assert!(store.autonomy().unwrap().overrides.is_empty());
}

#[test]
fn removing_an_override_that_isnt_there_is_not_found() {
    let mut store = world();
    let before = dump(&store);
    let error = refused(store.remove_override(
        &RemoveOverride {
            bridge: bridge("slack"),
            kind: kind("message.reply"),
            scope: scope("mentions"),
        },
        t("11:00"),
    ));
    assert_eq!(error.code, ApiErrorCode::NotFound);
    assert_eq!(dump(&store), before);
}

/// Removing a bridge removes its levels and overrides: added again under the same id, it starts
/// at *Ask*.
#[test]
fn a_bridge_added_again_starts_at_ask() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "jira", "ticket.transition", None, Level::Auto).unwrap();
    set(
        &mut store,
        "jira",
        "ticket.transition",
        Some("project:PAY"),
        Level::Never,
    )
    .unwrap();
    set(&mut store, "slack", "message.send", None, Level::Never).unwrap();
    store.forget_bridge(&bridge("jira"), t("11:10")).unwrap();
    let levels: i64 = store
        .connection()
        .query_row(
            "SELECT (SELECT count(*) FROM autonomy_levels WHERE bridge_id = 'jira')
                  + (SELECT count(*) FROM autonomy_overrides WHERE bridge_id = 'jira')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(levels, 0);
    store
        .insert_bridge(&Registration {
            id: bridge("jira"),
            name: "jira".into(),
            created_at: t("11:11").into(),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
        })
        .unwrap();
    declare_scopes(&mut store);
    let autonomy = store.autonomy().unwrap();
    assert!(autonomy.kinds.contains(&KindLevel {
        previous_level: None,
        bridge: bridge("jira"),
        kind: kind("ticket.transition"),
        level: Level::Ask,
    }));
    assert!(autonomy.overrides.is_empty());
    assert!(
        autonomy.kinds.contains(&KindLevel {
            previous_level: None,
            bridge: bridge("slack"),
            kind: kind("message.send"),
            level: Level::Never,
        }),
        "another bridge's stay"
    );
}

/// The scopes kept against `ref`, as `role`.
fn kept(store: &Store, r#ref: &str, role: &str) -> Vec<String> {
    let conn = store.connection();
    let mut stmt = conn
        .prepare(
            "SELECT scope FROM target_scopes
             WHERE bridge_id = 'slack' AND ref = ?1 AND role = ?2 ORDER BY scope",
        )
        .unwrap();
    stmt.query_map([r#ref, role], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// `events.scope` holds the latest report's; every scope an event was reported under is kept,
/// by a duplicate and by a new revision alike.
#[test]
fn every_scope_an_event_was_reported_under_is_kept() {
    let mut store = world();
    let dana = "slack:msg:C0123:1734259200.000100";
    let root = "slack:msg:C0123:1734259000.000050";
    assert_eq!(kept(&store, dana, "id"), ["mentions"]);
    dana_under(&mut store, "channel:C0123");
    let latest: String = store
        .connection()
        .query_row("SELECT scope FROM events WHERE id = ?1", [dana], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(latest, "channel:C0123", "the latest report's");
    assert_eq!(kept(&store, dana, "id"), ["channel:C0123", "mentions"]);
    // A new revision, under a third.
    let mut event =
        serde_json::to_value(&previews()[0].action.as_ref().unwrap().context.events[1].event)
            .unwrap();
    event["scope"] = json!("dms");
    event["text"] = json!("edited");
    report(&mut store, "slack", event);
    assert_eq!(
        kept(&store, dana, "id"),
        ["channel:C0123", "dms", "mentions"]
    );
    assert_eq!(
        kept(&store, root, "subject"),
        ["channel:C0123", "dms", "mentions"],
        "as its subject: the root's thread"
    );
    assert_eq!(
        kept(&store, "slack:channel:C0123", "place"),
        ["channel:C0123", "dms", "mentions"]
    );
    assert_eq!(
        kept(&store, root, "id"),
        ["channel:C0123"],
        "the root's own"
    );
}

/// The level each kind's target gets from an override in `scope`: what [`level_of`] decides for
/// the card at *Never* there.
fn overridden(card: usize, payload: Option<Value>, within: &str) -> bool {
    let mut store = world();
    declare_scopes(&mut store);
    // PAY-42, found through PAY, as its subject.
    report(
        &mut store,
        "jira",
        json!({"id": "jira:comment:PAY-42:1", "kind": "ticket.commented",
            "occurred_at": "2026-12-15T10:00:00Z", "scope": "project:PAY",
            "subject": "jira:issue:PAY-42", "text": "Any news?"}),
    );
    let card = &previews()[card];
    let What::Action(brief) = &card.brief.what else {
        panic!("a suggestion")
    };
    let payload = payload.unwrap_or_else(|| card.action.as_ref().unwrap().payload.clone());
    store
        .set_autonomy(
            &SetAutonomy {
                bridge: brief.bridge.clone(),
                kind: brief.kind.clone(),
                scope: Some(scope(within)),
                level: Level::Never,
                confirmed: false,
            },
            t("11:00"),
        )
        .unwrap();
    let decided = level_of(store.connection(), &brief.bridge, &brief.kind, &payload).unwrap();
    decided.level == Level::Never
}

/// Rule 2, per kind: a message takes its own event's scopes; a place, its events'; a ticket or
/// a change, those of the events about it.
#[test]
fn each_kind_takes_its_targets_scopes() {
    // Dana's message was found through mentions; its thread's root through #team-payments.
    assert!(overridden(0, None, "mentions"));
    assert!(!overridden(0, None, "channel:C0123"), "not its thread's");
    // A reply to the root takes the root's, never its replies'.
    let to_root = json!({"in": "slack:msg:C0123:1734259000.000050", "text": "On it."});
    assert!(overridden(0, Some(to_root.clone()), "channel:C0123"));
    assert!(!overridden(0, Some(to_root), "mentions"));
    // PAY-42, by the comment about it.
    assert!(overridden(1, None, "project:PAY"));
    // pay/api!118, by Sam's review request about it.
    assert!(overridden(2, None, "project:pay/api"));
    // #checkout-oncall, by Marco's message in it.
    assert!(overridden(3, None, "channel:C0456"));
    assert!(!overridden(3, None, "channel:C0123"));
    // Priya's message, by its own.
    assert!(overridden(4, None, "channel:C0789"));
    assert!(!overridden(4, None, "mentions"));
}

/// Of the overrides that apply, the most cautious wins: *Never* > *Ask* > the longest
/// countdown > *Auto*. They are exceptions to the kind's level, which counts only when none
/// applies.
#[test]
fn the_most_cautious_override_wins() {
    let mut store = world();
    declare_scopes(&mut store);
    for scope in ["channel:C0123", "dms", "channel:C0456", "channel:C0789"] {
        dana_under(&mut store, scope);
    }
    let card = &previews()[0];
    let payload = card.action.as_ref().unwrap().payload.clone();
    let decide = |store: &Store| {
        level_of(
            store.connection(),
            &bridge("slack"),
            &kind("message.reply"),
            &payload,
        )
        .unwrap()
    };
    set(&mut store, "slack", "message.reply", None, Level::Never).unwrap();
    assert_eq!(
        decide(&store),
        Decided {
            level: Level::Never,
            scope: None,
            held: None,
        },
        "none applies: the kind's"
    );
    let steps: [(&str, Level, Level); 5] = [
        ("mentions", Level::Auto, Level::Auto),
        (
            "channel:C0123",
            Level::Countdown { seconds: 30 },
            Level::Countdown { seconds: 30 },
        ),
        (
            "dms",
            Level::Countdown { seconds: 90 },
            Level::Countdown { seconds: 90 },
        ),
        ("channel:C0456", Level::Ask, Level::Ask),
        ("channel:C0789", Level::Never, Level::Never),
    ];
    for (within, level, wins) in steps {
        set(&mut store, "slack", "message.reply", Some(within), level).unwrap();
        let decided = decide(&store);
        assert_eq!(decided.level, wins, "after {within} at {level:?}");
        if wins == level {
            assert_eq!(decided.scope, Some(scope(within)));
        }
    }
    // An override on a scope the target wasn't found through never applies.
    let mut fresh = world();
    declare_scopes(&mut fresh);
    set(
        &mut fresh,
        "slack",
        "message.reply",
        Some("channel:C0456"),
        Level::Never,
    )
    .unwrap();
    assert_eq!(decide(&fresh).level, Level::Ask);
}

/// Each lookup is one index range per role, bounded by the overrides, never a scan of events or
/// of `target_scopes`: a busy channel's 100,000 events cost nothing.
#[test]
fn each_lookup_uses_its_index() {
    let store = world();
    for (sql, params) in [
        (
            OVERRIDES,
            vec![
                "slack",
                "message.send",
                "slack:channel:C0456",
                "place",
                "place",
            ],
        ),
        (KIND_LEVEL, vec!["slack", "message.send"]),
        (ANY_OVERRIDE, vec!["slack", "message.send"]),
        (KNOWN, vec!["slack", "slack:channel:C0999", "subject", "id"]),
    ] {
        let conn = store.connection();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!plan.is_empty());
        for step in &plan {
            assert!(!step.contains("SCAN"), "{sql}: {plan:?}");
        }
        assert!(
            !plan.iter().any(|s| s.contains("events")),
            "{sql}: {plan:?}"
        );
    }
}

/// V7 on a database version 6 left: every event's scope is kept against its refs, as ingest
/// keeps them from then on.
#[test]
fn a_version_6_database_gains_its_events_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let today = dir.path().join("today.db");
    {
        let mut store = Store::open(&today).unwrap();
        populate(&mut store);
    }
    let old = dir.path().join("old.db");
    {
        let conn = rusqlite::Connection::open(&old).unwrap();
        for step in &crate::store::schema::MIGRATIONS[..6] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        conn.execute("ATTACH DATABASE ?1 AS today", [today.to_str().unwrap()])
            .unwrap();
        let cols = "rowid, bridge_id, id, kind, scope, subject, occurred_at, observed_at, \
                    received_at, revised_at, seen_at, deleted, request_id, scan_id, revision, \
                    late, event";
        conn.execute_batch(&format!(
            "INSERT INTO main.events ({cols}) SELECT {cols} FROM today.events; DETACH today;"
        ))
        .unwrap();
    }
    let rows = |store: &Store| -> Vec<String> {
        let conn = store.connection();
        let mut stmt = conn
            .prepare(
                "SELECT bridge_id || ' ' || ref || ' ' || role || ' ' || scope FROM target_scopes
                 ORDER BY 1",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let migrated = Store::open(&old).unwrap();
    assert_eq!(migrated.schema_version().unwrap(), Store::known_version());
    let ingested = Store::open(&today).unwrap();
    let want = rows(&ingested);
    assert!(
        want.contains(&"slack slack:channel:C0456 place channel:C0456".to_owned()),
        "{want:?}"
    );
    assert_eq!(rows(&migrated), want);
}

/// A proposal pending when its kind goes to *Countdown* or *Auto* stays pending: a level
/// changes what comes, never what you were already shown.
#[test]
fn proposals_already_pending_are_left_as_they_are() {
    let mut store = world();
    let id = reply(&mut store, "before");
    for level in [Level::Countdown { seconds: 30 }, Level::Auto] {
        let (_, out) = set(&mut store, "slack", "message.reply", None, level).unwrap();
        assert_eq!(out, Executed::default());
        assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    }
}

/// Lead's review: a quiet channel set to Never, while its kind is at Auto.
#[test]
fn lead_a_quiet_place_at_never_isnt_sent_by_auto() {
    let mut store = world();
    store
        .set_hello(
            &bridge("slack"),
            &hello_with(
                "slack",
                world_kinds("slack"),
                &[
                    ("channel:C0123", "#team-payments"),
                    ("channel:C0999", "#exec"),
                ],
            ),
            t("08:30"),
        )
        .unwrap();
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    set(
        &mut store,
        "slack",
        "message.send",
        Some("channel:C0999"),
        Level::Never,
    )
    .unwrap();
    let payload = json!({"to": "slack:channel:C0999", "text": "Deploying now"});
    let decided = level_of(
        store.connection(),
        &bridge("slack"),
        &kind("message.send"),
        &payload,
    )
    .unwrap();
    assert_ne!(decided.level, Level::Auto, "{decided:?}");
}

/// A post to #exec, a place no report has named yet.
pub(super) fn to_exec(key: &str) -> DevPropose {
    let mut params = dev(&previews()[3], key);
    params.payload = json!({"to": "slack:channel:C0999", "text": "Deploying now"});
    params
}

/// With an override of its kind, a target no scope has reported waits for you: at *Auto* it is
/// pending, nothing reserved or posted; at a countdown, pending with no countdown.
#[test]
fn an_unknown_target_with_an_override_of_its_kind_waits_for_you() {
    for level in [Level::Auto, Level::Countdown { seconds: 30 }] {
        let mut store = world();
        declare_scopes(&mut store);
        set(&mut store, "slack", "message.send", None, level).unwrap();
        set(
            &mut store,
            "slack",
            "message.send",
            Some("channel:C0999"),
            Level::Never,
        )
        .unwrap();
        let (proposed, out) = store
            .propose(&to_exec("exec"), &Author::Dev, &Accept, t("11:18"))
            .unwrap();
        assert_eq!(out, Executed::default(), "{level:?}");
        assert_eq!(
            get(&store, &proposed.proposal).brief.state,
            ProposalState::Pending,
            "{level:?}"
        );
        assert_eq!(
            (count(&store, "approvals"), count(&store, "countdowns")),
            (0, 0)
        );
    }
}

/// The kind at *Never* stays *Never* for an unknown target, whatever its overrides elsewhere.
#[test]
fn an_unknown_target_of_a_kind_at_never_is_refused() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Never).unwrap();
    set(
        &mut store,
        "slack",
        "message.send",
        Some("channel:C0456"),
        Level::Auto,
    )
    .unwrap();
    let before = dump(&store);
    let error = refused(store.propose(&to_exec("exec"), &Author::Dev, &Accept, t("11:18")));
    assert_eq!(error.message, "The person set this kind to Never");
    assert_eq!(dump(&store), before);
}

/// With no override of its kind, an unknown target has no exception to miss: its kind's level.
#[test]
fn an_unknown_target_with_no_override_keeps_its_kinds_level() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    // Another kind's override changes nothing for this one.
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("channel:C0999"),
        Level::Never,
    )
    .unwrap();
    let (proposed, out) = store
        .propose(&to_exec("exec"), &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    assert_eq!(
        get(&store, &proposed.proposal).brief.state.name(),
        armageddon_proto::local_api::StateName::Sending
    );
    assert!(matches!(
        out.effects[0],
        crate::effects::Effect::Post { .. }
    ));
}

/// Once an event at #exec is reported under its scope, the override applies.
#[test]
fn a_report_at_the_place_brings_its_override() {
    let mut store = world();
    declare_scopes(&mut store);
    set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
    set(
        &mut store,
        "slack",
        "message.send",
        Some("channel:C0999"),
        Level::Never,
    )
    .unwrap();
    report(&mut store, "slack", exec_event());
    let before = dump(&store);
    let error = refused(store.propose(&to_exec("exec"), &Author::Dev, &Accept, t("11:18")));
    assert_eq!(error.message, "The person set this kind to Never in #exec");
    assert_eq!(dump(&store), before);
}

/// A message in #exec, found through its channel.
pub(super) fn exec_event() -> Value {
    json!({"id": "slack:msg:C0999:1765796000.000100", "kind": "message.channel",
        "occurred_at": "2026-12-15T10:50:00Z", "scope": "channel:C0999",
        "subject": "slack:msg:C0999:1765796000.000100", "text": "deploy at noon",
        "actor": {"id": "U0ROB", "name": "rob"},
        "location": {"label": "#exec", "ref": "slack:channel:C0999"}})
}

/// Lead's round 2: a target named in a form that isn't a ref is refused at propose, at its
/// field, whatever the payload check said, and nothing is written. Here the send would have gone
/// by auto to the place the person set to Never.
#[test]
fn a_target_that_isnt_a_ref_is_refused_at_propose() {
    let rows: [(usize, &str, Value); 3] = [
        (
            3,
            "payload.to",
            json!({"to": "C0999", "text": "Deploying now"}),
        ),
        (
            0,
            "payload.in",
            json!({"in": "C0123/1734259200.000100", "text": "Yes"}),
        ),
        (
            1,
            "payload.ticket",
            json!({"ticket": "PAY-42", "to_status": "In Review"}),
        ),
    ];
    for (card, path, payload) in rows {
        let mut store = world();
        declare_scopes(&mut store);
        set(&mut store, "slack", "message.send", None, Level::Auto).unwrap();
        set(
            &mut store,
            "slack",
            "message.send",
            Some("channel:C0999"),
            Level::Never,
        )
        .unwrap();
        let mut params = dev(&previews()[card], "bad");
        params.payload = payload;
        let before = dump(&store);
        assert_invalid_at(
            store.propose(&params, &Author::Dev, &Accept, t("11:18")),
            path,
        );
        assert_eq!(dump(&store), before, "{path}: nothing written");
    }
}

/// So no revision made later lacks a readable target: edit_and_approve refuses it too.
#[test]
fn a_target_that_isnt_a_ref_is_refused_at_edit_and_approve() {
    let mut store = world();
    let (proposed, _) = store
        .propose(&to_exec("exec"), &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    let id = proposed.proposal;
    let params = edit_params(&store, &id, json!({"to": "C0999", "text": "Deploying now"}));
    let before = dump(&store);
    assert_invalid_at(
        store.edit_and_approve(&params, &Accept, t("11:19")),
        "payload.to",
    );
    assert_eq!(dump(&store), before);
    let What::Action(brief) = get(&store, &id).brief.what else {
        panic!("a suggestion")
    };
    assert_eq!(brief.revision, 1);
}

/// A payload stored before this rule, with no readable target, is decided as an unknown
/// target: with an override of its kind, *Ask* at most, so Approve at a countdown sends at
/// once rather than counting down by a level that might not hold there.
#[test]
fn a_stored_target_that_isnt_a_ref_is_decided_as_unknown() {
    let mut store = world();
    declare_scopes(&mut store);
    let (proposed, _) = store
        .propose(&to_exec("exec"), &Author::Dev, &Accept, t("11:18"))
        .unwrap();
    let id = proposed.proposal;
    // Revision 2, written as a payload from before propose refused it.
    store
        .connection()
        .execute_batch(&format!(
            "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, author,
               created_at)
             SELECT proposal_id, 2, '{{\"text\":\"Deploying now\",\"to\":\"C0999\"}}',
               preconditions, payload_hash, author, created_at
             FROM revisions WHERE proposal_id = '{id}';
             UPDATE proposals SET revision = 2 WHERE id = '{id}';"
        ))
        .unwrap();
    set(
        &mut store,
        "slack",
        "message.send",
        None,
        Level::Countdown { seconds: 30 },
    )
    .unwrap();
    set(
        &mut store,
        "slack",
        "message.send",
        Some("channel:C0456"),
        Level::Never,
    )
    .unwrap();
    let stored = json!({"text": "Deploying now", "to": "C0999"});
    let decided = level_of(
        store.connection(),
        &bridge("slack"),
        &kind("message.send"),
        &stored,
    )
    .unwrap();
    assert_eq!(
        decided,
        Decided {
            level: Level::Ask,
            scope: None,
            held: None,
        }
    );
    let approved = store
        .approve(&approve_params(&store, &id), t("11:19"))
        .unwrap();
    assert_eq!(
        approved.answer.state.name(),
        armageddon_proto::local_api::StateName::Sending,
        "sent at once by you, not counted down by the level"
    );
}

fn replace_slack(store: &mut Store) {
    let slack = bridge("slack");
    let original = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == slack)
        .unwrap();
    store.forget_bridge(&slack, t("11:11")).unwrap();
    store.insert_bridge(&original).unwrap();
    declare_scopes(store);
}

#[test]
fn scope_reuse_cannot_send_by_an_old_scope_or_bypass_a_restrictive_exception() {
    for base_auto in [false, true] {
        let mut store = world();
        declare_scopes(&mut store);
        dana_under(&mut store, "channel:C0123");
        replace_slack(&mut store);
        if base_auto {
            set(&mut store, "slack", "message.reply", None, Level::Auto).unwrap();
            set(
                &mut store,
                "slack",
                "message.reply",
                Some("dms"),
                Level::Never,
            )
            .unwrap();
        } else {
            set(
                &mut store,
                "slack",
                "message.reply",
                Some("channel:C0123"),
                Level::Auto,
            )
            .unwrap();
        }
        let (answer, out) = store
            .propose(
                &dev(&previews()[0], "fresh"),
                &Author::Dev,
                &Accept,
                t("11:18"),
            )
            .unwrap();
        assert_eq!(
            get(&store, &answer.proposal).brief.state,
            ProposalState::Pending,
            "base_auto={base_auto}, effects={:?}",
            out.effects
        );
        assert!(out.effects.is_empty());
        assert_eq!(count(&store, "actions"), 0);
        assert_eq!(count(&store, "approvals"), 0);
    }
}

#[test]
fn scope_reuse_separates_id_subject_and_place_even_on_a_duplicate() {
    use super::results::{DANA, THREAD};
    let mut store = world();
    declare_scopes(&mut store);
    dana_under(&mut store, "channel:C0123");
    let event = || {
        [
            (DANA, "id"),
            (THREAD, "subject"),
            ("slack:channel:C0123", "place"),
        ]
    };
    let scopes = |s: &Store| event().map(|(name, role)| kept(s, name, role));
    let old = store
        .event(&bridge("slack"), &DANA.parse().unwrap())
        .unwrap()
        .unwrap();
    let gitlab = |s: &Store| count(s, "target_scopes WHERE bridge_id='gitlab'");
    let n = gitlab(&store);
    assert!(n > 0);
    replace_slack(&mut store);
    assert_eq!(gitlab(&store), n);
    assert_eq!(
        store
            .event(&bridge("slack"), &old.event.id)
            .unwrap()
            .unwrap(),
        old
    );
    assert!(scopes(&store).iter().all(Vec::is_empty));
    dana_under(&mut store, "dms");
    assert_eq!(
        store
            .event(&bridge("slack"), &old.event.id)
            .unwrap()
            .unwrap()
            .revision,
        old.revision
    );
    for kept in scopes(&store) {
        assert_eq!(kept, ["dms"]);
    }
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("dms"),
        Level::Auto,
    )
    .unwrap();
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("mentions"),
        Level::Never,
    )
    .unwrap();
    let decision = |s: &Store| {
        level_of(
            s.connection(),
            &bridge("slack"),
            &kind("message.reply"),
            &json!({"in":DANA}),
        )
        .unwrap()
        .level
    };
    assert_eq!(decision(&store), Level::Auto);
    dana_under(&mut store, "mentions");
    for kept in scopes(&store) {
        assert_eq!(kept, ["dms", "mentions"]);
    }
    assert_eq!(decision(&store), Level::Never);
}

#[test]
fn scope_reuse_partial_tombstones_never_supply_a_previous_registrations_place_or_scope() {
    use super::results::{DANA, THREAD};
    let mut store = world();
    replace_slack(&mut store);
    let mut gone = json!({"id":DANA,"kind":"message.mention","subject":THREAD,
        "occurred_at":"2026-12-15T09:21:00Z","deleted":true});
    report(&mut store, "slack", gone.clone());
    assert!(kept(&store, DANA, "id").is_empty());
    assert!(kept(&store, THREAD, "subject").is_empty());
    gone["scope"] = json!("dms");
    report(&mut store, "slack", gone);
    assert_eq!(kept(&store, DANA, "id"), ["dms"]);
    assert_eq!(kept(&store, THREAD, "subject"), ["dms"]);
    assert!(kept(&store, "slack:channel:C0123", "place").is_empty());
}

#[test]
fn scope_reuse_clears_intervening_reports_and_keeps_fresh_ones_across_disable() {
    use super::results::DANA;
    let mut store = world();
    let slack = bridge("slack");
    let original = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == slack)
        .unwrap();
    store.forget_bridge(&slack, t("11:11")).unwrap();
    assert!(kept(&store, DANA, "id").is_empty());
    dana_under(&mut store, "mentions");
    store.insert_bridge(&original).unwrap();
    declare_scopes(&mut store);
    assert!(kept(&store, DANA, "id").is_empty());
    let mut fresh = super::stale::dana("new account");
    fresh["id"] = json!("slack:msg:fresh");
    fresh["scope"] = json!("dms");
    report(&mut store, "slack", fresh);
    for enabled in [false, true] {
        store
            .set_bridge_enabled(&slack, enabled, t("11:12"))
            .unwrap();
        assert_eq!(kept(&store, "slack:msg:fresh", "id"), ["dms"]);
        assert!(kept(&store, DANA, "id").is_empty());
    }
}

#[test]
fn scope_reuse_a_duplicate_can_revoke_a_policy_deadline() {
    let mut store = world();
    declare_scopes(&mut store);
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("mentions"),
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    set(
        &mut store,
        "slack",
        "message.reply",
        Some("dms"),
        Level::Never,
    )
    .unwrap();
    let id = reply(&mut store, "policy");
    assert_eq!(count(&store, "countdowns"), 1);
    dana_under(&mut store, "dms");
    assert!(store.wake(t("11:20")).unwrap().effects.is_empty());
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "countdowns"), 0);
    assert_eq!(count(&store, "actions"), 0);
    assert_eq!(
        count(&store, "activity WHERE idempotency_key IS NOT NULL"),
        0
    );
}
