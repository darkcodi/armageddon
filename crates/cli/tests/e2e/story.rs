//! The BRIEF §10 story: the five scenarios as the daemon's bridges, and what armctl says of
//! them once their histories have played (1). Then a stop and a start on the same folders lose
//! nothing (7).

use std::collections::BTreeMap;

use armageddon_proto::BridgeId;
use serde_json::{Value, json};

use crate::harness::{Api, E2e, armctl_out, history_played, masked_line, time};

/// slack, jira, gitlab and confluence as command bridges; splunk as a URL bridge the test runs.
///
/// BRIEF §10 is an install watched for a long time, at 11:24, where GitLab's and Splunk's
/// scopes are stale. A daemon that has just added them gives each scope 3 intervals of watching
/// first (SPEC §11.3), so here every scope is fresh: what a fresh install shows. Splunk's stale
/// scopes, once watched 15 minutes, are [`crate::watched`]'s.
pub async fn story(e2e: &mut E2e, api: &mut Api) {
    for id in ["slack", "jira", "gitlab", "confluence"] {
        e2e.command_mock(api, id, id).await;
    }
    e2e.url_mock(api, "splunk", "splunk").await;
    e2e.until("coverage", "the histories played", async |api| {
        let list = api.ok("bridges.list", json!({})).await;
        let bridges = list["bridges"].as_array()?;
        let by = |id: &str| bridges.iter().find(|b| b["id"] == id).cloned();
        let scopes = |b: &Value| b["hello"]["scopes"].as_array().map_or(0, Vec::len);
        let fresh = |b: &Value| b["coverage"]["fresh"] == scopes(b);
        let (slack, jira, gitlab) = (by("slack")?, by("jira")?, by("gitlab")?);
        let (splunk, confluence) = (by("splunk")?, by("confluence")?);
        for id in ["slack", "jira", "gitlab", "splunk"] {
            if !history_played(api, id).await {
                return None;
            }
        }
        let coverage = api.ok("coverage", json!({"bridge": "splunk"})).await;
        let gap = overnight_gap(&coverage);
        (fresh(&slack)
            && fresh(&jira)
            && gitlab["status"]["state"] == "degraded"
            && fresh(&gitlab)
            && fresh(&splunk)
            && confluence["status"]["state"] == "needs_settings"
            && gap.is_some())
        .then_some(())
    })
    .await;
}

