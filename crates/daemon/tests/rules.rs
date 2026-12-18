//! Settings → Rules and memory over the socket (M9-rules-serve): each `rules.*` and
//! `memories.*` method read from or written to core's rules book, with core's refusals as they
//! are. Every answer has its method fixture's shape: the same keys, and the same kind of value
//! at each, all the way down.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::api::{Client, Harness, Options};
use serde_json::{Value, json};

/// The method's fixture: its request's params and its answer's result.
fn fixture(method: &str) -> (Value, Value) {
    let path = format!(
        "{}/../../fixtures/local_api/methods/{method}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let golden: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    (
        golden["request"]["params"].clone(),
        golden["response"]["result"].clone(),
    )
}

/// What a value is, without what it says: an object's keys each with its shape, an array's
/// first item's shape, and a scalar's kind. `skip` leaves out the keys whose kind the
/// fixture shows another variant of.
fn shape(v: &Value, skip: &[&str]) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .filter(|(k, _)| !skip.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), shape(v, skip)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Array(a) => json!([a.first().map(|v| shape(v, skip))]),
        Value::String(_) => json!("string"),
        Value::Number(_) => json!("number"),
        Value::Bool(_) => json!("bool"),
        Value::Null => json!("null"),
    }
}

/// `answer` has the shape of `method`'s fixture result.
fn like(method: &str, answer: &Value, skip: &[&str]) {
    let (_, result) = fixture(method);
    assert_eq!(
        shape(answer, skip),
        shape(&result, skip),
        "{method}: {answer}"
    );
}

async fn started() -> (Harness, Client) {
    let h = Harness::start(Options::default()).await;
    let app = h.app().await;
    (h, app)
}

/// A rule that does what `method`'s fixture rule does, added as the person says it.
async fn rule_like(app: &mut Client, method: &str, name: &str) -> Value {
    let (_, result) = fixture(method);
    app.ok("rules.add", json!({"name": name, "does": result["does"]}))
        .await
}

