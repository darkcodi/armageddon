//! Dana asks about PAY-42 in Sam's thread. Only the reply that comes back
//! through Slack's scheduled scan can become a promise.

use super::{Config, MESSAGE, TEXT, THREAD, drivers, scripted};
use crate::harness::{Api, E2e, free_port, history_played, register_url_at};
use crate::{m4, relay::Relay};
use armageddon_bridge::sdk::{Env, Log, Running, Sdk, Token};
use armageddon_bridge::testing::FakeClock;
use armageddon_core::store::LedgerEntry;
use armageddon_mock::{Mock, Scenario, executions};
use armageddon_proto::local_api::{
    WorkstreamId,
    briefings::Briefing,
    events::FoundEvent,
    proposals::{AgentRole, Approver, ConfirmedBy, Proposal, ProposalState},
    workstreams::{TimelineItem, Workstream, WorkstreamState},
};
use armageddond::timer::ManualTimer;
use jiff::{civil::date, tz::TimeZone};
use serde_json::json;
use std::{sync::Arc, time::Duration};

const WORDS: &str = "I'll review the PAY-42 rounding fix by Wednesday.";
const STATE: &str = "url-bridges/slack";

async fn slack(e: &E2e, app: &mut Api, clock: FakeClock) -> (Running, Relay) {
    let port = free_port();
    let calls = Relay::start(port);
    let token = register_url_at(app, "slack", calls.port).await;
    let pushes = Relay::start(e.running().local_addr().port());
    pushes.rewrite(
        &format!("http://127.0.0.1:{port}"),
        &format!("http://127.0.0.1:{}", calls.port),
    );
    let env = Env {
        daemon: format!("http://127.0.0.1:{}", pushes.port)
            .as_str()
            .try_into()
            .unwrap(),
        bridge_id: "slack".try_into().unwrap(),
        token: Token::new(&token).unwrap(),
        state_dir: e.path(STATE),
        port,
    };
    std::fs::create_dir_all(&env.state_dir).unwrap();
    let bridge = Sdk::new(Mock::new(Scenario::named("slack").unwrap()), env)
        .clock(clock)
        .log(Log::to(|_, _| {}))
        .start()
        .await
        .unwrap();
    e.until("coverage", "Slack history", async |api| {
        history_played(api, "slack").await.then_some(())
    })
    .await;
    (bridge, calls)
}

async fn event(app: &mut Api, id: &str) -> FoundEvent {
    let found: FoundEvent = serde_json::from_value(
        app.ok("events.get", json!({"bridge":"slack","id":id,"revision":1}))
            .await,
    )
    .unwrap();
    assert_eq!(found.bridge.as_str(), "slack");
    assert_eq!(found.event.id.as_str(), id);
    assert_eq!(found.revision, 1);
    found
}

async fn stream(app: &mut Api, id: &WorkstreamId) -> Workstream {
    let page: Workstream =
        serde_json::from_value(app.ok("workstreams.get", json!({"id":id})).await).unwrap();
    assert_eq!(&page.head.id, id);
    assert!(!matches!(
        page.head.state,
        WorkstreamState::Archived | WorkstreamState::Done
    ));
    assert_eq!(page.commitments_more, 0);
    page
}

async fn summaries(e: &E2e) -> Vec<LedgerEntry> {
    e.running()
        .store()
        .call(|s| s.ledger_since(jiff::Timestamp::UNIX_EPOCH.into()))
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.reservation.role == AgentRole::Summarize)
        .collect()
}

// In this test database alone, observe how the guard left the queue.
// Settlement deletes a claimed run directly. Failure and recovery first
// mark it abandoned, even if the backend was successfully charged.
fn observe_settlement(e: &E2e) {
    rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap()
    .execute_batch(
        "CREATE TABLE fixture_finished (run TEXT PRIMARY KEY);
         CREATE TRIGGER fixture_finish AFTER DELETE ON commitment_runs
         WHEN OLD.state='claimed' AND OLD.members=1
         BEGIN INSERT INTO fixture_finished VALUES(OLD.run); END;",
    )
    .unwrap();
}

