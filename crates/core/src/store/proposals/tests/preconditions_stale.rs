//! Tests for open preconditions, default enforcement, dependent-ref staleness, disappearing
//! hello action kinds, stale re-check guardrails, daemon check/recheck helpers, and
//! `link_workstream_refs`.

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::dev::{DevContext, DevPropose, Target};
use armageddon_proto::local_api::ids::{ModelName, SessionId, WorkstreamId};
use armageddon_proto::local_api::proposals::{
    AgentKind, Author, GetProposal, Packet, Provenance, SubagentCapability,
};
use armageddon_proto::local_api::workstreams::{CreateWorkstream, Priority};
use armageddon_proto::{
    ActionKind, BridgeId, Event, Hello, LoopbackUrl, OpaqueId, PerItem, PreconditionName, Ref,
    Timestamp,
};
use rusqlite::params;
use serde_json::{Value, json};

use super::autonomy::set as set_level;
use super::*;
use crate::store::time::to_ns;
use crate::store::{
    Mode, NewProposalPrecondition, ProposalExtras, Registration, SessionRecord, Store,
};

fn ts(hm: &str) -> Timestamp {
    format!("2026-12-15T{hm}:00Z").parse().unwrap()
}

fn register_bridge(store: &mut Store, id: &str, created: &str) -> BridgeId {
    let bridge = BridgeId::try_from(id).unwrap();
    store
        .insert_bridge(&Registration {
            id: bridge.clone(),
            name: id.into(),
            created_at: ts(created),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:19950").unwrap()),
        })
        .unwrap();
    bridge
}

fn make_hello(system: &str, action_kinds: Value, preconditions: Value) -> Hello {
    serde_json::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": format!("{system}-bridge"), "version": "1.0.0"},
        "base_url": "http://127.0.0.1:19950",
        "system": system,
        "state": "ok",
        "account": {"id": "acct-1", "name": "me"},
        "scopes": [{"id": "main", "label": "Main", "kind": "channel", "interval_seconds": 300}],
        "event_kinds": ["message.channel", "ticket.updated"],
        "action_kinds": action_kinds,
        "request_kinds": [{"kind": "test.ping"}],
        "preconditions": preconditions
    }))
    .unwrap()
}

fn event_msg(id: &str, subject: &str, refs: &[&str], occurred: &str, is_me: bool) -> Event {
    serde_json::from_value(json!({
        "id": id,
        "kind": "message.channel",
        "occurred_at": format!("2026-12-15T{occurred}:00Z"),
        "subject": subject,
        "scope": "main",
        "refs": refs,
        "actor": {"id": if is_me { "me" } else { "peer" }, "name": "user", "is_me": is_me},
        "text": format!("event {id}")
    }))
    .unwrap()
}

fn working_session(store: &mut Store, n: u32, started: &str) -> SessionId {
    let id = SessionId::try_from(format!("ses_01JFX{n:021}").as_str()).unwrap();
    let queued: SessionState = serde_json::from_value(json!({
        "state": "queued",
        "why": "at_once",
        "since": ts(started)
    }))
    .unwrap();
    let mut rec = SessionRecord {
        id: id.clone(),
        kind: AgentKind::Subagent,
        capability: SubagentCapability::ReadOnly,
        workstream: None,
        parent_session: None,
        playbook: None,
        label: None,
        cwd: format!("/runs/{n}"),
        claude_session_id: format!("0193f000-0000-7000-8000-{n:012}"),
        model: ModelName::try_from("sonnet").unwrap(),
        state: queued,
        queued_turn: None,
        given_through: 0,
        pressed_through: 0,
        started_at: ts(started),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    };
    store.save_session(&rec, ts(started)).unwrap();
    rec.state = serde_json::from_value(json!({"state": "working"})).unwrap();
    rec.running_since = Some(ts(started));
    store.save_session(&rec, ts(started)).unwrap();
    id
}

fn reply_params(bridge: &BridgeId, key: &str, target: &str, text: &str, now: &str) -> DevPropose {
    DevPropose {
        key: OpaqueId::try_from(key).unwrap(),
        workstream: Target::None,
        bridge: bridge.clone(),
        kind: ActionKind::try_from("message.reply").unwrap(),
        payload: json!({"in": target, "text": text}),
        packet: Box::new(Packet {
            why_now: "Needs a timely answer".into(),
            summary: None,
            sources: vec![],
            checked: vec![],
            risk: None,
            alternatives: vec![],
            prepared_at: ts(now),
            finding: None,
            provenance: Provenance::Dev,
        }),
        context: DevContext {
            events: vec![target.parse().unwrap()],
            ..Default::default()
        },
        cause: None,
    }
}

