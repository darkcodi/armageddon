//! GitLab, Jira and Splunk as BRIEF §10 tells them: their health, their actions on the world,
//! and what their requests answer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::testing::FakeDaemon;
use armageddon_mock::{Mock, Scenario};
use common::*;
use serde_json::{Value, json};

const MR118: &str = "gitlab:mr:pay/api!118";
const MR123: &str = "gitlab:mr:pay/api!123";
const HEAD118: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";

fn live(daemon: &FakeDaemon, scope: &str) -> Vec<Value> {
    reports(daemon)
        .into_iter()
        .filter(|r| r["scope"] == scope && !r["scan_id"].as_str().unwrap().starts_with('h'))
        .collect()
}

async fn object(played: &Played, daemon: &FakeDaemon, r#ref: &str) -> Value {
    let (outcome, _) = ask(played, daemon, "object", json!({"ref": r#ref})).await;
    assert_eq!(outcome["status"], "completed", "{outcome}");
    outcome["result"].clone()
}

/// GitLab is rate-limited until 11:40: degraded with that `until`, its live scans partial
/// `rate_limited`. Its 30 h history holds Sam's 26 h-old review request. Past 11:40 it is ok,
/// and a scan is complete.
#[tokio::test]
async fn gitlab_is_rate_limited_until_11_40() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (_played, clock) = story("gitlab", &daemon, dir.path()).await;
    until("a live scan of pay/api", || {
        !live(&daemon, "project:pay/api").is_empty()
    })
    .await;
    let hello = &hellos(&daemon)[0].body;
    assert_eq!(
        (&hello["state"], &hello["message"]),
        (&json!("degraded"), &json!("Rate-limited"))
    );
    let status = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/status"))
        .await
        .into_iter()
        .find(|s| s.path == "/v1/status")
        .unwrap();
    assert_eq!(status.body["until"], "2026-12-15T11:40:00Z");
    let first = &live(&daemon, "project:pay/api")[0];
    assert_eq!(first["status"], "partial");
    assert_eq!(first["error"]["code"], "rate_limited");
    let asked = events(&daemon)
        .into_iter()
        .find(|e| e["kind"] == "change.review_requested")
        .unwrap();
    assert_eq!(asked["subject"], MR118);
    assert_eq!(asked["occurred_at"], "2026-12-14T09:24:00Z");

    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        clock.advance(Duration::from_secs(300));
    }
    until("an ok hello and a complete scan", || {
        hellos(&daemon).iter().any(|h| h.body["state"] == "ok")
            && live(&daemon, "project:pay/api")
                .iter()
                .any(|r| r["status"] == "complete")
    })
    .await;
}

/// `change.diff` answers !118's files, the loop at `src/client.rs:118` among them; a comment
/// on that line at the MR's head is a note the next scan finds; one at another head is
/// refused with what it found.
#[tokio::test]
async fn a_comment_on_a_line_of_118_is_a_note_at_its_head() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("gitlab").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    let (diff, _) = ask(&played, &daemon, "change.diff", json!({"ref": MR118})).await;
    assert_eq!(diff["status"], "completed", "{diff}");
    let diff = &diff["result"];
    assert_eq!(diff["head_sha"], HEAD118);
    let files: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["src/client.rs", "tests/retry.rs"]);
    assert!(
        diff["files"][0]["diff"]
            .as_str()
            .unwrap()
            .contains("+                Err(_) if self.budget.take() => attempt += 1,")
    );

    let comment = |text: &str| {
        json!({
            "change": MR118,
            "text": text,
            "in_reply_to": null,
            "position": {"path": "src/client.rs", "line": 118, "side": "new"}
        })
    };
    // As the daemon sends them: every precondition the scenario declares.
    let at_head = |sha: &str| json!({"change_head_sha": sha, "exists": true});
    let stale = "0000000000000000000000000000000000000000";
    act(
        &played,
        1,
        "change.comment",
        comment("old head"),
        at_head(stale),
    )
    .await;
    let refused = outcome(&daemon, 1).await;
    assert_eq!(refused["status"], "rejected", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains(HEAD118),
        "{refused}"
    );

    let text = "The retry loop has no upper bound when the budget is refilled concurrently.";
    act(
        &played,
        2,
        "change.comment",
        comment(text),
        at_head(HEAD118),
    )
    .await;
    let done = outcome(&daemon, 2).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    // An MR that isn't there fails `exists`, before the head it can't have (SPEC §12.4),
    // whichever of the two comes first in the map.
    act(
        &played,
        3,
        "change.comment",
        json!({"change": "gitlab:mr:pay/api!999", "text": "Gone?", "in_reply_to": null,
            "position": null}),
        at_head(HEAD118),
    )
    .await;
    let gone = outcome(&daemon, 3).await;
    assert_eq!(
        gone["error"],
        json!({
            "code": "precondition_failed",
            "message": "exists: found nothing",
            "field": "preconditions.exists"
        })
    );
    let made = done["receipt"]["ref"].as_str().unwrap().to_owned();
    let n = made.rsplit(':').next().unwrap();
    assert_eq!(made, format!("gitlab:note:pay/api!118:{n}"));
    assert_eq!(
        done["receipt"]["url"],
        format!("https://gitlab.acme.dev/pay/api/-/merge_requests/118#note_{n}")
    );
    clock.advance(Duration::from_secs(1));
    let (from, to) = ("2026-12-15T11:20:00Z", "2026-12-15T11:25:00Z");
    let found = scan(&mock, &played, "project:pay/api", from, to).await;
    assert_eq!(ids(&found), [made.as_str()]);
    assert_eq!(found[0]["kind"], "change.commented");
    assert_eq!(
        found[0]["fields"],
        json!({"path": "src/client.rs", "line": 118})
    );
    assert_eq!(found[0]["text"], text);
}

