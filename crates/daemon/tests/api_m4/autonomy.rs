//! Review a snapshot through the socket and submit exactly one change.

use super::*;
use armageddon_proto::local_api::autonomy::AppliedAutonomy;

async fn snapshot(app: &mut Client) -> Value {
    app.ok("autonomy.get", json!({})).await
}

fn apply(seen: &Value, change: Value) -> Value {
    json!({"revision":seen["revision"],"change":change})
}

fn auto() -> Value {
    json!({"op":"set","bridge":"b1","kind":"message.send","level":"auto","confirmed":true})
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_reviewed_revision_can_change_the_level_even_after_changing_back() {
    let Setup { mut app, h, fake } = setup(false).await;
    let mut other = h.app().await;
    let first = snapshot(&mut app).await;
    assert!(first["revision"].is_string());
    assert_eq!(snapshot(&mut other).await, first);

    let change =
        |level: &str| json!({"op":"set","bridge":"b1","kind":"message.send","level":level});
    let second = other
        .ok("autonomy.apply", apply(&first, change("never")))
        .await;
    let third = other
        .ok("autonomy.apply", apply(&second, change("ask")))
        .await;
    assert_ne!(first["revision"], third["revision"]);
    assert_eq!(first["kinds"], third["kinds"]);
    let err = app.err("autonomy.apply", apply(&first, auto())).await;
    assert_eq!(code(&err), "conflict");
    assert_eq!(snapshot(&mut app).await, third);

    let changed = app.ok("autonomy.apply", apply(&third, auto())).await;
    let _: AppliedAutonomy = read("autonomy.apply", changed.clone());
    assert_eq!(snapshot(&mut other).await, changed);
    assert_ne!(changed["revision"], third["revision"]);
    assert_eq!(changed["kinds"][0]["level"], "auto");
    let err = app.err("autonomy.apply", apply(&third, auto())).await;
    assert_eq!(code(&err), "conflict");
    assert_eq!(snapshot(&mut app).await, changed);
    assert!(fake.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_an_exception_to_auto_requires_new_consent_and_no_legacy_bypass() {
    let Setup {
        mut app,
        fake,
        h: _h,
    } = setup(true).await;
    let initial = snapshot(&mut app).await;
    let exception =
        json!({"op":"set","bridge":"b1","kind":"message.send","scope":"dms","level":"ask"});
    let set = app.ok("autonomy.apply", apply(&initial, exception)).await;
    let seen = app.ok("autonomy.apply", apply(&set, auto())).await;
    let mut remove = json!({"op":"remove","bridge":"b1","kind":"message.send","scope":"dms"});
    let error = app
        .err("autonomy.apply", apply(&seen, remove.clone()))
        .await;
    assert_eq!(code(&error), "invalid_params");
    assert_eq!(error["path"], "change.confirmed");
    assert_eq!(snapshot(&mut app).await, seen);
    for (method, params) in [
        (
            "autonomy.remove_override",
            json!({"bridge":"b1","kind":"message.send","scope":"dms"}),
        ),
        (
            "autonomy.set",
            json!({"bridge":"b1","kind":"message.send","level":"never"}),
        ),
    ] {
        let error = app.err(method, params).await;
        assert_eq!(code(&error), "unknown_method");
        assert_eq!(snapshot(&mut app).await, seen);
    }
    remove["confirmed"] = json!(true);
    let after = app.ok("autonomy.apply", apply(&seen, remove)).await;
    assert_eq!(after["overrides"], json!([]));
    assert_eq!(after["kinds"][0]["level"], "auto");
    assert_eq!(snapshot(&mut app).await, after);
    assert!(fake.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_withdrawal_updates_the_inbox_even_if_the_caller_disconnects() {
    let Setup { mut app, h, fake } = setup(true).await;
    let first = snapshot(&mut app).await;
    let countdown =
        json!({"op":"set","bridge":"b1","kind":"message.send","level":"countdown","seconds":600});
    let seen = app.ok("autonomy.apply", apply(&first, countdown)).await;
    let id = propose_as(
        &mut app,
        "guard",
        None,
        "message.send",
        json!({"to":"slack:channel:C0123","text":"hello"}),
    )
    .await;
    until_state(&mut app, &id, StateName::CountingDown).await;
    app.ok("subscribe", json!({"topic":"inbox"})).await;
    let ask = json!({"op":"set","bridge":"b1","kind":"message.send","level":"ask"});
    let stale = app.err("autonomy.apply", apply(&first, ask.clone())).await;
    assert_eq!(code(&stale), "conflict");
    assert_eq!(
        state(&get(&mut app, &id).await.brief),
        StateName::CountingDown
    );
    let mut gone = h.app().await;
    gone.send("autonomy.apply", apply(&seen, ask)).await;
    drop(gone);
    app.push_where("the countdown was withdrawn", |p| {
        let row = &p["data"]["row"];
        p["topic"] == "inbox" && row["id"] == id.as_str() && row["state"]["state"] == "pending"
    })
    .await;
    assert_eq!(state(&get(&mut app, &id).await.brief), StateName::Pending);
    assert_eq!(snapshot(&mut app).await["kinds"][0]["level"], "ask");
    assert!(fake.action_calls().is_empty());
}

// Registry::update commits the new mode and name before the in-memory list
// can publish them. Hold that exact interval by performing only the store job.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_revision_is_not_disclosed_beside_old_registration_facts() {
    let Setup { mut app, h, .. } = setup(false).await;
    let old = snapshot(&mut app).await;
    let changed = h
        .daemon()
        .store()
        .call(|s| {
            let b = s.bridges()?.remove(0);
            s.update_bridge(&b.id, "Renamed", &b.mode)
        })
        .await
        .unwrap();
    assert!(changed);
    let listed = app.ok("bridges.list", json!({})).await;
    assert_eq!(listed["bridges"][0]["name"], "B1");
    let error = app.err("autonomy.get", json!({})).await;
    assert_eq!(code(&error), "unavailable");
    let error = app.err("autonomy.apply", apply(&old, auto())).await;
    assert_eq!(code(&error), "conflict");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_account_must_be_published_before_the_new_rules_can_be_reviewed() {
    let Setup { mut app, h, .. } = setup(false).await;
    let old = snapshot(&mut app).await;
    // Reproduce a token switch between committing a hello and publishing it.
    // Use the same instant to distinguish identities even with a fixed clock.
    let next = h
        .daemon()
        .store()
        .call(|s| {
            let mut row = s.hellos()?.remove(0);
            row.hello.account = Some(serde_json::from_value(json!({"id":"account-b"})).unwrap());
            let _ = s.set_hello(&row.bridge, &row.hello, row.received_at)?;
            s.autonomy()
        })
        .await
        .unwrap();
    let next = serde_json::to_value(next).unwrap();
    assert_ne!(old["revision"], next["revision"]);
    let err = app.err("autonomy.apply", apply(&old, auto())).await;
    assert_eq!(code(&err), "conflict");
    let err = app.err("autonomy.get", json!({})).await;
    assert_eq!(code(&err), "unavailable");
    let err = app.err("autonomy.apply", apply(&next, auto())).await;
    assert_eq!(code(&err), "unavailable");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reset_link_cannot_use_a_stored_declaration_to_enable_auto() {
    let Setup { mut app, h, .. } = setup(false).await;
    let seen = snapshot(&mut app).await;
    h.daemon()
        .registry()
        .links()
        .reset(&common::id("b1"), true, true, jiff::Timestamp::now())
        .await;
    let err = app.err("autonomy.apply", apply(&seen, auto())).await;
    assert_eq!(code(&err), "unavailable");
    assert_eq!(snapshot(&mut app).await, seen);
}