#[test]
fn default_preconditions_enforced_and_cross_bridge_preconditions_displayed() {
    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    let beta = register_bridge(&mut store, "beta", "09:00");

    let alpha_hello = make_hello(
        "alpha",
        json!([
            {"kind": "message.reply", "label": "Reply", "preconditions": []},
            {"kind": "test.echo", "label": "Echo", "preconditions": []}
        ]),
        json!([
            {
                "name": "alpha.exists",
                "for": ["message.reply"],
                "about": "The target message still exists",
                "default": true
            }
        ]),
    );
    let beta_hello = make_hello(
        "beta",
        json!([{"kind": "test.echo", "label": "Echo", "preconditions": []}]),
        json!([
            {
                "name": "beta.head_sha",
                "for": [],
                "about": "The tracked change has not advanced",
                "default": false
            }
        ]),
    );
    store
        .set_hello(&alpha, &alpha_hello, ts("09:01").as_jiff())
        .unwrap();
    store
        .set_hello(&beta, &beta_hello, ts("09:01").as_jiff())
        .unwrap();

    let ev = event_msg("alpha:msg:1", "alpha:msg:1", &[], "09:05", false);
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:05").as_jiff())
        .unwrap();

    let cross_ref: Ref = "beta:change:42".parse().unwrap();
    let extra_dep: Ref = "beta:ticket:7".parse().unwrap();
    let extras = ProposalExtras {
        preconditions: vec![NewProposalPrecondition {
            bridge: beta.clone(),
            name: PreconditionName::try_from("beta.head_sha").unwrap(),
            value: json!({"change": cross_ref.as_str(), "sha": "abc123"}),
        }],
        depends_on: vec![extra_dep.clone()],
        ..ProposalExtras::default()
    };

    // Agent omits `alpha.exists` completely; core MUST enforce it as default!
    let params = reply_params(&alpha, "k-open-1", "alpha:msg:1", "Working on it", "09:10");
    let (proposed, _) = store
        .propose_with_extras(
            &params,
            &Author::Dev,
            &extras,
            &Accept,
            ts("09:10").as_jiff(),
        )
        .unwrap();

    let detail = store
        .proposal(&GetProposal {
            id: proposed.proposal.clone(),
        })
        .unwrap()
        .action
        .unwrap();

    // Same-bridge default precondition is inside `revisions.preconditions` (covered by PayloadHash).
    assert_eq!(
        detail.preconditions.as_map().get("alpha.exists"),
        Some(&json!({"exists": true}))
    );
    // Cross-bridge precondition is NOT inside same-bridge `revisions.preconditions`, but IS in
    // `precondition_displays` and `proposal_preconditions_for_check`.
    assert!(detail.preconditions.as_map().get("beta.head_sha").is_none());

    assert_eq!(detail.precondition_displays.len(), 2);
    let d_alpha = detail
        .precondition_displays
        .iter()
        .find(|d| d.name.as_str() == "alpha.exists")
        .unwrap();
    assert_eq!(d_alpha.bridge, alpha);
    assert_eq!(d_alpha.about, "The target message still exists");
    assert_eq!(d_alpha.value, json!({"exists": true}));
    assert!(d_alpha.is_default);

    let d_beta = detail
        .precondition_displays
        .iter()
        .find(|d| d.name.as_str() == "beta.head_sha")
        .unwrap();
    assert_eq!(d_beta.bridge, beta);
    assert_eq!(d_beta.about, "The tracked change has not advanced");
    assert!(!d_beta.is_default);

    assert_eq!(
        store
            .proposal_preconditions_for_check(&proposed.proposal)
            .unwrap(),
        detail.precondition_displays
    );

    // Dependent refs include target + extracted ref from cross-bridge precondition + explicit dep.
    assert!(detail.depends_on.contains(&"alpha:msg:1".parse().unwrap()));
    assert!(detail.depends_on.contains(&cross_ref));
    assert!(detail.depends_on.contains(&extra_dep));
}

