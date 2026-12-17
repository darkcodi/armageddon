//! A name, URL and wall clock can all be reused across different senders.
use super::*;

fn identity(url: &str, system: &str, who: Value) -> Value {
    let mut h = hello(url);
    h["limits"] = json!({"max_in_flight":1});
    h["system"] = json!(system);
    if !who.is_null() {
        h["account"] = who;
    }
    h
}

async fn first() -> Setup {
    setup_with(
        ExecutorConfig {
            permit_wait: HOUR,
            ..Default::default()
        },
        SPEC_CALL,
        |h| {
            h["limits"] = json!({"max_in_flight":1});
            h["account"] = json!({"id":"A"});
        },
    )
    .await
}

async fn announce(s: &Setup, system: &str, who: Value) {
    let h = identity(&s.fake.url, system, who);
    assert_eq!(s.d.post("/v1/hello", &s.token, &h).await.status, 200);
}

async fn revoked(d: &Daemon) {
    tokio::time::timeout(Duration::from_secs(3), d.executor.idle())
        .await
        .expect("revocation must wake the call even with its permit still held");
}

#[tokio::test]
async fn a_post_waiting_for_a_permit_cannot_cross_even_a_temporary_change() {
    for (system, who) in [
        ("slack", json!({"id":"B"})),
        ("slack", Value::Null),
        ("mail", json!({"id":"A"})),
    ] {
        let s = first().await;
        let caller = s.d.links.action_caller(&id("b1")).unwrap();
        let held = caller.permits.try_acquire().unwrap();
        let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
        tokio::task::yield_now().await;
        announce(&s, system, who).await;
        announce(&s, "slack", json!({"id":"A"})).await;
        revoked(&s.d).await;
        drop(held);
        assert!(s.fake.action_calls().is_empty());
        assert_eq!(
            calls(s.data.path(), &key),
            calls_of(&["post not_delivered"])
        );
        s.d.close().await;
    }
}

#[tokio::test]
async fn a_label_change_keeps_a_waiting_post() {
    let s = first().await;
    let caller = s.d.links.action_caller(&id("b1")).unwrap();
    let held = caller.permits.try_acquire().unwrap();
    s.fake.answer_post(succeeded());
    let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    tokio::task::yield_now().await;
    announce(&s, "slack", json!({"id":"A","display_name":"renamed"})).await;
    drop(held);
    idle(&s.d).await;
    assert_eq!(s.fake.action_calls(), [format!("POST {key}")]);
    assert_eq!(state(s.data.path(), &key), "succeeded");
    s.d.close().await;
}

#[tokio::test]
async fn a_delayed_effect_cannot_borrow_the_new_authority_after_a_round_trip() {
    let s = first().await;
    let card = propose(&s.d, &s.clock, "b1", 1).await;
    let now = s.clock.now();
    let effects =
        s.d.store
            .call(move |db| {
                let p = db.proposal(&GetProposal { id: card.clone() }).unwrap();
                let What::Action(ref brief) = p.brief.what else {
                    panic!("expected action")
                };
                Ok(db
                    .approve(
                        &Approve {
                            id: card,
                            revision: brief.revision,
                            payload_hash: p.payload_hash().unwrap().unwrap(),
                        },
                        now,
                    )
                    .unwrap()
                    .effects)
            })
            .await
            .unwrap();
    assert_eq!(effects.len(), 1);
    announce(&s, "slack", json!({"id":"B"})).await;
    announce(&s, "slack", json!({"id":"A"})).await;
    s.d.executor.carry(armageddon_core::effects::Executed {
        effects,
        ..Default::default()
    });
    idle(&s.d).await;
    assert!(s.fake.action_calls().is_empty());
    s.d.close().await;
}

