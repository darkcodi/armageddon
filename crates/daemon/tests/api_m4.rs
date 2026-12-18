//! M4's methods through the socket (plan §3.3): each answer read by proto's own type, the
//! errors core gives, `dev.propose` only with `--dev`, Decide refused to any client but the app
//! with nothing changed, and a decision whose caller goes away carried all the same.
//!
//! The daemon is in-process, with `--dev`, and one URL bridge `b1` played by a fake that
//! answers its actions.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

#[path = "api_m4/autonomy.rs"]
mod autonomy;
mod common;
#[path = "api_m4/create.rs"]
mod create;
#[path = "api_m4/looked.rs"]
mod looked;
#[path = "api_m4/undo.rs"]
mod undo;
#[path = "api_m4/workstream.rs"]
mod workstream;

use armageddon_proto::local_api::autonomy::Autonomy;
use armageddon_proto::local_api::dev::Proposed;
use armageddon_proto::local_api::proposals::{
    GroupApproved, Proposal, ProposalBrief, ProposalPage, StateName, Watch,
};
use armageddon_proto::local_api::workstreams::{
    Commitment, Note, TimelinePage, Workstream, WorkstreamHead, WorkstreamList,
};
use armageddon_proto::local_api::{Empty, ProposalId};
use common::api::{Client, Harness, Options, until, url};
use common::fake::{ActionAnswer, Fake};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

struct Setup {
    h: Harness,
    app: Client,
    fake: Fake,
}

/// A daemon (with `--dev` when `dev`), and `b1`, a URL bridge that has said hello: test.echo,
/// and message.send, which has an autonomy level of its own.
async fn setup(dev: bool) -> Setup {
    setup_with(Options {
        dev,
        ..Options::default()
    })
    .await
}

async fn setup_with(options: Options) -> Setup {
    let h = Harness::start(options).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind": "message.send", "label": "Send", "payload_schema": null, "preconditions": []}),
    );
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    Setup { h, app, fake }
}

/// `value` read as `T`, as a client would.
fn read<T: DeserializeOwned>(what: &str, value: Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{what}: {e}: {value}"))
}

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

/// A test.echo proposed by `dev.propose`, key `key`, in a new workstream titled `title` or in
/// none.
async fn propose(app: &mut Client, key: &str, title: Option<&str>) -> ProposalId {
    propose_as(
        app,
        key,
        title,
        "test.echo",
        json!({"text": format!("echo {key}")}),
    )
    .await
}

/// A `kind` with `payload`, proposed by `dev.propose`.
async fn propose_as(
    app: &mut Client,
    key: &str,
    title: Option<&str>,
    kind: &str,
    payload: Value,
) -> ProposalId {
    let workstream = match title {
        Some(title) => json!({"target": "new", "title": title}),
        None => json!({"target": "none"}),
    };
    let proposed: Proposed = read(
        "dev.propose",
        app.ok(
            "dev.propose",
            json!({
                "key": key, "workstream": workstream, "bridge": "b1", "kind": kind,
                "payload": payload,
                "packet": {"why_now": "a test", "provenance": {"by": "dev"}, "prepared_at": now()}
            }),
        )
        .await,
    );
    assert!(proposed.created);
    proposed.proposal
}

async fn get(app: &mut Client, id: &ProposalId) -> Proposal {
    read(
        "proposals.get",
        app.ok("proposals.get", json!({"id": id})).await,
    )
}

/// What `proposals.approve` takes for `id` as it is now.
async fn approval(app: &mut Client, id: &ProposalId) -> Value {
    let proposal = get(app, id).await;
    let hash = proposal.payload_hash().unwrap().unwrap();
    let revision = match &proposal.brief.what {
        armageddon_proto::local_api::proposals::What::Action(a) => a.revision,
        armageddon_proto::local_api::proposals::What::Suggestion(_) => panic!("a suggestion"),
    };
    json!({"id": id, "revision": revision, "payload_hash": hash})
}

/// The hash of `payload` as `id`'s next revision, as the app computes it.
async fn hash_of(app: &mut Client, id: &ProposalId, payload: &Value) -> Value {
    let proposal = get(app, id).await;
    let preconditions = proposal.action.unwrap().preconditions;
    let hash =
        armageddon_proto::PayloadHash::of("test.echo", payload, preconditions.as_map()).unwrap();
    serde_json::to_value(hash).unwrap()
}

