//! The Coder's acquisition (M8d-coder-acquire): a failed pipeline pushed by its bridge is
//! stamped, read and settled by the daemon itself, and the failure its reads agree on is
//! offered to the Coder. One whose reads disagree ends with its word and no job.
use super::coder::{MR, PIPELINE, SOURCE, WAIT, enable, repo, sql, start};
use super::*;
use common::fake::Fake;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

/// The bridge, its hello.
async fn bridge(h: &mut Harness, fake: &Fake) {
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "GitLab", &fake.url))
        .await;
    let mut hello = common::hello(&fake.url);
    hello["system"] = json!("gitlab");
    hello["account"] = json!({"id":"U0ZZZ","name":"zzz","display_name":"Zed Ward"});
    hello["scopes"] =
        json!([{"id":"project:pay/api","label":"pay/api","kind":"project","interval_seconds":300}]);
    hello["event_kinds"] = json!(["pipeline.failed"]);
    hello["request_kinds"] = json!([{"kind":"object"},{"kind":"test.ping"}]);
    let (code, reply) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(code, 200, "{reply}");
}

/// What `b1` answers each read with, keyed by the `ref` its params name: the answer's `at`
/// is stamped when it is served, so the daemon's real clock sees it in time.
fn answers(fake: &Fake, mr: Value, pipeline: Value) {
    let mut map = std::collections::BTreeMap::new();
    for (r, result) in [(MR, mr), (PIPELINE, pipeline)] {
        map.insert(
            r.to_owned(),
            json!({"status":"completed","at":null,"result":result}),
        );
    }
    *fake.state.outcomes.lock().unwrap() = map;
}

fn mr_fields(author: &str, head: &str) -> Value {
    json!({"state":"opened","author":author,"source_branch":SOURCE,
        "target_branch":"main","head_sha":head,"pipeline_status":"failed",
        "failed_jobs":["test_proration"],"approvals":0,"approvals_required":2})
}

fn pipeline_fields(head: &str) -> Value {
    json!({"ref":SOURCE,"sha":head,"status":"failed","failed_jobs":["test_proration"],
        "duration_seconds":412})
}

/// Pushes the failed pipeline on the merge request: the trigger the daemon acquires.
async fn trigger(h: &Harness) {
    let at = jiff::Timestamp::now().to_string();
    // The person's own push: the triage rule settles it without the model, whose scripted
    // default answers nothing.
    let event = json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
        "scope":"project:pay/api","occurred_at":at,"refs":[MR],
        "actor":{"id":"U0ZZZ","name":"zzz","is_me":true},
        "fields":{"status":"failed","failed_jobs":["test_proration"]}});
    let (code, reply) = h.push("b1", "/v1/events", &json!({"events":[event]})).await;
    assert_eq!(code, 200, "{reply}");
}

/// Several rows of one query, as strings.
fn sql_vec(h: &Harness, q: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    conn.prepare(q)
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[tokio::test]
async fn a_failed_pipeline_is_read_settled_and_offered_by_the_daemon_itself() {
    let mut h = Harness::prepare(Options::default());
    let mut peers = start(&mut h).await;
    let fake = Fake::start().await;
    bridge(&mut h, &fake).await;
    let (directory, head) = repo(h.root.path());
    enable(&h, directory).await;
    // The reads answer as the person's own merge request, at its head.
    answers(
        &fake,
        json!({"ref":MR,"fields":mr_fields("zzz", &head)}),
        json!({"ref":PIPELINE,"fields":pipeline_fields(&head)}),
    );
    trigger(&h).await;

    // The whole acquisition: stamped, promoted, both reads made and answered, settled.
    until("the failure observed", async || {
        sql::<i64>(&h, "SELECT count(*) FROM coder_intake") == 1
    })
    .await;
    assert_eq!(
        sql::<String>(&h, "SELECT stage FROM coder_acquire"),
        "observed"
    );
    // Exactly two object reads reached the bridge: the merge request, then the pipeline.
    let made = sql_vec(
        &h,
        "SELECT json_extract(params,'$.ref') FROM requests
         WHERE kind='object' AND bridge_id='b1' ORDER BY created_at",
    );
    assert_eq!(made, vec![MR.to_owned(), PIPELINE.to_owned()], "{made:?}");
    // The observed failure's workstream, made by the settle and linked to its merge request.
    assert_eq!(
        sql::<i64>(
            &h,
            &format!("SELECT count(*) FROM workstream_links WHERE ref='{MR}'")
        ),
        1
    );
    // The offer: the Coder takes it, and its editor is admitted.
    let peer = timeout(WAIT, peers.recv()).await.unwrap().unwrap();
    // The Coder's job was claimed for this very failure, with the admitted editor.
    assert!(sql::<String>(&h, "SELECT session_id FROM coder_jobs").starts_with("ses_"));
    assert_eq!(
        sql::<String>(&h, "SELECT claude FROM coder_jobs"),
        peer.spec.ticket().session.to_string()
    );
}

#[tokio::test]
async fn a_merge_request_that_is_not_the_persons_is_never_offered() {
    let mut h = Harness::prepare(Options::default());
    let mut peers = start(&mut h).await;
    let fake = Fake::start().await;
    bridge(&mut h, &fake).await;
    let (directory, head) = repo(h.root.path());
    enable(&h, directory).await;
    answers(
        &fake,
        json!({"ref":MR,"fields":mr_fields("someone-else", &head)}),
        json!({"ref":PIPELINE,"fields":pipeline_fields(&head)}),
    );
    trigger(&h).await;
    until("the acquisition refused", async || {
        sql::<String>(&h, "SELECT stage FROM coder_acquire") == "refused"
    })
    .await;
    assert_eq!(
        sql::<Option<String>>(&h, "SELECT why FROM coder_acquire"),
        Some("evidence".into())
    );
    assert_eq!(sql::<i64>(&h, "SELECT count(*) FROM coder_intake"), 0);
    assert_eq!(sql::<i64>(&h, "SELECT count(*) FROM coder_jobs"), 0);
    // Nothing is offered: no editor was ever admitted.
    assert!(timeout(Duration::from_secs(1), peers.recv()).await.is_err());
}
