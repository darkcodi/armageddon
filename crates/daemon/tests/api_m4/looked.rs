//! Mark seen acknowledges only the event revisions displayed on that workstream.

use super::*;
use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::workstreams::ShownEvent;
use armageddond::timer::ManualTimer;
use std::sync::Arc;

const MARK: &str = "workstreams.mark_shown";
const LINK: &str = "jira:issue:PAY-42";

async fn linked(app: &mut Client) -> WorkstreamId {
    let mut params = dev_params("linked", "test.echo", json!({"text":"pending"}));
    params["workstream"] = json!({"target":"new","title":"PAY-42","links":[LINK]});
    let p: Proposed = read("dev.propose", app.ok("dev.propose", params).await);
    get(app, &p.proposal).await.brief.workstream.unwrap().id
}

async fn arrive(h: &Harness, range: std::ops::Range<u32>, edited: bool) {
    let mut batch = common::events(range);
    for row in batch["events"].as_array_mut().unwrap() {
        row["refs"] = json!([LINK]);
        if edited {
            row["text"] = json!("changed");
        }
    }
    let (status, body) = h.push("b1", "/v1/events", &batch).await;
    assert_eq!(status, 200, "{body}");
}

async fn page(c: &mut Client, id: &WorkstreamId) -> Workstream {
    read(
        "workstreams.get",
        c.ok("workstreams.get", json!({"id":id})).await,
    )
}

