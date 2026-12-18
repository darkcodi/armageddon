//! The Coder's offers (M8d-coder-offer): the daemon itself offers the Coder each observed
//! failure that has no job, oldest first, once the Coder has recovered. A failure whose merge
//! request merged, closed or ran another pipeline before its job started is never offered.
//! The failures are recorded by hand, as the intake (M8d-coder-acquire) will record them.
use super::coder::{MR, PIPELINE, WAIT, enable, fail, observe, repo, sql, start};
use super::*;
use std::time::Duration;
use tokio::time::timeout;

/// A GitLab bridge with a watched project, declaring what the failures' MRs report.
async fn connect(h: &Harness) -> Fake {
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "GitLab", &fake.url))
        .await;
    let mut hello = common::hello(&fake.url);
    hello["system"] = json!("gitlab");
    hello["account"] = json!({"id":"U0ZZZ","name":"zzz","display_name":"Zed Ward"});
    hello["scopes"] =
        json!([{"id":"project:pay/api","label":"pay/api","kind":"project","interval_seconds":300}]);
    hello["event_kinds"] = json!([
        "pipeline.failed",
        "pipeline.succeeded",
        "change.updated",
        "change.closed",
        "change.merged"
    ]);
    hello["request_kinds"] = json!([{"kind":"object"},{"kind":"test.ping"}]);
    let (code, reply) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(code, 200, "{reply}");
    fake
}

/// The Coder takes the offered failure and fixes it, unverified: its generation.
async fn fixed(h: &Harness, peers: &mut tokio::sync::mpsc::Receiver<super::coder::Peer>) -> i64 {
    let peer = timeout(WAIT, peers.recv()).await.unwrap().unwrap();
    let generation = sql::<i64>(h, "SELECT generation FROM coder_jobs");
    peer.edit_and_report().await;
    until("the fix finished", async || {
        sql::<Option<String>>(h, "SELECT outcome FROM coder_jobs").is_some()
    })
    .await;
    assert_eq!(
        sql::<String>(h, "SELECT outcome FROM coder_jobs"),
        "unverified"
    );
    generation
}

#[tokio::test]
async fn an_observed_failure_with_no_job_is_offered_when_the_daemon_starts() {
    let mut h = Harness::prepare(Options::default());
    start(&mut h).await;
    let _fake = connect(&h).await;
    let (directory, head) = repo(h.root.path());
    let key = observe(&h, directory, &head).await;
    let mut peers = start(&mut h).await;
    let generation = fixed(&h, &mut peers).await;
    assert_eq!(u64::try_from(generation).unwrap(), key.generation);
    assert_eq!(sql::<i64>(&h, "SELECT count(*) FROM coder_jobs"), 1);
    h.stop_now().await;
}

#[tokio::test]
async fn a_failure_whose_mr_ended_or_ran_again_before_its_job_is_never_offered() {
    let now = || jiff::Timestamp::now().to_string();
    let location = json!({"ref":"gitlab:project:pay/api","label":"pay/api"});
    for (why, later) in [
        (
            "merged",
            json!({"id":"gitlab:note:pay/api!120:merged","subject":MR,"kind":"change.merged",
                "scope":"project:pay/api","occurred_at":now(),"location":location,
                "fields":{"state":"merged"}}),
        ),
        (
            "closed",
            json!({"id":"gitlab:note:pay/api!120:closed","subject":MR,"kind":"change.updated",
                "scope":"project:pay/api","occurred_at":now(),"location":location,
                "fields":{"state":"closed"}}),
        ),
        (
            "pipeline",
            json!({"id":"gitlab:pipeline:pay/api#5521","subject":"gitlab:pipeline:pay/api#5521",
                "kind":"pipeline.succeeded","scope":"project:pay/api","occurred_at":now(),
                "refs":[MR],"location":location,"fields":{"status":"success"}}),
        ),
    ] {
        let mut h = Harness::prepare(Options::default());
        start(&mut h).await;
        let _fake = connect(&h).await;
        let (directory, head) = repo(h.root.path());
        enable(&h, directory).await;
        let ended = fail(&h, PIPELINE, MR, &head).await;
        // The later report comes after the failure, by the clock.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut later = later;
        later["occurred_at"] = json!(now());
        let (code, reply) = h.push("b1", "/v1/events", &json!({"events":[later]})).await;
        assert_eq!(code, 200, "{why}: {reply}");
        let open = fail(
            &h,
            "gitlab:pipeline:pay/api#5530",
            "gitlab:mr:pay/api!121",
            &head,
        )
        .await;
        assert!(ended.generation < open.generation);
        let mut peers = start(&mut h).await;
        // The older failure would be offered first: the job is the open one's.
        let generation = fixed(&h, &mut peers).await;
        assert_eq!(u64::try_from(generation).unwrap(), open.generation, "{why}");
        assert_eq!(
            sql::<String>(
                &h,
                &format!(
                    "SELECT stale_why FROM coder_intake WHERE generation={}",
                    ended.generation
                )
            ),
            why
        );
        h.stop_now().await;
    }
}
