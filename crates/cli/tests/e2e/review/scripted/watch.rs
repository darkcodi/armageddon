//! A successful review comment starts waiting for another human on this change.

use armageddon_proto::local_api::{
    ActivityId,
    activity::{ActivityPage, Answered, Happened},
    bridges::ScanStarted,
    workstreams::{TimelineItem, Workstream},
};
use serde_json::{Value, json};

use super::{Event, MR, ProposalBrief, RequestCall, Run, event, m4, nothing_sent, requests};

async fn stream(run: &mut Run) -> Workstream {
    let id = &run.session.head.workstream.as_ref().unwrap().id;
    let page: Workstream =
        serde_json::from_value(run.app.ok("workstreams.get", json!({"id":id})).await).unwrap();
    assert_eq!(&page.head.id, id);
    assert_eq!(page.waiting_on_more, 0);
    page
}

pub(super) async fn before_final(run: &mut Run, key: &str) -> Value {
    // The relay holds the actual final while we check that approval alone
    // hasn't started a watch. Keep the exact outcome for duplicate delivery.
    let matching = |s: &crate::relay::Seen| {
        if s.path != "/v1/outcomes" {
            return None;
        }
        s.json()["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["idempotency_key"] == key)
            .cloned()
    };
    let seen = run.gitlab.pushes.until("GitLab's review comment", |seen| {
        seen.iter().any(|s| matching(s).is_some())
    });
    let page = stream(run).await;
    run.gitlab.pushes.release();
    assert!(page.waiting_on.is_empty());
    let outcome = seen.iter().find_map(matching).unwrap();
    assert_eq!(outcome["status"], "succeeded");
    outcome
}

async fn redeliver(run: &Run, outcome: &Value) {
    let (status, body) = run
        .e
        .push(
            &run.gitlab.mock.token,
            "/v1/outcomes",
            &json!({"outcomes":[outcome]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], 1);
}

async fn activity(run: &mut Run, sent: &ProposalBrief, answer: Option<Answered>) -> ActivityId {
    let page: ActivityPage =
        serde_json::from_value(run.app.ok("activity.list", json!({"limit":50})).await).unwrap();
    assert!(page.next.is_none());
    let mut actions = page
        .items
        .into_iter()
        .filter(|row| matches!(row.item, Happened::Action { .. }));
    let row = actions.next().unwrap();
    assert!(actions.next().is_none());
    assert_eq!(
        row.item,
        Happened::Action {
            proposal: sent.clone(),
            answered: answer
        }
    );
    row.id
}

async fn scan_own_comment(run: &mut Run, receipt: &str, edited: &Value) -> Event {
    let scan: ScanStarted = serde_json::from_value(
        run.app
            .ok(
                "bridges.scan_now",
                json!({"id":"gitlab","scopes":["project:pay/api"]}),
            )
            .await,
    )
    .unwrap();
    requests::finished(&run.e, &scan.request_id).await;
    // The only extra request beyond object and change.diff is our explicit scan.
    let calls = run.gitlab.calls.of("POST", "/v1/requests");
    assert_eq!(calls.len(), 3);
    let last: RequestCall = serde_json::from_value(calls[2].json()).unwrap();
    assert_eq!(last.request_id, scan.request_id);
    assert_eq!(last.kind.as_str(), "scan");
    assert_eq!(json!(last.params), json!({"scopes":["project:pay/api"]}));
    let mine = event(&mut run.app, receipt).await;
    assert!(mine.scan_id.is_some());
    assert!(mine.actor.as_ref().unwrap().is_me);
    assert_eq!(mine.kind.as_str(), "change.commented");
    assert_eq!(mine.subject.as_str(), MR);
    assert_eq!(mine.scope.as_ref().unwrap().as_str(), "project:pay/api");
    assert_eq!(json!(mine.text), edited["text"]);
    assert_eq!(
        json!(mine.fields),
        json!({"path":"src/client.rs","line":118})
    );
    mine
}

async fn deliver(run: &Run, source: &m4::Bridge, comment: &Event, duplicate: bool) {
    let (status, body) = run
        .e
        .push(
            &source.mock.token,
            "/v1/events",
            &json!({"events":[comment]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], u32::from(!duplicate));
    assert_eq!(body["duplicates"], u32::from(duplicate));
}

pub(super) async fn after_final(
    run: &mut Run,
    sent: &ProposalBrief,
    outcome: &Value,
    edited: &Value,
) {
    let initial = stream(run).await.waiting_on;
    let [waiting] = initial.as_slice() else {
        panic!(
            "expected one automatic watch on !118 after GitLab confirmed the comment, got {initial:?}"
        )
    };
    assert_eq!(waiting.watch.subject.as_str(), MR);
    assert_eq!(json!(waiting.watch.kinds), json!(["change.commented"]));
    assert!(waiting.watch.by.is_none());
    let action = activity(run, sent, None).await;
    redeliver(run, outcome).await;
    assert_eq!(stream(run).await.waiting_on, initial);
    let mine = scan_own_comment(run, outcome["receipt"]["ref"].as_str().unwrap(), edited).await;
    assert_eq!(stream(run).await.waiting_on, initial);
    assert_eq!(activity(run, sent, None).await, action);

    // Reopen with the ordinary test daemon. The watch must survive, and
    // unrelated comments mustn't invoke the review-only inference script.
    run.e.restart().await;
    run.app = run.e.api().await;
    assert_eq!(stream(run).await.waiting_on, initial);

    // No comment asserts a direct parent or mentions the reviewer.
    let sam = event(&mut run.app, "gitlab:note:pay/api!118:99001")
        .await
        .actor
        .unwrap();
    assert!(!sam.is_me && !sam.is_bot);
    let comment = |run: &Run, mr: u32, note: u32, text: &str| -> Event {
        serde_json::from_value(json!({
            "id": format!("gitlab:note:pay/api!{mr}:{note}"),
            "subject": format!("gitlab:mr:pay/api!{mr}"),
            "kind": "change.commented", "scope": "project:pay/api",
            "actor": sam, "occurred_at": run.e.timer.now(), "text": text
        }))
        .unwrap()
    };
    // Same subject, different registration. Then same registration, different MR.
    let second = m4::bridge(
        &mut run.e,
        &mut run.app,
        "other-gitlab",
        run.project.scenario.to_str().unwrap(),
    )
    .await;
    let foreign = comment(run, 118, 99004, "That works here.");
    deliver(run, &second, &foreign, false).await;
    assert_eq!(stream(run).await.waiting_on, initial);
    assert_eq!(activity(run, sent, None).await, action);

    let other = comment(run, 123, 99002, "The pipeline is green.");
    let mut bot = comment(run, 118, 99005, "Coverage unchanged.");
    bot.actor =
        Some(serde_json::from_value(json!({"id":"bot","name":"Coverage","is_bot":true})).unwrap());
    for ignored in [&other, &bot] {
        deliver(run, &run.gitlab, ignored, false).await;
        assert_eq!(stream(run).await.waiting_on, initial);
        assert_eq!(activity(run, sent, None).await, action);
    }

    let answer = comment(
        run,
        118,
        99003,
        "I added a hard cap on the number of attempts.",
    );
    assert!(answer.occurred_at > mine.occurred_at);
    deliver(run, &run.gitlab, &answer, false).await;
    let page = stream(run).await;
    assert!(page.waiting_on.is_empty());
    let replies: Vec<_> = page
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Event { event }
                if event.event.id == answer.id || event.event.id == other.id =>
            {
                Some(event)
            }
            _ => None,
        })
        .collect();
    let [reply] = replies.as_slice() else {
        panic!("expected only Sam's !118 comment")
    };
    assert_eq!(reply.bridge.as_str(), "gitlab");
    assert_eq!(reply.revision, 1);
    assert_eq!(reply.event, answer);
    let answered = Some(Answered {
        by: sam,
        at: answer.occurred_at,
    });
    assert_eq!(activity(run, sent, answered.clone()).await, action);

    redeliver(run, outcome).await;
    assert!(stream(run).await.waiting_on.is_empty());
    deliver(run, &run.gitlab, &answer, true).await;
    assert_eq!(stream(run).await, page);
    assert_eq!(activity(run, sent, answered).await, action);
    nothing_sent(&second);
}
