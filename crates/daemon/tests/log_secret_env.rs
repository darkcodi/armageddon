//! A command bridge's secret variables are masked in its log as its token is: it prints the
//! value on stdout and stderr, twice in a line and across the 16 KiB cut, and the value is in
//! no `bridges.log` answer and no push of its `bridge_log:<id>` topic. Registered through the
//! API, so the value goes the real way: keyring item, launch, reader.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_core::bridge_run::log::MAX_LINE;
use common::api::{Client, Harness, Options, command};
use serde_json::{Value, json};

const FIRST: &str = "zq7first-secret-variable-value";
const SECOND: &str = "zq7second-secret-variable-value";
/// A multi-line secret, as a key or a certificate is.
const PEM_LINES: [&str; 3] = [
    "-----BEGIN zq7 KEY-----",
    "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCzq7",
    "-----END zq7 KEY-----",
];

/// Prints `$API_KEY` every way a log line can hold it, then `done <run>` on each stream, and
/// waits to be stopped.
fn script(run: &str) -> String {
    let pad = MAX_LINE - 3;
    format!(
        r#"printf 'key=%s again %s\n' "$API_KEY" "$API_KEY"
printf 'stderr has %s\n' "$API_KEY" >&2
printf '%s\n' "$PEM"
printf '%s\n' "$PEM" | awk 'BEGIN {{ ORS = "\\n" }} {{ print }}'; echo
head -c {pad} /dev/zero | tr '\0' x; printf '%s tail\n' "$API_KEY"
(head -c {pad} /dev/zero | tr '\0' y; printf '%s tail\n' "$API_KEY") >&2
echo 'done {run}'
echo 'done {run}' >&2
exec sleep 600"#
    )
}

/// Pushes of `bridge_log:echo` until both streams have said `done <run>`, `already` of them
/// before the first push.
async fn until_done(app: &mut Client, run: &str, already: usize, seen: &mut Vec<Value>) {
    let mut streams = already;
    while streams < 2 {
        let push = app
            .push_where(&format!("done {run}"), |p| p["topic"] == "bridge_log:echo")
            .await;
        if push["data"]["text"] == format!("done {run}") {
            streams += 1;
        }
        seen.push(push);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_variable_printed_by_its_bridge_is_never_in_its_log() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    h.script("echo-bridge", &script("1"));
    let env = |value: &str| {
        json!([
            {"name": "API_KEY", "value": value, "secret": true},
            {"name": "PEM", "value": PEM_LINES.join("\n"), "secret": true}
        ])
    };
    let mut seen = vec![
        app.ok(
            "bridges.register",
            command("echo", "Echo", "echo-bridge", &[], env(FIRST)),
        )
        .await,
    ];
    seen.push(
        app.ok("subscribe", json!({"topic": "bridge_log:echo"}))
            .await,
    );
    let snapshot_done = |seen: &[Value]| {
        seen.iter()
            .filter_map(|v| v["snapshot"]["lines"].as_array())
            .flatten()
            .filter(|l| l["text"] == "done 1")
            .count()
    };
    let already = snapshot_done(&seen);
    until_done(&mut app, "1", already, &mut seen).await;
    let first = app
        .ok("bridges.log", json!({"id": "echo", "limit": 100}))
        .await;
    let texts: Vec<String> = first["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["text"].as_str().map(str::to_owned))
        .collect();
    assert!(
        texts.contains(&"key=armb_[redacted] again armb_[redacted]".to_owned()),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"stderr has armb_[redacted]".to_owned()),
        "{texts:?}"
    );
    // Across the cut, on both streams: cut, and the value isn't there in part either.
    let cut: Vec<&Value> = first["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["cut"] == true)
        .collect();
    assert_eq!(cut.len(), 2, "{cut:?}");
    for line in cut {
        // The value masked whole, then cut three bytes into its mark, which hides nothing.
        let text = line["text"].as_str().unwrap();
        assert_eq!(text.len(), MAX_LINE);
        assert!(
            text.ends_with("xxxarm") || text.ends_with("yyyarm"),
            "{}",
            text.get(MAX_LINE - 20..).unwrap()
        );
    }

    // A new value, and the bridge runs again with it: its lines mask the new one, and the
    // lines already kept stay as they were masked.
    h.script("echo-bridge", &script("2"));
    let mode = command("echo", "Echo", "echo-bridge", &[], env(SECOND))["mode"].clone();
    app.ok(
        "bridges.update",
        json!({"id": "echo", "name": "Echo", "mode": mode}),
    )
    .await;
    until_done(&mut app, "2", 0, &mut seen).await;
    let second = app
        .ok("bridges.log", json!({"id": "echo", "limit": 100}))
        .await;
    seen.push(first.clone());
    seen.push(second.clone());
    let kept: Vec<&str> = second["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["text"].as_str())
        .filter(|t| t.starts_with("key="))
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(
        kept.iter()
            .all(|t| *t == "key=armb_[redacted] again armb_[redacted]"),
        "{kept:?}"
    );

    let all = serde_json::to_string(&seen).unwrap();
    // The multi-line one was printed raw across lines, and on one line with its breaks
    // escaped: each of its lines masked either way.
    assert!(
        texts.contains(&"armb_[redacted]\\narmb_[redacted]\\narmb_[redacted]\\n".to_owned()),
        "{texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| *t == "armb_[redacted]").count(),
        3,
        "{texts:?}"
    );
    for line in PEM_LINES {
        assert!(!all.contains(line), "{line} in what a client saw");
    }
    assert!(
        !all.contains("zq7"),
        "part of a secret in what a client saw"
    );
    for value in [FIRST, SECOND] {
        // Nor its start, which a cut could leave.
        let part = value.get(..6).unwrap();
        assert!(!all.contains(part), "{part} in what a client saw");
    }
    h.stop_now().await;
}
