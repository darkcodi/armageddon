//! The only proposal here comes from the real review writer. The card fixture
//! supplies the comment text for the model script, never a proposal or packet.

use armageddon_proto::{
    ActionRequest,
    jcs::PayloadHash,
    local_api::{
        activity::{ActivityPage, Happened},
        proposals::{
            AgentRole, Approver, Author, ConfirmedBy, Proposal, ProposalBrief, ProposalState,
            Provenance, What,
        },
    },
    review_diff::Index,
};
use serde_json::{Value, json};

use super::{MR, Project, Run, m4, nothing_sent, review};
use crate::review::{git, lines};

const SUMMARY: &str = "1 finding, 2 nitpicks held back";
const UNCERTAIN: &str = "Concurrent refill was not reproduced.";
const NITS: [&str; 2] = ["Rename processor to flaky.", "Rename charged to result."];

fn findings(project: &Project, payload: &Value) -> Value {
    let tests = project
        .diff
        .files
        .iter()
        .find(|f| f.path.as_str() == "tests/retry.rs")
        .unwrap();
    let committed = git(
        project.bare.parent().unwrap(),
        &[
            "--git-dir=pay.git",
            "show",
            &format!("{}:tests/retry.rs", project.head),
        ],
    );
    assert_eq!(committed, lines(&tests.diff, true));
    assert_eq!(
        committed.lines().nth(11).unwrap().trim(),
        "assert_eq!(processor.calls(), 2);"
    );

    let at = |line: u32| json!({"path":"tests/retry.rs","line":line,"side":"new"});
    let support = at(12);
    let index = Index::new(&project.diff.files).unwrap();
    for p in [payload["position"].clone(), support.clone(), at(6), at(9)] {
        assert!(index.contains(&serde_json::from_value(p).unwrap()));
    }
    json!([
        {"kind":"nit","position":at(6),"text":NITS[0],"uncertainty":"Naming preference."},
        {"kind":"issue","position":payload["position"],"text":payload["text"],
            "support":support,"uncertainty":UNCERTAIN},
        {"kind":"nit","position":at(9),"text":NITS[1],"uncertainty":"Naming preference."}
    ])
}

