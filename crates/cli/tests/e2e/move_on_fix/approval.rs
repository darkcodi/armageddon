//! Only the comment is editable. Saving it cannot authorize a move.
use super::*;
use crate::{dana, m4};
use armageddon_mock::executions;
use armageddon_proto::{
    ActionRequest, ActionStatus, Outcome,
    jcs::PayloadHash,
    local_api::{
        ActivityId,
        activity::{ActivityPage, Happened},
        proposals::{Approver, Author, ConfirmedBy, Proposal, ProposalBrief, ProposalState, What},
    },
};

async fn pending(api: &mut Api, inbox: &mut m4::Inbox, link: &FixLink) -> Proposal {
    inbox
        .until("the linked ticket action", |rows| {
            rows.values().any(|r| r["what"]["type"] == "action")
        })
        .await;
    let mut actions = inbox
        .rows
        .values()
        .filter(|r| r["what"]["type"] == "action");
    let row = actions.next().unwrap();
    assert!(actions.next().is_none());
    let proposal: Proposal =
        serde_json::from_value(m4::get(api, row["id"].as_str().unwrap()).await).unwrap();
    assert_eq!(&json!(proposal.brief), row);
    assert_eq!(
        proposal.brief.workstream.as_ref().unwrap().id,
        link.workstream
    );
    assert_eq!(proposal.brief.state, ProposalState::Pending);
    let What::Action(action) = &proposal.brief.what else {
        panic!("expected an action")
    };
    assert_eq!(action.bridge, link.jira);
    assert_eq!(action.kind.as_str(), "ticket.transition");
    assert_eq!(action.revision, 1);
    let detail = proposal.action.as_ref().unwrap();
    assert!(detail.draft.is_none());
    assert_eq!(
        detail.payload,
        json!({"ticket":TICKET,"to_status":"In Review","comment":"Fix in pay/api!123."})
    );
    assert_eq!(
        json!(detail.preconditions),
        json!({"exists":true,"ticket_status":"In Progress"})
    );
    assert_eq!(
        proposal.payload_hash().unwrap().unwrap(),
        detail.payload_hash
    );
    proposal
}

