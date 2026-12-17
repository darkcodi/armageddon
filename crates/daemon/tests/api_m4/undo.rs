//! Explicit all-or-none local commands, with no agent host.
use super::*;
use armageddon_proto::local_api::proposals::{
    DeferralStatus, SuggestionDeferral, SuggestionPreview, SuggestionReceipt,
};
use armageddond::timer::ManualTimer;
use std::sync::Arc;

const REVIEW: &str = "proposals.preview_defer_suggestions";
const APPLY: &str = "proposals.defer_suggestions";
const UNDO: &str = "proposals.undo_defer";
const LOOKUP: &str = "proposals.suggestion_deferral";

async fn assign(h: &Harness, numbers: std::ops::RangeInclusive<u32>) {
    let events = numbers.map(common::assigned).collect::<Vec<_>>();
    let (status, body) = h.push("b1", "/v1/events", &json!({"events":events})).await;
    assert_eq!(status, 200, "{body}");
}

async fn preview(c: &mut Client) -> SuggestionPreview {
    let p: SuggestionPreview = read(REVIEW, c.ok(REVIEW, json!({})).await);
    p.check().unwrap();
    p
}

fn apply(p: &SuggestionPreview, key: &str) -> Value {
    json!({"key":key,"revision":p.revision,"until":p.until})
}

async fn receipt(c: &mut Client, method: &str, params: Value) -> SuggestionReceipt {
    let r: SuggestionReceipt = read(method, c.ok(method, params).await);
    r.check().unwrap();
    r
}

async fn lookup(c: &mut Client, params: Value) -> Option<SuggestionReceipt> {
    let r: SuggestionDeferral = read(LOOKUP, c.ok(LOOKUP, params).await);
    r.receipt
}

#[tokio::test]
async fn operate_defers_the_reviewed_set_and_replays_current_status_across_restart() {
    let Setup {
        mut h,
        mut app,
        fake,
    } = setup(true).await;
    let action = propose(&mut app, "outward", None).await;
    drop(app);
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut cli = Client::connect(&h.socket).await;
    assert_eq!(
        cli.hello("armctl").await["result"]["capabilities"],
        json!(["read", "operate"])
    );
    assert!(lookup(&mut cli, json!({})).await.is_none());
    let empty = preview(&mut cli).await;
    assert!(empty.items.is_empty() && !empty.too_many);
    assert_eq!(
        cli.err(APPLY, apply(&empty, "empty")).await["code"],
        "conflict"
    );
    assign(&h, 1..=2).await;
    let p = preview(&mut cli).await;
    assert_eq!(p.items.len(), 2);
    let request = apply(&p, "batch");
    let mut other = h.client("armctl").await;
    let (mut r, same) = tokio::join!(
        receipt(&mut cli, APPLY, request.clone()),
        receipt(&mut other, APPLY, request.clone())
    );
    assert_eq!(same, r);
    assert_eq!(r.items, p.items);
    assert_eq!(r.until, p.until);
    assert_eq!(r.status, DeferralStatus::Active);
    assert!(preview(&mut cli).await.items.is_empty());
    assert_eq!(
        state(&get(&mut cli, &action).await.brief),
        StateName::Pending
    );
    let id = json!({"id": r.id});
    let mut different = request.clone();
    different["revision"] = json!("another");
    assert_eq!(cli.err(APPLY, different).await["code"], "conflict");
    drop((cli, other));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    assert_eq!(lookup(&mut cli, id.clone()).await.as_ref(), Some(&r));
    assert_eq!(lookup(&mut cli, json!({})).await.as_ref(), Some(&r));
    assert_eq!(receipt(&mut cli, APPLY, request.clone()).await, r);
    r.status = DeferralStatus::Undone;
    assert_eq!(receipt(&mut cli, UNDO, id.clone()).await, r);
    assert_eq!(receipt(&mut cli, UNDO, id.clone()).await, r);
    assert_eq!(receipt(&mut cli, APPLY, request).await, r);
    assert_eq!(lookup(&mut cli, id).await.as_ref(), Some(&r));
    let restored = preview(&mut cli).await;
    assert_eq!(restored.items, p.items);
    let latest = receipt(&mut cli, APPLY, apply(&restored, "later")).await;
    assert_ne!(latest.id, r.id);
    assert_eq!(lookup(&mut cli, json!({})).await, Some(latest.clone()));
    assert_eq!(
        lookup(&mut cli, json!({"key":"batch"})).await,
        Some(r.clone())
    );
    assert_eq!(lookup(&mut cli, json!({"id":r.id})).await, Some(r));
    assert_eq!(cli.ok(LOOKUP, json!({"key":"missing"})).await, json!({}));
    assert_eq!(lookup(&mut cli, json!({})).await, Some(latest));
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty());
    h.stop_now().await;
}

