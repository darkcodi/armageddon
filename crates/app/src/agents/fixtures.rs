//! The three Agents frames, composed from the API examples. The Coder has a
//! question in this view, later than the list's in-progress test run.
use armageddon_proto::local_api::agents::{
    AgentSession,
    asks::{AskBrief, AskRow},
};
use serde_json::{Value, json};

pub fn read(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/local_api")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

pub fn investigator() -> AgentSession {
    serde_json::from_value(read("methods/agents.get.json")["response"]["result"].take()).unwrap()
}

pub fn coder() -> (AgentSession, AskRow) {
    let mut head =
        read("topics/agents.json")["response"]["result"]["snapshot"]["current"][1].take();
    let ask = read("objects/asks.json")
        .as_array()
        .unwrap()
        .iter()
        .find(|a| {
            a["what"]["ask"] == "question"
                && a["session"] == head["id"]
                && a["state"]["state"] == "waiting"
                && a["id"].as_str().unwrap().ends_with("ROUNDING1")
        })
        .unwrap()
        .clone();
    let ask: AskRow = serde_json::from_value(ask).unwrap();
    head["state"] = json!({"state":"needs_you","ask":AskBrief::of(&ask)});
    let examples = read("objects/transcript.json");
    let mut entries = vec![];
    for i in [6, 7, 11] {
        entries.push(examples[i]["entry"].clone());
    }
    // The tools and diff are in the goldens. The paragraph between them
    // comes from docs/design/mock/src/pages/agent-question.html.
    entries.insert(2,json!({
        "at":"2026-12-15T11:18:00Z",
        "what":{
            "entry":"words",
            "text":"`test_proration` fails because each line item is rounded before the sum. In minor units, a 3-way split of 100.00 gives 33.33 three times and loses a cent."
        }
    }));
    for (i, e) in entries.iter_mut().enumerate() {
        e["n"] = json!(i + 1);
    }
    entries.reverse();
    let session = serde_json::from_value(json!({"head":head,"entries":entries})).unwrap();
    (session, ask)
}

pub enum Review {
    Working,
    Failed,
    Done,
}

/// A synthetic transcript for the !118 list fixture. Keep the flag independent
/// of the workstream title and role, including a historical retryable failure.
pub fn reviewer(state: Review, automatic: bool) -> AgentSession {
    let mut head =
        read("topics/agents.json")["response"]["result"]["snapshot"]["earlier"][0].take();
    head["automatic_review"] = json!(automatic);
    let mut entries = vec![json!({
        "n":1, "at":"2026-12-15T11:17:00Z",
        "what":{"entry":"tool","call":{"tool":"read","path":"src/client.rs"},
            "outcome":{"status":"ok"},"took_ms":100}
    })];
    match state {
        Review::Working => {
            head.as_object_mut().unwrap().remove("ended_at");
            head["state"] = json!({"state":"working","doing":{"tool":"read","path":"src/client.rs"}});
        }
        Review::Failed => {
            head["state"] = json!({"state":"failed","why":{"failure":"error","text":"The checkout was unavailable"},"retry":true});
        }
        Review::Done => entries.insert(0, json!({
            "n":2, "at":"2026-12-15T11:19:00Z",
            "what":{"entry":"words","text":"In `src/client.rs`, a concurrent refill can keep the retry loop running past `max_retries`."}
        })),
    }
    serde_json::from_value(json!({"head":head,"entries":entries})).unwrap()
}

pub fn review_list(page: &AgentSession) -> Value {
    let mut topic = read("topics/agents.json")["response"]["result"].take();
    let list = &mut topic["snapshot"];
    if page.head.state.ended() {
        list["earlier"][0] = json!(page.head);
    } else {
        list["earlier"].as_array_mut().unwrap().remove(0);
        list["current"]
            .as_array_mut()
            .unwrap()
            .insert(1, json!(page.head));
    }
    topic
}

/// A completed automatic review, the exact pending finding and its stream.
pub fn linked_review() -> (AgentSession, Value, Value) {
    let mut page = reviewer(Review::Done, true);
    let card = read("../app/cards.json")["proposals"][6].take();
    page.entries.insert(
        0,
        serde_json::from_value(json!({
            "n":3, "at":"2026-12-15T11:20:00Z",
            "what":{"entry":"tool","call":{"tool":"propose_action","proposal":card["brief"]["id"]},
                "outcome":{"status":"ok"}}
        }))
        .unwrap(),
    );
    let ws = &card["brief"]["workstream"];
    let stream = json!({"head":{"id":ws["id"],"title":ws["title"],"state":"waiting","needs_you":1,
        "priority":"high","updated_at":"2026-12-15T11:20:00Z"},"decisions":[card["brief"]]});
    (page, card, stream)
}

/// The automatic search has an exact watched scope and offers no rule.
pub fn incident() -> (AgentSession, AskRow) {
    let mut page = investigator();
    let mut row = read("topics/inbox.json")["response"]["result"]["snapshot"]["asks"][0].take();
    let why = "Check splunk:search:checkout/p95 for latency (ms), every 60 seconds from 2026-12-15T10:51:00Z up to but excluding 2026-12-15T11:21:00Z. Saved search revision 7.";
    row["what"]["call"]["params"] = Value::String(
        json!({
            "limit":50, "query":"index=checkout | timechart span=1m p95(duration) as latency",
            "scope":"saved:checkout-p95"
        })
        .to_string(),
    );
    row["what"]["call"]["why"] = json!({"text":why,"chars":why.chars().count()});
    row["what"].as_object_mut().unwrap().remove("always_allow");
    let row: AskRow = serde_json::from_value(row).unwrap();
    page.head.automatic_incident = true;
    page.head.state = armageddon_proto::local_api::agents::SessionState::NeedsYou {
        ask: Box::new(AskBrief::of(&row)),
    };
    page.entries.retain(|e| e.n == 1);
    (page, row)
}

pub fn incident_list(page: &AgentSession) -> Value {
    let mut topic = read("topics/agents.json")["response"]["result"].take();
    let list = &mut topic["snapshot"];
    if page.head.state.ended() {
        list["current"].as_array_mut().unwrap().remove(0);
        list["earlier"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!(page.head));
    } else {
        list["current"][0] = json!(page.head);
    }
    topic
}
