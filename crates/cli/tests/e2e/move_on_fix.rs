//! A passing pipeline on a pair of explicitly selected subjects. The control
//! supplies the reads itself. The scripted host must make them on its own.

use std::{sync::Arc, time::Duration};

use armageddon_bridge::testing::FakeClock;
use armageddon_core::{
    move_on_fix::Fix,
    store::{FixLink, RequestState},
};
use armageddon_mock::Scenario;
use armageddon_proto::{
    BridgeId, Ref, RequestCall, RequestId, RequestOutcome,
    local_api::{
        Workstream, WorkstreamHead, WorkstreamState, events::FoundEvent, proposals::ContextObject,
        search::SearchHits, workstreams::WorkstreamLink,
    },
    requests::RequestStatus,
};
use armageddond::timer::ManualTimer;
use serde_json::{Value, json};

use crate::harness::{Api, E2e};
use crate::private_mock::{PrivateMock, read_db, start};
use crate::requests;

mod approval;
mod scripted;

const CHANGE: &str = "gitlab:mr:pay/api!123";
const UPDATE: &str = "gitlab:note:pay/api!123:88177";
const PIPELINE: &str = "gitlab:pipeline:pay/api#5531";
const HEAD: &str = "9f2e1b7c4d8a0e3f6b1c5d9a2e7f4b0c8d3a6e15";
const TICKET: &str = "jira:issue:PAY-42";

fn gitlab_story() -> Scenario {
    // Leave the opening and head observation in history. Move just the
    // passing pipeline past registration so the links can precede it.
    let story = include_str!("../../../../fixtures/scenarios/gitlab.toml");
    let original = format!("at = \"08:58\"\nsubject = \"{PIPELINE}\"");
    assert_eq!(story.matches(&original).count(), 1);
    Scenario::parse(&story.replace(&original, &original.replace("08:58", "11:25"))).unwrap()
}