/// An approval adds one to the MR's approvals, which `object` then answers, and the next scan
/// finds it as the account's own `change.approved`, which the receipt names.
#[tokio::test]
async fn an_approval_counts_on_the_mr_and_comes_back_as_the_accounts_own() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("gitlab").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    assert_eq!(
        object(&played, &daemon, MR123).await["fields"]["approvals"],
        1
    );
    let head = "9f2e1b7c4d8a0e3f6b1c5d9a2e7f4b0c8d3a6e15";
    act(
        &played,
        1,
        "change.approve",
        json!({"change": MR123}),
        json!({"change_head_sha": head, "exists": true}),
    )
    .await;
    let done = outcome(&daemon, 1).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(
        done["receipt"]["url"],
        "https://gitlab.acme.dev/pay/api/-/merge_requests/123"
    );
    assert_eq!(
        object(&played, &daemon, MR123).await["fields"]["approvals"],
        2
    );
    clock.advance(Duration::from_secs(1));
    let (from, to) = ("2026-12-15T11:20:00Z", "2026-12-15T11:25:00Z");
    let found = scan(&mock, &played, "project:pay/api", from, to).await;
    assert_eq!(ids(&found), [done["receipt"]["ref"].as_str().unwrap()]);
    assert_eq!(found[0]["kind"], "change.approved");
    assert_eq!(found[0]["subject"], MR123);
    assert_eq!(found[0]["actor"]["is_me"], true);
    assert_eq!(
        found[0]["fields"],
        json!({"approvals": 2, "approvals_required": 2})
    );
    let pipeline = object(&played, &daemon, "gitlab:pipeline:pay/api#5520").await;
    assert_eq!(pipeline["fields"]["failed_jobs"], json!(["test_proration"]));
}

/// Moving PAY-42 and taking PAY-57 change the issues, which `object` and `ticket_status` then
/// read, and come back at the next scan as the account's own changes, as their receipts name.
#[tokio::test]
async fn jira_moves_and_assigns_issues_as_the_account() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("jira").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    act(
        &played,
        1,
        "ticket.transition",
        json!({"ticket": "jira:issue:PAY-42", "to_status": "In Review"}),
        json!({"ticket_status": "In Progress"}),
    )
    .await;
    act(
        &played,
        2,
        "ticket.assign",
        json!({"ticket": "jira:issue:PAY-57", "assignee": "me"}),
        json!({"ticket_status": "To Do"}),
    )
    .await;
    let (moved, assigned) = (outcome(&daemon, 1).await, outcome(&daemon, 2).await);
    assert_eq!(moved["status"], "succeeded", "{moved}");
    assert_eq!(assigned["status"], "succeeded", "{assigned}");
    let pay42 = object(&played, &daemon, "jira:issue:PAY-42").await;
    assert_eq!(pay42["fields"]["status"], "In Review");
    let pay57 = object(&played, &daemon, "jira:issue:PAY-57").await;
    assert_eq!(pay57["fields"]["assignee"], "zed");

    clock.advance(Duration::from_secs(1));
    // From after Dana's comment at 11:22: only what was made at now.
    let (from, to) = ("2026-12-15T11:23:00Z", "2026-12-15T11:25:00Z");
    let found = scan(&mock, &played, "project:PAY", from, to).await;
    let receipts = [&moved, &assigned].map(|o| o["receipt"]["ref"].as_str().unwrap());
    assert_eq!(ids(&found), receipts);
    assert_eq!(found[0]["kind"], "ticket.transitioned");
    assert_eq!(found[0]["text"], "In Progress → In Review");
    assert_eq!(
        found[0]["fields"],
        json!({"from_status": "In Progress", "to_status": "In Review"})
    );
    assert_eq!(found[1]["kind"], "ticket.assigned");
    assert_eq!(found[1]["subject_title"], "PAY-57 Refund webhook retries");
    assert_eq!(found[1]["fields"], json!({"assignee": "zed"}));
    assert!(found.iter().all(|e| e["actor"]["is_me"] == true));

    // PAY-42 has moved: a transition expecting where it was is refused.
    act(
        &played,
        3,
        "ticket.transition",
        json!({"ticket": "jira:issue:PAY-42", "to_status": "Done"}),
        json!({"ticket_status": "In Progress"}),
    )
    .await;
    assert_eq!(outcome(&daemon, 3).await["status"], "rejected");
}