fn rows(page: &Workstream) -> Vec<ShownEvent> {
    page.since_looked.iter().map(ShownEvent::from).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn mark_shown_keeps_omitted_and_later_arrivals_across_competing_reads_and_restart() {
    let Setup {
        mut h,
        mut app,
        fake,
    } = setup(true).await;
    let id = linked(&mut app).await;
    arrive(&h, 1..22, false).await;
    let first = page(&mut app, &id).await;
    let shown = rows(&first);
    assert_eq!((shown.len(), first.since_looked_more), (20, 1));
    let mut cli = h.client("armctl").await;
    let second = rows(&page(&mut cli, &id).await);
    assert_eq!(shown, second);

    arrive(&h, 22..23, false).await;
    let before = page(&mut app, &id).await;
    let timeline = app.ok("workstreams.timeline", json!({"id":id})).await;
    let all = json!({"id":id,"shown":shown});
    let one = json!({"id":id,"shown":[second[0]]});
    let (a, b) = tokio::join!(app.ok(MARK, all.clone()), cli.ok(MARK, one));
    assert_eq!((a, b), (json!({}), json!({})));
    let after = page(&mut cli, &id).await;
    assert_eq!(after.head, before.head);
    assert_eq!(after.decisions, before.decisions);
    assert_eq!(after.since_looked_more, 0);
    let left = rows(&after);
    assert_eq!(left.len(), 2);
    assert!(left.iter().all(|row| !shown.contains(row)));
    assert!(
        left.iter()
            .any(|row| row.id.as_str() == "slack:msg:D1:22.0")
    );
    assert_eq!(
        app.ok("workstreams.timeline", json!({"id":id})).await,
        timeline
    );
    assert!(fake.action_calls().is_empty());

    drop((app, cli));
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut cli = Client::connect(&h.socket).await;
    assert_eq!(cli.err(MARK, json!({})).await["code"], "hello_required");
    assert_eq!(
        cli.hello("armctl").await["result"]["capabilities"],
        json!(["read", "operate"])
    );
    let _: Empty = read(MARK, cli.ok(MARK, all).await);
    let replay = page(&mut cli, &id).await;
    assert_eq!(replay.looked_at, after.looked_at);
    assert_eq!(rows(&replay), left);
    cli.ok(MARK, json!({"id":id,"shown":[left[0]]})).await;
    assert_eq!(rows(&page(&mut cli, &id).await), left[1..]);
    h.stop_now().await;
}

#[tokio::test]
async fn mark_shown_conflicts_as_a_whole_on_an_unlinked_row_or_an_edit() {
    let Setup {
        h,
        mut app,
        fake: _fake,
    } = setup(true).await;
    let id = linked(&mut app).await;
    arrive(&h, 1..3, false).await;
    let original = rows(&page(&mut app, &id).await);
    assert_eq!(original.len(), 2);
    let missing = json!({"id":"ws_00000000000000000000000000","shown":original});
    assert_eq!(app.err(MARK, missing).await["code"], "not_found");
    assert_eq!(
        h.push("b1", "/v1/events", &common::events(3..4)).await.0,
        200
    );
    let mut unlinked = original[1].clone();
    unlinked.id = "slack:msg:D1:3.0".try_into().unwrap();
    let mixed = json!({"id":id,"shown":[original[0],unlinked]});
    assert_eq!(app.err(MARK, mixed).await["code"], "conflict");
    assert_eq!(rows(&page(&mut app, &id).await), original);

    let stale = json!({"id":id,"shown":original});
    let mut cli = h.client("armctl").await;
    let seen = json!({"id":id,"shown":[original[0]]});
    cli.ok(MARK, seen.clone()).await;
    // Both revisions change. Only the link still unread remains an arrival.
    arrive(&h, 1..3, true).await;
    arrive(&h, 4..5, false).await;
    let current = page(&mut app, &id).await;
    let fresh = rows(&current);
    assert_eq!(fresh.len(), 2);
    assert!(
        fresh
            .iter()
            .any(|r| r.id == original[1].id && r.revision == 2)
    );
    assert_eq!(app.err(MARK, stale).await["code"], "conflict");
    assert_eq!(app.err(MARK, seen).await["code"], "conflict");
    let new = fresh.iter().find(|r| r.revision == 1).unwrap();
    assert_eq!(
        app.err(MARK, json!({"id":id,"shown":[new,original[1]]}))
            .await["code"],
        "conflict"
    );
    assert_eq!(page(&mut app, &id).await, current);
}

#[tokio::test]
async fn mark_shown_counts_an_explicit_app_click_only_and_checks_bounds_before_any_mark() {
    let at: jiff::Timestamp = "2026-12-15T11:00:00Z".parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at));
    let Setup {
        h,
        mut app,
        fake: _fake,
    } = setup_with(Options {
        dev: true,
        timer: timer.clone(),
        ..Options::default()
    })
    .await;
    let id = linked(&mut app).await;
    arrive(&h, 1..3, false).await;
    let db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    let last = || {
        db.query_row("SELECT max(at) FROM app_actions", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let previous = last();
    timer.set(at + jiff::SignedDuration::from_secs(1));
    let before = page(&mut app, &id).await;
    let shown = rows(&before);
    assert_eq!(shown.len(), 2);
    let mut zero = shown[1].clone();
    zero.revision = 0;
    let mut duplicate = shown[0].clone();
    duplicate.revision += 1;
    for (bad, path) in [
        (json!([]), "shown"),
        (json!([shown[0], duplicate]), "shown[1]"),
        (json!([shown[0], zero]), "shown[1].revision"),
        (json!(vec![&shown[0]; 21]), "shown"),
    ] {
        let error = app.err(MARK, json!({"id":id,"shown":bad})).await;
        assert_eq!(error["code"], "invalid_params", "{error}");
        assert_eq!(error["path"], path, "{error}");
    }
    assert_eq!(
        app.err("workstreams.mark_looked", json!({"id":id})).await["code"],
        "unknown_method"
    );
    assert_eq!(page(&mut app, &id).await, before);
    let mut cli = h.client("armctl").await;
    cli.ok(MARK, json!({"id":id,"shown":[shown[0]]})).await;
    assert_eq!(last(), previous);
    assert_eq!(rows(&page(&mut app, &id).await), shown[1..]);
    let click = at + jiff::SignedDuration::from_secs(2);
    timer.set(click);
    let _: Empty = read(
        MARK,
        app.ok(MARK, json!({"id":id,"shown":[shown[1]]})).await,
    );
    assert_eq!(i128::from(last()), click.as_nanosecond());
    assert!(page(&mut app, &id).await.since_looked.is_empty());
}
