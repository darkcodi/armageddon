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
