//! Hold the opaque host finish after charging. The tests can delay or lose
//! its acknowledgement without manufacturing a dispatch or changing SQL.
use super::*;
use armageddon_agents::host::incident::IncidentStore;
use armageddon_proto::local_api::agents::transcript::EntryWhat;

pub(super) struct Capture {
    pub(super) writer: Arc<Writer>,
    pub(super) wall: Arc<ManualWall>,
    pub(super) clock: Arc<ManualTimer>,
    pub(super) tx: mpsc::Sender<job::Finish>,
}
impl IncidentStore for Capture {
    fn claim(&self, k: job::IncidentKey, c: job::Candidate) -> job::Write<'_, job::Claimed> {
        self.writer.claim(k, c)
    }
    fn begin(&self, b: job::Begin) -> job::Write<'_, Option<job::Snapshot>> {
        self.writer.begin(b)
    }
    fn pending(
        &self,
        after: Option<HostSessionId>,
        limit: usize,
    ) -> job::Write<'_, Vec<job::Pending>> {
        self.writer.pending(after, limit)
    }
    fn reserve(&self, r: job::Reservation) -> job::Write<'_, Option<job::Dispatch>> {
        self.writer.reserve(r)
    }
    fn resolve<'a>(&'a self, d: &'a job::Dispatch) -> job::Write<'a, bool> {
        Box::pin(async move {
            let resolved = self.writer.resolve(d).await?;
            assert!(resolved);
            // Closed search deadline at 11:30. The host must charge after it.
            self.clock.set(t(31).as_jiff());
            self.wall.set(t(31).as_jiff());
            Ok(true)
        })
    }
    fn finish(&self, f: job::Finish) -> job::Write<'_, ()> {
        Box::pin(async move {
            assert!(self.tx.send(f).await.is_ok());
            Ok(())
        })
    }
}

async fn captured(channel: bool, samples: &[(u8, u64)]) -> (Fixture, job::Finish) {
    let dir = tempfile::tempdir().unwrap();
    let (s, k) = seed(
        Store::open(&dir.path().join("private.db")).unwrap(),
        true,
        channel,
        false,
    );
    let c = owner(&evidence(&s, &k));
    let (tx, mut rx) = mpsc::channel(1);
    let mut f = Fixture::attach(dir, s, c, 1, Some(tx)).await;
    let id = f.start().await;
    let post = f.next().await;
    let call = post.call();
    assert_eq!(call.deadline, t(30));
    let bridge = f.key.bridge.clone();
    let rows = samples
        .iter()
        .map(|(time, value)| {
            serde_json::from_value(json!({
                "id":format!("splunk:sample:{time}"), "kind":"query.result",
                "request_id":call.request_id, "scope":"saved:latency",
                "subject":"splunk:search:ops/p95", "occurred_at":t(*time),
                "text":"Private bridge commentary",
                "fields":{"metric":"Latency","value":value,
                    "unit":if channel {"ms"} else {"%"},"span_seconds":60}
            }))
            .unwrap()
        })
        .collect::<Vec<_>>();
    if !rows.is_empty() {
        f.api
            .store
            .call(move |s| {
                let events = s.ingest_events_with_changes(&bridge, &rows, t(25).as_jiff())?;
                assert!(events.response.rejected.is_empty());
                Ok(())
            })
            .await
            .unwrap();
    }
    post.answer(
        StatusCode::OK,
        json!({"status":"final","outcome":{
            "request_id":call.request_id,"status":"completed","events":samples.len(),"at":t(25)
        }}),
    );
    let finish = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
    assert!(matches!(finish.outcome, job::Outcome::Searched(_)));
    assert_eq!(finish.record.id, id);
    assert_eq!(finish.record.ended_at, Some(t(31)));
    assert_eq!(
        f.count("SELECT count(*) FROM incident_reads WHERE state='ready'"),
        1
    );
    assert_eq!(
        f.count("SELECT count(*) FROM agent_ledger WHERE failed=0 AND usd=0 AND estimated=0"),
        1
    );
    f.api.changes.take();
    f.api.changes.watch_session(&id);
    f.clock.set(t(32).as_jiff());
    (f, finish)
}

