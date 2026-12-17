//! Real triage and automatic object reads. No proposal writer or approval.
use super::*;
use crate::{dana, relay::Rule};
use armageddon_agents::triage::{EventKey, TriageRecord};

fn update() -> Value {
    json!({"verdicts":[{"event":"e1", "kind":"update", "needs_you":false,
        "playbook":"none", "why_now":"The pipeline passed."}]})
}

pub(super) fn script() -> Value {
    let answer = json!({"type":"result","subtype":"success","is_error":false,
        "total_cost_usd":0.001,"structured_output":update()});
    json!({"inference":[{"emit":answer}]})
}

// The replay record uses the host's wall clock. Bind it to the stored
// pipeline sequence instead of guessing the record's time.
pub(super) async fn triaged(e: &E2e, seq: i64) {
    e.until("bridges", "triage of pipeline #5531", async |_| {
        let cursor = e
            .running()
            .store()
            .call(|s| s.intake_cursor())
            .await
            .unwrap()?;
        (cursor >= seq).then_some(())
    })
    .await;
    let (events, record): (String, String) = read_db(e)
        .query_row(
            "SELECT events,record FROM triage_records WHERE after < ?1 AND through >= ?1",
            [seq],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(serde_json::from_str::<Vec<i64>>(&events).unwrap(), [seq]);
    let triage: TriageRecord = serde_json::from_str(&record).unwrap();
    let [call] = triage.calls.as_slice() else {
        panic!("expected a single scripted triage call")
    };
    assert!(call.failure.is_none() && call.notes.is_empty());
    assert_eq!(call.output, Some(update()));
    let [item] = call.refs.as_slice() else {
        panic!("expected one event for triage")
    };
    assert_eq!(item.r#ref, "e1");
    assert_eq!(
        item.event,
        EventKey::Stored {
            bridge: "gitlab".try_into().unwrap(),
            id: PIPELINE.try_into().unwrap()
        }
    );
}

pub(super) fn check_binding(
    e: &E2e,
    seq: i64,
    link: &FixLink,
    stage: &str,
    first: &RequestId,
    second: Option<&RequestId>,
    proposal: Option<&str>,
) {
    let bound: bool = read_db(e)
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM fix_intake
               WHERE seq=?1 AND workstream=?2 AND gitlab=?3 AND change_ref=?4 AND head=?5
                 AND jira=?6 AND ticket=?7 AND stage=?8 AND change_id=?9 AND ticket_id IS ?10
                 AND waiting IS ?11 AND proposal IS ?12)",
            rusqlite::params![
                seq,
                link.workstream.as_str(),
                link.gitlab.as_str(),
                link.change.as_str(),
                link.head.as_str(),
                link.jira.as_str(),
                link.ticket.as_str(),
                stage,
                first.as_str(),
                second.map(RequestId::as_str),
                (stage == "waiting").then_some(first.as_str()),
                proposal
            ],
            |row| row.get(0),
        )
        .unwrap();
    assert!(bound, "expected {stage} for pipeline seq {seq}");
    // Include reservations that never made it as far as a relay.
    let reads: i64 = read_db(e)
        .query_row(
            "SELECT count(*) FROM requests WHERE kind='object'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reads, 1 + i64::from(second.is_some()));
}

pub(super) async fn moved(e: &E2e) {
    let transition = json!({"id":"jira:changelog:PAY-42:99001","subject":TICKET,
        "scope":"project:PAY", "kind":"ticket.transitioned", "occurred_at":e.timer.now(),
        "fields":{"from_status":"In Progress","to_status":"Done"}});
    let (status, body) = e
        .push(
            &e.token("jira"),
            "/v1/events",
            &json!({"events":[transition]}),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["accepted"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_two_automatic_reads_settle_once_across_restart() {
    run(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ticket_move_before_gitlab_settles_prevents_the_second_read() {
    run(true).await;
}

async fn run(late_change: bool) {
    let story = gitlab_story();
    let timer = Arc::new(ManualTimer::new(story.now().as_jiff()));
    let clock = FakeClock::manual_at(story.now());
    let mut e = E2e::prepare(timer.clone());
    let config = dana::scripted_fixes(&e, &script());
    e.boot_with_agents(config(&e)).await;
    let mut api = e.api().await;
    api.ok("first_run.done", json!({})).await;
    let (gitlab, jira) = register(&e, &mut api, &clock, story).await;
    gitlab.pushes.next("POST", "/v1/outcomes", Rule::Hold);
    let (_, _, seq, link) = fresh_pipeline(&e, &mut api, &timer, &clock).await;
    triaged(&e, seq).await;
    gitlab
        .pushes
        .until("held automatic GitLab receipt", |seen| {
            seen.iter()
                .any(|s| s.method == "POST" && s.path == "/v1/outcomes")
        });
    let first = object_call(&gitlab, &link.gitlab, &link.change).request_id;
    // The SDK's outcome can reach the relay before the acceptance reaches
    // the daemon. Exercise a change after acceptance, during settlement.
    e.until("bridges", "GitLab accepted the read", async |_| {
        let request = requests::stored(&e, &first).await;
        assert!(request.finished_at.is_none());
        (request.state == RequestState::Sent).then_some(())
    })
    .await;
    check_binding(&e, seq, &link, "waiting", &first, None, None);
    assert!(jira.calls.of("POST", "/v1/requests").is_empty());
    if late_change {
        let step = Duration::from_secs(1);
        timer.advance(step);
        clock.advance(step);
        moved(&e).await;
        check_binding(&e, seq, &link, "stale", &first, None, None);
    }
    gitlab.pushes.release();
    let mr = receipt(&e, &gitlab, &link.gitlab, &link.change, &first).await;
    let change = mr.object.fields.change().unwrap();
    assert_eq!(change.head_sha.unwrap().as_str(), HEAD);
    let second = if late_change {
        None
    } else {
        e.until("bridges", "both automatic reads ready", async |_| {
            let ready = e
                .running()
                .store()
                .call(|s| s.ready_fixes(None, 2))
                .await
                .unwrap();
            (ready.len() == 1).then_some(())
        })
        .await;
        let call = object_call(&jira, &link.jira, &link.ticket);
        assert_ne!(call.request_id, first);
        let issue = receipt(&e, &jira, &link.jira, &link.ticket, &call.request_id).await;
        let ticket = issue.object.fields.ticket().unwrap();
        assert_eq!(ticket.status.unwrap().as_str(), "In Progress");
        assert_eq!(ticket.assignee.unwrap().as_str(), "zed");
        Some(call.request_id)
    };
    let stage = if late_change { "stale" } else { "ready" };
    check_binding(&e, seq, &link, stage, &first, second.as_ref(), None);
    no_actions(&e);
    drop(api);
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    check_binding(&e, seq, &link, stage, &first, second.as_ref(), None);
    no_actions(&e);
    let ready = e
        .running()
        .store()
        .call(|s| s.ready_fixes(None, 2))
        .await
        .unwrap();
    assert_eq!(ready.len(), usize::from(second.is_some()));
    assert!(
        e.running()
            .store()
            .call(|s| s.fix_work(None, 1))
            .await
            .unwrap()
            .is_empty()
    );
    e.stop().await;
    for (mock, count) in [(gitlab, 1), (jira, usize::from(second.is_some()))] {
        assert_eq!(mock.calls.of("POST", "/v1/requests").len(), count);
        assert!(mock.calls.of("POST", "/v1/actions").is_empty());
        mock.bridge.stop(Duration::from_secs(5)).await;
    }
}
