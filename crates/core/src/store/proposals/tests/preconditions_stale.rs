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
    let (changed, out) = store
        .withdraw_proposal_by_agent(&id, &ses, ts("09:16"))
        .unwrap();
    assert!(changed);
    assert_eq!(out.withdrawn, vec![id.clone()]);
    assert_eq!(
        get(&store, &id).brief.state,
        ProposalState::Withdrawn {
            at: ts("09:16"),
            bridge_change: None,
        }
    );
    // Already withdrawn => returns false.
    let (again, out_again) = store
        .withdraw_proposal_by_agent(&id, &ses, ts("09:17"))
        .unwrap();
    assert!(!again);
    assert!(out_again.withdrawn.is_empty());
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

fn working_session_in(
    store: &mut Store,
    n: u32,
    kind: AgentKind,
    workstream: Option<WorkstreamId>,
    started: &str,
) -> SessionId {
    let id = SessionId::try_from(format!("ses_01JFX{n:021}").as_str()).unwrap();
    let queued: SessionState = serde_json::from_value(json!({
        "state": "queued",
        "why": "at_once",
        "since": ts(started)
    }))
    .unwrap();
    let mut rec = SessionRecord {
        id: id.clone(),
        kind,
        capability: SubagentCapability::ReadOnly,
        workstream,
        parent_session: None,
        playbook: None,
        label: Some(format!("session-{n}")),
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

#[test]
fn lead_can_withdraw_own_suggestions_subagent_proposals_and_legacy_workstream_proposals() {
    use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
    use armageddon_proto::local_api::proposals::{ProposalOrigin, Suggestion};
    use armageddon_proto::local_api::workstreams::GetWorkstream;

    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    store
        .set_hello(
            &alpha,
            &make_hello(
                "alpha",
                json!([{"kind": "message.reply", "label": "Reply", "preconditions": []}]),
                json!([]),
            ),
            ts("09:01").as_jiff(),
        )
        .unwrap();
    let ev = event_msg("alpha:msg:91", "alpha:msg:91", &[], "09:02", false);
    store
        .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:02").as_jiff())
        .unwrap();

    let ws_a = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("ws-withdraw-a").unwrap(),
                title: "Workstream A".into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            ts("09:03").as_jiff(),
        )
        .unwrap()
        .0
        .id;
    let ws_b = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("ws-withdraw-b").unwrap(),
                title: "Workstream B".into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            ts("09:03").as_jiff(),
        )
        .unwrap()
        .0
        .id;

    let lead_a = working_session_in(&mut store, 10, AgentKind::Lead, Some(ws_a.clone()), "09:04");
    let lead_b = working_session_in(&mut store, 11, AgentKind::Lead, Some(ws_b.clone()), "09:04");
    let sub_a = working_session_in(
        &mut store,
        12,
        AgentKind::Subagent,
        Some(ws_a.clone()),
        "09:04",
    );

    // 1. Lead's own suggestion records `agent_session` and can be withdrawn by the Lead.
    let (lead_sug, _) = store
        .propose_suggestion_as_agent(
            &lead_a,
            Some(&ws_a),
            &Suggestion::PromiseAdd {
                to: None,
                text: "Send update by Friday".into(),
                due: None,
            },
            ProposalOrigin::UserChat,
            None,
            None,
            ts("09:05").as_jiff(),
        )
        .unwrap();
    let recorded_session: Option<i64> = store
        .connection()
        .query_row(
            "SELECT agent_session FROM proposals WHERE id = ?1",
            [lead_sug.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let lead_a_seq: i64 = store
        .connection()
        .query_row(
            "SELECT seq FROM agent_sessions WHERE id = ?1",
            [lead_a.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded_session, Some(lead_a_seq));

    // Other workstream's Lead and same-workstream Subagent cannot withdraw Lead A's suggestion.
    assert!(matches!(
        store.withdraw_proposal_by_agent(&lead_sug, &lead_b, ts("09:06")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));
    assert!(matches!(
        store.withdraw_proposal_by_agent(&lead_sug, &sub_a, ts("09:06")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));

    let (changed, out) = store
        .withdraw_proposal_by_agent(&lead_sug, &lead_a, ts("09:06"))
        .unwrap();
    assert!(changed);
    assert_eq!(out.withdrawn, vec![lead_sug.clone()]);
    assert_eq!(out.workstreams, vec![ws_a.clone()]);
    assert!(matches!(
        get(&store, &lead_sug).brief.state,
        ProposalState::Withdrawn { .. }
    ));
    let ws_detail = store
        .workstream(&GetWorkstream { id: ws_a.clone() })
        .unwrap();
    assert!(ws_detail.decisions.is_empty());

    // 2. Lead's workstream-less suggestion (direct ownership) can also be withdrawn.
    let (global_sug, _) = store
        .propose_suggestion_as_agent(
            &lead_a,
            None,
            &Suggestion::PlaybookCreate {
                name: "Triage".into(),
                prompt: "Check alerts".into(),
                autonomy: PlaybookAutonomy::ProposeOnly,
                model: None,
                reason: "Helpful".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            ts("09:07").as_jiff(),
        )
        .unwrap();
    let (changed, _) = store
        .withdraw_proposal_by_agent(&global_sug, &lead_a, ts("09:08"))
        .unwrap();
    assert!(changed);
    assert!(matches!(
        get(&store, &global_sug).brief.state,
        ProposalState::Withdrawn { .. }
    ));

    // 3. Pre-fix legacy suggestion in ws_a (agent_session IS NULL, origin = Proactive) can still
    //    be withdrawn by ws_a's Lead, but NOT by ws_b's Lead.
    let (legacy_sug, _) = store
        .propose_suggestion(
            Some(&ws_a),
            &Suggestion::WorkstreamArchive {
                reason: "All done".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            ts("09:09").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        store.withdraw_proposal_by_agent(&legacy_sug, &lead_b, ts("09:10")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));
    let (changed, _) = store
        .withdraw_proposal_by_agent(&legacy_sug, &lead_a, ts("09:10"))
        .unwrap();
    assert!(changed);
    assert!(matches!(
        get(&store, &legacy_sug).brief.state,
        ProposalState::Withdrawn { .. }
    ));

    // 4. Proposal created by a Subagent in ws_a can be withdrawn by ws_a's Lead.
    let (sub_prop, _) = store
        .propose_as_agent(
            &sub_a,
            &reply_params(
                &alpha,
                "k-sub-ws",
                "alpha:msg:91",
                "Subagent draft",
                "09:11",
            ),
            &Accept,
            ts("09:11").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        store.withdraw_proposal_by_agent(&sub_prop.proposal, &lead_b, ts("09:12")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));
    let (changed, out) = store
        .withdraw_proposal_by_agent(&sub_prop.proposal, &lead_a, ts("09:12"))
        .unwrap();
    assert!(changed);
    assert_eq!(out.workstreams, vec![ws_a.clone()]);
    assert!(matches!(
        get(&store, &sub_prop.proposal).brief.state,
        ProposalState::Withdrawn { .. }
    ));

    // 5. System-originated proposals (origin = System, agent_session IS NULL) cannot be withdrawn
    //    by a Lead agent.
    let (sys_sug, _) = store
        .propose_suggestion(
            Some(&ws_a),
            &Suggestion::RuleAdd {
                name: "Style findings".into(),
                dismissed: 5,
                since: ts("09:00"),
                rule: None,
            },
            ProposalOrigin::System,
            None,
            None,
            ts("09:13").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        store.withdraw_proposal_by_agent(&sys_sug, &lead_a, ts("09:14")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));
}

#[test]
fn withdraw_proposal_handles_deferred_hidden_failed_expired_countdown_and_refuses_decided() {
    use armageddon_proto::local_api::proposals::{
        AcceptSuggestion, Defer, DeferProposal, DismissProposal, ProposalOrigin, Suggestion,
    };

    let mut store = Store::open_in_memory().unwrap();
    let alpha = register_bridge(&mut store, "alpha", "09:00");
    store
        .set_hello(
            &alpha,
            &make_hello(
                "alpha",
                json!([{"kind": "message.reply", "label": "Reply", "preconditions": []}]),
                json!([]),
            ),
            ts("09:01").as_jiff(),
        )
        .unwrap();
    for i in 1..=4 {
        let id = format!("alpha:msg:20{i}");
        let ev = event_msg(&id, &id, &[], "09:02", false);
        store
            .ingest_events(&alpha, &[PerItem::Valid(ev)], ts("09:02").as_jiff())
            .unwrap();
    }
    let ws = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("ws-withdraw-states").unwrap(),
                title: "States".into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            ts("09:03").as_jiff(),
        )
        .unwrap()
        .0
        .id;
    let lead = working_session_in(&mut store, 20, AgentKind::Lead, Some(ws.clone()), "09:04");

    // Deferred suggestion can be withdrawn cleanly.
    let (deferred_id, _) = store
        .propose_suggestion_as_agent(
            &lead,
            Some(&ws),
            &Suggestion::PromiseAdd {
                to: None,
                text: "Follow up".into(),
                due: None,
            },
            ProposalOrigin::Proactive,
            None,
            None,
            ts("09:05").as_jiff(),
        )
        .unwrap();
    store
        .defer(
            &DeferProposal {
                id: deferred_id.clone(),
                until: Defer::Time { at: ts("12:00") },
            },
            ts("09:06").as_jiff(),
        )
        .unwrap();
    let (changed, out) = store
        .withdraw_proposal_by_agent(&deferred_id, &lead, ts("09:07"))
        .unwrap();
    assert!(changed);
    assert_eq!(out.withdrawn, vec![deferred_id.clone()]);
    assert!(matches!(
        get(&store, &deferred_id).brief.state,
        ProposalState::Withdrawn { .. }
    ));

    // CountingDown action withdraws countdown and populates out.changed.
    set_level(
        &mut store,
        "alpha",
        "message.reply",
        None,
        Level::Countdown { seconds: 60 },
    )
    .unwrap();
    let (cd_prop, _) = store
        .propose_as_agent(
            &lead,
            &reply_params(&alpha, "k-cd", "alpha:msg:201", "Countdown draft", "09:08"),
            &Accept,
            ts("09:08").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        get(&store, &cd_prop.proposal).brief.state,
        ProposalState::CountingDown { .. }
    ));
    let (changed, out) = store
        .withdraw_proposal_by_agent(&cd_prop.proposal, &lead, ts("09:09"))
        .unwrap();
    assert!(changed);
    assert_eq!(out.changed.len(), 1);
    assert_eq!(out.workstreams, vec![ws.clone()]);
    assert!(matches!(
        get(&store, &cd_prop.proposal).brief.state,
        ProposalState::Withdrawn { .. }
    ));
    let cd_left: i64 = store
        .connection()
        .query_row("SELECT count(*) FROM countdowns", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cd_left, 0);

    // Failed and Expired proposals in Inbox can be withdrawn cleanly.
    set_level(&mut store, "alpha", "message.reply", None, Level::Ask).unwrap();
    let (failed_prop, _) = store
        .propose_as_agent(
            &lead,
            &reply_params(&alpha, "k-fail", "alpha:msg:202", "Failed draft", "09:10"),
            &Accept,
            ts("09:10").as_jiff(),
        )
        .unwrap();
    let (expired_prop, _) = store
        .propose_as_agent(
            &lead,
            &reply_params(&alpha, "k-exp", "alpha:msg:203", "Expired draft", "09:10"),
            &Accept,
            ts("09:10").as_jiff(),
        )
        .unwrap();
    let make_approval = |suffix: &str| armageddon_proto::local_api::Approval {
        by: armageddon_proto::local_api::Approver::You,
        at: ts("09:10"),
        revision: 1,
        idempotency_key: format!("act_01JFX00000000000000000000{suffix}")
            .parse()
            .unwrap(),
        deadline: ts("09:25"),
    };
    let failed_state = ProposalState::Failed {
        approval: make_approval("1"),
        at: ts("09:11"),
        error: None,
        confirmed: armageddon_proto::local_api::proposals::ConfirmedBy::Bridge,
    };
    let expired_state = ProposalState::Expired {
        approval: make_approval("2"),
        at: ts("09:26"),
    };
    store
        .connection()
        .execute(
            "UPDATE proposals SET state = ?2, state_name = 'failed', needs_you = 1 WHERE id = ?1",
            params![
                failed_prop.proposal.as_str(),
                serde_json::to_string(&failed_state).unwrap()
            ],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE proposals SET state = ?2, state_name = 'expired', needs_you = 1 WHERE id = ?1",
            params![
                expired_prop.proposal.as_str(),
                serde_json::to_string(&expired_state).unwrap()
            ],
        )
        .unwrap();
    assert!(
        store
            .withdraw_proposal_by_agent(&failed_prop.proposal, &lead, ts("09:12"))
            .unwrap()
            .0
    );
    assert!(
        store
            .withdraw_proposal_by_agent(&expired_prop.proposal, &lead, ts("09:27"))
            .unwrap()
            .0
    );

    // Hidden proposal can also be withdrawn cleanly.
    let (hidden_prop, _) = store
        .propose_as_agent(
            &lead,
            &reply_params(&alpha, "k-hid", "alpha:msg:204", "Hidden draft", "09:12"),
            &Accept,
            ts("09:12").as_jiff(),
        )
        .unwrap();
    let hidden_state = ProposalState::Hidden {
        rule: armageddon_proto::local_api::proposals::RuleTitle {
            id: "rule_01JFX000000000000000000001".parse().unwrap(),
            name: "Hide noise".into(),
        },
    };
    store
        .connection()
        .execute(
            "UPDATE proposals SET state = ?2, state_name = 'hidden', needs_you = 0 WHERE id = ?1",
            params![
                hidden_prop.proposal.as_str(),
                serde_json::to_string(&hidden_state).unwrap()
            ],
        )
        .unwrap();
    assert!(
        store
            .withdraw_proposal_by_agent(&hidden_prop.proposal, &lead, ts("09:13"))
            .unwrap()
            .0
    );
    assert!(matches!(
        get(&store, &hidden_prop.proposal).brief.state,
        ProposalState::Withdrawn { .. }
    ));

    // Sent proposal is refused with Conflict.
    let (sent_prop, _) = store
        .propose_as_agent(
            &lead,
            &reply_params(&alpha, "k-sent", "alpha:msg:204", "Sent draft", "09:13"),
            &Accept,
            ts("09:13").as_jiff(),
        )
        .unwrap();
    let sent_state = ProposalState::Sent {
        approval: make_approval("3"),
        at: ts("09:14"),
        receipt: None,
        confirmed: armageddon_proto::local_api::proposals::ConfirmedBy::Bridge,
    };
    store
        .connection()
        .execute(
            "UPDATE proposals SET state = ?2, state_name = 'sent', needs_you = 0 WHERE id = ?1",
            params![
                sent_prop.proposal.as_str(),
                serde_json::to_string(&sent_state).unwrap()
            ],
        )
        .unwrap();
    assert!(matches!(
        store.withdraw_proposal_by_agent(&sent_prop.proposal, &lead, ts("09:15")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));

    // Accepted and Dismissed proposals are refused with Conflict (never silently reported withdrawn).
    let (accepted_id, _) = store
        .propose_suggestion_as_agent(
            &lead,
            Some(&ws),
            &Suggestion::PromiseAdd {
                to: None,
                text: "Ship fix".into(),
                due: None,
            },
            ProposalOrigin::UserChat,
            None,
            None,
            ts("09:13").as_jiff(),
        )
        .unwrap();
    store
        .accept_suggestion(
            &AcceptSuggestion {
                id: accepted_id.clone(),
            },
            ts("09:14").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        store.withdraw_proposal_by_agent(&accepted_id, &lead, ts("09:15")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));

    let (dismissed_id, _) = store
        .propose_suggestion_as_agent(
            &lead,
            Some(&ws),
            &Suggestion::PromiseAdd {
                to: None,
                text: "Old promise".into(),
                due: None,
            },
            ProposalOrigin::UserChat,
            None,
            None,
            ts("09:16").as_jiff(),
        )
        .unwrap();
    store
        .dismiss(
            &DismissProposal {
                id: dismissed_id.clone(),
            },
            ts("09:17").as_jiff(),
        )
        .unwrap();
    assert!(matches!(
        store.withdraw_proposal_by_agent(&dismissed_id, &lead, ts("09:18")),
        Err(CallError::Refused(e)) if e.code == ApiErrorCode::Conflict
    ));
}