#[tokio::test]
async fn a_timely_receipt_can_close_after_its_deadline_without_a_route() {
    let (f, finish) = captured(false, &[(20, 42), (21, 49), (22, 51)]).await;
    let id = finish.record.id.clone();
    f.api.incidents().unwrap().finish(finish).await.unwrap();
    assert!(matches!(
        f.api.session(id.clone()).await.unwrap().unwrap().state,
        SessionState::Done { .. }
    ));
    let entries = f.api.changes.take_entries(&id).unwrap();
    assert_eq!(entries.rows.len(), 1);
    let (entry, _) = entries.rows.first_key_value().unwrap().1;
    assert_eq!(entry.at, t(31));
    let EntryWhat::Words { text } = &entry.what else {
        panic!("expected report")
    };
    for fact in [
        "Latency",
        "3 samples",
        "51",
        "%",
        "11:21",
        "11:22",
        "unknown",
        "Partial scan coverage",
    ] {
        assert!(text.contains(fact), "missing {fact}");
    }
    assert!(!text.contains("index=fixture") && !text.contains("Private bridge commentary"));
    assert_eq!(f.count("SELECT count(*) FROM proposals"), 0);
    f.close().await;
}

pub(super) struct Marks(pub(super) mpsc::Sender<armageddon_core::effects::Executed>);
impl crate::executor::Carry for Marks {
    fn carry(&self, out: armageddon_core::effects::Executed) {
        assert!(self.0.try_send(out).is_ok());
    }
}

const SERIES: &[(u8, u64)] = &[(20, 802), (21, 910), (22, 860)];

#[tokio::test]
async fn a_dropped_finish_waiter_still_publishes_the_bound_card_and_entries() {
    use crate::agents::tests::drop_waiter;
    let (mut f, finish) = captured(true, SERIES).await;
    let id = finish.record.id.clone();
    let owner = finish.claim.clone();
    let work = finish.claim.workstream.clone();
    drop_waiter(&f.api.store, f.api.incidents().unwrap().finish(finish)).await;
    assert!(matches!(
        f.api.session(id.clone()).await.unwrap().unwrap().state,
        SessionState::Done { .. }
    ));
    let dirty = f.api.changes.take();
    assert!(dirty.agents && dirty.proposals);
    let out = f.carried.try_recv().unwrap();
    assert!(out.workstreams.contains(&work));
    assert!(f.carried.try_recv().is_err());
    assert_eq!(
        f.count(
            "SELECT count(*) FROM proposals WHERE bridge_id='slack'
        AND kind='message.send' AND state_name='pending'"
        ),
        1
    );
    let entries = f.api.changes.take_entries(&id).unwrap();
    assert_eq!(entries.rows.len(), 2);
    let mut rows = entries.rows.values().map(|(e, _)| &e.what);
    assert!(matches!(rows.next(), Some(EntryWhat::Words { .. })));
    use armageddon_proto::local_api::{
        AgentRole,
        agents::transcript::ToolCall,
        proposals::{GetProposal, Provenance},
    };
    let Some(EntryWhat::Tool {
        call: ToolCall::ProposeAction {
            proposal: Some(proposal),
        },
        ..
    }) = rows.next()
    else {
        panic!("expected a linked proposal")
    };
    let params = GetProposal {
        id: proposal.clone(),
    };
    let p = f
        .api
        .store
        .call(move |s| Ok(s.proposal(&params).unwrap()))
        .await
        .unwrap();
    let checked = serde_json::to_string(&p).unwrap();
    assert!(!checked.contains("index=fixture") && !checked.contains("Private bridge commentary"));
    let a = p.action.unwrap();
    assert_eq!(a.payload["to"], "slack:channel:C42");
    let body = a.payload["text"].as_str().unwrap();
    for fact in ["802 ms", "860 ms", "unknown", "Partial scan coverage"] {
        assert!(body.contains(fact), "missing {fact}");
    }
    assert!(
        matches!(a.packet.provenance,Provenance::Agent{role:AgentRole::Investigator, session} if session==id)
    );
    let [chart] = a.context.charts.as_slice() else {
        panic!("expected one chart")
    };
    assert_eq!(chart.unit.as_deref(), Some("ms"));
    assert!(
        chart
            .points
            .iter()
            .map(|p| (p.at, p.value.as_u64().unwrap()))
            .eq(SERIES.iter().map(|(at, value)| (t(*at), *value)))
    );
    assert!(f.api.changes.take_notices().is_empty());
    let text = serde_json::to_string(&entries.rows).unwrap();
    assert!(!text.contains("fixture") && !text.contains("Private bridge commentary"));
    assert!(text.contains("Latency") && text.contains("ms") && text.contains("unknown"));
    assert!(!f.api.changes.entries_pending());
    assert!(
        f.api
            .incidents()
            .unwrap()
            .pending(None, 8)
            .await
            .unwrap()
            .is_empty()
    );
    let copy = tempfile::tempdir().unwrap();
    let db = copy.path().join("private.db");
    rusqlite::Connection::open(f.dir.path().join("private.db"))
        .unwrap()
        .execute("VACUUM INTO ?1", [db.to_str().unwrap()])
        .unwrap();
    f.close().await;
    let mut store = Store::open(&db).unwrap();
    store.enable_incident_intake();
    let mut reopened = Fixture::attach(copy, store, owner, 1, None).await;
    assert_eq!(reopened.start().await, id);
    reopened.ended().await;
    assert_eq!(reopened.count("SELECT count(*) FROM agent_entries"), 2);
    assert_eq!(reopened.count("SELECT count(*) FROM proposals"), 1);
    assert_eq!(reopened.count("SELECT count(*) FROM requests"), 1);
    assert_eq!(reopened.count("SELECT count(*) FROM agent_ledger"), 1);
    assert_eq!(reopened.count("SELECT count(*) FROM approvals"), 0);
    assert_eq!(reopened.count("SELECT count(*) FROM actions"), 0);
    assert!(reopened.carried.try_recv().is_err());
    reopened.close().await;
}

