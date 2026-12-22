//! A bridge that can't sign in keeps its places. That they are late isn't what is wrong with it.
use super::*;

/// What the list of bridges says about one whose places are all late.
fn says(source: Source, signed: &str) -> Vec<String> {
    let hello = serde_json::json!({
        "protocol":"1.0","bridge":{"name":"Tracker","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"tracker","state":signed,"message":"HTTP 503",
        "scopes":[{"id":"@assigned","kind":"assignee","label":"Assigned to me","interval_seconds":60}],
        "event_kinds":[],"action_kinds":[],"request_kinds":[]
    });
    let mut c = Connection {
        id: 6,
        name: "Tracker".into(),
        source: Source::Protocol,
        scopes: vec!["@assigned".into()],
        interval: 1,
        enabled: true,
        status: "Ready".into(),
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(source),
            online: true,
            hello: Some(serde_json::from_value(hello).unwrap()),
            ..Default::default()
        })),
        ..Default::default()
    };
    c.prepare_scans(domain::now() - 3600, false);
    let mut s = state();
    s.connections.push(c);
    let mut h = Harness::new(s);
    h.label("Settings");
    h.frame(vec![]).into_iter().map(|(s, _)| s).collect()
}

#[test]
fn a_bridge_that_cannot_sign_in_says_so_and_is_not_just_late() {
    // A bridge with a token of its own can have it refused. Slack depends on Claude Code.
    for (source, state, status) in [
        (Source::Jira, "needs_settings", "Can’t sign in"),
        (Source::Slack, "needs_settings", "Needs attention"),
        (Source::Jira, "error", "Offline"),
        (Source::Jira, "ok", "Behind schedule"),
    ] {
        let labels = says(source, state);
        for text in [
            "Can’t sign in",
            "Needs attention",
            "Offline",
            "Behind schedule",
        ] {
            let shown = labels.iter().any(|s| s == text);
            assert_eq!(shown, text == status, "{source:?} {state}: {labels:?}");
        }
    }
}
