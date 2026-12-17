//! Allowing Splunk to read does not approve a post to Slack.
use super::*;
use crate::m4;
use armageddon_mock::executions;
use armageddon_proto::{
    ActionRequest, ActionStatus, Outcome, PayloadHash,
    local_api::{
        ActivityId,
        activity::{ActivityPage, Happened},
        proposals::{Approver, Author, ConfirmedBy, Proposal, ProposalBrief, ProposalState, What},
    },
};

const TO: &str = "slack:channel:C0456";
const ORIGINAL: &str = concat!(
    "Splunk reported an alert at 2026-12-15 11:02 UTC (value 910, threshold 800). ",
    "Current status is unknown. Samples for Checkout p95 measured 910 ms at 11:02 UTC ",
    "and 701.5 ms at 11:03 UTC. Partial scan coverage from 11:00 UTC to 11:06 UTC."
);
const EDIT: &str = concat!(
    "Please check checkout latency. On 2026-12-15, p95 was 910 ms at 11:02 UTC ",
    "and 701.5 ms at 11:03 UTC. Partial coverage only. Current status is unknown."
);

fn quiet(e: &E2e, f: &Fixture) {
    let actions: u32 = read_db(e)
        .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(actions, 0);
    for (id, mock) in [("splunk", &f.splunk), ("slack", &f.slack)] {
        assert!(mock.calls.of("POST", "/v1/actions").is_empty());
        assert!(executions(&e.path(id)).unwrap().is_empty());
    }
}