#[test]
fn dependent_ref_event_stales_pending_and_countdown_but_action_receipt_does_not() {
    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    let beta = register_bridge(&mut store, "beta", "09:00");

    let alpha_hello = make_hello(
        "alpha",
        json!([
            {"kind": "message.reply", "label": "Reply", "preconditions": []},
            {"kind": "test.echo", "label": "Echo", "preconditions": []}
        ]),
        json!([]),
    );
    let beta_hello = make_hello(
        "beta",
        json!([{"kind": "test.echo", "label": "Echo", "preconditions": []}]),
        json!([]),
    );
    store
        .set_hello(&alpha, &alpha_hello, ts("09:01").as_jiff())
        .unwrap();
    store
        .set_hello(&beta, &beta_hello, ts("09:01").as_jiff())
        .unwrap();

    let ev = event_msg("alpha:msg:10", "alpha:msg:10", &[], "09:05", false);
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:05").as_jiff())
        .unwrap();

    let dep_ref: Ref = "beta:ticket:55".parse().unwrap();
    let extras = ProposalExtras {
        preconditions: vec![],
        depends_on: vec![dep_ref.clone()],
        ..ProposalExtras::default()
    };

    // Put action at Countdown so we also verify countdown withdrawal on dependent-ref staleness.
    set_level(
        &mut store,
        "alpha",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let (p_countdown, _) = store
        .propose_with_extras(
            &reply_params(&alpha, "k-cd", "alpha:msg:10", "First", "09:10"),
            &Author::Dev,
            &extras,
            &Accept,
            ts("09:10").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        get(&store, &p_countdown.proposal).brief.state,
        ProposalState::CountingDown { .. }
    ));

    // Armageddon's own action receipt naming `dep_ref` MUST NOT stale the proposal!
    // Pre-insert a succeeded action on `beta` with receipt_ref = "beta:evt:own-receipt".
    {
        let conn = store.connection();
        conn.execute("PRAGMA defer_foreign_keys = ON", []).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO proposals
               (id, created_at, bridge_id, kind, revision, state, state_name, state_at, needs_you)
             VALUES ('prop_01JFX000000000000000000099', ?1, 'beta', 'test.echo', 1,
                     '{\"state\":\"sent\"}', 'sent', ?1, 0)",
            [to_ns(ts("09:08")).unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO revisions
               (proposal_id, n, payload, preconditions, payload_hash, packet, context, author, created_at)
             VALUES ('prop_01JFX000000000000000000099', 1, '{}', '{}',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000000',
                     '{}', '{}', '{\"by\":\"you\"}', ?1)",
            [to_ns(ts("09:08")).unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
             VALUES ('act_01JFX000000000000000000099', 'prop_01JFX000000000000000000099', 1, 'you', ?1, ?2)",
            params![to_ns(ts("09:08")).unwrap(), to_ns(ts("09:20")).unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO actions (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at)
             VALUES ('act_01JFX000000000000000000099', 'prop_01JFX000000000000000000099', 1, 'beta', X'7B7D', 'reserved', ?1)",
            [to_ns(ts("09:08")).unwrap()],
        )
        .unwrap();
        tx.execute(
            "UPDATE actions SET state = 'succeeded', receipt_ref = 'beta:evt:own-receipt', settled_at = ?1
             WHERE idempotency_key = 'act_01JFX000000000000000000099'",
            [to_ns(ts("09:09")).unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    // Verify recent_action_receipts_for_bridge reads that receipt.
    assert_eq!(
        store.recent_action_receipts_for_bridge(&beta, 10).unwrap(),
        vec![Ref::try_from("beta:evt:own-receipt").unwrap()]
    );

    let own_receipt_ev = event_msg(
        "beta:evt:own-receipt",
        dep_ref.as_str(),
        &[dep_ref.as_str()],
        "09:11",
        true,
    );
    let (_, out_own) = store
        .ingest_events(
            &beta,
            &[PerItem::Valid(own_receipt_ev)],
            ts("09:11").as_jiff(),
        )
        .unwrap();
    assert!(out_own.stale.is_empty());
    assert!(matches!(
        get(&store, &p_countdown.proposal).brief.state,
        ProposalState::CountingDown { .. }
    ));

    // An external event on `beta` touching `dep_ref` immediately stales the countdown proposal!
    let external_ev = event_msg("beta:evt:ext-1", dep_ref.as_str(), &[], "09:12", false);
    let (_, out_ext) = store
        .ingest_events(&beta, &[PerItem::Valid(external_ev)], ts("09:12").as_jiff())
        .unwrap();
    assert_eq!(out_ext.stale, vec![p_countdown.proposal.clone()]);
    assert_eq!(
        get(&store, &p_countdown.proposal).brief.state,
        ProposalState::Stale {
            since: ts("09:12"),
            changed: dep_ref,
        }
    );
    assert_eq!(count(&store, "countdowns"), 0);
}

#[test]
fn disappearing_action_kind_in_hello_stales_pending_proposals() {
    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    store
        .set_hello(
            &alpha,
            &make_hello(
                "alpha",
                json!([
                    {"kind": "message.reply", "label": "Reply", "preconditions": []},
                    {"kind": "test.echo", "label": "Echo", "preconditions": []}
                ]),
                json!([]),
            ),
            ts("09:01").as_jiff(),
        )
        .unwrap();
    let ev = event_msg("alpha:msg:20", "alpha:msg:20", &[], "09:05", false);
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:05").as_jiff())
        .unwrap();

    let (p, _) = store
        .propose(
            &reply_params(&alpha, "k-hello-drop", "alpha:msg:20", "Reply", "09:10"),
            &Author::Dev,
            &Accept,
            ts("09:10").as_jiff(),
        )
        .unwrap();
    assert_eq!(get(&store, &p.proposal).brief.state, ProposalState::Pending);

    // New hello drops `message.reply`.
    let out = store
        .set_hello(
            &alpha,
            &make_hello(
                "alpha",
                json!([{"kind": "test.echo", "label": "Echo", "preconditions": []}]),
                json!([]),
            ),
            ts("09:15").as_jiff(),
        )
        .unwrap();
    assert_eq!(out.stale, vec![p.proposal.clone()]);
    assert_eq!(
        get(&store, &p.proposal).brief.state,
        ProposalState::Stale {
            since: ts("09:15"),
            changed: "alpha:msg:20".parse().unwrap(),
        }
    );
}

#[test]
fn stale_recheck_never_auto_and_enforces_max_three_rechecks_and_helpers() {
    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    store
        .set_hello(
            &alpha,
            &make_hello(
                "alpha",
                json!([
                    {"kind": "message.reply", "label": "Reply", "preconditions": []},
                    {"kind": "test.echo", "label": "Echo", "preconditions": []}
                ]),
                json!([]),
            ),
            ts("09:01").as_jiff(),
        )
        .unwrap();
    let ev = event_msg("alpha:msg:30", "alpha:msg:30", &[], "09:05", false);
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:05").as_jiff())
        .unwrap();

    let ses = working_session(&mut store, 1, "09:06");
    let other_ses = working_session(&mut store, 2, "09:06");

    // Initial proposal at Ask.
    let (created, _) = store
        .propose_as_agent(
            &ses,
            &reply_params(&alpha, "k-rc-0", "alpha:msg:30", "Draft 1", "09:10"),
            &Accept,
            ts("09:10").as_jiff(),
        )
        .unwrap();
    let id = created.proposal;

    // Now set bridge+kind to Level::Auto!
    set_level(&mut store, "alpha", "message.reply", None, Level::Auto).unwrap();

    // Mark NotSent via cross-bridge check helper.
    store
        .mark_proposal_not_sent_from_check(
            &id,
            &PreconditionName::try_from("beta.head_sha").unwrap(),
            "deadbeef",
            ts("09:11"),
        )
        .unwrap();
    assert!(matches!(
        get(&store, &id).brief.state,
        ProposalState::NotSent { .. }
    ));

    // Non-owner session cannot withdraw it; owning session can withdraw cleanly.
    let wrong_owner = store
        .withdraw_proposal_by_agent(&id, &other_ses, ts("09:16"))
        .unwrap_err();
    assert!(matches!(
        wrong_owner,
        CallError::Refused(e) if e.code == ApiErrorCode::Conflict
    ));
    assert!(
        store
            .withdraw_proposal_by_agent(&id, &ses, ts("09:16"))
            .unwrap()
    );
    assert_eq!(
        get(&store, &id).brief.state,
        ProposalState::Withdrawn {
            at: ts("09:16"),
            bridge_change: None,
        }
    );
    // Already withdrawn => returns false.
    assert!(
        !store
            .withdraw_proposal_by_agent(&id, &ses, ts("09:17"))
            .unwrap()
    );
}

#[test]
fn link_workstream_refs_links_without_revision_and_returns_false_when_missing() {
    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    let r: Ref = "alpha:item:77".parse().unwrap();
    let ev = event_msg("alpha:msg:77", r.as_str(), &[], "09:05", false);
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:05").as_jiff())
        .unwrap();

    let missing = WorkstreamId::try_from("ws_01JFX000000000000000000000").unwrap();
    assert!(
        !store
            .link_workstream_refs(&missing, std::slice::from_ref(&r), ts("09:06"))
            .unwrap()
    );

    let (head, _) = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("ws-link-test").unwrap(),
                title: "Linked workstream".into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            ts("09:06").as_jiff(),
        )
        .unwrap();
    assert!(
        store
            .link_workstream_refs(&head.id, std::slice::from_ref(&r), ts("09:07"))
            .unwrap()
    );

    // Both `workstream_links` and retroactively linked `workstream_events` are populated.
    let link_count: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM workstream_links WHERE workstream_id = ?1 AND ref = ?2",
            params![head.id.as_str(), r.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(link_count, 1);
    let event_count: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM workstream_events WHERE workstream_id = ?1",
            [head.id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(event_count, 1);
}