fn succeeded() -> ActionAnswer {
    ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "succeeded",
            "at": "2026-12-15T10:05:14Z", "receipt": null, "error": null
        }}),
    )
}

fn state(brief: &ProposalBrief) -> StateName {
    brief.state.name()
}

async fn until_state(app: &mut Client, id: &ProposalId, want: StateName) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let now = state(&get(app, id).await.brief);
        if now == want {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{id} stayed {now:?}, not {want:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn code(error: &Value) -> &str {
    error["code"].as_str().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_m4_method_answers_as_proto_reads_it_and_refuses_as_core_does() {
    let Setup {
        h: _h,
        mut app,
        fake,
    } = setup(true).await;
    let a = &mut app;
    // Read.
    let p1 = propose(a, "k1", Some("PAY-42")).await;
    let p2 = propose(a, "k2", None).await;
    let first = get(a, &p1).await;
    let ws = first.brief.workstream.clone().unwrap().id;
    let page: ProposalPage = read(
        "proposals.list",
        a.ok("proposals.list", json!({"filter": "needs_you"})).await,
    );
    let listed: Vec<&ProposalId> = page.rows.iter().map(|r| &r.id).collect();
    assert_eq!(listed, [&p2, &p1]);
    let list: WorkstreamList = read(
        "workstreams.list",
        a.ok("workstreams.list", json!({})).await,
    );
    assert!(list.workstreams.iter().any(|w| w.id == ws), "{list:?}");
    let _: Workstream = read(
        "workstreams.get",
        a.ok("workstreams.get", json!({"id": ws})).await,
    );
    let _: TimelinePage = read(
        "workstreams.timeline",
        a.ok("workstreams.timeline", json!({"id": ws})).await,
    );
    let _: Autonomy = read("autonomy.get", a.ok("autonomy.get", json!({})).await);
    // Operate.
    let _: Note = read(
        "workstreams.note",
        a.ok("workstreams.note", json!({"id": ws, "text": "Ask Marco"}))
            .await,
    );
    let _: Watch = read(
        "workstreams.watch",
        a.ok(
            "workstreams.watch",
            json!({"id": ws, "watch": {"subject": "slack:msg:D1:1.0", "kinds": []}}),
        )
        .await,
    );
    assert_eq!(
        a.err("workstreams.mark_looked", json!({"id": ws})).await["code"],
        "unknown_method"
    );
    let head: WorkstreamHead = read(
        "workstreams.set_state",
        a.ok("workstreams.set_state", json!({"id": ws, "state": "doing"}))
            .await,
    );
    assert_eq!(head.id, ws);
    let _: Commitment = read(
        "commitments.add",
        a.ok(
            "commitments.add",
            json!({"workstream": ws, "to": {"id": "U0DANA", "name": "dana"}, "text": "!123 merged"}),
        )
        .await,
    );
    let drafted: ProposalBrief = read(
        "proposals.save_draft",
        a.ok(
            "proposals.save_draft",
            json!({"id": p1, "base_revision": 1, "payload": {"text": "echo k1, edited"}}),
        )
        .await,
    );
    assert_eq!(drafted.id, p1);
    let later = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1)).to_string();
    let deferred: ProposalBrief = read(
        "proposals.defer",
        a.ok(
            "proposals.defer",
            json!({"id": p2, "until": {"on": "time", "at": later}}),
        )
        .await,
    );
    assert_eq!(state(&deferred), StateName::Deferred);
    let restored: ProposalBrief = read(
        "proposals.restore",
        a.ok("proposals.restore", json!({"id": p2})).await,
    );
    assert_eq!(state(&restored), StateName::Pending);
    let rejected: ProposalBrief = read(
        "proposals.reject",
        a.ok("proposals.reject", json!({"id": p2, "reason": "not now"}))
            .await,
    );
    assert_eq!(state(&rejected), StateName::Rejected);
    let p3 = propose(a, "k3", None).await;
    let dismissed: ProposalBrief = read(
        "proposals.dismiss",
        a.ok("proposals.dismiss", json!({"id": p3})).await,
    );
    assert_eq!(state(&dismissed), StateName::Dismissed);
    let _: Empty = read(
        "proposals.feedback",
        a.ok(
            "proposals.feedback",
            json!({"id": p3, "not_like_this": true, "text": "Too chatty."}),
        )
        .await,
    );
    // Decide: approve, edit and approve, approve a group, each sent by the bridge.
    for _ in 0..4 {
        fake.answer_post(succeeded());
    }
    let approve = approval(a, &p1).await;
    let approved: ProposalBrief = read(
        "proposals.approve",
        a.ok("proposals.approve", approve).await,
    );
    assert_eq!(approved.id, p1);
    until_state(a, &p1, StateName::Sent).await;
    let p4 = propose(a, "k4", None).await;
    let edited = json!({"text": "echo k4, edited"});
    let hash = hash_of(a, &p4, &edited).await;
    let edited: ProposalBrief = read(
        "proposals.edit_and_approve",
        a.ok(
            "proposals.edit_and_approve",
            json!({"id": p4, "base_revision": 1, "payload": edited, "payload_hash": hash}),
        )
        .await,
    );
    assert_eq!(edited.id, p4);
    until_state(a, &p4, StateName::Sent).await;
    let p5 = propose(a, "k5", None).await;
    let p6 = propose(a, "k6", None).await;
    let items = json!([approval(a, &p5).await, approval(a, &p6).await]);
    let _: GroupApproved = read(
        "proposals.approve_group",
        a.ok("proposals.approve_group", json!({"items": items}))
            .await,
    );
    until_state(a, &p5, StateName::Sent).await;
    until_state(a, &p6, StateName::Sent).await;
    // A countdown, then cancelled; the override set and removed.
    let set: Autonomy = read(
        "autonomy.apply",
        a.apply_autonomy(
            json!({"op": "set", "bridge": "b1", "kind": "message.send", "level": "countdown", "seconds": 600}),
        )
        .await,
    );
    let _ = set;
    let p7 = propose_as(
        a,
        "k7",
        None,
        "message.send",
        json!({"to": "slack:channel:C0123", "text": "hello"}),
    )
    .await;
    until_state(a, &p7, StateName::CountingDown).await;
    let cancelled: ProposalBrief = read(
        "proposals.cancel_countdown",
        a.ok("proposals.cancel_countdown", json!({"id": p7})).await,
    );
    assert_ne!(state(&cancelled), StateName::CountingDown);
    a.apply_autonomy(
        json!({"op": "set", "bridge": "b1", "kind": "message.send", "level": "ask", "scope": "dms"}),
    )
    .await;
    let _: Autonomy = read(
        "autonomy.apply",
        a.apply_autonomy(
            json!({"op": "remove", "bridge": "b1", "kind": "message.send", "scope": "dms"}),
        )
        .await,
    );
    // answer_unknown: only an unknown card takes it.
    let refused = a
        .err(
            "proposals.answer_unknown",
            json!({"id": p7, "posted": true}),
        )
        .await;
    assert_eq!(code(&refused), "conflict", "{refused}");

    // Errors: not_found, invalid_params at its path, conflict.
    let nobody = "prop_01JFP0000000000000000000ZZ";
    for (method, params) in [
        ("proposals.get", json!({"id": nobody})),
        ("proposals.reject", json!({"id": nobody})),
        (
            "workstreams.get",
            json!({"id": "ws_01JFW00000000000000000NONE"}),
        ),
    ] {
        let e = a.err(method, params).await;
        assert_eq!(code(&e), "not_found", "{method}: {e}");
    }
    let e = a
        .err("workstreams.note", json!({"id": ws, "text": ""}))
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    assert_eq!(e["path"], "text", "{e}");
    let p8 = propose(a, "k8", None).await;
    let mut stale = approval(a, &p8).await;
    stale["revision"] = json!(2);
    let e = a.err("proposals.approve", stale).await;
    assert_eq!(code(&e), "conflict", "{e}");
    // A payload the kind refuses, at its path under `payload`.
    let bad = json!({"text": 7});
    let hash = hash_of(a, &p8, &bad).await;
    let e = a
        .err(
            "proposals.edit_and_approve",
            json!({"id": p8, "base_revision": 1, "payload": bad, "payload_hash": hash}),
        )
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    assert!(e["path"].as_str().unwrap().starts_with("payload"), "{e}");
    // The app can request a recheck, but this daemon has no drafter.
    let e = a.err("proposals.recheck", json!({"id": p8})).await;
    assert_eq!(code(&e), "unavailable", "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_propose_is_served_only_with_dev() {
    let Setup { h: _h, mut app, .. } = setup(false).await;
    let e = app
        .err(
            "dev.propose",
            json!({
                "key": "k1", "workstream": {"target": "none"}, "bridge": "b1",
                "kind": "test.echo", "payload": {"text": "echo"},
                "packet": {"why_now": "a test", "provenance": {"by": "dev"}, "prepared_at": now()}
            }),
        )
        .await;
    assert_eq!(code(&e), "unknown_method", "{e}");
}

/// Everything a Decide method could change: every filter's proposals, autonomy, and the calls
/// the bridge was sent.
async fn everything(app: &mut Client, fake: &Fake) -> Value {
    let mut all = json!({});
    for filter in ["needs_you", "deferred", "hidden", "decided"] {
        all[filter] = app.ok("proposals.list", json!({"filter": filter})).await;
    }
    all["autonomy"] = app.ok("autonomy.get", json!({})).await;
    all["calls"] = json!(fake.action_calls());
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn each_decide_method_is_forbidden_to_armctl_and_changes_nothing() {
    let Setup {
        mut h,
        mut app,
        fake,
    } = setup(true).await;
    let p1 = propose(&mut app, "k1", None).await;
    let p2 = propose(&mut app, "k2", None).await;
    // The app is elsewhere now: no connection of this test may decide, as armctl's may not.
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut app = h.app().await;
    let approve = approval(&mut app, &p1).await;
    let approve2 = approval(&mut app, &p2).await;
    let before = everything(&mut app, &fake).await;
    let mut armctl = h.client("armctl").await;
    let edited = json!({"text": "edited"});
    let edited_hash = hash_of(&mut app, &p1, &edited).await;
    for (method, params) in [
        ("proposals.approve", approve.clone()),
        (
            "proposals.edit_and_approve",
            json!({"id": p1, "base_revision": 1, "payload": edited,
                   "payload_hash": edited_hash}),
        ),
        (
            "proposals.approve_group",
            json!({"items": [approve, approve2]}),
        ),
        (
            "proposals.answer_unknown",
            json!({"id": p1, "posted": true}),
        ),
        (
            "autonomy.apply",
            json!({"revision":before["autonomy"]["revision"],"change":{
                "op":"set","bridge":"b1","kind":"message.send","level":"auto","confirmed":true
            }}),
        ),
        (
            "autonomy.set",
            json!({"bridge": "b1", "kind": "message.send", "level": "auto", "confirmed": true}),
        ),
        (
            "autonomy.remove_override",
            json!({"bridge": "b1", "kind": "message.send", "scope": "dms"}),
        ),
    ] {
        let e = armctl.err(method, params).await;
        assert_eq!(code(&e), "forbidden", "{method}: {e}");
    }
    assert_eq!(everything(&mut app, &fake).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_whose_caller_goes_at_once_is_sent_once() {
    let Setup { h, mut app, fake } = setup(true).await;
    let p1 = propose(&mut app, "k1", None).await;
    let approve = approval(&mut app, &p1).await;
    fake.answer_post(succeeded());
    let mut gone = h.app().await;
    gone.send("proposals.approve", approve).await;
    drop(gone);
    until_state(&mut app, &p1, StateName::Sent).await;
    until("the bridge called once", async || {
        fake.action_calls().len() == 1
    })
    .await;
    let calls = fake.action_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].starts_with("POST "), "{calls:?}");
}

/// `dev.propose`'s params for `kind` on b1 with `payload`.
fn dev_params(key: &str, kind: &str, payload: Value) -> Value {
    json!({
        "key": key, "workstream": {"target": "none"}, "bridge": "b1", "kind": kind,
        "payload": payload,
        "packet": {"why_now": "a test", "provenance": {"by": "dev"}, "prepared_at": now()}
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_fields_are_checked_by_the_daemon_independently_of_the_store() {
    use armageddon_core::store::PayloadCheck;
    use armageddond::payload::Payloads;

    let setup = setup(true).await;
    let check = Payloads::new(setup.h.daemon().registry().links().clone());
    let bridge = "b1".try_into().unwrap();
    let kind = "change.comment".try_into().unwrap();
    let mut payload = json!({"change": "gitlab:mr:api!1", "text": "hi", "in_reply_to": null,
        "position": {"path": "lib.rs", "side": "new", "line": 1}});
    assert_eq!(check.check(&bridge, &kind, &payload), Ok(()));
    payload["position"]["hidden"] = Value::Null;
    let problems = check.check(&bridge, &kind, &payload).unwrap_err();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "payload.position.hidden");
}

/// The daemon's own `git.push` is no bridge's, and comes only from a Coder's fix: refused
/// whatever its payload, by the daemon's check and, before it, by the store, since no hello
/// can declare it.
#[tokio::test(flavor = "multi_thread")]
async fn git_push_comes_from_no_proposer_but_a_coders_fix() {
    use armageddon_core::store::PayloadCheck;
    use armageddond::payload::Payloads;

    let Setup { mut app, fake, h } = setup(true).await;
    let push: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/objects/push-preview.json"
    ))
    .unwrap();
    let payload = push["action"]["payload"].clone();
    let check = Payloads::new(h.daemon().registry().links().clone());
    let problems = check
        .check(
            &"b1".try_into().unwrap(),
            &"git.push".try_into().unwrap(),
            &payload,
        )
        .unwrap_err();
    assert_eq!(
        (problems[0].path.as_str(), problems[0].message.as_str()),
        ("kind", "git.push comes only from a Coder's fix")
    );
    let before = everything(&mut app, &fake).await;
    let e = app
        .err("dev.propose", dev_params("push", "git.push", payload))
        .await;
    assert_eq!(
        (code(&e), e["path"].as_str()),
        ("invalid_params", Some("kind")),
        "{e}"
    );
    assert_eq!(everything(&mut app, &fake).await, before);
    assert!(fake.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_fields_never_echo_a_malformed_standard_value() {
    let Setup {
        mut app,
        fake,
        h: _h,
    } = setup(true).await;
    let payload =
        json!({"to": "b1:channel:C1", "text": "hi", "text_format": "private-value".repeat(100)});
    let e = app
        .err("dev.propose", dev_params("format", "message.send", payload))
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    assert_eq!(e["path"], "payload.text_format");
    assert!(!e.to_string().contains("private-value"));
    assert!(e.to_string().len() < 512);
    assert!(fake.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_fields_are_checked_on_dev_propose_and_on_a_hashed_edit() {
    let Setup {
        mut app,
        fake,
        h: _h,
    } = setup(true).await;
    let before = everything(&mut app, &fake).await;
    for hidden in [json!(true), Value::Null] {
        let p = dev_params(
            "preview",
            "test.echo",
            json!({"text": "echo", "hidden": hidden}),
        );
        let e = app.err("dev.propose", p).await;
        assert_eq!(code(&e), "invalid_params", "{e}");
        assert_eq!(e["path"], "payload.hidden");
        assert_eq!(everything(&mut app, &fake).await, before);
    }
    let id = propose(&mut app, "preview", None).await;
    let before = everything(&mut app, &fake).await;
    let payload = json!({"text": "edited", "recipient": "private-value"});
    let hash = hash_of(&mut app, &id, &payload).await;
    let e = app
        .err(
            "proposals.edit_and_approve",
            json!({
                "id": id, "base_revision": 1, "payload": payload, "payload_hash": hash
            }),
        )
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    assert_eq!(e["path"], "payload.recipient");
    assert!(!e.to_string().contains("private-value"));
    assert_eq!(everything(&mut app, &fake).await, before);
    assert!(fake.action_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_vendor_payload_is_checked_by_the_schema_its_bridge_said_hello_with() {
    let mut h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["action_kinds"].as_array_mut().unwrap().push(json!({
        "kind": "x.b1.pin", "label": "Pin", "preconditions": [],
        "payload_schema": {"type": "object", "required": ["n"],
                           "properties": {"n": {"type": "integer"}}}
    }));
    hello["action_kinds"].as_array_mut().unwrap().push(json!({
        "kind": "x.b1.list", "label": "List", "preconditions": [],
        "payload_schema": {"type": "array", "items": {"type": "integer"}}
    }));
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");

    let payload = json!({"n": 1, "other": {"position": {"extra": null}}});
    let proposed: Proposed = read(
        "dev.propose",
        app.ok("dev.propose", dev_params("v1", "x.b1.pin", payload.clone()))
            .await,
    );
    assert!(proposed.created);
    assert_eq!(
        get(&mut app, &proposed.proposal)
            .await
            .action
            .unwrap()
            .payload,
        payload
    );
    fake.answer_post(succeeded());
    let params = approval(&mut app, &proposed.proposal).await;
    app.ok("proposals.approve", params).await;
    until_state(&mut app, &proposed.proposal, StateName::Sent).await;
    let sent: Value = serde_json::from_slice(&fake.action_bodies()[0]).unwrap();
    assert_eq!(sent["payload"], payload);
    let e = app
        .err(
            "dev.propose",
            dev_params("v2", "x.b1.pin", json!({"n": "one"})),
        )
        .await;
    // At the field's path; the problem's message without the place, quoting the caller's own
    // value.
    assert_eq!(
        (
            code(&e),
            e["problems"][0]["path"].as_str(),
            e["problems"][0]["message"].as_str()
        ),
        (
            "invalid_params",
            Some("payload.n"),
            Some(r#""one" is not of type "integer""#)
        ),
        "{e}"
    );
    // A problem at the payload itself is at `payload`.
    let e = app
        .err("dev.propose", dev_params("v2", "x.b1.pin", json!({})))
        .await;
    assert_eq!(
        (
            code(&e),
            e["problems"][0]["path"].as_str(),
            e["problems"][0]["message"].as_str()
        ),
        (
            "invalid_params",
            Some("payload"),
            Some(r#""n" is a required property"#)
        ),
        "{e}"
    );
    // An array's item is at its index.
    let e = app
        .err("dev.propose", dev_params("v2", "x.b1.list", json!(["one"])))
        .await;
    assert_eq!(
        (
            code(&e),
            e["problems"][0]["path"].as_str(),
            e["problems"][0]["message"].as_str()
        ),
        (
            "invalid_params",
            Some("payload[0]"),
            Some(r#""one" is not of type "integer""#)
        ),
        "{e}"
    );
    let e = app
        .err("dev.propose", dev_params("v3", "x.b1.other", json!({})))
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    assert_eq!(e["path"], "kind", "{e}");

    // Started again, b1's hello on record is restored with its schemas: still checked.
    h.restart().await;
    let mut app = h.app().await;
    let e = app
        .err(
            "dev.propose",
            dev_params("v4", "x.b1.pin", json!({"n": "one"})),
        )
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    let proposed: Proposed = read(
        "dev.propose",
        app.ok("dev.propose", dev_params("v5", "x.b1.pin", json!({"n": 2})))
            .await,
    );
    assert!(proposed.created);

    // Moving b1 retires the declaration itself. Even after restart the kind
    // is unavailable until a fresh hello at the new address.
    let fake2 = Fake::start().await;
    app.ok("bridges.update", url("b1", "B1", &fake2.url)).await;
    h.restart().await;
    let mut app = h.app().await;
    let e = app
        .err("dev.propose", dev_params("v6", "x.b1.pin", json!({"n": 1})))
        .await;
    assert_eq!(code(&e), "invalid_params", "{e}");
    assert_eq!(e["path"], "kind", "{e}");
    assert_eq!(
        e["message"], "b1 doesn't declare x.b1.pin in its hello",
        "{e}"
    );
    hello["base_url"] = json!(fake2.url);
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    let proposed: Proposed = read(
        "dev.propose",
        app.ok("dev.propose", dev_params("v7", "x.b1.pin", json!({"n": 3})))
            .await,
    );
    assert!(proposed.created);
}
