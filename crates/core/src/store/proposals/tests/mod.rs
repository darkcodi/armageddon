//! The proposals store's tests, on the fixtures' story: Dana's reply, PAY-42's move, the
//! comment on pay/api!118, the post in #checkout-oncall and the reaction to Priya's message.

mod activity;
mod agent;
mod attention;
mod autonomy;
mod autonomy_model;
mod autonomy_store;
mod bytes;
mod countdowns;
mod db;
mod edits;
mod groups;
mod head;
mod inbox;
mod invariants;
mod preconditions_stale;
mod preview;
mod propose;
mod push;
mod recent_action;
mod removed;
mod results;
mod rules_apply;
mod rules_learn;
mod rules_reeval;
mod stale;
mod suggest;
mod table;
mod v3_core;
pub(in crate::store) mod workstream_group;
mod workstreams;

use std::collections::BTreeMap;

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::dev::{DevContext, DevPropose, Target};
use armageddon_proto::local_api::proposals::{Approve, Author, EditAndApprove, GetProposal};
use armageddon_proto::local_api::{
    ApiErrorCode, Proposal, ProposalBrief, ProposalId, ProposalState, What,
};
use armageddon_proto::{
    ActionKind, BridgeId, Event, Hello, LoopbackUrl, OpaqueId, PayloadHash, PerItem,
};
use serde_json::{Value, json};

use super::{CallError, PayloadCheck, set_state};
use crate::store::tests::blank;
use crate::store::{Mode, Registration, Store};

/// `2026-12-15T{hm}:00Z`.
pub(super) fn t(hm: &str) -> jiff::Timestamp {
    format!("2026-12-15T{hm}:00Z").parse().unwrap()
}

/// The daemon's schemas, standing in: every payload passes.
pub(in crate::store) struct Accept;

impl PayloadCheck for Accept {
    fn check(&self, _: &BridgeId, _: &ActionKind, _: &Value) -> Result<(), Vec<Problem>> {
        Ok(())
    }
}

/// Every payload fails, at `payload.text`.
pub(super) struct Refuse;

impl PayloadCheck for Refuse {
    fn check(&self, _: &BridgeId, _: &ActionKind, _: &Value) -> Result<(), Vec<Problem>> {
        Err(vec![Problem::new(
            "payload.text",
            "at most 40000 characters",
        )])
    }
}

/// The Inbox's five action cards and three suggestions, as `proposals.get` answers them.
pub(in crate::store) fn previews() -> Vec<Proposal> {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/local_api/objects/previews.json"
    ))
    .unwrap()
}

/// Every `ProposalBrief` state, each once.
pub(super) fn fixture_states() -> Vec<ProposalBrief> {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/local_api/objects/proposal-states.json"
    ))
    .unwrap()
}

pub(super) fn bridge(id: &str) -> BridgeId {
    BridgeId::try_from(id).unwrap()
}

/// The world's hello: one scope, `c`, scanned on events only, so time alone never makes it
/// stale and puts nothing in `next_wake`. A test of staleness gives it an interval
/// ([`hello_with`]).
fn hello(system: &str, kinds: Value) -> Hello {
    hello_every(system, kinds, &[("c", "c")], None)
}

/// A hello declaring `kinds` and `scopes`, each an id and its label, scanned every 5 minutes.
pub(super) fn hello_with(system: &str, kinds: Value, scopes: &[(&str, &str)]) -> Hello {
    hello_every(system, kinds, scopes, Some(300))
}

/// A hello declaring `kinds` and `scopes`, each scanned every `interval` seconds, or on events
/// only.
pub(super) fn hello_every(
    system: &str,
    kinds: Value,
    scopes: &[(&str, &str)],
    interval: Option<u32>,
) -> Hello {
    let scopes: Vec<Value> = scopes
        .iter()
        .map(|(id, label)| {
            json!({"id": id, "label": label, "kind": "channel", "interval_seconds": interval})
        })
        .collect();
    serde_json::from_value(json!({
        "protocol": "1.0", "bridge": {"name": system, "version": "1"},
        "base_url": "http://127.0.0.1:47900", "system": system, "state": "ok",
        "scopes": scopes,
        "event_kinds": [], "action_kinds": kinds,
        "request_kinds": [{"kind": "test.ping"}]
    }))
    .unwrap()
}

