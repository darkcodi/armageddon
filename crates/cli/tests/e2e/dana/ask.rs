//! BRIEF §10 through the app socket, private daemon and tool-free subprocess.
//! Only the child sees the framed evidence. Expected IDs come from the cards.

use super::{Api, E2e, MESSAGE, Proposal, SystemTimer, boot, get, read_db, scripted};
use crate::m4::{Bridge, bridge, card, propose};
use armageddon_proto::local_api::agents::{
    assistant::{AskCitation, AskDetail, AskDetails, AskReceipt, AskSelection, GetAskDetails},
    transcript::{EntryWhat, TranscriptPage},
};
use armageddon_proto::local_api::proposals::{ProposalState, What};
use serde_json::{Value, json};
use std::{fs, sync::Arc};

const FIRST: &str = "What am I blocking?";
const ANSWER: &str = "Dana is waiting for your reply about PAY-42. Sam has waited longer for your review of pay/api!118.";
const NEXT: &str = "Which comment is ready here?";
const COMMENT: &str = "Your review comment for Sam on pay/api!118 is ready.";
const REVIEW: &str = "gitlab:note:pay/api!118:88101";

async fn event_at(api: &mut Api, bridge: &str, id: &str) -> jiff::Timestamp {
    let found = api
        .ok("events.get", json!({"bridge":bridge,"id":id,"revision":1}))
        .await;
    found["event"]["occurred_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn seed(api: &mut Api, name: &str, at: Option<jiff::Timestamp>) -> Proposal {
    let mut params = card(name, "ask");
    if let Some(at) = at {
        params["cause"]["at"] = json!(at.to_string());
    }
    let id = propose(api, params).await;
    let proposal: Proposal = serde_json::from_value(get(api, &id).await).unwrap();
    assert_eq!(proposal.brief.state, ProposalState::Pending);
    assert_eq!(proposal.brief.id.as_str(), id);
    proposal
}

fn stream(proposal: &Proposal) -> AskCitation {
    AskCitation::Workstream {
        id: proposal.brief.workstream.as_ref().unwrap().id.clone(),
    }
}

async fn submit(api: &mut Api, request: &Value) -> AskReceipt {
    let receipt: AskReceipt =
        serde_json::from_value(api.ok("agents.ask", request.clone()).await).unwrap();
    assert!(
        matches!(&receipt.entry.what, EntryWhat::You { text } if text == &request["turn"]["text"])
    );
    receipt
}

async fn answered(e: &E2e, r: &AskReceipt) {
    e.until(
        &format!("agent:{}", r.session.as_str()),
        "Ask idle",
        async |api| {
            let view = api.ok("agents.get", json!({"session":r.session})).await;
            let state = view["head"]["state"]["state"].as_str().unwrap();
            assert!(
                matches!(state, "queued" | "working" | "idle"),
                "Ask ended {state}"
            );
            (state == "idle").then_some(())
        },
    )
    .await;
}

async fn conversation(api: &mut Api, r: &AskReceipt, turns: usize) -> (TranscriptPage, AskDetails) {
    let assistant = api.ok("agents.assistant", json!({})).await;
    assert_eq!(assistant["session"], r.session.as_str());
    let page: TranscriptPage = serde_json::from_value(
        api.ok("agents.transcript", json!({"session":r.session}))
            .await,
    )
    .unwrap();
    assert!(page.next.is_none());
    assert_eq!(page.entries.len(), turns * 2);
    let request = GetAskDetails {
        session: r.session.clone(),
        entries: page.entries.iter().rev().map(|e| e.n).collect(),
    };
    let details: AskDetails =
        serde_json::from_value(api.ok("agents.ask_details", json!(request)).await).unwrap();
    details.check_for(&request).unwrap();
    assert_eq!(details.details.len(), turns * 2);
    for (entry, detail) in page.entries.iter().rev().zip(&details.details) {
        assert!(detail.matches_entry(entry));
    }
    (page, details)
}

fn check_turn(
    page: &TranscriptPage,
    details: &AskDetails,
    r: &AskReceipt,
    selection: AskSelection,
    answer: &str,
    citations: Vec<AskCitation>,
) {
    assert_eq!(page.entries[1], r.entry);
    assert!(matches!(&page.entries[0].what, EntryWhat::Words { text } if text == answer));
    let question_n = r.entry.n;
    assert_eq!(page.entries[0].n, question_n + 1);
    assert_eq!(
        &details.details[details.details.len() - 2..],
        &[
            AskDetail::Question {
                n: question_n,
                selection
            },
            AskDetail::Answer {
                n: question_n + 1,
                question_n,
                citations,
                steps: vec![]
            }
        ]
    );
}

fn launches(e: &E2e, n: usize) {
    assert_eq!(
        fs::read_to_string(e.path("log/starts"))
            .unwrap()
            .lines()
            .count(),
        n
    );
    for file in ["stdin.jsonl", "stdin.txt", "argv.json", "env.json"] {
        assert!(!e.path(&format!("log/{file}")).exists());
    }
}

// The mock history itself creates suggestions. Keep every existing
// proposal, including those suggestions, at the same state and revision.
fn proposals(e: &E2e) -> Vec<(String, String, Option<u32>)> {
    let db = read_db(e);
    db.prepare("SELECT id, state_name, revision FROM proposals ORDER BY seq")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn no_effects(e: &E2e, bridges: &[Bridge]) {
    let db = read_db(e);
    for (table, n) in [
        ("workstreams", 3),
        ("agent_sessions", 1),
        ("agent_runs", 2),
        ("agent_asks", 0),
        ("agent_fetched", 0),
        ("notes", 0),
        ("approvals", 0),
        ("actions", 0),
        ("action_calls", 0),
    ] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, n, "{table}");
    }
    for b in bridges {
        assert!(b.calls.of("POST", "/v1/actions").is_empty());
        assert!(b.calls.of("POST", "/v1/requests").is_empty());
        assert!(b.all_executions().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_am_i_blocking_links_the_two_waits_and_resumes_without_acting() {
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    e.dev = true;
    let (program, env) = scripted(
        &e,
        &json!({"checked_panel":{
            "resume":false,"waits":0,"facts":{},"sources":[],"text":"unexpected launch"
        }}),
    );
    boot(&mut e, program, env).await;
    let mut app = e.api().await;
    let mut bridges = vec![];
    for name in ["slack", "jira", "gitlab"] {
        bridges.push(bridge(&mut e, &mut app, name, name).await);
    }
    // URL mocks anchor the story to startup. Dana's cause must match her
    // exact event. Sam's card dates the request just before the nearby
    // review event, which must not be offered as evidence of that request.
    let asked = event_at(&mut app, "slack", MESSAGE).await;
    let reviewed = event_at(&mut app, "gitlab", REVIEW).await - jiff::SignedDuration::from_secs(1);
    assert!(reviewed < asked);
    let dana = seed(&mut app, "reply-dana", Some(asked)).await;
    let sam = seed(&mut app, "comment-118", Some(reviewed)).await;
    let assigned = seed(&mut app, "assign-pay57", None).await;
    assert_ne!(stream(&dana), stream(&sam));
    assert_ne!(stream(&assigned), stream(&sam));
    for p in [&dana, &sam] {
        let ws = p.brief.workstream.as_ref().unwrap();
        let found = app
            .ok("workstreams.get", json!({"id":ws.id.as_str()}))
            .await;
        assert_eq!(found["head"]["id"], ws.id.as_str());
        assert_eq!(found["head"]["title"], ws.title);
        assert_eq!(found["decisions"][0]["id"], p.brief.id.as_str());
    }

    let before = proposals(&e);
    let reply = |resume: bool, facts: Value, text: &str, sources: [&str; 2]| {
        let spec = json!({"checked_panel":{"resume":resume,"facts":facts,"text":text,"sources":sources,"waits":2}});
        fs::write(e.path("script.json"), spec.to_string()).unwrap();
    };
    // Ask sees handles, never the IDs returned to the app. The oldest
    // wait is first in evidence. The answer mentions Dana first.
    reply(
        false,
        json!({
            "/question":FIRST, "/selection/kind":"none", "/evidence/selection":[],
            "/evidence/waits/0/by/name":"Sam Patel",
            "/evidence/waits/0/kind":"change.comment",
            "/evidence/waits/0/target":"gitlab:mr:pay/api!118",
            "/evidence/waits/0/workstream/title":"Review: pay/api!118 retry budget",
            "/evidence/waits/0/since":reviewed.to_string(),"/evidence/waits/0/card_only":true,
            "/evidence/waits/0/request":null,
            "/evidence/waits/1/by/name":"Dana Kim",
            "/evidence/waits/1/kind":"message.reply", "/evidence/waits/1/target":MESSAGE,
            "/evidence/waits/1/workstream/title":"PAY-42 Refund rounding",
            "/evidence/waits/1/since":asked.to_string(),"/evidence/waits/1/card_only":false,
            "/evidence/waits/1/request/kind":"message.mention"
        }),
        ANSWER,
        [
            "/evidence/waits/1/workstream/source",
            "/evidence/waits/0/workstream/source",
        ],
    );
    assert_eq!(app.ok("agents.assistant", json!({})).await, json!({}));
    assert!(!e.path("log/starts").exists());
    let question = json!({"key":"blocking","turn":{"turn":"question","text":FIRST,
        "selection":{"selection":"none"}}});
    let first = submit(&mut app, &question).await;
    drop(app);
    answered(&e, &first).await;
    let mut app = e.api().await;
    let (page, details) = conversation(&mut app, &first, 1).await;
    check_turn(
        &page,
        &details,
        &first,
        AskSelection::None,
        ANSWER,
        vec![stream(&dana), stream(&sam)],
    );
    assert_eq!(submit(&mut app, &question).await, first);
    let mut altered = question.clone();
    altered["turn"]["text"] = json!("Changed");
    assert_eq!(
        app.call("agents.ask", altered).await["error"]["code"],
        "conflict"
    );
    launches(&e, 1);

    reply(
        true,
        json!({
            "/question":NEXT, "/selection/kind":"workstream",
            "/evidence/selection/0/title":"Review: pay/api!118 retry budget",
            "/evidence/waits/0/by/name":"Sam Patel"
        }),
        COMMENT,
        ["/selection/source", "/evidence/waits/0/source"],
    );
    let selection = AskSelection::Workstream {
        id: sam.brief.workstream.as_ref().unwrap().id.clone(),
    };
    let follow = json!({"key":"which","expected_session":first.session,
        "turn":{"turn":"question","text":NEXT,"selection":selection}});
    let second = submit(&mut app, &follow).await;
    assert_eq!(second.session, first.session);
    answered(&e, &second).await;
    assert_eq!(submit(&mut app, &question).await, first);
    let (after, all) = conversation(&mut app, &second, 2).await;
    assert_eq!(after.entries[2..], page.entries);
    assert_eq!(all.details[..2], details.details);
    let What::Action(review) = &sam.brief.what else {
        panic!("expected Sam's comment")
    };
    check_turn(
        &after,
        &all,
        &second,
        selection,
        COMMENT,
        vec![
            stream(&sam),
            AskCitation::Proposal {
                id: sam.brief.id.clone(),
                revision: review.revision,
            },
        ],
    );
    for p in [&sam, &dana, &assigned] {
        let current: Proposal =
            serde_json::from_value(get(&mut app, p.brief.id.as_str()).await).unwrap();
        assert_eq!(current, *p);
    }
    drop(app);
    e.stop().await;
    launches(&e, 2);
    let trace = fs::read_to_string(e.path("log/turns")).unwrap();
    let rows: Vec<Vec<_>> = trace
        .lines()
        .map(|s| s.split_whitespace().collect())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], rows[1][0], "native session changed");
    assert_ne!(rows[0][1], rows[1][1], "turn handle reused");
    assert_ne!(rows[0][3], rows[1][2], "Sam's handle reused");
    assert_eq!(proposals(&e), before);
    no_effects(&e, &bridges);
}