/// GitLab's settings: a budget over 300 is refused in its words; a change of URL or projects
/// takes a restart, as the goldens' PUTs show.
#[tokio::test]
async fn gitlabs_settings_answer_as_the_goldens() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = story("gitlab", &daemon, dir.path()).await;
    // The goldens edit from r9, where the scenario starts.
    let put = golden("errors/invalid_settings.json")["request"]["params"]["put"].clone();
    let (status, refused) = put_settings(&played, &put).await;
    assert_eq!(status, 422, "{refused}");
    let want = &golden("errors/invalid_settings.json")["response"]["error"]["problems"];
    assert_eq!(&refused["error"]["problems"], want);

    let golden_put = golden("methods/bridges.settings_put.json");
    let mut put = golden_put["request"]["params"]["put"].clone();
    let (status, taken) = put_settings(&played, &put).await;
    assert_eq!(status, 200, "{taken}");
    assert_eq!(taken, golden_put["response"]["result"]);
    put["base_revision"] = taken["revision"].clone();
    put["values"]["request_budget_per_min"] = json!(200);
    put.as_object_mut().unwrap().remove("secrets");
    let (status, taken) = put_settings(&played, &put).await;
    assert_eq!(status, 200, "{taken}");
    assert_eq!(taken["restart_required"], false, "the budget alone");
    assert!(!played.lines.text().contains("test-secret-value"));
}

/// Without the scenario's words, a value out of range is told its bound.
#[tokio::test]
async fn a_value_out_of_range_is_told_its_bound() {
    let text = include_str!("../../../fixtures/scenarios/gitlab.toml");
    let line = "out_of_range = { request_budget_per_min = \"This GitLab allows at most 300 per minute\" }\n";
    assert!(text.contains(line));
    let mock = Mock::new(Scenario::parse(&text.replacen(line, "", 1)).unwrap());
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = at_now(mock, &daemon, dir.path()).await;
    let mut put = golden("methods/bridges.settings_put.json")["request"]["params"]["put"].clone();
    for (budget, words) in [(0, "at least 1"), (301, "at most 300")] {
        put["values"]["request_budget_per_min"] = json!(budget);
        let (status, refused) = put_settings(&played, &put).await;
        assert_eq!(status, 422, "{refused}");
        let problems = refused["error"]["problems"].as_array().unwrap();
        assert!(
            problems
                .iter()
                .any(|p| p["path"] == "request_budget_per_min" && p["message"] == words),
            "{refused}"
        );
    }
}

