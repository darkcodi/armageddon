//! The palette creates a local workstream. A lost answer can be retried by key.

use super::*;
use armageddon_proto::local_api::workstreams::{Priority, WorkstreamState};

const CREATE: &str = "workstreams.create";

async fn list(c: &mut Client) -> Vec<WorkstreamHead> {
    let page: WorkstreamList = read(
        "workstreams.list",
        c.ok("workstreams.list", json!({})).await,
    );
    assert_eq!(page.more, 0);
    page.workstreams
}

#[tokio::test]
async fn create_needs_hello_and_operate_but_neither_decide_nor_a_bridge() {
    let mut h = Harness::start(Options {
        app: Some("/nowhere/armageddon".into()),
        ..Options::default()
    })
    .await;
    let mut cli = Client::connect(&h.socket).await;
    let params = json!({"key":"create-1","title":"  Plan release  ","goal":"   "});
    assert_eq!(
        cli.err(CREATE, params.clone()).await["code"],
        "hello_required"
    );
    assert_eq!(
        cli.hello("armctl").await["result"]["capabilities"],
        json!(["read", "operate"])
    );
    for (bad, path) in [
        (json!({"title":"Plan release"}), "key"),
        (json!({"key":"create-1","title":"   "}), "title"),
        (
            json!({"key":"create-1","title":"Plan release","links":[{"bridge":"b1","ref":"jira:ticket:PAY-57"}]}),
            "links[0].revision",
        ),
    ] {
        let error = cli.err(CREATE, bad).await;
        assert_eq!(error["code"], "invalid_params", "{error}");
        assert_eq!(error["path"], path, "{error}");
    }
    assert!(list(&mut cli).await.is_empty());

    let normalized =
        json!({"key":"create-1","title":"Plan release","priority":"normal","links":[]});
    let mut other = h.client("armctl").await;
    let (a, b) = tokio::join!(cli.ok(CREATE, params.clone()), other.ok(CREATE, normalized));
    assert_eq!(a, b);
    let head: WorkstreamHead = read(CREATE, a);
    assert_eq!(head.title, "Plan release");
    assert_eq!(head.state, WorkstreamState::Next);
    assert_eq!(head.priority, Some(Priority::Normal));
    assert_eq!(head.needs_you, 0);
    assert_eq!(list(&mut cli).await, std::slice::from_ref(&head));
    let id = json!({"id":head.id});
    let page: Workstream = read(
        "workstreams.get",
        cli.ok("workstreams.get", id.clone()).await,
    );
    assert_eq!(page.head, head);
    assert!(page.goal.is_none() && page.links.is_empty() && page.decisions.is_empty());

    let current = cli
        .ok(
            "workstreams.set_state",
            json!({"id":head.id,"state":"doing"}),
        )
        .await;
    assert_eq!(current["state"], "doing");
    drop((cli, other));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    let before = cli.ok("workstreams.timeline", id.clone()).await;
    assert_eq!(cli.ok(CREATE, params.clone()).await, current);
    let mut changed = params;
    changed["goal"] = json!("Different goal");
    assert_eq!(cli.err(CREATE, changed).await["code"], "conflict");
    assert_eq!(cli.ok("workstreams.timeline", id).await, before);
    assert_eq!(
        list(&mut cli).await,
        [read::<WorkstreamHead>(CREATE, current)]
    );
    h.stop_now().await;
}

#[tokio::test]
async fn create_checks_the_selected_local_revision_and_returns_the_published_head() {
    let Setup { h, mut app, fake } = setup(false).await;
    let mut event = common::event(1);
    event["subject_title"] = json!("Release checklist");
    // A real loopback address with no server. Any attempt to follow the
    // pasted URL would leave a connection waiting here.
    let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    target.set_nonblocking(true).unwrap();
    let url = format!(
        "http://{}/{}",
        target.local_addr().unwrap(),
        "ticket".repeat(40)
    );
    event["url"] = json!(url);
    let push = |event: &Value| json!({"events":[event]});
    assert_eq!(h.push("b1", "/v1/events", &push(&event)).await.0, 200);
    let link = app.select_link(&url).await;
    assert_eq!(link.bridge.as_str(), "b1");
    assert_eq!(link.r#ref.as_str(), "slack:msg:D1:1.0");
    let mut params = json!({"key":"create-linked","title":"Release","goal":"  Check QA\nShip  ","priority":"high","links":[link]});
    event["subject_title"] = json!("Updated checklist");
    assert_eq!(h.push("b1", "/v1/events", &push(&event)).await.0, 200);
    let fresh = app.select_link(&url).await;
    assert_ne!(link.revision, fresh.revision);
    assert!(list(&mut app).await.is_empty());
    assert_eq!(app.err(CREATE, params.clone()).await["code"], "conflict");
    assert!(list(&mut app).await.is_empty());
    params["links"] = json!([fresh]);
    let head: WorkstreamHead = read(CREATE, app.ok(CREATE, params.clone()).await);
    let page: Workstream = read(
        "workstreams.get",
        app.ok("workstreams.get", json!({"id":head.id})).await,
    );
    assert_eq!(page.head, head);
    assert_eq!(page.head.priority, Some(Priority::High));
    assert_eq!(page.goal.as_deref(), Some("Check QA\nShip"));
    assert!(page.decisions.is_empty());
    let [chip] = page.links.as_slice() else {
        panic!("{page:?}")
    };
    assert_eq!(chip.bridge, fresh.bridge);
    assert_eq!(chip.r#ref, fresh.r#ref);
    assert_eq!(chip.url.as_ref().unwrap().as_str(), url);
    assert_eq!(list(&mut app).await, std::slice::from_ref(&head));
    params["links"] = json!([]);
    assert_eq!(app.err(CREATE, params).await["code"], "conflict");
    assert_eq!(list(&mut app).await, [head]);
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty());
    assert_eq!(
        target.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    h.stop_now().await;
}
