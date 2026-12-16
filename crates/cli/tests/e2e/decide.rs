//! Approving is the app's alone, through the real peer check (plan §3.3, S4): a process that
//! isn't the app beside the daemon, here a copy of this test binary in the test's folder, gets
//! `forbidden` for every Decide method, the proposal's real approval among them, and nothing is
//! sent; this binary, the app, approves the same proposal and it is sent. And `dev.propose` is
//! refused by a daemon without `--dev`.
//!
//! Linux only: the copy's path is read in /proc, and the peer check on macOS is unrun here.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use armageddon_proto::local_api::{Capability, Method};
use armageddond::api::methods::serves;
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

use crate::harness::{Api, E2e};
use crate::m4::{approval, bridge, card, propose, until_state};

const SOCKET: &str = "ARMAGEDDON_E2E_PLAIN_SOCKET";
const PROPOSAL: &str = "ARMAGEDDON_E2E_PLAIN_PROPOSAL";
const APPROVE: &str = "ARMAGEDDON_E2E_PLAIN_APPROVE";

/// The Decide methods a `--dev` daemon serves: those not served yet (M6's agents) are refused as
/// unknown before any capability is read.
fn decide_methods() -> impl Iterator<Item = Method> {
    Method::ALL
        .iter()
        .copied()
        .filter(|m| m.capability() == Capability::Decide && serves(*m, true))
}

/// The plain client, when this binary is run as one: on `SOCKET` it calls every Decide method,
/// `proposals.approve` with `APPROVE`'s params and the rest with `{"id": PROPOSAL}`, and prints
/// `@@<method> <error code or ok>@@` for each. Without the variables it returns at once.
#[test]
#[ignore = "the plain client a decide test runs as a process of its own"]
fn plain_client() {
    let (Some(socket), Some(proposal), Some(approve)) = (
        std::env::var_os(SOCKET),
        std::env::var(PROPOSAL).ok(),
        std::env::var(APPROVE).ok(),
    ) else {
        return;
    };
    let approve: Value = serde_json::from_str(&approve).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        // It says it is the app: the daemon goes by what it runs.
        let mut api = Api::connect(Path::new(&socket)).await;
        for method in decide_methods() {
            let params = if method == Method::ProposalsApprove {
                approve.clone()
            } else {
                json!({"id": proposal})
            };
            let answer = api.call(method.as_str(), params).await;
            let code = answer["error"]["code"].as_str().unwrap_or("ok").to_owned();
            println!("@@{} {code}@@", method.as_str());
        }
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_app_may_approve() {
    let mut e2e = E2e::start_dev(Arc::new(SystemTimer)).await;
    let mut api = e2e.api().await;
    let slack = bridge(&mut e2e, &mut api, "slack", "slack").await;
    let id = propose(&mut api, card("reply-dana", "decide")).await;
    let params = approval(&mut api, &id).await;

    let copy = e2e.path("plain-client");
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    let output = tokio::task::spawn_blocking({
        let socket = e2e.socket();
        let params = params.to_string();
        let id = id.clone();
        move || {
            Command::new(&copy)
                .args([
                    "--exact",
                    "decide::plain_client",
                    "--ignored",
                    "--nocapture",
                ])
                .env_clear()
                .env(SOCKET, socket)
                .env(PROPOSAL, id)
                .env(APPROVE, params)
                .stdin(Stdio::null())
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    let answers: Vec<(&str, &str)> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("@@")?.strip_suffix("@@")?.split_once(' '))
        .collect();
    assert_eq!(answers.len(), decide_methods().count(), "{stdout}");
    assert!(
        answers.contains(&("proposals.approve", "forbidden")),
        "{stdout}"
    );
    for (method, code) in &answers {
        assert_eq!(*code, "forbidden", "{method}: {stdout}");
    }
    assert!(slack.all_executions().is_empty());
    assert!(slack.calls.of("POST", "/v1/actions").is_empty());

    // The app approves the same proposal.
    let brief = api.ok("proposals.approve", params).await;
    assert_eq!(brief["state"]["approval"]["by"], "you", "{brief}");
    until_state(&e2e, &id, "sent").await;
    assert_eq!(slack.all_executions().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_propose_is_refused_without_dev() {
    let e2e = E2e::start().await;
    let mut api = e2e.api().await;
    let refused = api.call("dev.propose", card("reply-dana", "no-dev")).await;
    assert!(refused.get("result").is_none(), "{refused}");
    assert_eq!(refused["error"]["code"], "unknown_method", "{refused}");
}
