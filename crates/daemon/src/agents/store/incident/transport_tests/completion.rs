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
    fn recover(
        &self,
        claim: job::Claim,
        run: armageddon_agents::mcp::RunRef,
    ) -> job::Write<'_, job::Recovery> {
        self.writer.recover(claim, run)
    }
    fn redeliver(&self, r: job::Reservation) -> job::Write<'_, Option<job::Dispatch>> {
        self.writer.redeliver(r)
    }
    fn published(
        &self,
        claim: job::Claim,
        until: armageddon_proto::Timestamp,
    ) -> job::Write<'_, bool> {
        self.writer.published(claim, until)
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

/// V43. Slack down on the configured route at finish: core settles with no
/// destination, the draft is refused for it, and the checked report stays.
#[tokio::test]
async fn an_unavailable_channel_at_finish_keeps_the_report_without_a_card() {
    use armageddon_proto::hello::BridgeState;
    let (f, finish) = captured(true, SERIES).await;
    let id = finish.record.id.clone();
    f.api
        .store
        .call(|s| {
            let slack = "slack".try_into().unwrap();
            let mut h = s
                .hellos()?
                .into_iter()
                .find(|r| r.bridge == slack)
                .unwrap()
                .hello;
            h.state = BridgeState::Error;
            h.message = Some("unavailable".into());
            s.set_hello(&slack, &h, t(31).as_jiff())?;
            Ok(())
        })
        .await
        .unwrap();
    f.api.changes.take();
    f.api.incidents().unwrap().finish(finish).await.unwrap();
    assert!(matches!(
        f.api.session(id.clone()).await.unwrap().unwrap().state,
        SessionState::Done { .. }
    ));
    let entries = f.api.changes.take_entries(&id).unwrap();
    assert_eq!(entries.rows.len(), 1);
    assert!(matches!(&entries.rows.first_key_value().unwrap().1.0.what,
        EntryWhat::Words { text } if text.ends_with("The on-call channel was unavailable.")));
    assert!(!f.api.changes.take().proposals);
    assert!(f.api.changes.take_notices().is_empty());
    assert_eq!(f.count("SELECT count(*) FROM proposals"), 0);
    assert_eq!(f.count("SELECT count(*) FROM incident_posts"), 0);
    f.close().await;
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

async fn set_countdown(f: &Fixture) {
    f.api
        .store
        .call(|s| {
            let set = serde_json::from_value(json!({
                "bridge":"slack", "kind":"message.send", "scope":"channel:C42",
                "level":"countdown", "seconds":600
            }))
            .unwrap();
            s.set_autonomy(&set, t(31).as_jiff()).unwrap();
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn one_scoped_countdown_notice_and_wake_follow_the_commit() {
    use armageddon_proto::local_api::{NoticeKind, StateName, proposals::GetProposal};
    let (mut f, finish) = captured(true, SERIES).await;
    set_countdown(&f).await;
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

#[tokio::test]
async fn publication_and_invalidation_rearm_the_executor_and_refresh_the_same_workstream() {
    use crate::executor::Executor;
    for countdown in [true, false] {
        let (f, finish) = captured(true, SERIES).await;
        let work = finish.claim.workstream.clone();
        let changes = &f.api.changes;
        let executor = Executor::start(
            f.api.store.clone(),
            f.links.clone(),
            f.supervisor.clone(),
            f.clock.clone(),
            changes.clone(),
            Default::default(),
        );
        executor.wake().await.unwrap();
        // The incident expires thirty minutes after the alert. A countdown
        // created by the writer must replace this later wake.
        let expiry = t(51).as_jiff();
        timeout(WAIT, executor.armed_when(|at| at == Some(expiry)))
            .await
            .unwrap();
        if countdown {
            set_countdown(&f).await;
        }
        let writer = Writer {
            store: f.api.store.clone(),
            changes: changes.clone(),
            timer: f.clock.clone(),
            access: Access::Scripted(f.links.clone()),
            carry: Some(executor.clone()),
            tamper: None,
        };
        changes.take();
        changes.take_touched();
        changes.take_activity();
        crate::agents::tests::drop_waiter(&f.api.store, writer.finish(finish)).await;
        let dirty = changes.take();
        assert!(dirty.proposals && dirty.agents && dirty.workstreams);
        assert_eq!(changes.take_touched(), [work.clone()].into());
        let notices = changes.take_notices();
        assert_eq!(notices.len(), usize::from(countdown));
        let due = if countdown { t(42).as_jiff() } else { expiry };
        timeout(WAIT, executor.armed_when(|at| at == Some(due)))
            .await
            .unwrap();
        changes.take_activity();
        if countdown {
            let bridge = f.key.bridge.clone();
            let ex = executor.clone();
            f.api
                .store
                .call(move |s| {
                    let resolved = serde_json::from_value(json!({
                        "id":"splunk:resolved:32", "kind":"alert.resolved",
                        "subject":"splunk:search:ops/p95", "scope":"saved:latency",
                        "occurred_at":t(32)
                    }))
                    .unwrap();
                    let receipt =
                        s.ingest_events_with_changes(&bridge, &[resolved], t(32).as_jiff())?;
                    assert!(receipt.response.rejected.is_empty());
                    ex.carry(receipt.executed);
                    Ok(())
                })
                .await
                .unwrap();
        } else {
            f.clock.set(expiry);
        }
        timeout(
            WAIT,
            executor.armed_when(|at| at.is_none_or(|w| w > expiry)),
        )
        .await
        .unwrap();
        let dirty = changes.take();
        assert!(dirty.proposals && dirty.workstreams && dirty.activity);
        assert_eq!(changes.take_touched(), [work].into());
        let activity = changes.take_activity();
        assert_eq!(activity.of.len(), 1);
        if countdown {
            assert_eq!(activity.of[0], notices[0].proposal);
        }
        assert_eq!(
            f.count("SELECT count(*) FROM proposals WHERE state_name='stale'"),
            1
        );
        assert!(changes.take_notices().is_empty());
        f.clock.set(t(52).as_jiff());
        executor.wake().await.unwrap();
        assert!(changes.take_activity().of.is_empty());
        assert_eq!(f.count("SELECT count(*) FROM actions"), 0);
        executor.shutdown().await;
        drop((writer, executor));
        f.close().await;
    }
}

/// Neither settings route returns effects for the posts it retires. Without
/// its executor wake the card stays approvable until the next scan or timer.
#[tokio::test]
async fn removing_the_saved_search_retires_the_card_without_a_tick() {
    retire_by_settings(true).await;
}

#[tokio::test]
async fn any_settings_revision_retires_the_card_without_a_tick() {
    retire_by_settings(false).await;
}

async fn retire_by_settings(remove: bool) {
    use crate::executor::Executor;
    use armageddon_core::clock::Clock as _;
    use armageddon_proto::local_api::agents::incident::{
        ApplyIncidentSettings, GetIncidentSettings, IncidentChange,
    };
    use armageddon_proto::local_api::agents::settings::PutAgentSettings;
    let (f, finish) = captured(true, SERIES).await;
    let changes = &f.api.changes;
    let executor = Executor::start(
        f.api.store.clone(),
        f.links.clone(),
        f.supervisor.clone(),
        f.clock.clone(),
        changes.clone(),
        Default::default(),
    );
    let writer = Writer {
        store: f.api.store.clone(),
        changes: changes.clone(),
        timer: f.clock.clone(),
        access: Access::Scripted(f.links.clone()),
        carry: Some(executor.clone()),
        tamper: None,
    };
    writer.finish(finish).await.unwrap();
    // The pending card's only wake is its incident's expiry.
    let expiry = t(51).as_jiff();
    timeout(WAIT, executor.armed_when(|at| at == Some(expiry)))
        .await
        .unwrap();
    assert_eq!(f.count("SELECT count(*) FROM incident_posts"), 1);
    assert_eq!(
        f.count("SELECT count(*) FROM proposals WHERE state_name='stale'"),
        0
    );
    changes.take();
    let bridge = f.key.bridge.clone();
    let reads = f.links.changes().clone();
    let ex = executor.clone();
    let now = f.clock.now();
    f.api
        .store
        .call(move |s| {
            if remove {
                let get = GetIncidentSettings { bridge };
                let view = s.incident_settings(&get).unwrap();
                let p = ApplyIncidentSettings {
                    bridge: get.bridge,
                    revision: view.revision,
                    change: IncidentChange::Remove {
                        id: view.saved.unwrap().id,
                    },
                };
                crate::api::agents::incident::commit(s, &p, now, &reads, &ex).unwrap();
            } else {
                // A revision that leaves no ask gate still ends the
                // incident's authority.
                let mut settings = s.agent_settings().unwrap();
                assert!(settings.investigator_ask.is_empty());
                settings.total.per_day_micros = Some(5_000_000);
                crate::api::agents::put_settings(s, &PutAgentSettings { settings }, &reads, &ex)
                    .unwrap();
            }
            Ok(())
        })
        .await
        .unwrap();
    timeout(WAIT, executor.armed_when(|at| at != Some(expiry)))
        .await
        .unwrap();
    // The wake arms at once; the executor's pass then retires the card.
    f.stage("SELECT count(*) FROM proposals WHERE state_name='stale'")
        .await;
    assert_eq!(f.clock.now(), now);
    assert_eq!(
        f.count("SELECT count(*) FROM proposals WHERE state_name='stale'"),
        1
    );
    assert!(changes.take().proposals);
    assert_eq!(f.count("SELECT count(*) FROM actions"), 0);
    executor.shutdown().await;
    drop((writer, executor));
    f.close().await;
}

fn live_executor(f: &Fixture) -> (Arc<crate::executor::Executor>, Writer) {
    let changes = f.links.changes().clone();
    let executor = crate::executor::Executor::start(
        f.api.store.clone(),
        f.links.clone(),
        f.supervisor.clone(),
        f.clock.clone(),
        changes.clone(),
        Default::default(),
    );
    let writer = Writer {
        store: f.api.store.clone(),
        changes,
        timer: f.clock.clone(),
        access: Access::Scripted(f.links.clone()),
        carry: Some(executor.clone()),
        tamper: None,
    };
    (executor, writer)
}

#[tokio::test]
async fn settled_search_sets_oncall_pin_refuses_press_and_removal_pushes_removed() {
    use armageddon_core::clock::Clock as _;
    use armageddon_proto::local_api::agents::incident::{
        ApplyIncidentSettings, GetIncidentSettings, IncidentChange,
    };
    use armageddon_proto::local_api::pins::{
        Block, BlockId, ChartStyle, Glyph, Marker, PinBy, PinKind, PinsChange, Press, PressPin,
    };
    let (f, finish) = captured(true, SERIES).await;
    let id = finish.claim.candidate.session.clone();
    let (executor, writer) = live_executor(&f);
    let changes = f.links.changes().clone();
    changes.take_pins();
    writer.finish(finish).await.unwrap();
    let queued = changes.take_pins();
    assert_eq!(queued.changes.len(), 1);
    let PinsChange::Changed { pin } = &queued.changes[0] else {
        panic!("expected Changed: {:?}", queued.changes);
    };
    assert_eq!(pin.kind, PinKind::Agent);
    assert_eq!(
        pin.by,
        PinBy::Agent {
            role: armageddon_proto::local_api::proposals::AgentRole::Investigator,
            session: id,
        }
    );
    assert_eq!(pin.bridge, None);
    assert_eq!(pin.title, "On-call: Latency");
    assert!(pin.wide);
    assert_eq!(pin.until, None);
    assert!(!pin.waits_on_you);
    assert!(pin.resting);
    assert_eq!(pin.blocks.len(), 3);
    assert!(matches!(
        &pin.blocks[0],
        Block::Stat { stats } if stats[0].value == "860"
            && stats[0].unit.as_deref() == Some("ms")
            && stats[0].note.as_deref() == Some("from 802 ms at 11:20 UTC")
    ));
    assert!(matches!(
        &pin.blocks[1],
        Block::Chart(c) if c.style == ChartStyle::Line
            && c.points.len() == 3
            && c.threshold == Some(serde_json::from_value(json!(800)).unwrap())
            && c.marks.is_empty()
    ));
    match &pin.blocks[2] {
        Block::List(l) => {
            assert_eq!(l.marker, Marker::Glyph);
            assert_eq!(l.items[0].glyph, Some(Glyph::Alert));
            assert_eq!(l.items[0].text, "Alert observed at 11:21 UTC");
            assert_eq!(l.items[0].note.as_deref(), Some("Scan coverage is stale"));
        }
        other => panic!("expected list: {other:?}"),
    }
    let listed = f
        .api
        .store
        .call(|s| Ok(s.pins().unwrap().pins))
        .await
        .unwrap();
    assert_eq!(listed, vec![(**pin).clone()]);

    // Any press on the On-call pin is refused and leaves pin_presses empty.
    let press = PressPin {
        pin: pin.id.clone(),
        version: pin.version,
        block: BlockId::try_from("chart").unwrap(),
        press: Press::Button {
            id: BlockId::try_from("x").unwrap(),
        },
    };
    assert!(executor.press_pin(press).await.is_err());
    assert_eq!(f.count("SELECT count(*) FROM pin_presses"), 0);

    // Removing the saved search through api::agents::incident::commit pushes Removed.
    let bridge = f.key.bridge.clone();
    let reads = changes.clone();
    let ex = executor.clone();
    let now = f.clock.now();
    f.api
        .store
        .call(move |s| {
            let get = GetIncidentSettings { bridge };
            let view = s.incident_settings(&get).unwrap();
            let p = ApplyIncidentSettings {
                bridge: get.bridge,
                revision: view.revision,
                change: IncidentChange::Remove {
                    id: view.saved.unwrap().id,
                },
            };
            crate::api::agents::incident::commit(s, &p, now, &reads, &ex).unwrap();
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        changes.take_pins().changes,
        vec![PinsChange::Removed { id: pin.id.clone() }]
    );
    let listed = f
        .api
        .store
        .call(|s| Ok(s.pins().unwrap().pins))
        .await
        .unwrap();
    assert!(listed.is_empty());
    executor.shutdown().await;
    drop((writer, executor));
    f.close().await;
}

#[tokio::test]
async fn resolved_alert_and_forgotten_bridge_push_oncall_pin_removed() {
    use armageddon_proto::local_api::pins::PinsChange;
    for how in ["resolved", "forget_bridge"] {
        let (f, finish) = captured(false, &[(20, 42), (21, 90)]).await;
        let (executor, writer) = live_executor(&f);
        let changes = f.links.changes().clone();
        changes.take_pins();
        writer.finish(finish).await.unwrap();
        let queued = changes.take_pins();
        assert_eq!(queued.changes.len(), 1, "{how}");
        let PinsChange::Changed { pin } = &queued.changes[0] else {
            panic!("{how}: {:?}", queued.changes);
        };
        let bridge = f.key.bridge.clone();
        let ex = executor.clone();
        f.api
            .store
            .call(move |s| {
                if how == "resolved" {
                    let resolved = serde_json::from_value(json!({
                        "id": "splunk:resolved:1",
                        "kind": "alert.resolved",
                        "scope": "saved:latency",
                        "subject": "splunk:search:ops/p95",
                        "occurred_at": t(32),
                        "fields": {"severity": "high"},
                    }))
                    .unwrap();
                    let receipt =
                        s.ingest_events_with_changes(&bridge, &[resolved], t(32).as_jiff())?;
                    assert!(receipt.response.rejected.is_empty());
                    ex.carry(receipt.executed);
                } else {
                    let out = s.forget_bridge(&bridge, t(32).as_jiff())?;
                    ex.carry(out);
                }
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            changes.take_pins().changes,
            vec![PinsChange::Removed { id: pin.id.clone() }],
            "{how}"
        );
        let listed = f
            .api
            .store
            .call(|s| Ok(s.pins().unwrap().pins))
            .await
            .unwrap();
        assert!(listed.is_empty(), "{how}");
        executor.shutdown().await;
        drop((writer, executor));
        f.close().await;
    }
}