fn settled(e: &E2e, run: &str, posted: &str, accepted: bool) -> bool {
    super::read_db(e)
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM fixture_finished WHERE run=?1)
                AND NOT EXISTS (SELECT 1 FROM commitment_runs WHERE run=?1)
                AND coalesce((SELECT stage FROM commitment_intake
                              WHERE bridge_id='slack' AND event_id=?2),'')=?3",
            [run, posted, if accepted { "published" } else { "" }],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_approved_promise_is_to_dana_once() {
    story(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declined_promise_is_consumed_without_adding_it() {
    story(false).await;
}

async fn story(accept: bool) {
    let start = TimeZone::system()
        .to_ambiguous_timestamp(date(2026, 12, 15).at(11, 24, 0, 0))
        .earlier()
        .unwrap();
    let timer = Arc::new(ManualTimer::new(start));
    let clock = FakeClock::manual_at(start.into());
    let mut e = E2e::prepare(timer.clone());
    e.dev = true;
    let (program, env) = scripted(
        &e,
        &json!({"checked_promise":{"quote":WORDS,"date":"by Wednesday","accept":accept}}),
    );
    let config = |e: &E2e| Config::InjectedCommitments(drivers(e, program.clone(), env.clone()));
    e.boot_with_agents(config(&e)).await;
    let mut app = e.api().await;
    observe_settlement(&e);
    app.ok("first_run.done", json!({})).await;
    let (bridge, calls) = slack(&e, &mut app, clock.clone()).await;
    let target = event(&mut app, MESSAGE).await.event;
    assert_eq!(target.kind.as_str(), "message.mention");
    assert_eq!(target.subject.as_str(), THREAD);
    assert_eq!(target.text.as_ref().unwrap().as_str(), TEXT);
    let dana = target.actor.unwrap();
    assert_eq!(dana.id.as_str(), "U0DANA");
    assert!(!dana.is_bot && !dana.is_me);
    assert_ne!(
        event(&mut app, THREAD).await.event.actor.unwrap().id,
        dana.id
    );

    let mut card = m4::card("reply-dana", "promise");
    card["workstream"]["links"]
        .as_array_mut()
        .unwrap()
        .push(json!(THREAD));
    let id = m4::propose(&mut app, card).await;
    let original: Proposal = serde_json::from_value(m4::get(&mut app, &id).await).unwrap();
    let ws = &original.brief.workstream.as_ref().unwrap().id;
    let page = stream(&mut app, ws).await;
    assert_eq!(page.head.title, "PAY-42 Refund rounding");
    assert!(page.commitments.is_empty());
    let mut draft = original.action.unwrap().payload;
    assert_eq!(draft["in"], MESSAGE);
    draft["text"] = json!(WORDS);
    app.ok(
        "proposals.save_draft",
        json!({"id":id,"base_revision":1,"payload":draft}),
    )
    .await;
    let saved: Proposal = serde_json::from_value(m4::get(&mut app, &id).await).unwrap();
    assert_eq!(saved.action.unwrap().draft.unwrap().payload, draft);
    assert_eq!(saved.brief.state, ProposalState::Pending);
    assert!(stream(&mut app, ws).await.commitments.is_empty());
    assert!(calls.of("POST", "/v1/actions").is_empty());
    assert!(summaries(&e).await.is_empty());

    let (approved, key) = m4::edit_and_approve(&mut app, &id, draft.clone()).await;
    let sent: Proposal = serde_json::from_value(m4::until_state(&e, &id, "sent").await).unwrap();
    let ProposalState::Sent {
        approval,
        confirmed: ConfirmedBy::Bridge,
        receipt: Some(receipt),
        ..
    } = &sent.brief.state
    else {
        panic!("expected a Slack receipt")
    };
    assert_eq!(json!(approval), approved["state"]["approval"]);
    assert_eq!(approval.by, Approver::You);
    assert_eq!(approval.idempotency_key.as_str(), key);
    assert_eq!(sent.brief.id, original.brief.id);
    assert_eq!(approval.revision, 2);
    let posted = receipt.r#ref.as_ref().unwrap().as_str();
    assert_eq!(sent.action.as_ref().unwrap().payload, draft);
    assert!(stream(&mut app, ws).await.commitments.is_empty());
    assert!(summaries(&e).await.is_empty());

    // scan_now would put a request id on the event, excluding it from intake.
    let interval = Duration::from_secs(61);
    timer.advance(interval);
    clock.advance(interval);
    e.until(
        "coverage",
        "scheduled scan of the approved reply",
        async |api| {
            let found = api
                .call(
                    "events.get",
                    json!({"bridge":"slack","id":posted,"revision":1}),
                )
                .await;
            found.get("result").map(|_| ())
        },
    )
    .await;
    let mine = event(&mut app, posted).await.event;
    assert!(mine.scan_id.is_some() && mine.request_id.is_none());
    assert_eq!(mine.kind.as_str(), "message.thread_reply");
    assert_eq!(mine.subject.as_str(), THREAD);
    assert_eq!(mine.scope.as_ref().unwrap().as_str(), "channel:C0123");
    assert_eq!(mine.text.as_ref().unwrap().as_str(), WORDS);
    let me = mine.actor.as_ref().unwrap();
    assert!(me.is_me && !me.is_bot);
    assert_eq!(me.id.as_str(), "U0ZZZ");
    let timeline = stream(&mut app, ws).await.timeline;
    let actions: Vec<_> = timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Action { proposal } => Some(proposal),
            _ => None,
        })
        .collect();
    assert_eq!(actions, [&sent.brief]);
    // Repeat this delivery with its original identity and scan metadata.
    let (status, counts) = e
        .push(&e.token("slack"), "/v1/events", &json!({"events":[mine]}))
        .await;
    assert_eq!(status, 200, "{counts}");
    assert_eq!(counts["accepted"], 0);
    assert_eq!(counts["duplicates"], 1);
    assert_eq!(event(&mut app, posted).await.event, mine);

    let (run, charge) = e
        .until(
            "workstreams",
            "one settled Summarize call for the scanned reply",
            async |_| {
                let rows = summaries(&e).await;
                assert!(rows.len() <= 1);
                let summary = rows.first()?;
                let charge = summary.charge?;
                let run = &summary.reservation.run;
                settled(&e, run, posted, accept).then(|| (run.clone(), charge))
            },
        )
        .await;
    assert!(!charge.failed && !charge.estimated);
    assert_eq!(charge.usd, 1000);
    let page = stream(&mut app, ws).await;
    assert_eq!(page.commitments.len(), usize::from(accept));
    if accept {
        let item = &page.commitments[0];
        assert_eq!(item.to.as_ref(), Some(&dana));
        assert_eq!(item.text, WORDS);
        assert_eq!(item.due.unwrap().to_string(), "2026-12-16");
    }
    bridge.stop(Duration::from_secs(5)).await;
    // The fixture started after Tuesday's slot. Read Wednesday's briefing
    // once the first morning since setup is due.
    timer.set(
        TimeZone::system()
            .to_ambiguous_timestamp(date(2026, 12, 16).at(8, 45, 0, 0))
            .earlier()
            .unwrap(),
    );
    let briefing: Briefing =
        serde_json::from_value(app.ok("briefings.get", json!({"kind":"morning"})).await).unwrap();
    assert_eq!(briefing.promises.more, 0);
    assert_eq!(briefing.promises.rows.len(), page.commitments.len());
    for (row, c) in briefing.promises.rows.iter().zip(&page.commitments) {
        assert_eq!(&row.commitment, c);
        assert_eq!(row.workstream, sent.brief.workstream);
    }

    drop(app);
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    let mut app = e.api().await;
    assert_eq!(stream(&mut app, ws).await.commitments, page.commitments);
    let rows = summaries(&e).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reservation.run, run);
    assert!(settled(&e, &run, posted, accept));
    e.stop().await;
    assert_eq!(
        std::fs::read_to_string(e.path("log/promise")).unwrap(),
        "start\nchecked\n"
    );
    let posts = calls.of("POST", "/v1/actions");
    assert_eq!(posts.len(), 1);
    let post: armageddon_proto::ActionRequest = serde_json::from_value(posts[0].json()).unwrap();
    assert_eq!(post.idempotency_key, approval.idempotency_key);
    assert_eq!(post.payload, draft);
    assert_eq!(post.kind.as_str(), "message.reply");
    assert_eq!(
        post.payload_hash().unwrap(),
        sent.action.as_ref().unwrap().payload_hash
    );
    let performed = executions(&e.path(STATE)).unwrap();
    assert_eq!(performed.len(), 1);
    assert_eq!(performed[&key], 1);
}