async fn evidence(
    e: &E2e,
    bridges: (&PrivateMock, &PrivateMock),
    link: &FixLink,
    seq: i64,
    proposal: &Proposal,
) {
    let (gitlab, jira) = bridges;
    let first = object_call(gitlab, &link.gitlab, &link.change).request_id;
    let second = object_call(jira, &link.jira, &link.ticket).request_id;
    assert_ne!(first, second);
    let mr = receipt(e, gitlab, &link.gitlab, &link.change, &first).await;
    let ticket = receipt(e, jira, &link.jira, &link.ticket, &second).await;
    let detail = proposal.action.as_ref().unwrap();
    assert_eq!(
        json!(detail.packet.provenance),
        json!({"by":"playbook","name":"move-on-fix"})
    );
    let [source, pipeline, issue] = detail.packet.sources.as_slice() else {
        panic!("expected MR, pipeline, issue")
    };
    for (source, bridge, target, note, at) in [
        (source, &link.gitlab, CHANGE, HEAD, mr.fetched_at),
        (
            pipeline,
            &link.gitlab,
            PIPELINE,
            "Passed",
            "2026-12-15T11:25:00Z".parse().unwrap(),
        ),
        (issue, &link.jira, TICKET, "In Progress", ticket.fetched_at),
    ] {
        assert_eq!(source.bridge.as_ref(), Some(bridge));
        assert_eq!(source.r#ref.as_ref().unwrap().as_str(), target);
        assert_eq!(source.note.as_deref(), Some(note));
        assert_eq!(source.at, Some(at));
    }
    assert_eq!(
        json!(detail.context.objects),
        json!([
            {"bridge":"jira","fetched_at":ticket.fetched_at,"object":{"ref":TICKET,"fields":{"status":"In Progress"}}},
            {"bridge":"gitlab","fetched_at":mr.fetched_at,"object":{"ref":CHANGE,"fields":{"state":"opened","head_sha":HEAD,"pipeline_status":"success"}}}
        ])
    );
    scripted::check_binding(
        e,
        seq,
        link,
        "proposed",
        &first,
        Some(&second),
        Some(proposal.brief.id.as_str()),
    );
}

fn nothing_sent(e: &E2e, bridges: (&PrivateMock, &PrivateMock)) {
    let reserved: i64 = read_db(e)
        .query_row("SELECT count(*) FROM actions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(reserved, 0);
    for (id, mock) in [("gitlab", bridges.0), ("jira", bridges.1)] {
        assert!(mock.calls.of("POST", "/v1/actions").is_empty());
        assert!(executions(&e.path(id)).unwrap().is_empty());
    }
}

// Keep the expected edit independent of the writer's payload.
const COMMENT: &str = "Refund rounding is fixed in pay/api!123. Pipeline #5531 passed.";

async fn review_edit(api: &mut Api, proposal: &Proposal) -> Value {
    let id = proposal.brief.id.as_str();
    let original = proposal.action.as_ref().unwrap();
    let hash = |payload: &Value| {
        PayloadHash::of(
            "ticket.transition",
            payload,
            original.preconditions.as_map(),
        )
        .unwrap()
    };
    // Supply a matching hash, so only the immutable target can reject the edit.
    for (field, other) in [("ticket", "jira:issue:PAY-57"), ("to_status", "Done")] {
        let mut altered = original.payload.clone();
        altered[field] = json!(other);
        let rejected = api
            .call(
                "proposals.edit_and_approve",
                json!({"id":id,"base_revision":1,"payload":altered,"payload_hash":hash(&altered)}),
            )
            .await;
        assert_eq!(rejected["error"]["code"], "conflict", "changed {field}");
        assert_eq!(m4::get(api, id).await, json!(proposal));
    }
    let edit = json!({"ticket":TICKET,"to_status":"In Review","comment":COMMENT});
    let mut params = json!({"id":id,"base_revision":1,"payload":edit});
    api.ok("proposals.save_draft", params.clone()).await;
    let saved: Proposal = serde_json::from_value(m4::get(api, id).await).unwrap();
    assert_eq!(saved.brief.state, ProposalState::Pending);
    let detail = saved.action.as_ref().unwrap();
    assert_eq!(detail.payload, original.payload);
    assert_eq!(detail.preconditions, original.preconditions);
    let draft = detail.draft.as_ref().unwrap();
    assert_eq!(draft.base_revision, 1);
    assert_eq!(draft.payload, edit);
    // The unedited hash cannot authorize the reviewed comment.
    params["payload_hash"] = json!(original.payload_hash);
    let rejected = api.call("proposals.edit_and_approve", params.clone()).await;
    assert_eq!(rejected["error"]["code"], "conflict");
    assert_eq!(m4::get(api, id).await, json!(saved));
    params["payload_hash"] = json!(hash(&edit));
    params
}

async fn approve(e: &E2e, api: &mut Api, proposal: &Proposal, params: Value) -> Proposal {
    let approved: ProposalBrief =
        serde_json::from_value(api.ok("proposals.edit_and_approve", params.clone()).await).unwrap();
    assert_eq!(approved.id, proposal.brief.id);
    let ProposalState::Sending { approval, .. } = approved.state else {
        panic!("expected explicit approval")
    };
    assert_eq!(approval.by, Approver::You);
    assert_eq!(approval.revision, 2);
    let sent: Proposal =
        serde_json::from_value(m4::until_state(e, approved.id.as_str(), "sent").await).unwrap();
    let ProposalState::Sent {
        approval: recorded,
        receipt: Some(receipt),
        confirmed: ConfirmedBy::Bridge,
        ..
    } = &sent.brief.state
    else {
        panic!("expected Jira receipt")
    };
    assert_eq!(*recorded, approval);
    assert_eq!(
        receipt.r#ref.as_ref().unwrap().as_str(),
        format!(
            "jira:changelog:PAY-42:{}",
            receipt.external_id.as_ref().unwrap().as_str()
        )
    );
    let detail = sent.action.as_ref().unwrap();
    let original = proposal.action.as_ref().unwrap();
    assert!(detail.draft.is_none());
    assert_eq!(detail.payload, params["payload"]);
    assert_eq!(json!(detail.payload_hash), params["payload_hash"]);
    assert_eq!(detail.preconditions, original.preconditions);
    let [edited, base] = detail.revisions.as_slice() else {
        panic!("expected edit and original")
    };
    assert_eq!(edited.by, Author::You);
    assert_eq!(edited.revision, 2);
    assert_eq!(edited.payload, detail.payload);
    assert_eq!(base.revision, 1);
    assert_eq!(base.payload, original.payload);
    assert!(matches!(&base.by, Author::Playbook { name } if name.as_str() == "move-on-fix"));
    sent
}

fn check_post(e: &E2e, bridges: (&PrivateMock, &PrivateMock), sent: &Proposal) {
    let (gitlab, jira) = bridges;
    assert!(gitlab.calls.of("POST", "/v1/actions").is_empty());
    assert!(executions(&e.path("gitlab")).unwrap().is_empty());
    let ProposalState::Sent {
        approval,
        receipt,
        at,
        ..
    } = &sent.brief.state
    else {
        panic!("not sent")
    };
    let posts = jira.calls.of("POST", "/v1/actions");
    let [post] = posts.as_slice() else {
        panic!("expected exactly one Jira POST")
    };
    let post: ActionRequest = serde_json::from_value(post.json()).unwrap();
    let detail = sent.action.as_ref().unwrap();
    assert_eq!(post.kind.as_str(), "ticket.transition");
    let context = post.context.as_ref().unwrap();
    assert_eq!(
        context.proposal_id.as_ref().unwrap().as_str(),
        sent.brief.id.as_str()
    );
    assert_eq!(context.revision, Some(approval.revision));
    assert_eq!(context.approved_at, Some(approval.at));
    assert_eq!(post.idempotency_key, approval.idempotency_key);
    assert_eq!(post.deadline, approval.deadline);
    assert_eq!(post.preconditions, detail.preconditions);
    assert_eq!(post.payload, detail.payload);
    assert_eq!(post.payload_hash().unwrap(), detail.payload_hash);
    let pushes = jira.pushes.of("POST", "/v1/outcomes");
    let mut finals = pushes
        .iter()
        .flat_map(|push| {
            serde_json::from_value::<Vec<Outcome>>(push.json()["outcomes"].clone()).unwrap()
        })
        .filter_map(|outcome| match outcome {
            Outcome::Action(action) => Some(action),
            Outcome::Request(_) => None,
        });
    let confirmed = finals.next().unwrap();
    assert!(finals.next().is_none());
    assert_eq!(confirmed.status, ActionStatus::Succeeded);
    assert_eq!(confirmed.idempotency_key, approval.idempotency_key);
    assert_eq!(confirmed.receipt, *receipt);
    assert_eq!(confirmed.at, *at);
    let performed = executions(&e.path("jira")).unwrap();
    assert_eq!(performed.len(), 1);
    assert_eq!(performed[approval.idempotency_key.as_str()], 1);
}

async fn activity(api: &mut Api, expected: &ProposalBrief) -> Option<ActivityId> {
    let page: ActivityPage =
        serde_json::from_value(api.ok("activity.list", json!({"limit":200})).await).unwrap();
    assert!(page.next.is_none());
    let mut actions = page
        .items
        .into_iter()
        .filter(|row| matches!(row.item, Happened::Action { .. }));
    if !matches!(expected.state, ProposalState::Sent { .. }) {
        assert!(actions.next().is_none());
        return None;
    }
    let action = actions.next().unwrap();
    assert!(actions.next().is_none());
    assert_eq!(
        action.item,
        Happened::Action {
            proposal: expected.clone(),
            answered: None
        }
    );
    Some(action.id)
}

enum Case {
    Approve,
    NewPipeline,
    MovedTicket,
}

async fn failed_pipeline(e: &E2e) {
    let next = "gitlab:pipeline:pay/api#5532";
    let event = json!({"id":next,"subject":next,"scope":"project:pay/api","kind":"pipeline.failed",
      "occurred_at":e.timer.now(),"refs":[CHANGE],
      "fields":{"status":"failed","ref":"fix/refund-rounding","sha":HEAD,"failed_jobs":["test_refund_rounding"]}});
    let (status, body) = e
        .push(&e.token("gitlab"), "/v1/events", &json!({"events":[event]}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["accepted"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_approved_comment_moves_pay_42_once() {
    run(Case::Approve).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_pipeline_stales_the_pending_move() {
    run(Case::NewPipeline).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_ticket_transition_stales_the_pending_move() {
    run(Case::MovedTicket).await;
}

async fn run(case: Case) {
    let story = gitlab_story();
    let timer = Arc::new(ManualTimer::new(story.now().as_jiff()));
    let clock = FakeClock::manual_at(story.now());
    let mut e = E2e::prepare(timer.clone());
    let config = dana::scripted_moves(&e, &scripted::script());
    e.boot_with_agents(config(&e)).await;
    let mut api = e.api().await;
    api.ok("first_run.done", json!({})).await;
    let (gitlab, jira) = register(&e, &mut api, &clock, story).await;
    let bridges = (&gitlab, &jira);
    let mut inbox = m4::Inbox::subscribe(&e).await;
    let (_, _, seq, link) = fresh_pipeline(&e, &mut api, &timer, &clock).await;
    scripted::triaged(&e, seq).await;
    let proposal = pending(&mut api, &mut inbox, &link).await;
    evidence(&e, bridges, &link, seq, &proposal).await;
    nothing_sent(&e, bridges);
    let id = proposal.brief.id.as_str();
    let final_state = match case {
        Case::Approve => {
            let reviewed = review_edit(&mut api, &proposal).await;
            nothing_sent(&e, bridges);
            assert!(activity(&mut api, &proposal.brief).await.is_none());
            let sent = approve(&e, &mut api, &proposal, reviewed).await;
            check_post(&e, bridges, &sent);
            sent
        }
        Case::NewPipeline | Case::MovedTicket => {
            let reviewed = m4::approval(&mut api, id).await;
            let step = Duration::from_secs(1);
            timer.advance(step);
            clock.advance(step);
            if matches!(case, Case::NewPipeline) {
                failed_pipeline(&e).await;
            } else {
                scripted::moved(&e).await;
            }
            let row = inbox.row_in(id, "stale").await;
            let refused = api.call("proposals.approve", reviewed).await;
            assert_eq!(refused["error"]["code"], "conflict");
            let stale: Proposal = serde_json::from_value(m4::get(&mut api, id).await).unwrap();
            assert_eq!(json!(stale.brief), row);
            assert!(matches!(stale.brief.state, ProposalState::Stale { .. }));
            nothing_sent(&e, bridges);
            stale
        }
    };
    let action = activity(&mut api, &final_state.brief).await;
    drop(inbox);
    drop(api);
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    let mut app = e.api().await;
    assert_eq!(m4::get(&mut app, id).await, json!(final_state));
    assert_eq!(activity(&mut app, &final_state.brief).await, action);
    drop(app);
    e.stop().await;
    if action.is_some() {
        check_post(&e, bridges, &final_state);
    } else {
        nothing_sent(&e, bridges);
    }
    for mock in [gitlab, jira] {
        assert_eq!(mock.calls.of("POST", "/v1/requests").len(), 1);
        mock.bridge.stop(Duration::from_secs(5)).await;
    }
}
