//! Each scenario agrees with its bridge in `fixtures/local_api`'s goldens: its hello, as the
//! local API shows it, is the golden's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::testing::FakeDaemon;
use common::*;

async fn agrees_with_its_golden(name: &str) {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (_played, _clock) = story(name, &daemon, dir.path()).await;
    let seen = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    let hello = seen.iter().find(|s| s.path == "/v1/hello").unwrap();
    let golden = golden_bridge(name);
    assert_eq!(
        facts(hello, &golden["hello"]["at"]),
        golden["hello"],
        "{name}"
    );
    assert_eq!(hello.body["state"], golden["status"]["state"], "{name}");
    if let Some(message) = golden["status"]["message"].as_str() {
        assert_eq!(hello.body["message"], message, "{name}");
    }
}

#[tokio::test]
async fn slack_agrees_with_its_golden() {
    agrees_with_its_golden("slack").await;
}

#[tokio::test]
async fn jira_agrees_with_its_golden() {
    agrees_with_its_golden("jira").await;
}

#[tokio::test]
async fn gitlab_agrees_with_its_golden() {
    agrees_with_its_golden("gitlab").await;
}

#[tokio::test]
async fn splunk_agrees_with_its_golden() {
    agrees_with_its_golden("splunk").await;
}

#[tokio::test]
async fn confluence_agrees_with_its_golden() {
    agrees_with_its_golden("confluence").await;
}