/// splunk `saved:checkout-p95`'s gaps that end before its complete-until: the history's.
fn overnight_gap(coverage: &Value) -> Option<(jiff::Timestamp, jiff::Timestamp)> {
    let scope = coverage["scopes"]
        .as_array()?
        .iter()
        .find(|s| s["scope"] == "saved:checkout-p95")?;
    let until: jiff::Timestamp = scope["complete_until"].as_str()?.parse().ok()?;
    scope["gaps"].as_array()?.iter().find_map(|g| {
        let from: jiff::Timestamp = g["from"].as_str()?.parse().ok()?;
        let to: jiff::Timestamp = g["to"].as_str()?.parse().ok()?;
        (to < until).then_some((from, to))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_brief_s_story_as_armctl_shows_it() {
    let mut e2e = E2e::start().await;
    let mut api = e2e.api().await;
    story(&mut e2e, &mut api).await;
    let socket = e2e.socket();

    // Plain: a line each, in the order they were added.
    let plain = armctl_out(&socket, &["bridges"]);
    let line = |id: &str, state: &str, rest: &str| format!("{id:<20} {state:<15} {rest}");
    // Each ends with when it was last heard from, to the second: each has said hello.
    let lines: Vec<&str> = plain
        .lines()
        .map(|l| {
            let (line, heard) = l.split_once("  last heard ").expect(l);
            assert!(heard.len() == 20 && heard.ends_with('Z'), "{l}");
            line
        })
        .collect();
    assert_eq!(
        lines,
        [
            line("slack", "ok", "Slack"),
            line("jira", "ok", "Jira"),
            line("gitlab", "degraded", "GitLab: Rate-limited"),
            line(
                "confluence",
                "needs settings",
                "Confluence: Needs a base URL and a token"
            ),
            line("splunk", "ok", "Splunk"),
        ],
        "{plain}"
    );

    // --json: the same, as the daemon gives it.
    let json: Value = serde_json::from_str(&armctl_out(&socket, &["--json", "bridges"])).unwrap();
    let by: BTreeMap<String, Value> = json["bridges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["id"].as_str().unwrap().to_owned(), b.clone()))
        .collect();
    for id in ["slack", "jira", "gitlab", "splunk"] {
        assert_eq!(by[id]["coverage"]["stale"], 0, "{id}");
        assert_eq!(by[id]["coverage"]["broken"], 0, "{id}");
    }
    for id in ["slack", "jira", "splunk"] {
        assert_eq!(by[id]["status"]["state"], "ok", "{id}");
    }
    assert_eq!(by["gitlab"]["status"]["state"], "degraded");
    assert_eq!(by["gitlab"]["status"]["message"], "Rate-limited");
    assert_eq!(by["splunk"]["coverage"]["fresh"], 2);
    assert_eq!(by["confluence"]["status"]["state"], "needs_settings");
    assert_eq!(
        by["confluence"]["status"]["message"],
        "Needs a base URL and a token"
    );
    assert_eq!(by["confluence"]["hello"]["scopes"], json!([]));

    // Coverage: splunk's 40 minutes overnight, plain and --json; fresh, so nothing after its
    // complete-until is a gap yet.
    let coverage: Value =
        serde_json::from_str(&armctl_out(&socket, &["--json", "coverage", "splunk"])).unwrap();
    let (from, to) = overnight_gap(&coverage).unwrap();
    assert_eq!(to.duration_since(from), jiff::SignedDuration::from_mins(40));
    let plain = armctl_out(&socket, &["coverage"]);
    let p95 = plain
        .lines()
        .find(|l| l.starts_with("splunk       saved:checkout-p95"))
        .unwrap_or_else(|| panic!("{plain}"));
    assert!(
        masked_line(p95).starts_with(
            "splunk       saved:checkout-p95       fresh   complete until <t>  gaps <t>–<t>"
        ),
        "{p95}"
    );
    let second = |t: jiff::Timestamp| t.round(jiff::Unit::Second).unwrap().to_string();
    assert!(
        p95.ends_with(&format!("gaps {}–{}", second(from), second(to))),
        "{p95}"
    );
    e2e.stop().await;
}

/// What a restart must keep: the bridges in order with their enabled state and settings
/// revisions, the events, each scope's coverage, and the requests with their outcomes.
#[derive(Debug)]
struct Kept {
    bridges: Vec<(String, String, bool)>,
    revisions: BTreeMap<String, Value>,
    events: BTreeMap<String, Value>,
    coverage: BTreeMap<String, Value>,
    requests: Vec<String>,
}

async fn kept(e2e: &E2e, api: &mut Api, requests: &[armageddon_proto::RequestId]) -> Kept {
    let list = api.ok("bridges.list", json!({})).await;
    let bridges: Vec<(String, String, bool)> = list["bridges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["id"].as_str().unwrap().to_owned(),
                b["name"].as_str().unwrap().to_owned(),
                b["enabled"].as_bool().unwrap(),
            )
        })
        .collect();
    let mut revisions = BTreeMap::new();
    let mut events = BTreeMap::new();
    for (id, _, _) in &bridges {
        let settings = api.call("bridges.settings_get", json!({"id": id})).await;
        revisions.insert(
            id.clone(),
            settings["result"]["settings"]["revision"].clone(),
        );
        let found = api
            .ok(
                "events.search",
                json!({"text": "", "bridge": id, "limit": 1000}),
            )
            .await;
        let list = found["events"].as_array().unwrap();
        assert!(list.len() < 1000, "{id}: more events than one page");
        for event in list {
            let key = format!("{id}/{}", event["event"]["id"].as_str().unwrap_or_default());
            // A later scan that reports it again moves when and by which scan it was last
            // observed; the event itself, its revision and its receipt stay.
            let mut event = event.clone();
            for field in ["observed_at", "scan_id"] {
                if let Some(o) = event["event"].as_object_mut() {
                    o.remove(field);
                }
                if let Some(o) = event.as_object_mut() {
                    o.remove(field);
                }
            }
            events.insert(key, event);
        }
    }
    let coverage = api.ok("coverage", json!({})).await;
    let coverage = coverage["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                format!(
                    "{}/{}",
                    s["bridge"].as_str().unwrap(),
                    s["scope"].as_str().unwrap()
                ),
                s.clone(),
            )
        })
        .collect();
    let mut stored = Vec::new();
    for id in requests {
        let id = id.clone();
        let request = e2e
            .running()
            .store()
            .call(move |s| s.request(&id))
            .await
            .unwrap();
        stored.push(format!("{request:?}"));
    }
    Kept {
        bridges,
        revisions,
        events,
        coverage,
        requests: stored,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_daemon_has_lost_nothing() {
    let mut e2e = E2e::start().await;
    let mut api = e2e.api().await;
    story(&mut e2e, &mut api).await;
    // A request answered, so the requests have an outcome to keep.
    let slack = BridgeId::try_from("slack").unwrap();
    let thread = crate::requests::thread(&e2e, &slack, crate::requests::THREAD).await;
    crate::requests::finished(&e2e, &thread).await;
    let splunk_token = api.ok("bridges.token", json!({"id": "splunk"})).await["token"].clone();

    let before = kept(&e2e, &mut api, std::slice::from_ref(&thread)).await;
    assert!(before.events.len() > 10, "{}", before.events.len());
    assert!(
        before.revisions.values().all(Value::is_string),
        "{:?}",
        before.revisions
    );
    let restarted = jiff::Timestamp::now();
    e2e.restart().await;
    let mut api = e2e.api().await;
    // The command bridges come back and say hello with the tokens they had.
    e2e.until(
        "bridges",
        "the command bridges said hello again",
        async |api| {
            let list = api.ok("bridges.list", json!({})).await;
            list["bridges"]
                .as_array()?
                .iter()
                .filter(|b| b["mode"]["mode"] == "command")
                .all(|b| {
                    b["hello"]["at"]
                        .as_str()
                        .and_then(|t| t.parse::<jiff::Timestamp>().ok())
                        .is_some_and(|at| at > restarted)
                })
                .then_some(())
        },
    )
    .await;
    let after = kept(&e2e, &mut api, std::slice::from_ref(&thread)).await;

    assert_eq!(after.bridges, before.bridges, "the bridges, in order");
    assert_eq!(after.revisions, before.revisions, "the settings revisions");
    assert_eq!(after.requests, before.requests, "the requests and outcomes");
    for (key, event) in &before.events {
        assert_eq!(after.events.get(key), Some(event), "{key}");
    }
    for (key, was) in &before.coverage {
        let now = &after.coverage[key];
        assert!(never_back(was, now), "{key}: complete until went back");
        // The gaps the history left are the same: those before what was complete.
        assert_eq!(history(now, was), history(was, was), "{key}: the gaps");
    }
    // splunk's token, given before the restart, is still accepted: no new registration.
    let (status, body) = e2e
        .push(
            splunk_token.as_str().unwrap(),
            "/v1/status",
            &json!({"state": "ok", "message": null}),
        )
        .await;
    assert!((200..300).contains(&status), "{status}: {body}");
    e2e.stop().await;
}

/// Whether a scope's `complete_until` is at or after what it `was`, as times: none is before
/// any. As strings, "…:00.5Z" would sort before "…:00Z".
fn never_back(was: &Value, now: &Value) -> bool {
    time(&now["complete_until"]) >= time(&was["complete_until"])
}

/// `scope`'s gaps that end before what `was` complete: the history's.
fn history(scope: &Value, was: &Value) -> Vec<Value> {
    let Some(until) = time(&was["complete_until"]) else {
        return Vec::new();
    };
    scope["gaps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| time(&g["to"]).is_some_and(|to| to < until))
        .cloned()
        .collect()
}

#[test]
fn coverage_times_compare_as_times_not_as_text() {
    let at = |t: &str| json!({"complete_until": t});
    // Half a second later, though "." sorts before "Z".
    assert!(never_back(
        &at("2026-12-15T10:00:00Z"),
        &at("2026-12-15T10:00:00.5Z")
    ));
    assert!(!never_back(
        &at("2026-12-15T10:00:00.5Z"),
        &at("2026-12-15T10:00:00Z")
    ));
    assert!(never_back(&json!({}), &at("2026-12-15T10:00:00Z")));
    let scope = json!({"gaps": [
        {"from": "2026-12-15T09:00:00Z", "to": "2026-12-15T09:59:59.5Z"},
        {"from": "2026-12-15T10:00:00.25Z", "to": "2026-12-15T10:00:00.75Z"},
    ]});
    // Before 10:00:00.5: the first gap, not the one ending at .75.
    let was = at("2026-12-15T10:00:00.5Z");
    assert_eq!(history(&scope, &was), [scope["gaps"][0].clone()]);
}