/// The kinds the world's bridge `id` declares.
pub(super) fn world_kinds(id: &str) -> Value {
    match id {
        "slack" => json!([
            decl("message.reply", &["exists", "not_replied_since"]),
            decl("message.send", &[]),
            decl("message.react", &["exists"]),
            decl("test.echo", &[])
        ]),
        "jira" => json!([
            decl("ticket.transition", &["ticket_status"]),
            decl("test.echo", &[])
        ]),
        "gitlab" => json!([
            decl("change.comment", &["change_head_sha", "exists"]),
            decl("test.echo", &[])
        ]),
        _ => json!([decl("test.echo", &[])]),
    }
}

fn decl(kind: &str, preconditions: &[&str]) -> Value {
    json!({"kind": kind, "label": kind, "preconditions": preconditions})
}

#[test]
fn blank_copies_match_a_new_store_and_own_their_writes() {
    fn tables(conn: &rusqlite::Connection) -> Vec<String> {
        conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }
    fn columns(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
        conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))
            .unwrap()
            .query_map([], |r| r.get(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
    fn rows(
        conn: &rusqlite::Connection,
        table: &str,
        cols: &[String],
    ) -> Vec<Vec<rusqlite::types::Value>> {
        let list = cols
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        conn.prepare(&format!("SELECT {list} FROM \"{table}\""))
            .unwrap()
            .query_map([], |row| {
                (0..cols.len())
                    .map(|i| row.get::<_, rusqlite::types::Value>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
    fn schema(conn: &rusqlite::Connection) -> Vec<(String, String, String)> {
        conn.prepare(
            "SELECT type, name, coalesce(sql, '') FROM sqlite_master
             WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    let fresh = Store::open_in_memory().unwrap();
    let original = fresh.connection();
    let a = blank();
    let b = blank();
    let copy = a.connection();
    assert_eq!(schema(copy), schema(original));
    for table in tables(original) {
        let mut cols = columns(original, &table);
        if table == "autonomy_revision" {
            assert_ne!(
                a.autonomy().unwrap().revision,
                b.autonomy().unwrap().revision
            );
            assert_ne!(
                a.autonomy().unwrap().revision,
                fresh.autonomy().unwrap().revision
            );
            cols.retain(|name| name != "prefix");
        }
        assert_eq!(
            rows(copy, &table, &cols),
            rows(original, &table, &cols),
            "{table}"
        );
    }
    for name in [
        "user_version",
        "journal_mode",
        "foreign_keys",
        "synchronous",
        "busy_timeout",
    ] {
        let pragma = |c: &rusqlite::Connection| {
            c.pragma_query_value(None, name, |r| r.get::<_, rusqlite::types::Value>(0))
                .unwrap()
        };
        assert_eq!(pragma(copy), pragma(original), "{name}");
    }
    let error = copy
        .execute(
            "INSERT INTO bridge_env VALUES ('absent',0,'NAME',0,'test')",
            [],
        )
        .unwrap_err();
    assert_eq!(
        error.sqlite_error().unwrap().extended_code.get(),
        rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
    );

    // Both copies can advance the same counter without touching each other or the template.
    for (store, last) in [(&a, 1), (&b, 2)] {
        store
            .connection()
            .execute("UPDATE event_changes SET last=?1", [last])
            .unwrap();
    }
    let last = |store: &Store| {
        store
            .connection()
            .query_row("SELECT last FROM event_changes", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!((last(&a), last(&b), last(&blank())), (1, 2, 0));
}

/// The fixtures' bridges, registered and with their hellos, and every event the cards rest on,
/// with a message in #checkout-oncall and Sam's request for a review of pay/api!118.
pub(in crate::store) fn world() -> Store {
    let mut store = blank();
    populate(&mut store);
    store
}

/// Gives `store` the world's bridges, hellos and events.
pub(super) fn populate(store: &mut Store) {
    for id in ["slack", "jira", "gitlab", "splunk"] {
        let kinds = world_kinds(id);
        store
            .insert_bridge(&Registration {
                id: bridge(id),
                name: id.into(),
                created_at: t("08:00").into(),
                enabled: true,
                removing: false,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
            })
            .unwrap();
        store
            .set_hello(&bridge(id), &hello(id, kinds), t("08:00"))
            .unwrap();
    }
    let mut events: BTreeMap<String, Vec<PerItem<Event>>> = BTreeMap::new();
    for card in previews() {
        let Some(action) = card.action else { continue };
        for found in action.context.events {
            events
                .entry(found.bridge.as_str().to_owned())
                .or_default()
                .push(PerItem::Valid(found.event));
        }
    }
    let extra = [
        (
            "slack",
            json!({"id": "slack:msg:C0456:1765796700.000100", "kind": "message.channel",
                "occurred_at": "2026-12-15T11:05:00Z", "scope": "channel:C0456",
                "subject": "slack:msg:C0456:1765796700.000100", "text": "anyone seeing checkout?",
                "actor": {"id": "U0MARCO", "name": "marco"},
                "location": {"label": "#checkout-oncall", "ref": "slack:channel:C0456",
                    "url": "https://acme.slack.com/archives/C0456"}}),
        ),
        (
            "gitlab",
            json!({"id": "gitlab:review_request:pay/api!118:1012", "kind": "change.review_requested",
                "occurred_at": "2026-12-15T09:12:00Z", "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!118",
                "actor": {"id": "1012", "name": "sam", "display_name": "Sam Patel"}}),
        ),
    ];
    for (id, event) in extra {
        events
            .entry(id.to_owned())
            .or_default()
            .push(serde_json::from_value(event).unwrap());
    }
    for (id, batch) in events {
        let response = store
            .ingest_events(&bridge(&id), &batch, t("11:00"))
            .unwrap()
            .0;
        assert!(response.rejected.is_empty(), "{:?}", response.rejected);
    }
}

/// `dev.propose` for one of the fixtures' cards, under `key`.
pub(in crate::store) fn dev(card: &Proposal, key: &str) -> DevPropose {
    let What::Action(brief) = &card.brief.what else {
        panic!("a suggestion")
    };
    let action = card.action.as_ref().unwrap();
    DevPropose {
        key: OpaqueId::try_from(key).unwrap(),
        workstream: Target::None,
        bridge: brief.bridge.clone(),
        kind: brief.kind.clone(),
        payload: action.payload.clone(),
        packet: Box::new(action.packet.clone()),
        context: DevContext {
            events: action
                .context
                .events
                .iter()
                .map(|e| e.event.id.clone())
                .collect(),
            objects: action.context.objects.clone(),
            diff: action.context.diff.clone().map(Box::new),
            charts: action.context.charts.clone(),
        },
        cause: card.brief.cause.clone().map(Box::new),
    }
}

/// Returns (creating if absent) a shared default workstream for tests that verify
/// workstream-scoped `activity` rows.
pub(super) fn default_ws(store: &Store) -> armageddon_proto::local_api::WorkstreamId {
    let ws = armageddon_proto::local_api::WorkstreamId::try_from("ws_01JFTEST000000000000000000")
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT OR IGNORE INTO workstreams (id, title, state, priority, created_at, updated_at)
             VALUES (?1, 'Test Workstream', 'doing', 'normal', 0, 0)",
            rusqlite::params![ws.as_str()],
        )
        .unwrap();
    ws
}

/// Dana's reply, proposed under `key`: preconditions `exists` and `not_replied_since`.
pub(super) fn reply(store: &mut Store, key: &str) -> ProposalId {
    let card = &previews()[0];
    store
        .propose(&dev(card, key), &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal
}

/// The proposal as the app has it.
pub(super) fn get(store: &Store, id: &ProposalId) -> Proposal {
    store.proposal(&GetProposal { id: id.clone() }).unwrap()
}

/// `proposals.approve` as the app sends it: the current revision and its hash.
pub(super) fn approve_params(store: &Store, id: &ProposalId) -> Approve {
    let proposal = get(store, id);
    let What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    Approve {
        id: id.clone(),
        revision: brief.revision,
        payload_hash: proposal.action.unwrap().payload_hash,
    }
}

/// `proposals.edit_and_approve` with `payload`, hashed as the app hashes it: the kind, the
/// edited payload and the current revision's preconditions.
pub(super) fn edit_params(store: &Store, id: &ProposalId, payload: Value) -> EditAndApprove {
    let proposal = get(store, id);
    let What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let detail = proposal.action.unwrap();
    EditAndApprove {
        id: id.clone(),
        base_revision: brief.revision,
        payload_hash: PayloadHash::of(brief.kind.as_str(), &payload, detail.preconditions.as_map())
            .unwrap(),
        payload,
    }
}

/// Puts `id` in `state`, as M4-core-executor, autonomy, rules and suggestions will.
pub(super) fn force(
    store: &mut Store,
    id: &ProposalId,
    state: &ProposalState,
    now: jiff::Timestamp,
) {
    set_state(store.connection(), id, state, now).unwrap();
}

/// A pending suggestion: add a folder to a workstream.
pub(super) fn suggestion(store: &mut Store, n: u32) -> ProposalId {
    let id = ProposalId::try_from(format!("prop_01JFS0000000000000000000{n:02}").as_str()).unwrap();
    let ws = crate::ids::workstream_id(t("08:00")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, priority, created_at, updated_at)
             VALUES (?1, 'Test', 'next', 'normal', 0, 0)",
            rusqlite::params![ws.as_str()],
        )
        .unwrap();
    let suggestion = json!({
        "suggestion": "workstream.add_folder",
        "path": format!("/tmp/folder-{n}"),
        "reason": "Needs write access"
    });
    store
        .connection()
        .execute(
            "INSERT INTO proposals (id, workstream_id, created_at, suggestion, state, state_name, state_at,
               needs_you)
             VALUES (?1, ?2, 0, ?3, '{\"state\":\"pending\"}', 'pending', 0, 1)",
            rusqlite::params![id.as_str(), ws.as_str(), suggestion.to_string()],
        )
        .unwrap();
    id
}

/// Every row of every table proposals use, to show a refused call wrote nothing.
pub(super) fn dump(store: &Store) -> Vec<String> {
    let mut out = Vec::new();
    for table in [
        "workstreams",
        "proposals",
        "revisions",
        "proposal_targets",
        "drafts",
        "approvals",
        "actions",
        "activity",
        "feedback",
        "countdowns",
        "autonomy_levels",
        "autonomy_overrides",
        "target_scopes",
        "workstream_links",
        "workstream_events",
        "event_refs",
        "notes",
        "commitments",
        "watches",
    ] {
        let conn = store.connection();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT * FROM {table} ORDER BY {}",
                match table {
                    "proposal_targets" => "proposal_id, n",
                    "target_scopes" => "bridge_id, ref, role, scope",
                    "workstream_links" => "ref, workstream_id",
                    "workstream_events" => "workstream_id, bridge_id, event_id",
                    "event_refs" => "ref, event",
                    _ => "rowid",
                }
            ))
            .unwrap();
        let columns = stmt.column_count();
        let rows = stmt
            .query_map([], |row| {
                (0..columns)
                    .map(|i| row.get::<_, rusqlite::types::Value>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap();
        out.push(format!("-- {table}"));
        out.extend(rows.map(|r| format!("{:?}", r.unwrap())));
    }
    out
}

pub(super) fn count(store: &Store, table: &str) -> i64 {
    store
        .connection()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// The refusal's error, or a panic naming what came instead.
#[track_caller]
pub(super) fn refused<T: std::fmt::Debug>(
    result: Result<T, CallError>,
) -> armageddon_proto::local_api::ApiError {
    match result {
        Err(CallError::Refused(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// An `invalid_params` at `path`.
#[track_caller]
pub(super) fn assert_invalid_at<T: std::fmt::Debug>(result: Result<T, CallError>, path: &str) {
    let error = refused(result);
    assert_eq!(error.code, ApiErrorCode::InvalidParams, "{error:?}");
    assert_eq!(error.details.path.as_deref(), Some(path), "{error:?}");
}