#[tokio::test]
async fn invalid_or_missing_selectors_never_expose_input_or_fall_back_to_latest() {
    let Setup {
        h, app: mut cli, ..
    } = setup(false).await;
    assign(&h, 1..=1).await;
    let p = preview(&mut cli).await;
    let r = receipt(&mut cli, APPLY, apply(&p, "batch")).await;
    for (params, path) in [
        (json!({"id":r.id,"key":"private-selector"}), "key"),
        (json!({"id":null}), "id"),
        (json!({"key":null}), "key"),
        (json!({"key":"   "}), "key"),
        (json!({"id":"private-selector"}), "id"),
    ] {
        let error = cli.err(LOOKUP, params).await;
        assert_eq!(error["code"], "invalid_params", "{error}");
        assert_eq!(error["path"], path, "{error}");
        assert!(!error.to_string().contains("private-selector"));
    }
    let missing = json!({"id":"def_01JFP000000000000000000001"});
    assert_eq!(cli.ok(LOOKUP, missing.clone()).await, json!({}));
    assert_eq!(cli.err(UNDO, missing).await["code"], "not_found");
    for method in [REVIEW, APPLY, UNDO, LOOKUP] {
        let e = cli.err(method, json!("private-selector")).await;
        assert_eq!(e["code"], "invalid_params", "{e}");
        assert!(!e.to_string().contains("private-selector"));
    }
    assert_eq!(lookup(&mut cli, json!({})).await, Some(r));
    h.stop_now().await;
}

#[tokio::test]
async fn stale_review_or_deadline_and_changed_member_never_apply_a_subset() {
    let Setup { h, mut app, fake } = setup(false).await;
    assign(&h, 1..=1).await;
    let stale = preview(&mut app).await;
    assign(&h, 2..=2).await;
    assert_eq!(
        app.err(APPLY, apply(&stale, "stale")).await["code"],
        "conflict"
    );
    let p = preview(&mut app).await;
    let mut bad = apply(&p, "deadline");
    bad["until"] = json!("2026-11-01T00:00:00Z");
    assert_eq!(app.err(APPLY, bad).await["code"], "conflict");
    for (method, params, path) in [
        (APPLY, json!({}), "key"),
        (UNDO, json!({"id":"bad"}), "id"),
        (LOOKUP, json!({"id":"bad"}), "id"),
    ] {
        let error = app.err(method, params).await;
        assert_eq!(error["code"], "invalid_params", "{error}");
        assert_eq!(error["path"], path, "{error}");
    }
    assert_eq!(preview(&mut app).await, p);
    assert!(lookup(&mut app, json!({})).await.is_none());
    let mut r = receipt(&mut app, APPLY, apply(&p, "valid")).await;
    let [one, two] = r.items.as_slice() else {
        panic!("{r:?}")
    };
    app.ok("proposals.restore", json!({"id":one.id})).await;
    r.status = DeferralStatus::Changed;
    assert_eq!(receipt(&mut app, UNDO, json!({"id":r.id})).await, r);
    assert_eq!(
        state(&get(&mut app, &two.id).await.brief),
        StateName::Deferred
    );
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty());
    h.stop_now().await;
}

#[tokio::test]
async fn fifty_are_reviewable_and_overflow_never_offers_a_partial_set() {
    let Setup { h, mut app, .. } = setup(false).await;
    assign(&h, 1..=50).await;
    let p = preview(&mut app).await;
    assert_eq!(p.items.len(), 50);
    assign(&h, 51..=51).await;
    let overflow = preview(&mut app).await;
    assert!(overflow.too_many && overflow.items.is_empty());
    for review in [p, overflow] {
        assert_eq!(
            app.err(APPLY, apply(&review, "overflow")).await["code"],
            "conflict"
        );
    }
    assert!(lookup(&mut app, json!({})).await.is_none());
    h.stop_now().await;
}

#[tokio::test]
async fn expiry_is_observed_on_read_and_undo_does_not_reopen_the_receipt() {
    let clock = Arc::new(ManualTimer::new("2026-12-15T17:00:00Z".parse().unwrap()));
    let Setup { h, mut app, .. } = setup_with(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    assign(&h, 1..=1).await;
    let p = preview(&mut app).await;
    let local = p
        .until
        .as_jiff()
        .to_zoned_datetime(jiff::tz::TimeZone::system());
    assert_eq!(local.date().to_string(), "2026-12-21");
    assert_eq!(local.time().to_string(), "09:00:00");
    let mut r = receipt(&mut app, APPLY, apply(&p, "expire")).await;
    let [item] = p.items.as_slice() else {
        panic!("{p:?}")
    };
    let key = json!({"key":"expire"});
    assert_eq!(lookup(&mut app, key.clone()).await.as_ref(), Some(&r));
    assert_eq!(
        state(&get(&mut app, &item.id).await.brief),
        StateName::Deferred
    );

    clock.set(r.until.as_jiff());
    // Let the executor return the proposal independently of receipt lookup.
    until_state(&mut app, &item.id, StateName::Pending).await;
    let returned = preview(&mut app).await;
    assert_eq!(returned.items, p.items);
    // A miss or ambiguous selector must not observe expiry on the latest receipt.
    assert!(lookup(&mut app, json!({"key":"unknown"})).await.is_none());
    assert_eq!(
        app.err(LOOKUP, json!({"key":"  "})).await["code"],
        "invalid_params"
    );
    let ambiguous = json!({"id":r.id,"key":"expire"});
    assert_eq!(app.err(LOOKUP, ambiguous).await["code"], "invalid_params");
    let db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    let saved: String = db
        .query_row("SELECT status FROM suggestion_deferrals", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(saved, "active");
    drop(db);
    r.status = DeferralStatus::Expired;
    assert_eq!(lookup(&mut app, key).await.as_ref(), Some(&r));
    assert_eq!(preview(&mut app).await, returned);
    clock.set(r.at.as_jiff());
    assert_eq!(lookup(&mut app, json!({})).await.as_ref(), Some(&r));
    assert_eq!(receipt(&mut app, UNDO, json!({"id":r.id})).await, r);
    h.stop_now().await;
}
