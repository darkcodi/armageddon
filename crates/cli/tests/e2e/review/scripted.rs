//! Sam asks for review again after the project is connected. Only the host
//! can acquire the object and diff in this test.

use std::{fs, sync::Arc};

use armageddon_agents::triage::{EventKey, Playbook, Rule, Ruled, TriageRecord, Why};
use armageddon_core::store::RequestState;
use armageddon_proto::events::Event;
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::{
    ProposalBrief, ProposalId,
    agents::{
        AgentPage, AgentSession, SessionState,
        transcript::{EntryWhat, OutcomeStatus, ToolCall},
    },
    proposals::{AgentRole, ProposalPage},
};
use armageddon_proto::requests::RequestCall;
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

use super::{MR, PROJECT, Project};
use crate::harness::{Api, E2e};
use crate::{dana, m4, requests};

mod approval;
mod watch;

async fn event(app: &mut Api, id: &str) -> Event {
    let found: FoundEvent = serde_json::from_value(
        app.ok(
            "events.get",
            json!({"bridge":"gitlab","id":id,"revision":1}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(found.bridge.as_str(), "gitlab");
    assert_eq!(found.event.id.as_str(), id);
    assert_eq!(found.revision, 1);
    found.event
}

async fn ask_again(e: &E2e, app: &mut Api, gitlab: &m4::Bridge) {
    let mut sam = event(app, "gitlab:note:pay/api!118:88101").await;
    assert_eq!(sam.actor.as_ref().unwrap().id.as_str(), "1012");
    assert_eq!(sam.kind.as_str(), "change.review_requested");
    assert_eq!(sam.subject.as_str(), MR);
    assert_eq!(sam.scope.as_ref().unwrap().as_str(), "project:pay/api");
    assert_eq!(
        sam.text.as_ref().unwrap().as_str(),
        "requested review from @zzz"
    );
    sam.id = "gitlab:note:pay/api!118:99001".try_into().unwrap();
    sam.url = Some(
        "https://gitlab.acme.dev/pay/api/-/merge_requests/118#note_99001"
            .try_into()
            .unwrap(),
    );
    sam.occurred_at = e.timer.now().into();
    sam.observed_at = None;
    sam.scan_id = None;
    let batch = json!({"events":[sam]});
    for (accepted, duplicates) in [(1, 0), (0, 1)] {
        let (status, body) = e.push(&gitlab.mock.token, "/v1/events", &batch).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["accepted"], accepted, "{body}");
        assert_eq!(body["duplicates"], duplicates, "{body}");
    }
    assert_eq!(event(app, sam.id.as_str()).await, sam);

    // An accepted delivery alone doesn't prove the host picked it up. The
    // intake's decision is stored for replay but has no app socket method.
    let key = EventKey::Stored {
        bridge: "gitlab".try_into().unwrap(),
        id: sam.id,
    };
    let from = sam.occurred_at;
    let decision = e
        .until("bridges", "triage of Sam's fresh request", async |_| {
            let to = e.timer.now().into();
            let records = e
                .running()
                .store()
                .call(move |s| s.triage_records(from, to, 100))
                .await
                .unwrap();
            records
                .into_iter()
                .flat_map(|r| {
                    serde_json::from_str::<TriageRecord>(&r.record)
                        .unwrap()
                        .events
                })
                .find(|entry| entry.id == key)
        })
        .await;
    let Ruled::Decided(verdict) = decision.ruled else {
        panic!("Sam's fresh request was skipped or sent to inference")
    };
    assert_eq!(
        verdict.why,
        Why::Rule {
            rule: Rule::ReviewRequested
        }
    );
    assert_eq!(verdict.playbook, Some(Playbook::Review));
}

fn nothing_sent(gitlab: &m4::Bridge) {
    assert!(gitlab.calls.of("POST", "/v1/actions").is_empty());
    assert!(gitlab.all_executions().is_empty());
}

struct Run {
    e: E2e,
    app: Api,
    gitlab: m4::Bridge,
    project: Project,
    session: AgentSession,
}

async fn review(findings: impl FnOnce(&Project) -> Value, summary: &str) -> Run {
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let project = Project::new(&e);
    let items = findings(&project);
    dana::boot_scripted_review(
        &mut e,
        &json!({"checked_review":{"diff":project.diff,"items":items}}),
    )
    .await;
    let (app, gitlab) = acquire(&mut e, &project).await;
    let session = completed(&e, summary).await;
    nothing_sent(&gitlab);
    Run {
        e,
        app,
        gitlab,
        project,
        session,
    }
}

async fn acquire(e: &mut E2e, project: &Project) -> (Api, m4::Bridge) {
    let mut app = e.api().await;
    let gitlab = m4::bridge(e, &mut app, "gitlab", project.scenario.to_str().unwrap()).await;
    let before = app
        .ok("agents.review_projects", json!({"bridge":"gitlab"}))
        .await;
    assert_eq!(before["projects"], json!([]));
    let saved = app
        .ok(
            "agents.apply_review_project",
            json!({
                "bridge":"gitlab","revision":before["revision"],
                "change":{"op":"connect","project":PROJECT,"directory":project.bare}
            }),
        )
        .await;
    assert_eq!(saved["projects"][0]["project"], PROJECT);
    assert_eq!(
        saved["projects"][0]["directory"],
        project.bare.to_str().unwrap()
    );
    assert!(gitlab.calls.of("POST", "/v1/requests").is_empty());
    nothing_sent(&gitlab);
    ask_again(e, &mut app, &gitlab).await;
    nothing_sent(&gitlab);
    // Wait for the relay, then correlate both persisted outcomes by request id.
    // Check the pair independently of arrival order.
    for (count, what) in [
        (1, "first automatic read after Sam's request"),
        (2, "second automatic read after Sam's request"),
    ] {
        gitlab.calls.until(what, |seen| {
            seen.iter()
                .filter(|s| s.method == "POST" && s.path == "/v1/requests")
                .count()
                >= count
        });
    }
    let mut calls: Vec<RequestCall> = gitlab
        .calls
        .of("POST", "/v1/requests")
        .iter()
        .map(|s| serde_json::from_value(s.json()).unwrap())
        .collect();
    calls.sort_by(|a, b| a.kind.as_str().cmp(b.kind.as_str()));
    let [diff, object] = calls.as_slice() else {
        panic!("expected exactly two reads")
    };
    assert_eq!(diff.kind.as_str(), "change.diff");
    assert_eq!(object.kind.as_str(), "object");
    assert_ne!(diff.request_id, object.request_id);
    for call in [object, diff] {
        assert_eq!(json!(call.params), json!({"ref":MR}));
        let read = requests::finished(e, &call.request_id).await;
        assert_eq!(read.bridge.as_str(), "gitlab");
        assert_eq!(read.kind, call.kind);
        assert_eq!(read.params, call.params);
        assert_eq!(read.state, RequestState::Completed);
        let answer = read.outcome.unwrap().result.unwrap();
        if call.kind.as_str() == "object" {
            assert_eq!(answer["ref"], MR);
            assert_eq!(answer["fields"]["head_sha"], project.head);
        } else {
            assert_eq!(answer, json!(project.diff));
        }
    }
    (app, gitlab)
}

async fn completed(e: &E2e, summary: &str) -> AgentSession {
    let head = e
        .until("agents", "one completed automatic review", async |app| {
            let page: AgentPage =
                serde_json::from_value(app.ok("agents.list", json!({})).await).unwrap();
            assert!(page.next.is_none() && page.sessions.len() <= 1);
            let head = page.sessions.into_iter().next()?;
            assert!(head.automatic_review);
            assert_eq!(head.role, AgentRole::Reviewer);
            match &head.state {
                SessionState::Queued { .. } | SessionState::Working { .. } => None,
                SessionState::Done { .. } => Some(head),
                other => panic!("unexpected automatic review state {other:?}"),
            }
        })
        .await;
    assert_eq!(
        head.state,
        SessionState::Done {
            summary: Some(summary.into())
        }
    );
    let session: AgentSession = serde_json::from_value(
        e.api()
            .await
            .ok("agents.get", json!({"session":head.id}))
            .await,
    )
    .unwrap();
    assert_eq!(session.head, head);
    assert!(session.next.is_none());
    session
}

impl Run {
    fn proposed(&self) -> Vec<&ProposalId> {
        self.session
            .entries
            .iter()
            .filter_map(|entry| match &entry.what {
                EntryWhat::Tool {
                    call: ToolCall::ProposeAction { proposal },
                    outcome,
                    ..
                } => {
                    assert_eq!(outcome.as_ref().unwrap().status, OutcomeStatus::Ok);
                    Some(proposal.as_ref().unwrap())
                }
                _ => None,
            })
            .collect()
    }

    async fn pending(&mut self) -> Vec<ProposalBrief> {
        let page: ProposalPage = serde_json::from_value(
            self.app
                .ok("proposals.list", json!({"filter":"needs_you"}))
                .await,
        )
        .unwrap();
        assert!(page.next.is_none());
        page.rows
    }

    async fn stop(&mut self) -> &m4::Bridge {
        self.stop_after_requests(2).await
    }

    async fn stop_after_requests(&mut self, expected: usize) -> &m4::Bridge {
        self.e.stop().await;
        assert_eq!(self.gitlab.calls.of("POST", "/v1/requests").len(), expected);
        assert_eq!(
            fs::read_to_string(self.e.path("log/reader")).unwrap(),
            "start\nchecked\n"
        );
        &self.gitlab
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sams_fresh_request_acquires_the_connected_change_once() {
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let project = Project::new(&e);
    dana::boot_scripted(
        &mut e,
        &json!({"checked_review":{"diff":project.diff,"items":[]}}),
    )
    .await;
    let (app, gitlab) = acquire(&mut e, &project).await;
    drop(app);
    e.stop().await;
    assert_eq!(gitlab.calls.of("POST", "/v1/requests").len(), 2);
    assert!(!e.path("log/reader").exists());
    nothing_sent(&gitlab);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_review_finishes_without_a_proposal_or_send() {
    let mut run = review(|_| json!([]), "0 findings").await;
    assert!(run.proposed().is_empty());
    assert!(run.pending().await.is_empty());
    nothing_sent(run.stop().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_reader_output_ends_the_bound_session_without_publishing_or_retrying() {
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let project = Project::new(&e);
    dana::boot_scripted_review(
        &mut e,
        &json!({"checked_review":{
            "diff":project.diff,
            "items":[{"kind":"issue", "text":"No file or line supplied."}]
        }}),
    )
    .await;
    let (mut app, gitlab) = acquire(&mut e, &project).await;
    let head = e
        .until("agents", "the automatic review refusal", async |api| {
            let page: AgentPage =
                serde_json::from_value(api.ok("agents.list", json!({})).await).unwrap();
            assert!(page.next.is_none() && page.sessions.len() <= 1);
            let head = page.sessions.into_iter().next()?;
            assert!(head.automatic_review && head.workstream.is_some());
            match head.state {
                SessionState::Failed { retry: false, .. } => Some(head),
                SessionState::Queued { .. } | SessionState::Working { .. } => None,
                _ => panic!("unexpected state for malformed findings"),
            }
        })
        .await;
    let session: AgentSession =
        serde_json::from_value(app.ok("agents.get", json!({"session":head.id})).await).unwrap();
    assert_eq!(session.head, head);
    let mut run = Run {
        e,
        app,
        gitlab,
        project,
        session,
    };
    assert!(run.pending().await.is_empty());
    assert!(run.proposed().is_empty());
    nothing_sent(run.stop().await);
}
