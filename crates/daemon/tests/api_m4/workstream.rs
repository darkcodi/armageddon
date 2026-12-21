//! A workstream decision across two accounts, made through the local socket.

use super::*;
use armageddon_core::store::{Store, StoreError, StoredHello};
use armageddon_proto::local_api::WorkstreamId;

const APPROVE: &str = "proposals.approve_workstream";

struct Group {
    h: Harness,
    app: Client,
    bridges: [Fake; 2],
    ids: [ProposalId; 2],
    reviewed: Value,
}

fn second_hello(s: &mut Store) -> Result<StoredHello, StoreError> {
    Ok(s.hellos()?
        .into_iter()
        .find(|h| h.bridge == common::id("b2"))
        .unwrap())
}

async fn group() -> Group {
    let Setup { h, mut app, fake } = setup(true).await;
    let other = Fake::start().await;
    app.ok("bridges.register", url("b2", "B2", &other.url))
        .await;
    let mut hello = common::hello(&other.url);
    hello["account"] = json!({"id":"reviewed"});
    hello["settings_schema"] = json!({"type":"object","title":"private-settings-marker"});
    assert_eq!(h.push("b2", "/v1/hello", &hello).await.0, 200);
    let first = propose(&mut app, "one", Some("Both")).await;
    let ws = get(&mut app, &first).await.brief.workstream.unwrap().id;
    let mut params = dev_params("two", "test.echo", json!({"text":"echo two"}));
    params["workstream"] = json!({"target":"existing","id":ws});
    params["bridge"] = json!("b2");
    let second: Proposed = read("dev.propose", app.ok("dev.propose", params).await);
    let second = second.proposal;
    let snapshot = app.ok("autonomy.get", json!({})).await;
    let reviewed = json!({
        "workstream": ws, "revision": snapshot["revision"],
        "items": [approval(&mut app, &first).await, approval(&mut app, &second).await]
    });
    Group {
        h,
        app,
        bridges: [fake, other],
        ids: [first, second],
        reviewed,
    }
}

impl Group {
    async fn untouched(&mut self) {
        for (id, bridge) in self.ids.iter().zip(&self.bridges) {
            assert_eq!(
                state(&get(&mut self.app, id).await.brief),
                StateName::Pending
            );
            assert!(bridge.action_calls().is_empty());
        }
    }

    async fn refused(&mut self, params: Value, want: &str) {
        let error = self.app.err(APPROVE, params).await;
        assert!(!error.to_string().contains("private-settings-marker"));
        assert!(!error.to_string().contains("undisclosed-account"));
        assert_eq!(code(&error), want, "{error}");
        self.untouched().await;
    }

