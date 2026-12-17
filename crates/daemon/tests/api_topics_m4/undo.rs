use super::*;

#[tokio::test]
async fn undo_republishes_the_whole_review_including_focus_held_rows() {
    let (h, mut app, fake) = setup(Options::default()).await;
    notices_at_any_hour(&mut app).await;
    let batch = json!({"events":[common::assigned(1), common::assigned(2)]});
    assert_eq!(h.push("b1", "/v1/events", &batch).await.0, 200);
    let mut inbox = Sub::new(&h, "inbox").await;
    let mut work = Sub::new(&h, "workstreams").await;
    let mut activity = Sub::new(&h, "activity").await;
    assert_eq!(inbox.model.items.len(), 2);
    let notices = |mut c: Client| async move {
        c.ok("subscribe", json!({"topic":"notifications"})).await["seq"].clone()
    };
    let before = notices(h.client("armctl").await).await;
    let review = "proposals.preview_defer_suggestions";
    let apply = "proposals.defer_suggestions";
    let undo = "proposals.undo_defer";
    let request = |p: &Value| json!({"key":"focus","revision":p["revision"],"until":p["until"]});
    let open = app.ok(review, json!({})).await;
    app.ok("focus.start", json!({})).await;
    inbox.check(&h, "start Focus").await;
    assert_eq!(inbox.model.rest["focus"]["held"], 2);
    let held = app.ok(review, json!({})).await;
    let items = held["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["held"] == true));
    assert_eq!(app.err(apply, request(&open)).await["code"], "conflict");
    assert!(inbox.check(&h, "refusal").await.is_empty());
    let active = app.ok(apply, request(&held)).await;
    assert_eq!(active["items"], held["items"]);
    let pushes = inbox.check(&h, "defer").await;
    assert_eq!(changes(&pushes), ["removed", "removed", "summary"]);
    assert!(inbox.model.items.is_empty());
    assert!(inbox.model.rest["focus"].get("held").is_none());
    assert_eq!(activity.check(&h, "defer").await.len(), 2);
    assert_eq!(app.ok(apply, request(&held)).await, active);
    assert!(inbox.check(&h, "replay").await.is_empty());
    assert!(activity.check(&h, "replay").await.is_empty());
    let id = json!({"id":active["id"]});
    let undone = app.ok(undo, id.clone()).await;
    assert_eq!(undone["status"], "undone");
    let pushes = inbox.check(&h, "Undo").await;
    assert_eq!(changes(&pushes), ["row", "row", "summary"]);
    assert_eq!(inbox.model.rest["focus"]["held"], 2);
    activity.check(&h, "Undo").await;
    assert_eq!(app.ok(undo, id).await, undone);
    assert_eq!(app.ok(apply, request(&held)).await, undone);
    assert!(inbox.check(&h, "Undo replay").await.is_empty());
    assert!(activity.check(&h, "Undo replay").await.is_empty());
    assert!(work.check(&h, "whole review").await.is_empty());
    assert_eq!(notices(h.client("armctl").await).await, before);
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty());
    h.stop_now().await;
}