#[tokio::test]
async fn lost_publication_or_changed_settings_at_finish_never_publish_a_report_or_draft() {
    for cause in ["source", "destination", "settings", "expired"] {
        let (mut f, finish) = captured(true, SERIES).await;
        let id = finish.record.id.clone();
        match cause {
            "settings" => f.revoke(true).await,
            "expired" => f.clock.set(t(52).as_jiff()),
            "source" => f.links.retire_sender(&f.key.bridge),
            _ => f.links.retire_sender(&"slack".try_into().unwrap()),
        }
        f.api.incidents().unwrap().finish(finish).await.unwrap();
        assert!(
            matches!(
                f.api.session(id.clone()).await.unwrap().unwrap().state,
                SessionState::Failed { retry: false, .. }
            ),
            "{cause}"
        );
        assert!(f.api.changes.take_entries(&id).is_none());
        assert_eq!(f.count("SELECT count(*) FROM proposals"), 0);
        assert!(f.carried.try_recv().is_err());
        f.close().await;
    }
}

#[tokio::test]
async fn a_draft_refusal_retains_the_checked_report_only() {
    for reason in ["never", "disagreement", "no samples"] {
        let rows = match reason {
            "disagreement" => &[(20, 200), (21, 300), (22, 310)][..],
            "never" => SERIES,
            _ => &[],
        };
        let (f, finish) = captured(true, rows).await;
        if reason == "never" {
            f.api
                .store
                .call(|s| {
                    let set = serde_json::from_value(
                        json!({"bridge":"slack","kind":"message.send","level":"never"}),
                    )
                    .unwrap();
                    s.set_autonomy(&set, t(31).as_jiff()).unwrap();
                    Ok(())
                })
                .await
                .unwrap();
        }
        let id = finish.record.id.clone();
        f.api.incidents().unwrap().finish(finish).await.unwrap();
        assert!(
            matches!(
                f.api.session(id.clone()).await.unwrap().unwrap().state,
                SessionState::Done { .. }
            ),
            "{reason}"
        );
        let entries = f.api.changes.take_entries(&id).unwrap();
        assert_eq!(entries.rows.len(), 1);
        assert!(matches!(&entries.rows.first_key_value().unwrap().1.0.what,
            EntryWhat::Words { text } if text.contains("unknown")));
        assert!(!f.api.changes.take().proposals);
        assert!(f.api.changes.take_notices().is_empty());
        assert_eq!(f.count("SELECT count(*) FROM proposals"), 0);
        f.close().await;
    }
}