/// Jira: a comment on PAY-42 while it is In Progress is a comment the next scan of PAY finds;
/// one that expects In Review is refused with what it found, and one on PAY-999, which isn't
/// there, is refused on `exists`. `object` answers OPS-7, which
/// no scope watches, and Dana's assignment of PAY-57 is in the history.
#[tokio::test]
async fn jira_comments_on_an_issue_in_the_status_it_expects() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("jira").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    let comment = json!({"ticket": "jira:issue:PAY-42", "text": "Fix in pay/api!123.", "text_format": "plain"});
    act(
        &played,
        1,
        "ticket.comment",
        comment.clone(),
        json!({"exists": true, "ticket_status": "In Review"}),
    )
    .await;
    let refused = outcome(&daemon, 1).await;
    assert_eq!(refused["status"], "rejected", "{refused}");
    // What was found goes as data, apart from the words (SPEC §12.4). The daemon's executor
    // test answers with this same error: keep the two alike.
    assert_eq!(
        refused["error"],
        json!({
            "code": "precondition_failed",
            "message": "ticket_status: found In Progress",
            "field": "preconditions.ticket_status",
            "found": "In Progress"
        })
    );
    // QA's case: an issue that isn't there fails `exists`, before the status it can't have,
    // and nothing is said found (SPEC §12.4).
    act(
        &played,
        3,
        "ticket.comment",
        json!({"ticket": "jira:issue:PAY-999", "text": "Gone?", "text_format": "plain"}),
        json!({"ticket_status": "In Progress", "exists": true}),
    )
    .await;
    let gone = outcome(&daemon, 3).await;
    assert_eq!(
        gone["error"],
        json!({
            "code": "precondition_failed",
            "message": "exists: found nothing",
            "field": "preconditions.exists"
        })
    );
    // Without `exists` sent, a gone issue still fails its status, finding nothing.
    act(
        &played,
        4,
        "ticket.comment",
        json!({"ticket": "jira:issue:PAY-999", "text": "Gone?", "text_format": "plain"}),
        json!({"ticket_status": "In Progress"}),
    )
    .await;
    let unsaid = outcome(&daemon, 4).await;
    assert_eq!(
        unsaid["error"],
        json!({
            "code": "precondition_failed",
            "message": "ticket_status: found nothing",
            "field": "preconditions.ticket_status"
        })
    );

    act(
        &played,
        2,
        "ticket.comment",
        comment,
        json!({"exists": true, "ticket_status": "In Progress"}),
    )
    .await;
    let done = outcome(&daemon, 2).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let made = done["receipt"]["ref"].as_str().unwrap().to_owned();
    let n = made.rsplit(':').next().unwrap();
    assert_eq!(made, format!("jira:comment:PAY-42:{n}"));
    assert_eq!(
        done["receipt"]["url"],
        format!("https://acme.atlassian.net/browse/PAY-42?focusedCommentId={n}")
    );
    clock.advance(Duration::from_secs(1));
    // From after Dana's comment at 11:22: only what was made at now.
    let (from, to) = ("2026-12-15T11:23:00Z", "2026-12-15T11:25:00Z");
    let found = scan(&mock, &played, "project:PAY", from, to).await;
    assert_eq!(ids(&found), [made.as_str()]);
    assert_eq!(found[0]["kind"], "ticket.commented");
    assert_eq!(found[0]["subject_title"], "PAY-42 Refund rounding");
    assert!(
        scan(&mock, &played, "project:CHK", from, to)
            .await
            .is_empty()
    );

    let ops = object(&played, &daemon, "jira:issue:OPS-7").await;
    assert_eq!(ops["fields"]["assignee"], "priya");
    let (missing, _) = ask(
        &played,
        &daemon,
        "object",
        json!({"ref": "jira:issue:OPS-8"}),
    )
    .await;
    assert_eq!(missing["error"]["code"], "not_found", "{missing}");
    until("the history", || {
        events(&daemon)
            .iter()
            .any(|e| e["kind"] == "ticket.assigned")
    })
    .await;
    let assigned = events(&daemon)
        .into_iter()
        .find(|e| e["kind"] == "ticket.assigned" && e["subject"] == "jira:issue:PAY-57")
        .unwrap();
    assert_eq!(assigned["occurred_at"], "2026-12-15T11:04:00Z");
    assert_eq!(assigned["actor"]["display_name"], "Dana Kim");
}

/// Splunk: the 11:02 alert comes through though every scan since 10:59 is partial, and a
/// live scan is partial with the search head's error.
#[tokio::test]
async fn splunks_alert_comes_through_its_partial_scans() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (_played, _clock) = story("splunk", &daemon, dir.path()).await;
    until("a live scan", || {
        !live(&daemon, "saved:checkout-p95").is_empty()
    })
    .await;
    let scan = &live(&daemon, "saved:checkout-p95")[0];
    assert_eq!(scan["status"], "partial");
    assert_eq!(scan["error"]["message"], "The search head timed out");
    assert_eq!(window(scan), "10:54..11:24");
    let alert: Vec<Value> = events(&daemon)
        .into_iter()
        .filter(|e| e["kind"] == "alert.fired" && e["occurred_at"] == "2026-12-15T11:02:00Z")
        .collect();
    assert!(!alert.is_empty());
    assert_eq!(alert[0]["fields"]["value"], 910);
    assert_eq!(alert[0]["subject"], "splunk:search:search/checkout-p95");
}