async fn select(api: &mut Api, bridge: &str, target: &str) -> WorkstreamLink {
    let hits: SearchHits = serde_json::from_value(
        api.ok("search.query", json!({"text":target,"section":"refs"}))
            .await,
    )
    .unwrap();
    let mut exact = hits
        .refs
        .iter()
        .filter(|hit| hit.bridge.as_str() == bridge && hit.r#ref.as_str() == target);
    let link = exact
        .next()
        .expect("the exact local subject")
        .workstream_link()
        .unwrap();
    assert!(exact.next().is_none());
    link
}

async fn connect(api: &mut Api) -> WorkstreamHead {
    let mr = select(api, "gitlab", CHANGE).await;
    let issue = select(api, "jira", TICKET).await;
    let head: WorkstreamHead = serde_json::from_value(
        api.ok(
            "workstreams.create",
            json!({
                "key":"move-pay42","title":"PAY-42 Refund rounding","links":[issue,mr]
            }),
        )
        .await,
    )
    .unwrap();
    let page: Workstream =
        serde_json::from_value(api.ok("workstreams.get", json!({"id":head.id})).await).unwrap();
    assert_eq!(page.head.id, head.id);
    assert_eq!(page.head.state, WorkstreamState::Next);
    assert_eq!(page.links.len(), 2);
    for chosen in [issue, mr] {
        assert!(
            page.links
                .iter()
                .any(|chip| chip.bridge == chosen.bridge && chip.r#ref == chosen.r#ref)
        );
    }
    head
}

async fn event(api: &mut Api, id: &str) -> FoundEvent {
    serde_json::from_value(
        api.ok(
            "events.get",
            json!({"bridge":"gitlab","id":id,"revision":1}),
        )
        .await,
    )
    .unwrap()
}

async fn object(e: &E2e, mock: &PrivateMock, bridge: &BridgeId, target: &Ref) -> ContextObject {
    let params = json!({"ref":target});
    let id = e
        .running()
        .registry()
        .links()
        .request(
            bridge,
            "object".try_into().unwrap(),
            params.as_object().unwrap().clone(),
            e.timer.now() + jiff::SignedDuration::from_mins(1),
        )
        .await
        .unwrap();
    receipt(e, mock, bridge, target, &id).await
}

fn object_call(mock: &PrivateMock, bridge: &BridgeId, target: &Ref) -> RequestCall {
    let calls = mock.calls.of("POST", "/v1/requests");
    let [call] = calls.as_slice() else {
        panic!("expected one object read on {bridge}")
    };
    let wire: RequestCall = serde_json::from_value(call.json()).unwrap();
    assert_eq!(wire.kind.as_str(), "object");
    assert_eq!(json!(wire.params), json!({"ref":target}));
    wire
}

async fn receipt(
    e: &E2e,
    mock: &PrivateMock,
    bridge: &BridgeId,
    target: &Ref,
    id: &RequestId,
) -> ContextObject {
    let stored = requests::finished(e, id).await;
    assert_eq!(stored.id, *id);
    assert_eq!(stored.bridge, *bridge);
    assert_eq!(stored.state, RequestState::Completed);
    let wire = object_call(mock, bridge, target);
    assert_eq!(wire.request_id, *id);
    assert_eq!(stored.kind, wire.kind);
    assert_eq!(stored.params, wire.params);
    assert_eq!(stored.deadline, wire.deadline);
    let pushes = mock.pushes.of("POST", "/v1/outcomes");
    let [push] = pushes.as_slice() else {
        panic!("expected one outcome on {bridge}")
    };
    let [receipt] =
        serde_json::from_value::<[RequestOutcome; 1]>(push.json()["outcomes"].clone()).unwrap();
    assert_eq!(receipt.request_id, *id);
    assert_eq!(receipt.status, RequestStatus::Completed);
    assert_eq!(receipt.events, 0);
    let timely = stored.created_at..stored.deadline;
    assert!(
        timely.contains(&receipt.at),
        "bridge outcome outside {timely:?}"
    );
    assert!(
        timely.contains(&stored.finished_at.unwrap()),
        "daemon receipt outside {timely:?}"
    );
    let accepted = stored.outcome.unwrap();
    assert_eq!(accepted.at, receipt.at);
    assert_eq!(
        accepted.result.as_ref(),
        Some(receipt.result.as_ref().unwrap().as_value())
    );
    let object = receipt
        .result_as::<armageddon_proto::requests::ObjectResult>()
        .unwrap()
        .unwrap();
    assert_eq!(object.r#ref, *target);
    ContextObject {
        bridge: bridge.clone(),
        fetched_at: receipt.at,
        object,
    }
}

async fn register(
    e: &E2e,
    api: &mut Api,
    clock: &FakeClock,
    story: Scenario,
) -> (PrivateMock, PrivateMock) {
    let gitlab = start(e, api, clock.clone(), "gitlab", story).await;
    let jira = start(
        e,
        api,
        clock.clone(),
        "jira",
        Scenario::named("jira").unwrap(),
    )
    .await;
    (gitlab, jira)
}

async fn fresh_pipeline(
    e: &E2e,
    api: &mut Api,
    timer: &ManualTimer,
    clock: &FakeClock,
) -> (FoundEvent, FoundEvent, i64, FixLink) {
    let opened = event(api, CHANGE).await;
    let update = event(api, UPDATE).await;
    assert_eq!(opened.event.kind.as_str(), "change.opened");
    assert_eq!(
        opened.event.occurred_at,
        "2026-12-14T17:40:00Z".parse().unwrap()
    );
    assert_eq!(update.event.kind.as_str(), "change.updated");
    assert_eq!(update.event.subject.as_str(), CHANGE);
    assert_eq!(
        update.event.occurred_at,
        "2026-12-15T08:20:00Z".parse().unwrap()
    );
    assert_eq!(
        update
            .event
            .fields
            .change()
            .unwrap()
            .head_sha
            .unwrap()
            .as_str(),
        HEAD
    );
    let head = connect(api).await;
    let before = api
        .call(
            "events.get",
            json!({"bridge":"gitlab","id":PIPELINE,"revision":1}),
        )
        .await;
    assert_eq!(
        before["error"]["code"], "not_found",
        "the pipeline must follow both selections"
    );
    let step = Duration::from_secs(121);
    timer.advance(step);
    clock.advance(step);
    e.until("coverage", "scheduled pipeline #5531", async |api| {
        api.call(
            "events.get",
            json!({"bridge":"gitlab","id":PIPELINE,"revision":1}),
        )
        .await
        .get("result")
        .map(|_| ())
    })
    .await;
    let passed = event(api, PIPELINE).await;
    assert!(passed.event.scan_id.is_some() && passed.event.request_id.is_none());
    assert_eq!(
        passed.event.occurred_at,
        "2026-12-15T11:25:00Z".parse().unwrap()
    );
    let store = e.running().store();
    let events = store.call(|s| s.events_after(0, 500)).await.unwrap();
    let intake = |found: &FoundEvent| {
        events
            .iter()
            .find(|row| row.event.bridge == found.bridge && row.event.event.id == found.event.id)
            .unwrap()
    };
    assert!(intake(&opened).history && intake(&update).history);
    let update_seq = intake(&update).seq;
    assert!(
        store
            .call(move |s| s.linked_fix(update_seq))
            .await
            .unwrap()
            .is_none()
    );
    let pipeline = intake(&passed);
    assert!(!pipeline.history);
    assert_eq!(pipeline.event.event, passed.event);
    let seq = pipeline.seq;
    let link = store
        .call(move |s| s.linked_fix(seq))
        .await
        .unwrap()
        .expect("linked fix");
    assert_eq!(
        link,
        FixLink {
            workstream: head.id,
            gitlab: "gitlab".try_into().unwrap(),
            change: CHANGE.try_into().unwrap(),
            head: HEAD.try_into().unwrap(),
            jira: "jira".try_into().unwrap(),
            ticket: TICKET.try_into().unwrap(),
        }
    );
    (opened, passed, seq, link)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_linked_pipeline_prepares_only_the_pay_42_move() {
    let story = gitlab_story();
    let at = story.now();
    let timer = Arc::new(ManualTimer::new(at.as_jiff()));
    let clock = FakeClock::manual_at(at);
    let mut e = E2e::start_on(timer.clone()).await;
    let mut api = e.api().await;
    let (gitlab, jira) = register(&e, &mut api, &clock, story).await;
    let (opened, passed, seq, link) = fresh_pipeline(&e, &mut api, &timer, &clock).await;
    let store = e.running().store();
    let hellos = store.call(|s| s.hellos()).await.unwrap();
    let hello = |id: &BridgeId| &hellos.iter().find(|h| &h.bridge == id).unwrap().hello;
    let fix = Fix::select(&opened, &passed, hello(&link.gitlab)).unwrap();
    assert_eq!(fix.head(), &link.head);
    assert_eq!(fix.change(), &link.change);
    assert_eq!(fix.ticket(), &link.ticket);
    assert!(gitlab.calls.of("POST", "/v1/requests").is_empty());
    let mr = object(&e, &gitlab, &link.gitlab, &link.change).await;
    let change = mr.object.fields.change().unwrap();
    assert_eq!(change.head_sha.unwrap().as_str(), HEAD);
    assert_eq!(
        change.source_branch.unwrap().as_str(),
        "fix/refund-rounding"
    );
    assert_eq!(change.author.unwrap().as_str(), "zzz");
    assert!(fix.current(&mr));
    assert!(jira.calls.of("POST", "/v1/requests").is_empty());
    let issue = object(&e, &jira, &link.jira, &link.ticket).await;
    let ticket = issue.object.fields.ticket().unwrap();
    assert_eq!(ticket.assignee.unwrap().as_str(), "zed");
    assert_eq!(ticket.status.unwrap().as_str(), "In Progress");
    assert_eq!(
        store
            .call(move |s| s.linked_fix(seq))
            .await
            .unwrap()
            .as_ref(),
        Some(&link)
    );
    let draft = fix
        .draft(&mr, hello(&link.jira), &issue, e.timer.now().into())
        .unwrap();
    let card: Value =
        serde_json::from_str(include_str!("../../../../fixtures/cards/move-pay42.json")).unwrap();
    assert_eq!(json!(draft.transition), card["payload"]);
    assert_eq!(json!(draft.packet.provenance), card["packet"]["provenance"]);
    assert_eq!(draft.packet.why_now, "The pipeline passed for pay/api!123");
    assert_eq!(draft.objects.len(), 2);
    assert_eq!(
        json!(draft.objects[0].object),
        json!({"ref":TICKET,"fields":{"status":"In Progress"}})
    );
    assert_eq!(
        json!(draft.objects[1].object),
        json!({"ref":CHANGE,"fields":{"state":"opened","head_sha":HEAD,"pipeline_status":"success"}})
    );
    no_actions(&e);
    for mock in [gitlab, jira] {
        assert_eq!(mock.calls.of("POST", "/v1/requests").len(), 1);
        assert!(mock.calls.of("POST", "/v1/actions").is_empty());
        mock.bridge.stop(Duration::from_secs(5)).await;
    }
    e.stop().await;
}

// History can create local suggestions. No action proposal may exist.
fn no_actions(e: &E2e) {
    assert_eq!(
        read_db(e)
            .query_row(
                "SELECT count(*) FROM proposals WHERE kind IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}