#[tokio::test]
async fn a_rolled_back_transcript_never_announces_a_card_or_a_success() {
    let (mut f, finish) = captured(true, SERIES).await;
    let id = finish.record.id.clone();
    // Abort the last part of publication, after the proposal insert.
    rusqlite::Connection::open(f.dir.path().join("private.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_report BEFORE INSERT ON agent_entries
            BEGIN SELECT RAISE(ABORT, 'private fixture diagnostic'); END;",
        )
        .unwrap();
    let error = f.api.incidents().unwrap().finish(finish).await.unwrap_err();
    assert!(!format!("{error:?}").contains("private fixture"));
    let dirty = f.api.changes.take();
    assert!(!dirty.agents && !dirty.proposals);
    assert!(f.api.changes.take_entries(&id).is_none());
    assert!(f.api.changes.take_notices().is_empty());
    assert!(f.carried.try_recv().is_err());
    assert_eq!(f.count("SELECT count(*) FROM proposals"), 0);
    assert_eq!(
        f.count("SELECT count(*) FROM incident_sessions WHERE terminal IS NOT NULL"),
        0
    );
    assert_eq!(f.count("SELECT count(*) FROM requests"), 1);
    f.close().await;
}

#[tokio::test]
async fn an_earlier_stop_or_a_mismatched_finish_cannot_publish() {
    for cause in ["stop", "summary", "run", "owner"] {
        let (mut f, mut finish) = captured(true, SERIES).await;
        let id = finish.record.id.clone();
        let writer = f.api.incidents().unwrap();
        match cause {
            "stop" => {
                let mut record = finish.record.clone();
                record.state = SessionState::Stopped;
                writer
                    .finish(job::Finish {
                        claim: finish.claim.clone(),
                        run: finish.run.clone(),
                        record,
                        outcome: job::Outcome::Stopped,
                    })
                    .await
                    .unwrap();
                assert!(f.api.changes.take().agents);
            }
            "summary" => {
                finish.record.state = SessionState::Done {
                    summary: Some(QUERY.into()),
                }
            }
            "run" => finish.run = None,
            _ => finish.claim.key.generation += 1,
        }
        assert!(writer.finish(finish).await.is_err(), "{cause}");
        let dirty = f.api.changes.take();
        assert!(!dirty.agents && !dirty.proposals);
        assert_eq!(f.count("SELECT count(*) FROM proposals"), 0);
        assert!(f.api.changes.take_entries(&id).is_none());
        assert!(f.carried.try_recv().is_err());
        if cause == "stop" {
            assert_eq!(
                f.api.session(id).await.unwrap().unwrap().state,
                SessionState::Stopped
            );
        }
        f.close().await;
    }
}

#[tokio::test]
async fn one_scoped_countdown_notice_and_wake_follow_the_commit() {
    use armageddon_proto::local_api::{NoticeKind, StateName, proposals::GetProposal};
    let (mut f, finish) = captured(true, SERIES).await;
    f.api
        .store
        .call(|s| {
            let set = serde_json::from_value(json!({"bridge":"slack","kind":"message.send",
            "scope":"channel:C42","level":"countdown","seconds":600}))
            .unwrap();
            s.set_autonomy(&set, t(31).as_jiff()).unwrap();
            Ok(())
        })
        .await
        .unwrap();
    f.api.incidents().unwrap().finish(finish).await.unwrap();
    let mut notices = f.api.changes.take_notices();
    assert_eq!(notices.len(), 1);
    let notice = notices.pop().unwrap();
    assert_eq!(notice.what, NoticeKind::CountdownStarted);
    assert_eq!(notice.at, t(32));
    let params = GetProposal {
        id: notice.proposal,
    };
    let p = f
        .api
        .store
        .call(move |s| Ok(s.proposal(&params).unwrap()))
        .await
        .unwrap();
    assert_eq!(p.brief.state.name(), StateName::CountingDown);
    assert!(f.carried.try_recv().is_ok());
    assert!(f.carried.try_recv().is_err());
    assert_eq!(f.count("SELECT count(*) FROM actions"), 0);
    f.close().await;
}