    async fn sent_once(&mut self) {
        for ((id, bridge), text) in self
            .ids
            .iter()
            .zip(&self.bridges)
            .zip(["echo one", "echo two"])
        {
            until_state(&mut self.app, id, StateName::Sent).await;
            assert_eq!(bridge.action_calls().len(), 1);
            let sent: Value = serde_json::from_slice(&bridge.action_bodies()[0]).unwrap();
            assert_eq!(sent["payload"], json!({"text":text}));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_app_can_approve_even_a_complete_current_group() {
    let mut g = group().await;
    g.refused(json!({}), "invalid_params").await;
    g.h.set_app(Some("/nowhere/armageddon".into()));
    g.h.restart().await;
    g.app = g.h.client("armctl").await;
    for params in [json!({}), g.reviewed.clone()] {
        let err = g.app.err(APPROVE, params).await;
        assert_eq!(code(&err), "forbidden");
        assert_eq!(err["capability"], "decide");
    }
    g.untouched().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_approved_rows_and_posts_match_the_review_and_cannot_be_replayed() {
    let mut g = group().await;
    // A registered bridge outside the workstream may be waiting for a hello.
    let third = Fake::start().await;
    g.app
        .ok("bridges.register", url("b3", "B3", &third.url))
        .await;
    assert_eq!(
        g.h.push("b3", "/v1/hello", &common::hello(&third.url))
            .await
            .0,
        200
    );
    g.h.daemon()
        .registry()
        .links()
        .reset(&common::id("b3"), true, true, jiff::Timestamp::now())
        .await;
    g.refused(g.reviewed.clone(), "conflict").await;
    g.reviewed["revision"] = g.app.ok("autonomy.get", json!({})).await["revision"].clone();
    for bridge in &g.bridges {
        bridge.answer_post(succeeded());
    }
    g.reviewed["items"].as_array_mut().unwrap().reverse();
    let result: GroupApproved = read(APPROVE, g.app.ok(APPROVE, g.reviewed.clone()).await);
    assert_eq!(result.rows.len(), 2);
    for (row, id) in result.rows.iter().zip(g.ids.iter().rev()) {
        assert_eq!(&row.id, id);
        assert_eq!(state(row), StateName::Sending);
    }
    assert_eq!(
        code(&g.app.err(APPROVE, g.reviewed.clone()).await),
        "conflict"
    );
    g.sent_once().await;
    assert!(third.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disconnected_decider_leaves_both_sends_and_both_inbox_removals() {
    let mut g = group().await;
    for bridge in &g.bridges {
        bridge.answer_post(succeeded());
    }
    g.app.ok("subscribe", json!({"topic":"inbox"})).await;
    let mut gone = g.h.app().await;
    gone.send(APPROVE, g.reviewed.clone()).await;
    drop(gone);
    let mut left = g.ids.to_vec();
    while !left.is_empty() {
        let push = g
            .app
            .push_where("a sent row", |p| p["data"]["change"] == "removed")
            .await;
        let row = &push["data"]["row"];
        assert_eq!(row["state"]["state"], "sent");
        let i = left.iter().position(|id| row["id"] == id.as_str()).unwrap();
        left.swap_remove(i);
    }
    g.sent_once().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_subset_or_altered_review_can_send_even_the_first_action() {
    let mut g = group().await;
    let mut request = g.reviewed.clone();
    request["items"][1]["payload_hash"] = request["items"][0]["payload_hash"].clone();
    g.refused(request, "conflict").await;
    let mut request = g.reviewed.clone();
    request["items"][1]["revision"] = json!(2);
    g.refused(request, "conflict").await;
    let mut request = g.reviewed.clone();
    request["items"][1] = request["items"][0].clone();
    g.refused(request, "invalid_params").await;

    let other = propose(&mut g.app, "other", Some("Elsewhere")).await;
    let mut request = g.reviewed.clone();
    request["workstream"] = json!(get(&mut g.app, &other).await.brief.workstream.unwrap().id);
    g.refused(request, "conflict").await;
    let mut request = g.reviewed.clone();
    request["items"]
        .as_array_mut()
        .unwrap()
        .push(approval(&mut g.app, &other).await);
    g.refused(request, "conflict").await;

    let mut extra = dev_params("new", "test.echo", json!({"text":"new"}));
    extra["workstream"] = json!({"target":"existing","id":g.reviewed["workstream"]});
    g.app.ok("dev.propose", extra).await;
    g.refused(g.reviewed.clone(), "conflict").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_a_draft_after_review_blocks_the_whole_workstream() {
    let mut g = group().await;
    g.app
        .ok(
            "proposals.save_draft",
            json!({
                "id":g.ids[1], "base_revision":1, "payload":{"text":"still editing"}
            }),
        )
        .await;
    g.refused(g.reviewed.clone(), "conflict").await;
}

// Start a question in the store as the host would. The daemon needs no model.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_arrives_after_review_blocks_both_sends() {
    use armageddon_agents::{AgentKind, SubagentCapability};
    use armageddon_core::{
        ids,
        store::{NewAsk, SessionRecord},
    };
    use armageddon_proto::local_api::agents::{Held, SessionState, asks::AskBrief};

    let mut g = group().await;
    let ws: WorkstreamId = read("workstream", g.reviewed["workstream"].clone());
    g.h.daemon()
        .store()
        .call(move |s| {
            let now = jiff::Timestamp::now();
            let at = now.into();
            let mut record = SessionRecord {
                id: ids::session_id(now).unwrap(),
                kind: AgentKind::Lead,
                capability: SubagentCapability::ReadOnly,
                workstream: Some(ws),
                parent_session: None,
                playbook: None,
                label: None,
                cwd: "/unused".into(),
                claude_session_id: "0193f000-0000-7000-8000-000000000001".into(),
                model: "fake".try_into().unwrap(),
                state: SessionState::Queued {
                    why: Held::AtOnce,
                    since: at,
                },
                started_at: at,
                ended_at: None,
                ran_ms: 0,
                running_since: None,
                cost_micros: None,
                queued_turn: None,
                given_through: 0,
                pressed_through: 0,
                host: "{}".into(),
            };
            s.save_session(&record, at).unwrap();
            record.state = SessionState::Working { doing: None };
            s.save_session(&record, at).unwrap();
            s.start_run(&record.id, "run", at).unwrap();
            let ask = NewAsk {
                id: ids::ask_id(now).unwrap(),
                session: record.id.clone(),
                key: "ask".into(),
                what: read(
                    "question",
                    json!({
                        "ask":"question", "question":"Which one?",
                        "choices":[{"title":"First"},{"title":"Second"}]
                    }),
                ),
                asked_at: at,
                by_rule: false,
                rule: None,
            };
            record.state = SessionState::NeedsYou {
                ask: Box::new(AskBrief {
                    id: ask.id.clone(),
                    what: ask.what.clone(),
                }),
            };
            s.ask(&ask, Some(&record)).unwrap();
            Ok(())
        })
        .await
        .unwrap();
    g.refused(g.reviewed.clone(), "conflict").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_declaration_refuses_both_actions_without_quoting_stored_values() {
    let mut g = group().await;
    // A change in health alone leaves the V22 revision current. Make its
    // decoder fail with an unknown enum variant that would echo the value.
    let conn = rusqlite::Connection::open(g.h.data.join("armageddon.db")).unwrap();
    assert_eq!(
        conn.execute(
            "UPDATE hellos SET hello = json_set(hello, '$.state', 'private-settings-marker')
         WHERE bridge_id = 'b2'",
            [],
        )
        .unwrap(),
        1
    );
    drop(conn);
    g.refused(g.reviewed.clone(), "internal").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_member_conflicts_even_after_refreshing_the_review() {
    let mut g = group().await;
    // An enable can be visible in Registry before Links. This is a
    // publication gap, so we must not authorize the newly enabled group.
    g.h.daemon()
        .registry()
        .links()
        .disable(&common::id("b2"))
        .await;
    g.refused(g.reviewed.clone(), "unavailable").await;
    // Once both sides agree it is disabled, preserve core's conflict.
    g.app
        .ok("bridges.set_enabled", json!({"id":"b2","enabled":false}))
        .await;
    g.refused(g.reviewed.clone(), "conflict").await;
    g.reviewed["revision"] = g.app.ok("autonomy.get", json!({})).await["revision"].clone();
    g.refused(g.reviewed.clone(), "conflict").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reset_second_link_cannot_approve_from_the_stored_hello_alone() {
    let mut g = group().await;
    g.h.daemon()
        .registry()
        .links()
        .reset(&common::id("b2"), true, true, jiff::Timestamp::now())
        .await;
    g.refused(g.reviewed.clone(), "unavailable").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_regenerated_url_must_confirm_its_account_again_before_approval() {
    let mut g = group().await;
    let stored = g.h.daemon().store().call(second_hello).await.unwrap();
    let before_rotation = g.reviewed.clone();
    g.app
        .ok("bridges.regenerate_token", json!({"id":"b2"}))
        .await;
    g.refused(before_rotation.clone(), "conflict").await;
    g.reviewed["revision"] = g.app.ok("autonomy.get", json!({})).await["revision"].clone();
    assert_ne!(g.reviewed["revision"], before_rotation["revision"]);
    g.refused(g.reviewed.clone(), "unavailable").await;

    let hello = serde_json::to_value(stored.hello).unwrap();
    assert_eq!(g.h.push("b2", "/v1/hello", &hello).await.0, 200);
    g.reviewed["revision"] = g.app.ok("autonomy.get", json!({})).await["revision"].clone();
    g.refused(before_rotation, "conflict").await;
    for bridge in &g.bridges {
        bridge.answer_post(succeeded());
    }
    g.app.ok(APPROVE, g.reviewed.clone()).await;
    g.sent_once().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn both_the_reviewed_revision_and_the_published_second_label_are_required() {
    let mut g = group().await;
    // Commit a new account label at exactly the same clock reading. Hold publication
    // as if a token switch had interrupted the hello. Even someone who knows
    // the new revision cannot authorize the still-displayed account.
    let current =
        g.h.daemon()
            .store()
            .call(|s| {
                let mut row = second_hello(s)?;
                row.hello.account = Some(read(
                    "account",
                    json!({"id":"reviewed","display_name":"undisclosed-account"}),
                ));
                let _ = s.set_hello(&row.bridge, &row.hello, row.received_at)?;
                Ok(s.autonomy()?.revision.unwrap())
            })
            .await
            .unwrap();
    g.refused(g.reviewed.clone(), "conflict").await;
    g.reviewed["revision"] = json!(current);
    g.refused(g.reviewed.clone(), "unavailable").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn equal_display_facts_at_a_different_live_endpoint_cannot_send() {
    let mut g = group().await;
    let moved = Fake::start().await;
    let mut row = g.h.daemon().store().call(second_hello).await.unwrap();
    // HelloFacts excludes the address. Keep the account and even the time identical.
    row.hello.base_url = moved.url.as_str().try_into().unwrap();
    g.h.daemon().registry().links().hello_accepted(
        &row.bridge,
        &row.hello,
        Default::default(),
        row.received_at,
    );
    g.refused(g.reviewed.clone(), "unavailable").await;
    assert!(moved.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_old_live_hello_is_insufficient_after_the_registration_moves() {
    let mut g = group().await;
    let moved = Fake::start().await;
    let old = g.h.daemon().store().call(second_hello).await.unwrap();
    g.app
        .ok("bridges.update", url("b2", "B2", &moved.url))
        .await;
    // Recreate the interval after Registry has published the new URL but
    // before Links has discarded its previous client.
    g.h.daemon().registry().links().hello_accepted(
        &old.bridge,
        &old.hello,
        Default::default(),
        old.received_at,
    );
    g.reviewed["revision"] = g.app.ok("autonomy.get", json!({})).await["revision"].clone();
    g.refused(g.reviewed.clone(), "unavailable").await;
    assert!(moved.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_link_is_not_the_new_url_registration_even_at_the_same_address() {
    let mut g = group().await;
    let row = g.h.daemon().store().call(second_hello).await.unwrap();
    let links = g.h.daemon().registry().links();
    links.reset(&row.bridge, false, true, row.received_at).await;
    links.hello_accepted(&row.bridge, &row.hello, Default::default(), row.received_at);
    g.refused(g.reviewed.clone(), "unavailable").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_registry_must_publish_a_registration_change_before_approval() {
    let mut g = group().await;
    let current =
        g.h.daemon()
            .store()
            .call(|s| {
                let b = s
                    .bridges()?
                    .into_iter()
                    .find(|b| b.id == common::id("b2"))
                    .unwrap();
                assert!(s.update_bridge(&b.id, "Unpublished", &b.mode)?);
                Ok(s.autonomy()?.revision.unwrap())
            })
            .await
            .unwrap();
    g.reviewed["revision"] = json!(current);
    g.refused(g.reviewed.clone(), "unavailable").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reannouncing_the_same_account_after_a_switch_cannot_revive_the_review() {
    let mut g = group().await;
    let stored = g.h.daemon().store().call(second_hello).await.unwrap();
    let original = serde_json::to_value(stored.hello).unwrap();
    let mut changed = original.clone();
    changed["account"]["id"] = json!("other");
    for hello in [changed, original] {
        assert_eq!(g.h.push("b2", "/v1/hello", &hello).await.0, 200);
        let error = g.app.err(APPROVE, g.reviewed.clone()).await;
        assert_eq!(code(&error), "conflict");
        g.reviewed["revision"] = g.app.ok("autonomy.get", json!({})).await["revision"].clone();
        let error = g.app.err(APPROVE, g.reviewed.clone()).await;
        assert_eq!(code(&error), "conflict");
        assert_eq!(
            state(&get(&mut g.app, &g.ids[0]).await.brief),
            StateName::Pending
        );
        assert_eq!(
            state(&get(&mut g.app, &g.ids[1]).await.brief),
            StateName::Withdrawn
        );
        assert!(g.bridges.iter().all(|b| b.action_calls().is_empty()));
    }
}