async fn pending_review(run: &mut Run, payload: &Value) -> Proposal {
    let rows = run.pending().await;
    let [row] = rows.as_slice() else {
        panic!("expected one pending comment")
    };
    assert_eq!(run.proposed(), [&row.id]);
    assert_eq!(row.state, ProposalState::Pending);
    assert_eq!(row.workstream, run.session.head.workstream);
    let What::Action(action) = &row.what else {
        panic!("expected an action")
    };
    assert_eq!(action.bridge.as_str(), "gitlab");
    assert_eq!(action.kind.as_str(), "change.comment");
    assert_eq!(action.revision, 1);
    let proposal: Proposal =
        serde_json::from_value(m4::get(&mut run.app, row.id.as_str()).await).unwrap();
    assert_eq!(&proposal.brief, row);
    let detail = proposal.action.as_ref().unwrap();
    assert_eq!(&detail.payload, payload);
    assert_eq!(
        proposal.payload_hash().unwrap().unwrap(),
        detail.payload_hash
    );
    assert_eq!(
        json!(detail.preconditions),
        json!({"change_head_sha": run.project.head, "exists":true})
    );
    let context = detail.context.diff.as_ref().unwrap();
    assert_eq!(context.bridge.as_str(), "gitlab");
    assert_eq!(context.diff.head_sha, run.project.diff.head_sha);
    assert_eq!(context.diff.base_sha, run.project.diff.base_sha);
    assert!(context.diff.files.contains(&run.project.diff.files[0]));
    let packet = &detail.packet;
    assert_eq!(
        packet.provenance,
        Provenance::Agent {
            role: AgentRole::Reviewer,
            session: run.session.head.id.clone()
        }
    );
    assert_eq!(packet.summary.as_deref(), Some(SUMMARY));
    assert_eq!(packet.checked.len(), 1);
    assert_eq!(packet.checked[0].text, UNCERTAIN);
    assert!(!packet.checked[0].verified);
    assert_eq!(packet.sources.len(), 2);
    for (source, label) in packet
        .sources
        .iter()
        .zip(["src/client.rs:118", "tests/retry.rs:12"])
    {
        assert_eq!(source.label, label);
        assert_eq!(source.bridge.as_ref().unwrap().as_str(), "gitlab");
        assert_eq!(source.r#ref.as_ref().unwrap().as_str(), MR);
        assert_eq!(
            source.note,
            Some(format!("New side · {}", run.project.head))
        );
    }
    for nit in NITS {
        assert!(!json!(proposal).to_string().contains(nit));
        assert!(!json!(run.session).to_string().contains(nit));
    }
    proposal
}

async fn edit_and_approve(run: &mut Run, proposal: &Proposal, edited: &Value) -> ProposalBrief {
    let original = proposal.action.as_ref().unwrap();
    let id = &proposal.brief.id;
    let mut params = json!({"id":id,"base_revision":1,"payload":edited});
    run.app.ok("proposals.save_draft", params.clone()).await;
    let saved: Proposal = serde_json::from_value(m4::get(&mut run.app, id.as_str()).await).unwrap();
    let draft = saved.action.as_ref().unwrap().draft.as_ref().unwrap();
    assert_eq!(draft.base_revision, 1);
    assert_eq!(&draft.payload, edited);
    assert_eq!(saved.brief.state, ProposalState::Pending);
    nothing_sent(&run.gitlab);

    // The hash of the unedited text cannot authorize the edited payload.
    params["payload_hash"] = json!(original.payload_hash);
    let refused = run
        .app
        .call("proposals.edit_and_approve", params.clone())
        .await;
    assert_eq!(refused["error"]["code"], "conflict");
    let unchanged: Proposal =
        serde_json::from_value(m4::get(&mut run.app, id.as_str()).await).unwrap();
    assert_eq!(unchanged, saved);
    nothing_sent(&run.gitlab);

    params["payload_hash"] =
        json!(PayloadHash::of("change.comment", edited, original.preconditions.as_map()).unwrap());
    serde_json::from_value(run.app.ok("proposals.edit_and_approve", params).await).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_reviewed_edit_reaches_gitlab_and_activity() {
    let payload = m4::card("comment-118", "script")["payload"].clone();
    assert_eq!(payload["change"], MR);
    assert_eq!(
        payload["position"],
        json!({"path":"src/client.rs","side":"new","line":118})
    );
    let mut run = review(|project| findings(project, &payload), SUMMARY).await;
    let proposal = pending_review(&mut run, &payload).await;
    let mut edited = payload.clone();
    edited["text"] = json!(
        "Could we cap attempts at `max_retries`?\nA concurrent refill can keep the loop running.\n"
    );
    let approved = edit_and_approve(&mut run, &proposal, &edited).await;
    assert_eq!(approved.id, proposal.brief.id);
    let ProposalState::Sending { approval, .. } = &approved.state else {
        panic!("expected approval")
    };
    assert_eq!(approval.by, Approver::You);
    assert_eq!(approval.revision, 2);
    let sent: Proposal =
        serde_json::from_value(m4::until_state(&run.e, approved.id.as_str(), "sent").await)
            .unwrap();
    let ProposalState::Sent {
        approval: final_approval,
        receipt: Some(receipt),
        confirmed: ConfirmedBy::Bridge,
        ..
    } = &sent.brief.state
    else {
        panic!("expected a bridge receipt")
    };
    assert_eq!(final_approval, approval);
    assert_eq!(
        receipt.r#ref.as_ref().unwrap().as_str(),
        format!(
            "gitlab:note:pay/api!118:{}",
            receipt.external_id.as_ref().unwrap().as_str()
        )
    );
    let detail = sent.action.as_ref().unwrap();
    assert!(detail.draft.is_none());
    assert_eq!(detail.payload, edited);
    assert_eq!(
        detail.preconditions,
        proposal.action.as_ref().unwrap().preconditions
    );
    let [current, original] = detail.revisions.as_slice() else {
        panic!("expected the edit and the original")
    };
    assert_eq!(current.revision, 2);
    assert_eq!(current.by, Author::You);
    assert_eq!(current.payload, edited);
    assert_eq!(current.payload_hash, detail.payload_hash);
    assert_eq!(original.revision, 1);
    assert_eq!(original.payload, payload);
    assert_eq!(sent.payload_hash().unwrap().unwrap(), detail.payload_hash);

    let activity: ActivityPage =
        serde_json::from_value(run.app.ok("activity.list", json!({"limit":50})).await).unwrap();
    assert!(activity.next.is_none());
    let actions: Vec<_> = activity
        .items
        .iter()
        .filter_map(|row| match &row.item {
            Happened::Action { proposal, .. } => Some(proposal),
            _ => None,
        })
        .collect();
    assert_eq!(actions, [&sent.brief]);

    let gitlab = run.stop().await;
    let posts = gitlab.calls.of("POST", "/v1/actions");
    assert_eq!(posts.len(), 1);
    let post: ActionRequest = serde_json::from_value(posts[0].json()).unwrap();
    assert_eq!(post.kind.as_str(), "change.comment");
    assert_eq!(post.payload, edited);
    assert_eq!(post.payload_hash().unwrap(), detail.payload_hash);
    assert_eq!(post.preconditions, detail.preconditions);
    assert_eq!(post.idempotency_key, approval.idempotency_key);
    assert_eq!(post.deadline, approval.deadline);
    assert_eq!(gitlab.all_executions().len(), 1);
    assert_eq!(gitlab.executions(post.idempotency_key.as_str()), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_head_stales_both_live_comments_before_the_group_can_send() {
    use crate::{dana, harness::E2e};
    use armageddond::timer::SystemTimer;
    use std::sync::Arc;

    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let project = Project::new(&e);
    let items = json!([
        {"kind":"issue","position":{"path":"src/client.rs","side":"new","line":118},
         "text":"What bounds this retry loop?","uncertainty":"I have not timed the refill."},
        {"kind":"issue","position":{"path":"tests/retry.rs","side":"new","line":12},
         "text":"Does this include the initial attempt?","uncertainty":"I have not run this test."}
    ]);
    dana::boot_scripted_review(
        &mut e,
        &json!({"checked_review":{
            "diff":project.diff,"items":items
        }}),
    )
    .await;
    let mut inbox = m4::Inbox::subscribe(&e).await;
    assert!(inbox.rows.is_empty());
    let (app, gitlab) = super::acquire(&mut e, &project).await;
    let session = super::completed(&e, "2 findings").await;
    let mut run = Run {
        e,
        app,
        gitlab,
        project,
        session,
    };
    let ws = run.session.head.workstream.clone().unwrap();
    assert_eq!(run.pending().await.len(), 2);
    // Transcript entries arrive newest first. Compare the original model
    // order with the two distinct revision-one cards on the live topic.
    let ids: Vec<_> = run.proposed().into_iter().rev().cloned().collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    let mut reviewed = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let row = inbox.row_in(id.as_str(), "pending").await;
        let detail = m4::get(&mut run.app, id.as_str()).await;
        assert_eq!(row, detail["brief"]);
        assert_eq!(row["workstream"]["id"], json!(ws.id));
        assert_eq!(row["what"]["revision"], 1);
        let action = &detail["action"];
        assert_eq!(action["payload"]["position"], items[i]["position"]);
        assert_eq!(action["payload"]["text"], items[i]["text"]);
        assert_eq!(action["preconditions"]["change_head_sha"], run.project.head);
        reviewed.push(m4::approval(&mut run.app, id.as_str()).await);
    }
    let snapshot = run.app.ok("autonomy.get", json!({})).await;
    let group = json!({"workstream":ws.id,"revision":snapshot["revision"],"items":reviewed});
    nothing_sent(&run.gitlab);

    let next = json!({"id":"gitlab:push:pay/api!118:next","kind":"change.updated",
        "occurred_at":run.e.timer.now(),"scope":"project:pay/api","subject":MR,
        "fields":{"head_sha":run.project.base}});
    let (status, body) = run
        .e
        .push(
            &run.gitlab.mock.token,
            "/v1/events",
            &json!({"events":[next]}),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["accepted"], 1);
    for id in ids {
        let changed = inbox.row_in(id.as_str(), "stale").await;
        assert_eq!(changed["state"]["changed"], MR);
    }
    let refused = run.app.call("proposals.approve_workstream", group).await;
    assert_eq!(refused["error"]["code"], "conflict");
    nothing_sent(run.stop().await);
}
