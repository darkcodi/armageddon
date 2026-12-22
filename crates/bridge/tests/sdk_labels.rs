//! The texts a bridge takes from its remote system, cleaned before hello declares them, and
//! the author's own, refused at start (SPEC §8.1).

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::time::Duration;

use armageddon_bridge::sdk::{Bridge, Configured, Ctx, Describe, Level, Sdk, Settings, StartError};
use armageddon_proto::Hello;
use armageddon_proto::hello::{Account, Scope};
use support::*;

const WITHIN: Duration = Duration::from_secs(20);

/// A bridge declaring one scope with the label the remote gave it, and an account.
#[derive(Clone)]
struct Remote {
    label: String,
    display_name: String,
    echo_label: String,
}

impl Remote {
    fn labelled(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            display_name: "Dana Reyes".to_owned(),
            echo_label: "Echo".to_owned(),
        }
    }
}

impl Bridge for Remote {
    fn describe(&self) -> Describe {
        Describe::new("Remote", "1.0.0", "echo")
            .event_kinds(["message.channel"])
            .action("test.echo", self.echo_label.clone(), Vec::<String>::new())
    }

    async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
        Configured::ok()
            .account(Account {
                id: "U0DANA".parse().unwrap(),
                name: Some("dana".into()),
                display_name: Some(self.display_name.clone()),
            })
            .scope(Scope {
                id: "channel:C0123".parse().unwrap(),
                label: self.label.clone(),
                kind: "channel".into(),
                interval_seconds: None,
            })
    }
}

/// The first hello the daemon was sent, and the bridge's warnings by then.
async fn hello_of(bridge: Remote) -> (Hello, Vec<String>) {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(bridge, &daemon, dir.path()).await;
    let seen = daemon
        .wait_for(WITHIN, |s| s.iter().any(|s| s.path == "/v1/hello"))
        .await;
    let hello: Hello = serde_json::from_value(
        seen.iter()
            .find(|s| s.path == "/v1/hello")
            .unwrap()
            .body
            .clone(),
    )
    .unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    (hello, started.lines.at(Level::Warn))
}

/// A channel named with U+202E used to keep the bridge from ever saying hello (QA 32b4e40):
/// its label is cleaned, the bridge connects, and one line names the scope and what was
/// removed, never the label.
#[tokio::test]
async fn a_scope_label_holding_u202e_arrives_cleaned_and_its_scope_is_named_once() {
    let (hello, warnings) = hello_of(Remote::labelled("#team-\u{202e}gnp.exe")).await;
    assert_eq!(hello.scopes[0].label, "#team-gnp.exe");
    assert_eq!(
        warnings,
        [
            "scope channel:C0123: its label held U+202E, which hides or reorders what is shown: \
          removed"
        ]
    );
}

/// A label that is only what §8.1 refuses arrives as its scope's id.
#[tokio::test]
async fn a_label_of_only_refused_characters_arrives_as_its_scopes_id() {
    let (hello, warnings) = hello_of(Remote::labelled("\u{202e}\u{200b}\n")).await;
    assert_eq!(hello.scopes[0].label, "channel:C0123");
    assert_eq!(
        warnings,
        [
            "scope channel:C0123: its label held 2 characters that hide or reorder what is shown \
          (U+202E, U+200B): removed; held U+000A, a line break or tab: made a space; its id is \
          its label"
        ]
    );
}

/// The account's display name is the person's own name in the remote: cleaned the same way.
#[tokio::test]
async fn the_accounts_display_name_holding_u202e_arrives_cleaned() {
    let bridge = Remote {
        display_name: "Dana \u{202e}seyeR".to_owned(),
        ..Remote::labelled("#team-payments")
    };
    let (hello, warnings) = hello_of(bridge).await;
    assert_eq!(hello.scopes[0].label, "#team-payments");
    let account = hello.account.unwrap();
    assert_eq!(account.display_name.as_deref(), Some("Dana seyeR"));
    assert_eq!(account.name.as_deref(), Some("dana"));
    assert_eq!(
        warnings,
        [
            "the account's display name held U+202E, which hides or reorders what is shown: \
          removed"
        ]
    );
}

/// A remote's label over 100 characters is cut to 100, with "…" where it was cut.
#[tokio::test]
async fn a_remote_label_over_100_characters_arrives_cut() {
    let (hello, warnings) = hello_of(Remote::labelled(&"p".repeat(140))).await;
    assert_eq!(hello.scopes[0].label, format!("{}…", "p".repeat(99)));
    assert_eq!(
        warnings,
        ["scope channel:C0123: its label was 140 characters: cut to 100"]
    );
}

/// The author's own texts are not cleaned: a kind's label holding U+202E can never pass, so
/// the bridge doesn't start (exit 78), naming it. A guard: this held before cleaning came.
#[tokio::test]
async fn a_kinds_label_holding_u202e_is_refused_at_start_with_exit_78() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let bridge = Remote {
        echo_label: "Ec\u{202e}ho".to_owned(),
        ..Remote::labelled("#team-payments")
    };
    let Err(error) = Sdk::new(bridge, env(&daemon.url, dir.path())).start().await else {
        panic!("a bridge whose own label hides text started");
    };
    assert!(matches!(error, StartError::Describe(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "the bridge describes itself wrongly: action_kinds[0].label: holds U+202E, which hides \
         or reorders what is shown"
    );
    assert_eq!(error.exit_code(), 78);
    assert!(daemon.seen().is_empty());
}