fn ids(list: &Value) -> Vec<&str> {
    list["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect()
}

/// Each rules method answers, from core's book, in its fixture's shape.
#[tokio::test]
async fn each_rules_method_reads_and_writes_the_book() {
    let (h, mut app) = started().await;
    assert_eq!(
        app.ok("rules.list", json!({})).await,
        json!({"rules": [], "memories": []})
    );

    let (params, _) = fixture("rules.add");
    let added = app.ok("rules.add", params.clone()).await;
    like("rules.add", &added, &[]);
    assert_eq!(
        (added["name"].clone(), added["does"].clone()),
        (params["name"].clone(), params["does"].clone())
    );
    assert_eq!(added["version"], 1);
    let id = added["id"].as_str().unwrap().to_owned();

    let edited = app
        .ok(
            "rules.edit",
            json!({"id": id, "version": 1, "name": "Keep Jira comments short"}),
        )
        .await;
    like("rules.edit", &edited, &[]);
    assert_eq!(
        (edited["version"].clone(), edited["name"].clone()),
        (json!(2), json!("Keep Jira comments short"))
    );
    let history = app.ok("rules.history", json!({"id": id})).await;
    like("rules.history", &history, &[]);
    let changes: Vec<&Value> = history["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| &v["change"]["change"])
        .collect();
    assert_eq!(changes, [&json!("edited"), &json!("added")]);

    let asks = rule_like(
        &mut app,
        "rules.set_enabled",
        "Ask before moving OPS tickets",
    )
    .await;
    let ask = asks["id"].as_str().unwrap().to_owned();
    let off = app
        .ok(
            "rules.set_enabled",
            json!({"id": ask, "version": 1, "enabled": false}),
        )
        .await;
    assert_eq!(
        (off["enabled"].clone(), off["version"].clone()),
        (json!(false), json!(2))
    );
    let on = app
        .ok(
            "rules.set_enabled",
            json!({"id": ask, "version": 2, "enabled": true}),
        )
        .await;
    like("rules.set_enabled", &on, &[]);
    assert_eq!(on["version"], 3);

    let never = rule_like(&mut app, "rules.remove", "Never post in #random").await;
    let gone = never["id"].as_str().unwrap().to_owned();
    let removed = app
        .ok("rules.remove", json!({"id": gone, "version": 1}))
        .await;
    like("rules.remove", &removed, &[]);
    assert_eq!(removed["removed"], true);
    assert_eq!(
        ids(&app.ok("rules.list", json!({})).await),
        [id.as_str(), ask.as_str()]
    );
    let e = app
        .err(
            "rules.edit",
            json!({"id": gone, "version": 2, "name": "Back"}),
        )
        .await;
    assert_eq!(e["code"], "not_found", "{e}");

    let back = app
        .ok("rules.undo", json!({"id": gone, "version": 2}))
        .await;
    like("rules.undo", &back, &[]);
    assert_eq!(back["version"], 3);
    let list = app.ok("rules.list", json!({})).await;
    // Each rule is its own last answer: its shape is that method's fixture's.
    let (_, book) = fixture("rules.list");
    assert_eq!(
        shape(&list["rules"], &["does", "origin"]),
        shape(&book["rules"], &["does", "origin"])
    );
    assert_eq!(ids(&list), [id.as_str(), ask.as_str(), gone.as_str()]);
    assert_eq!(list["rules"][2], back);
    h.stop_now().await;
}

/// Each memories method answers, from core's book, in its fixture's shape. The fixtures'
/// removed memory was learned; one the person adds is theirs, so its origin is left out there.
#[tokio::test]
async fn each_memories_method_reads_and_writes_the_book() {
    let (h, mut app) = started().await;
    let (params, _) = fixture("memories.add");
    let added = app.ok("memories.add", params.clone()).await;
    like("memories.add", &added, &[]);
    assert_eq!(
        (added["text"].clone(), added["version"].clone()),
        (params["text"].clone(), json!(1))
    );
    let id = added["id"].as_str().unwrap().to_owned();
    let edited = app
        .ok(
            "memories.edit",
            json!({"id": id, "version": 1, "text": "Priya and Sam own the staging certificates"}),
        )
        .await;
    like("memories.edit", &edited, &[]);
    assert_eq!(edited["version"], 2);

    let spelling = app
        .ok("memories.add", json!({"text": "Uses British spelling"}))
        .await;
    let gone = spelling["id"].as_str().unwrap().to_owned();
    let removed = app
        .ok("memories.remove", json!({"id": gone, "version": 1}))
        .await;
    like("memories.remove", &removed, &["origin"]);
    assert_eq!(removed["removed"], true);
    let e = app
        .err(
            "memories.edit",
            json!({"id": gone, "version": 2, "text": "Back"}),
        )
        .await;
    assert_eq!(e["code"], "not_found", "{e}");
    let back = app
        .ok("memories.undo", json!({"id": gone, "version": 2}))
        .await;
    like("memories.undo", &back, &["origin"]);
    assert_eq!(back["version"], 3);
    let history = app.ok("memories.history", json!({"id": gone})).await;
    like("memories.history", &history, &[]);
    let changes: Vec<&Value> = history["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| &v["change"]["change"])
        .collect();
    assert_eq!(
        changes,
        [&json!("undone"), &json!("removed"), &json!("added")]
    );
    assert_eq!(history["versions"][0]["change"]["to"], 1);
    let list = app.ok("rules.list", json!({})).await;
    assert_eq!(list["memories"], json!([edited, back]));
    let (_, book) = fixture("rules.list");
    assert_eq!(
        shape(&list["memories"], &["origin"]),
        shape(&book["memories"], &["origin"])
    );
    h.stop_now().await;
}

/// Core's refusals as they are: a stale version is conflict, an unknown id not_found, an undo
/// with nothing before it invalid at `version`, and no room invalid at the field that adds.
#[tokio::test]
async fn the_books_refusals_reach_the_caller_as_they_are() {
    let (h, mut app) = started().await;
    let rule = app.ok("rules.add", fixture("rules.add").0).await;
    let memory = app.ok("memories.add", fixture("memories.add").0).await;
    let (rule, memory) = (rule["id"].as_str().unwrap(), memory["id"].as_str().unwrap());
    let (r, m) = (rule.to_owned(), memory.to_owned());

    let e = app
        .err("rules.edit", json!({"id": r, "version": 2, "name": "Late"}))
        .await;
    assert_eq!(e["code"], "conflict", "{e}");
    let e = app
        .err(
            "memories.edit",
            json!({"id": m, "version": 2, "text": "Late"}),
        )
        .await;
    assert_eq!(e["code"], "conflict", "{e}");
    let e = app
        .err(
            "rules.history",
            json!({"id": "rule_01JFR00000000000000000ZZZZ"}),
        )
        .await;
    assert_eq!(e["code"], "not_found", "{e}");
    let e = app
        .err(
            "memories.undo",
            json!({"id": "mem_01JFM00000000000000000ZZZZ", "version": 1}),
        )
        .await;
    assert_eq!(e["code"], "not_found", "{e}");
    for (method, id) in [("rules.undo", &r), ("memories.undo", &m)] {
        let e = app.err(method, json!({"id": id, "version": 1})).await;
        assert_eq!(
            (e["code"].clone(), e["path"].clone()),
            (json!("invalid_params"), json!("version")),
            "{method}: {e}"
        );
    }

    for n in 2..=100 {
        app.ok("rules.add", json!({"name": format!("Rule {n}"), "does": {"does": "guide", "bridge": "jira", "kind": "ticket.comment"}})).await;
        app.ok("memories.add", json!({"text": format!("Memory {n}")}))
            .await;
    }
    let e = app.err("rules.add", json!({"name": "Rule 101", "does": {"does": "guide", "bridge": "jira", "kind": "ticket.comment"}})).await;
    assert_eq!(
        (e["code"].clone(), e["path"].clone()),
        (json!("invalid_params"), json!("name")),
        "{e}"
    );
    let e = app.err("memories.add", json!({"text": "Memory 101"})).await;
    assert_eq!(
        (e["code"].clone(), e["path"].clone()),
        (json!("invalid_params"), json!("text")),
        "{e}"
    );
    assert_eq!(
        app.ok("rules.list", json!({})).await["rules"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    h.stop_now().await;
}