async fn pending(e: &E2e, f: &Fixture, api: &mut Api, inbox: &mut m4::Inbox) -> Proposal {
    let (session, stream) = f.binding(e);
    inbox
        .until("one on-call message after the checked search", |rows| {
            rows.values().any(|row| row["what"]["type"] == "action")
        })
        .await;
    let mut actions = inbox
        .rows
        .values()
        .filter(|r| r["what"]["type"] == "action");
    let row = actions.next().unwrap();
    assert!(actions.next().is_none());
    let p: Proposal =
        serde_json::from_value(m4::get(api, row["id"].as_str().unwrap()).await).unwrap();
    assert_eq!(json!(p.brief), *row);
    assert_eq!(p.brief.state, ProposalState::Pending);
    assert!(p.brief.needs_you);
    let ws = p.brief.workstream.as_ref().unwrap();
    assert_eq!(ws.id.as_str(), stream);
    assert_eq!(ws.title, "Investigate search/checkout-p95");
    let view = wait::session(e, false).await;
    assert_eq!(view.head.id.as_str(), session);
    assert_eq!(view.head.workstream, p.brief.workstream);
    let mut calls = view.entries.iter().filter_map(|entry| match &entry.what {
        EntryWhat::Tool {
            call: ToolCall::ProposeAction { proposal: Some(id) },
            outcome: Some(outcome),
            ..
        } => {
            assert_eq!(outcome.status, OutcomeStatus::Ok);
            Some(id)
        }
        _ => None,
    });
    assert_eq!(calls.next(), Some(&p.brief.id));
    assert!(calls.next().is_none());
    // The app renders "Post in #checkout-oncall" only when place and
    // the exact payload destination agree.
    let What::Action(a) = &p.brief.what else {
        panic!("expected a post")
    };
    assert_eq!(a.kind.as_str(), "message.send");
    assert_eq!(a.revision, 1);
    assert_eq!(a.bridge.as_str(), "slack");
    assert_eq!(a.gist["to"], TO);
    let place = p.brief.place.as_ref().unwrap();
    assert_eq!(place.r#ref.as_ref().unwrap().as_str(), TO);
    assert_eq!(place.label, "#checkout-oncall");
    let mapping = f.saved.saved.as_ref().unwrap();
    let channel = mapping.config.channel.as_ref().unwrap();
    assert_eq!(channel.bridge, a.bridge);
    assert_eq!(channel.to.as_str(), TO);
    assert_eq!(channel.scope.as_str(), "channel:C0456");
    let (sender, enabled, hello) = slack(e);
    assert!(enabled);
    assert_eq!(channel.account, hello.account.unwrap().id);
    assert_eq!(channel.account.as_str(), "U0ZZZ");
    let saved_sender: [u8; 16] = read_db(e)
        .query_row(
            "SELECT m.channel_registration FROM incident_posts p
             JOIN incident_sessions s ON s.generation=p.generation
             JOIN incident_intake i ON i.seq=p.generation
             JOIN incident_searches m ON m.id=i.mapping AND m.generation=i.generation
             WHERE p.proposal=?1 AND p.bridge='slack' AND p.scope='channel:C0456' AND p.target=?2
             AND s.session_id=?3 AND s.request=?4 AND s.terminal IS NOT NULL
             AND m.id=?5 AND m.retired IS NULL",
            [
                p.brief.id.as_str(),
                TO,
                &session,
                f.result.call.request_id.as_str(),
                mapping.id.as_str(),
            ],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sender, saved_sender);
    let detail = p.action.as_ref().unwrap();
    assert!(detail.bridge_change.is_none() && detail.draft.is_none());
    assert!(detail.preconditions.is_empty());
    assert_eq!(detail.payload, json!({"to":TO,"text":ORIGINAL}));
    assert_eq!(p.payload_hash().unwrap().unwrap(), detail.payload_hash);
    assert_eq!(
        json!(detail.packet),
        json!({
            "why_now":"Splunk reported an alert at 2026-12-15 11:02 UTC",
            "risk":"Current status is unknown. Partial scan coverage from 2026-12-15 11:00 UTC to 2026-12-15 11:06 UTC.",
            "prepared_at":END,
            "sources":[
                {"bridge":"splunk","ref":SUBJECT,"label":"Splunk alert","note":"value 910, threshold 800","at":f.trigger.event.occurred_at},
                {"bridge":"splunk","ref":SUBJECT,"label":"Checkout p95","note":"2 samples from 2026-12-15 11:02 UTC to 2026-12-15 11:03 UTC","at":f.result.outcome.at}
            ],
            "provenance":{"by":"agent","role":"investigator","session":session}
        })
    );
    assert_eq!(
        json!(detail.context),
        json!({"charts":[{
            "title":"Checkout p95","unit":"ms","bridge":"splunk","from":START,"to":END,
            "points":[{"at":"2026-12-15T11:02:00Z","value":910},{"at":"2026-12-15T11:03:00Z","value":701.5}]
        }]})
    );
    p
}

async fn review(api: &mut Api, p: &Proposal) -> Value {
    let id = p.brief.id.as_str();
    let detail = p.action.as_ref().unwrap();
    let redirected = json!({"to":"slack:channel:C0123","text":EDIT});
    let hash = PayloadHash::of("message.send", &redirected, detail.preconditions.as_map()).unwrap();
    let refused = api
        .call(
            "proposals.edit_and_approve",
            json!({"id":id,"base_revision":1,"payload":redirected,"payload_hash":hash}),
        )
        .await;
    assert_eq!(refused["error"]["code"], "conflict");
    assert_eq!(m4::get(api, id).await, json!(p));
    let edit = json!({"to":TO,"text":EDIT});
    let mut params = json!({"id":id,"base_revision":1,"payload":edit});
    api.ok("proposals.save_draft", params.clone()).await;
    let saved: Proposal = serde_json::from_value(m4::get(api, id).await).unwrap();
    assert_eq!(saved.brief.state, ProposalState::Pending);
    let current = saved.action.as_ref().unwrap();
    assert_eq!(current.payload, detail.payload);
    assert_eq!(current.context, detail.context);
    let draft = current.draft.as_ref().unwrap();
    assert_eq!(draft.base_revision, 1);
    assert_eq!(draft.payload, edit);
    params["payload_hash"] = json!(detail.payload_hash);
    assert_eq!(
        api.call("proposals.edit_and_approve", params.clone()).await["error"]["code"],
        "conflict"
    );
    assert_eq!(m4::get(api, id).await, json!(saved));
    edit
}

async fn revoke(
    api: &mut Api,
    inbox: &mut m4::Inbox,
    settings: &IncidentSettings,
    id: &str,
) -> Proposal {
    let reviewed = m4::approval(api, id).await;
    let get = GetIncidentSettings {
        bridge: settings.bridge.clone(),
    };
    let current = read_settings(api, &get).await;
    assert_eq!(current.saved, settings.saved);
    let remove = ApplyIncidentSettings {
        bridge: get.bridge.clone(),
        revision: current.revision.clone(),
        change: IncidentChange::Remove {
            id: current.saved.as_ref().unwrap().id.clone(),
        },
    };
    current.check_change(&remove).unwrap();
    let removed = serde_json::from_value(
        api.ok("agents.apply_incident_settings", json!(remove))
            .await,
    )
    .unwrap();
    remove.check_result(&removed).unwrap();
    assert!(removed.saved.is_none());
    assert_eq!(read_settings(api, &get).await, removed);
    let row = inbox.row_in(id, "stale").await;
    assert_eq!(
        api.call("proposals.approve", reviewed).await["error"]["code"],
        "conflict"
    );
    let stale: Proposal = serde_json::from_value(m4::get(api, id).await).unwrap();
    assert_eq!(row, json!(stale.brief));
    assert!(matches!(stale.brief.state, ProposalState::Stale { .. }));
    stale
}

async fn activity(api: &mut Api, expected: &ProposalBrief) -> Option<ActivityId> {
    let page: ActivityPage =
        serde_json::from_value(api.ok("activity.list", json!({"limit":200})).await).unwrap();
    assert!(page.next.is_none());
    let mut actions = page
        .items
        .into_iter()
        .filter(|a| matches!(a.item, Happened::Action { .. }));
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

fn delivered(e: &E2e, f: &Fixture, p: &Proposal) {
    let ProposalState::Sent {
        approval,
        confirmed: ConfirmedBy::Bridge,
        receipt: Some(receipt),
        at,
        ..
    } = &p.brief.state
    else {
        panic!("expected Slack confirmation")
    };
    assert_eq!(approval.revision, 2);
    assert_eq!(approval.by, Approver::You);
    let posts = f.slack.calls.of("POST", "/v1/actions");
    let [post] = posts.as_slice() else {
        panic!("expected one Slack POST")
    };
    let call: ActionRequest = serde_json::from_value(post.json()).unwrap();
    assert_eq!(call.kind.as_str(), "message.send");
    assert_eq!(call.payload, json!({"to":TO,"text":EDIT}));
    assert_eq!(call.idempotency_key, approval.idempotency_key);
    assert_eq!(call.deadline, approval.deadline);
    let context = call.context.as_ref().unwrap();
    assert_eq!(
        context.proposal_id.as_ref().unwrap().as_str(),
        p.brief.id.as_str()
    );
    assert_eq!(context.revision, Some(approval.revision));
    assert_eq!(context.approved_at, Some(approval.at));
    let detail = p.action.as_ref().unwrap();
    assert_eq!(call.payload, detail.payload);
    assert_eq!(call.preconditions, detail.preconditions);
    assert_eq!(call.payload_hash().unwrap(), detail.payload_hash);
    assert!(detail.draft.is_none());
    let [edited, base] = detail.revisions.as_slice() else {
        panic!("one edit")
    };
    assert_eq!(edited.by, Author::You);
    assert_eq!(edited.revision, 2);
    assert_eq!(edited.payload, call.payload);
    assert_eq!(base.revision, 1);
    assert_eq!(
        base.by,
        Author::Agent {
            role: AgentRole::Investigator
        }
    );
    assert_eq!(base.payload, json!({"to":TO,"text":ORIGINAL}));
    let pushes = f.slack.pushes.of("POST", "/v1/outcomes");
    let [batch] = pushes.as_slice() else {
        panic!("one Slack final")
    };
    let [Outcome::Action(done)] =
        serde_json::from_value::<[Outcome; 1]>(batch.json()["outcomes"].clone()).unwrap()
    else {
        panic!("action outcome")
    };
    assert_eq!(done.idempotency_key, call.idempotency_key);
    assert_eq!(done.status, ActionStatus::Succeeded);
    assert_eq!(done.receipt.as_ref(), Some(receipt));
    assert_eq!(done.at, *at);
    let counts = executions(&e.path("slack")).unwrap();
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[approval.idempotency_key.as_str()], 1);
}

async fn approve(e: &E2e, f: &Fixture, api: &mut Api, p: &Proposal) -> Proposal {
    let id = p.brief.id.as_str();
    let edit = review(api, p).await;
    quiet(e, f);
    assert!(activity(api, &p.brief).await.is_none());
    let (approved, _) = m4::edit_and_approve(api, id, edit).await;
    let sent: Proposal = serde_json::from_value(m4::until_state(e, id, "sent").await).unwrap();
    assert_eq!(sent.brief.id, p.brief.id);
    let ProposalState::Sent {
        approval,
        receipt: Some(receipt),
        ..
    } = &sent.brief.state
    else {
        panic!("missing receipt")
    };
    assert_eq!(approved["state"]["approval"], json!(approval));
    delivered(e, f, &sent);
    // The sender is observed on the scheduled scan, not inferred from a
    // channel name or from the fact the POST succeeded.
    let posted = receipt.r#ref.as_ref().unwrap().as_str();
    let step = Duration::from_secs(61);
    f.timer.advance(step);
    f.clock.advance(step);
    let hit: FoundEvent = e
        .until("coverage", "the approved Slack message", async |api| {
            let response = api
                .call(
                    "events.get",
                    json!({"bridge":"slack","id":posted,"revision":1}),
                )
                .await;
            Some(serde_json::from_value(response.get("result")?.clone()).unwrap())
        })
        .await;
    assert_eq!(hit.event.id.as_str(), posted);
    assert_eq!(hit.bridge.as_str(), "slack");
    assert_eq!(source(e, &hit), slack(e).0);
    assert!(hit.event.scan_id.is_some() && hit.event.request_id.is_none());
    assert_eq!(hit.event.kind.as_str(), "message.channel");
    assert_eq!(hit.event.scope.unwrap().as_str(), "channel:C0456");
    assert_eq!(hit.event.location.unwrap().r#ref.unwrap().as_str(), TO);
    assert_eq!(hit.event.text.unwrap().as_str(), EDIT);
    let me = hit.event.actor.unwrap();
    assert!(me.is_me && !me.is_bot);
    assert_eq!(me.id.as_str(), "U0ZZZ");
    sent
}

async fn run(remove: bool) {
    let (f, mut e, config) = Fixture::start(true, true).await;
    let mut inbox = m4::Inbox::subscribe(&e).await;
    let mut api = e.api().await;
    let p = pending(&e, &f, &mut api, &mut inbox).await;
    quiet(&e, &f);
    assert!(activity(&mut api, &p.brief).await.is_none());
    let id = p.brief.id.as_str();
    let final_state = if remove {
        let stale = revoke(&mut api, &mut inbox, &f.saved, id).await;
        quiet(&e, &f);
        stale
    } else {
        approve(&e, &f, &mut api, &p).await
    };
    let action = activity(&mut api, &final_state.brief).await;
    drop(inbox);
    drop(api);
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    let mut api = e.api().await;
    assert_eq!(m4::get(&mut api, id).await, json!(final_state));
    assert_eq!(activity(&mut api, &final_state.brief).await, action);
    drop(api);
    e.stop().await;
    if remove {
        quiet(&e, &f)
    } else {
        delivered(&e, &f, &final_state)
    }
    assert!(f.splunk.calls.of("POST", "/v1/actions").is_empty());
    assert!(executions(&e.path("splunk")).unwrap().is_empty());
    assert_eq!(f.splunk.calls.of("POST", "/v1/requests").len(), 1);
    assert!(f.slack.calls.of("POST", "/v1/requests").is_empty());
    for mock in [f.slack, f.splunk] {
        mock.bridge.stop(Duration::from_secs(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_reviewed_words_reach_checkout_on_call() {
    run(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_the_saved_search_revokes_the_pending_post() {
    run(true).await;
}
