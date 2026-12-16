//! The scenarios' history is the coverage goldens': the same spans, gaps and `complete_until`
//! for every scope they show.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::testing::FakeDaemon;
use common::*;
use serde_json::Value;

/// Plays `name` and waits for its whole history: until each of its scopes has a report
/// whose window ends at `last`.
async fn history_of(name: &str, scopes: &[&str]) -> (FakeDaemon, Vec<Value>) {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = story(name, &daemon, dir.path()).await;
    until("a live scan of each scope", || {
        let reports = reports(&daemon);
        scopes.iter().all(|s| {
            reports
                .iter()
                .any(|r| r["scope"] == *s && !r["scan_id"].as_str().unwrap().starts_with('h'))
        })
    })
    .await;
    drop(played);
    let reports = reports(&daemon);
    (daemon, reports)
}

fn history(reports: &[Value], scope: &str) -> Vec<Value> {
    reports
        .iter()
        .filter(|r| r["scope"] == scope && r["scan_id"].as_str().unwrap().starts_with('h'))
        .cloned()
        .collect()
}

/// Where the history's complete reports end: the golden's moment, before the live scans.
fn complete_until(reports: &[Value], scope: &str) -> String {
    history(reports, scope)
        .iter()
        .filter(|r| r["status"] == "complete")
        .map(|r| r["window"]["to"].as_str().unwrap().to_owned())
        .max()
        .unwrap()
}

/// Splunk's two saved searches, span for span and gap for gap, as `coverage` shows them. The
/// golden's last gap, 11:23 to 11:24, is the live scan not yet reported.
#[tokio::test]
async fn splunks_timelines_are_the_coverage_goldens() {
    let golden = golden("methods/coverage.json")["response"]["result"]["scopes"].clone();
    let scopes: Vec<&str> = golden
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["scope"].as_str().unwrap())
        .collect();
    let (_daemon, reports) = history_of("splunk", &scopes).await;
    for scope in golden.as_array().unwrap() {
        let id = scope["scope"].as_str().unwrap();
        let (spans, gaps) = timeline(&reports, id);
        let want: Vec<Span> = scope["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                let at = |f: &str| t[f].as_str().unwrap().to_owned();
                (at("from"), at("to"), at("status"))
            })
            .collect();
        assert_eq!(spans, want, "{id}");
        let want_gaps: Vec<(String, String)> = scope["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                let at = |f: &str| g[f].as_str().unwrap().to_owned();
                (at("from"), at("to"))
            })
            .filter(|(from, _)| from != "2026-12-15T11:23:00Z")
            .collect();
        assert_eq!(gaps, want_gaps, "{id}");
        assert_eq!(
            complete_until(&reports, id),
            scope["complete_until"],
            "{id}"
        );
        let failed = reports
            .iter()
            .filter(|r| r["scope"] == id && r["status"] == "failed")
            .count();
        assert_eq!(
            failed,
            scope["failed_scans"].as_u64().unwrap() as usize,
            "{id}"
        );
    }
}

/// Every scope the coverage topic shows ends its complete history where the golden says, and
/// its last report before 11:24 has the golden's status.
#[tokio::test]
async fn each_scope_is_complete_until_the_goldens_time() {
    let snapshot = golden("topics/coverage.json")["response"]["result"]["snapshot"].clone();
    for name in ["slack", "gitlab", "splunk"] {
        let scopes: Vec<&Value> = snapshot
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["bridge"] == name)
            .collect();
        let ids: Vec<&str> = scopes
            .iter()
            .map(|s| s["scope"].as_str().unwrap())
            .collect();
        let (_daemon, reports) = history_of(name, &ids).await;
        for scope in scopes {
            let id = scope["scope"].as_str().unwrap();
            assert_eq!(
                complete_until(&reports, id),
                scope["complete_until"],
                "{name} {id}"
            );
            let last = history(&reports, id).pop().unwrap();
            assert_eq!(
                last["status"], scope["last_report"]["status"],
                "{name} {id}"
            );
        }
    }
}