#[tokio::test]
async fn an_in_flight_post_keeps_its_real_outcome_across_a_change() {
    let s = first().await;
    s.fake
        .answer_post(ActionAnswer::Held(Box::new(succeeded())));
    let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    s.fake.action_calls_reach(1).await;
    announce(&s, "slack", json!({"id":"B"})).await;
    s.fake.release_actions();
    idle(&s.d).await;
    assert_eq!(state(s.data.path(), &key), "succeeded");
    assert_eq!(s.fake.action_calls(), [format!("POST {key}")]);
    s.d.close().await;
}

#[tokio::test]
async fn a_late_404_cannot_authorize_a_second_post_on_another_account() {
    let s = first().await;
    s.fake.answer_post(ActionAnswer::Reset);
    s.fake
        .answer_get(ActionAnswer::Held(Box::new(ActionAnswer::Json(
            404,
            error("not_found"),
        ))));
    let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    s.fake.action_calls_reach(2).await;
    announce(&s, "slack", json!({"id":"B"})).await;
    s.fake.release_actions();
    idle(&s.d).await;
    assert_eq!(
        s.fake.action_calls(),
        [format!("POST {key}"), format!("GET {key}")]
    );
    s.d.close().await;
}

#[tokio::test]
async fn a_waiting_check_does_not_ask_a_new_account() {
    let (s, key) = pending_action(HOUR).await;
    let caller = s.d.links.action_caller(&id("b1")).unwrap();
    let held = caller
        .permits
        .try_acquire_many(caller.permits.available_permits().try_into().unwrap())
        .unwrap();
    let checking = s.d.executor.check_action(check(&key));
    let change = async {
        common::api::until("a waiting check", async || {
            s.d.executor.checks_waiting() == 1
        })
        .await;
        announce(&s, "slack", json!({"id":"B"})).await;
        revoked(&s.d).await;
    };
    tokio::time::timeout(WAIT, async { tokio::join!(checking, change) })
        .await
        .unwrap()
        .0
        .unwrap();
    drop(held);
    assert_eq!(s.fake.action_calls(), [format!("POST {key}")]);
    s.d.close().await;
}

#[tokio::test]
async fn a_failed_sender_write_blocks_approval_until_a_good_hello() {
    let s = first().await;
    let card = propose(&s.d, &s.clock, "b1", 1).await;
    let get = GetProposal { id: card.clone() };
    let p =
        s.d.store
            .call(move |db| Ok(db.proposal(&get)))
            .await
            .unwrap()
            .unwrap();
    let What::Action(ref brief) = p.brief.what else {
        panic!("expected action")
    };
    let params = Approve {
        id: card,
        revision: brief.revision,
        payload_hash: p.payload_hash().unwrap().unwrap(),
    };
    let db = rusqlite::Connection::open(s.data.path().join("armageddon.db")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON hellos BEGIN SELECT RAISE(ABORT,'intentional'); END;").unwrap();
    let h = identity(&s.fake.url, "slack", json!({"id":"B"}));
    assert!(s.d.post("/v1/hello", &s.token, &h).await.status >= 500);
    assert!(s.d.executor.approve(params.clone()).await.is_err());
    assert!(s.fake.action_calls().is_empty());
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    announce(&s, "slack", json!({"id":"A"})).await;
    s.fake.answer_post(succeeded());
    s.d.executor.approve(params).await.unwrap();
    idle(&s.d).await;
    assert_eq!(s.fake.action_calls().len(), 1);
    s.d.close().await;
}

#[tokio::test]
async fn a_retry_after_rotation_and_restart_waits_for_the_same_sender() {
    for same in [true, false] {
        let s = first().await;
        let bridge = id("b1");
        let caller = s.d.links.action_caller(&bridge).unwrap();
        let held = caller.permits.try_acquire().unwrap();
        let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
        tokio::task::yield_now().await;
        let fresh = s.d.registry.regenerate(&bridge).await.unwrap().unwrap();
        revoked(&s.d).await;
        drop(held);
        assert!(s.d.links.action_caller(&bridge).is_err());
        s.d.close().await;

        let d = daemon(
            s.data.path(),
            s.secrets.clone(),
            s.clock.clone(),
            ExecutorConfig::default(),
            SPEC_CALL,
        )
        .await;
        idle(&d).await;
        assert!(d.links.action_caller(&bridge).is_err());
        assert!(s.fake.action_calls().is_empty());
        let who = if same { "A" } else { "B" };
        let h = identity(&s.fake.url, "slack", json!({"id":who}));
        s.fake.answer_post(succeeded());
        assert_eq!(d.post("/v1/hello", &fresh, &h).await.status, 200);
        idle(&d).await;
        if same {
            assert_eq!(s.fake.action_calls(), [format!("POST {key}")]);
        } else {
            assert!(s.fake.action_calls().is_empty());
        }
        d.close().await;
    }
}

#[tokio::test]
async fn a_move_revokes_a_waiting_post_and_the_new_endpoint_must_reannounce() {
    use armageddond::registry::{Changed, NewMode};
    let s = first().await;
    let bridge = id("b1");
    let caller = s.d.links.action_caller(&bridge).unwrap();
    let held = caller.permits.try_acquire().unwrap();
    let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    tokio::task::yield_now().await;
    let moved = Fake::start().await;
    s.d.registry
        .update(Changed {
            id: bridge.clone(),
            name: "Moved".into(),
            mode: NewMode::Url {
                url: moved.url.clone(),
            },
        })
        .await
        .unwrap();
    revoked(&s.d).await;
    drop(held);
    assert!(s.d.links.action_caller(&bridge).is_err());
    assert!(moved.action_calls().is_empty());
    let h = identity(&moved.url, "slack", json!({"id":"A"}));
    moved.answer_post(succeeded());
    assert_eq!(s.d.post("/v1/hello", &s.token, &h).await.status, 200);
    idle(&s.d).await;
    assert!(s.fake.action_calls().is_empty());
    assert_eq!(moved.action_calls(), [format!("POST {key}")]);
    s.d.close().await;
}

#[tokio::test]
async fn a_command_restart_revokes_the_wait_and_needs_its_own_hello() {
    use armageddond::registry::{Changed, NewMode, NewVar};
    use armageddond::supervisor::RunState;
    for edit in [false, true] {
        let s = setup().await;
        let bridge = id("b2");
        let fake = Fake::start().await;
        let token = s.d.register_command("b2").await;
        let running = async || {
            common::api::until("live child", async || {
                matches!(s.d.sup.status(&bridge), Some(RunState::Running { .. }))
            })
            .await;
        };
        running().await;
        let h = identity(&fake.url, "slack", json!({"id":"A"}));
        assert_eq!(s.d.post("/v1/hello", &token, &h).await.status, 200);
        let caller = s.d.links.action_caller(&bridge).unwrap();
        let held = caller.permits.try_acquire().unwrap();
        let key = approved(&s.d, &s.clock, s.data.path(), "b2", 1).await;
        tokio::task::yield_now().await;
        if edit {
            s.d.registry
                .update(Changed {
                    id: bridge.clone(),
                    name: "Reconfigured".into(),
                    mode: NewMode::Command {
                        program: "sh".into(),
                        args: vec!["-c".into(), "exec sleep 60".into()],
                        cwd: None,
                        env: vec![NewVar {
                            name: "TEST_ONLY".into(),
                            value: Some("fixture".into()),
                            secret: true,
                        }],
                    },
                })
                .await
                .unwrap();
        } else {
            s.d.registry.restart(&bridge).await.unwrap();
        }
        running().await;
        revoked(&s.d).await;
        drop(held);
        assert!(s.d.links.action_caller(&bridge).is_err());
        assert!(fake.action_calls().is_empty());
        fake.answer_post(succeeded());
        assert_eq!(s.d.post("/v1/hello", &token, &h).await.status, 200);
        idle(&s.d).await;
        assert_eq!(fake.action_calls(), [format!("POST {key}")]);
        s.d.close().await;
    }
}
