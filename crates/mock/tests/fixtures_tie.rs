//! The local API's fixtures, the cards and the mock tell one story: every scenario event a
//! fixture shows (`{"bridge": …, "event": {…}}`) is the event its bridge's scenario reports,
//! every object a fixture's or a card's context holds is what the scenario's `object`
//! answers, and every diff one holds is what its `change.diff` answers for the change. Only what a scan sets
//! differs: `observed_at` and `scan_id`. The fixtures are on the story's clock, so the mock is
//! played at the story's now, unshifted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use armageddon_bridge::testing::FakeDaemon;
use armageddon_mock::{Mock, Scenario};
use common::*;
use serde_json::Value;

/// Where in the fixtures something was found: the file, and the path in it.
type Place = String;

#[derive(Default)]
struct Found {
    /// Per bridge: the events, with their place.
    events: BTreeMap<String, Vec<(Place, Value)>>,
    /// Per bridge: the context objects, with their place.
    objects: BTreeMap<String, Vec<(Place, Value)>>,
    /// Per bridge: the context diffs, with their place and the change the payload names.
    diffs: BTreeMap<String, Vec<(Place, String, Value)>>,
}

fn walk(value: &Value, place: &str, found: &mut Found) {
    match value {
        Value::Object(map) => {
            if let (Some(Value::String(bridge)), Some(event @ Value::Object(e))) =
                (map.get("bridge"), map.get("event"))
                && e.contains_key("id")
            {
                found
                    .events
                    .entry(bridge.clone())
                    .or_default()
                    .push((place.to_owned(), event.clone()));
            }
            if let (Some(Value::String(bridge)), Some(object @ Value::Object(_))) =
                (map.get("bridge"), map.get("object"))
            {
                found
                    .objects
                    .entry(bridge.clone())
                    .or_default()
                    .push((place.to_owned(), object.clone()));
            }
            // An action's payload names the change its context's diff is of.
            if let (Some(Value::String(change)), Some(diff)) = (
                map.get("payload").and_then(|p| p.get("change")),
                map.get("context").and_then(|c| c.get("diff")),
            ) && let Some(Value::String(bridge)) = diff.get("bridge")
            {
                found.diffs.entry(bridge.clone()).or_default().push((
                    format!("{place}.context.diff"),
                    change.clone(),
                    diff["diff"].clone(),
                ));
            }
            for (key, inner) in map {
                walk(inner, &format!("{place}.{key}"), found);
            }
        }
        Value::Array(items) => {
            for (i, inner) in items.iter().enumerate() {
                walk(inner, &format!("{place}[{i}]"), found);
            }
        }
        _ => {}
    }
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
}

/// What the fixtures in `dir` show of the scenarios.
fn found_in(dir: &Path) -> Found {
    let mut paths = Vec::new();
    files(dir, &mut paths);
    paths.sort();
    let mut found = Found::default();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let name = path.strip_prefix(dir).unwrap().display().to_string();
        walk(&value, &name, &mut found);
    }
    found
}

fn strip(mut event: Value) -> Value {
    let object = event.as_object_mut().unwrap();
    object.remove("observed_at");
    object.remove("scan_id");
    event
}

/// The fields of `a` and `b` that differ, each as `key: a ≠ b`.
fn differences(a: &Value, b: &Value) -> Vec<String> {
    let (Value::Object(a), Value::Object(b)) = (a, b) else {
        return vec![format!("{a} ≠ {b}")];
    };
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|k| {
            let show = |v: Option<&Value>| v.map_or("(none)".to_owned(), Value::to_string);
            format!("{k}: {} ≠ {}", show(a.get(k)), show(b.get(k)))
        })
        .collect()
}

/// Each of `bridge`'s found events against its scenario's, and each object against its
/// answer: what differs, said in words.
async fn tie(bridge: &str, found: &Found) -> Vec<String> {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named(bridge).unwrap());
    let (played, _clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    let mut wrong = Vec::new();
    // Per scope, the scenario's events of the last two days, by id.
    let mut scanned: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    for (place, event) in found.events.get(bridge).into_iter().flatten() {
        let id = event["id"].as_str().unwrap();
        let Some(scope) = event["scope"].as_str() else {
            wrong.push(format!("{place}: {id} has no scope"));
            continue;
        };
        if !scanned.contains_key(scope) {
            let events = scan(
                &mock,
                &played,
                scope,
                "2026-12-13T11:24:00Z",
                "2026-12-15T11:25:00Z",
            )
            .await;
            let events = events
                .into_iter()
                .map(|e| (e["id"].as_str().unwrap().to_owned(), strip(e)))
                .collect();
            scanned.insert(scope.to_owned(), events);
        }
        match scanned[scope].get(id) {
            None => wrong.push(format!("{place}: {bridge} has no {id} in {scope}")),
            Some(own) => {
                let theirs = strip(event.clone());
                for difference in differences(&theirs, own) {
                    wrong.push(format!("{place}: {id}: {difference}"));
                }
            }
        }
    }
    for (place, object) in found.objects.get(bridge).into_iter().flatten() {
        let r#ref = object["ref"].as_str().unwrap();
        let (answer, _) = ask(
            &played,
            &daemon,
            "object",
            serde_json::json!({"ref": r#ref}),
        )
        .await;
        if answer["status"] != "completed" {
            wrong.push(format!("{place}: {bridge} can't answer {ref}: {answer}"));
            continue;
        }
        for difference in differences(object, &answer["result"]) {
            wrong.push(format!("{place}: {ref}: {difference}"));
        }
    }
    // A context's diff may hold some of the change's files: each as the answer has it.
    for (place, change, diff) in found.diffs.get(bridge).into_iter().flatten() {
        let (answer, _) = ask(
            &played,
            &daemon,
            "change.diff",
            serde_json::json!({"ref": change}),
        )
        .await;
        if answer["status"] != "completed" {
            wrong.push(format!(
                "{place}: {bridge} can't answer {change}'s diff: {answer}"
            ));
            continue;
        }
        let answered = &answer["result"];
        for sha in ["head_sha", "base_sha"] {
            if diff[sha] != answered[sha] {
                wrong.push(format!(
                    "{place}: {change}: {sha}: {} ≠ {}",
                    diff[sha], answered[sha]
                ));
            }
        }
        for file in diff["files"].as_array().into_iter().flatten() {
            let own = answered["files"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|f| f["path"] == file["path"]);
            match own {
                None => wrong.push(format!("{place}: {change} has no file {}", file["path"])),
                Some(own) => {
                    for difference in differences(file, own) {
                        wrong.push(format!("{place}: {change}: {}: {difference}", file["path"]));
                    }
                }
            }
        }
    }
    wrong
}

#[tokio::test]
async fn the_fixtures_show_the_scenarios_own_events_and_objects() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let mut found = found_in(&fixtures.join("local_api"));
    let cards = found_in(&fixtures.join("cards"));
    assert!(
        cards.objects.values().map(Vec::len).sum::<usize>() >= 7,
        "the cards hold the story's objects"
    );
    for (bridge, objects) in cards.objects {
        let objects = objects
            .into_iter()
            .map(|(place, object)| (format!("cards/{place}"), object));
        found.objects.entry(bridge).or_default().extend(objects);
    }
    for (bridge, diffs) in cards.diffs {
        let diffs = diffs
            .into_iter()
            .map(|(place, change, diff)| (format!("cards/{place}"), change, diff));
        found.diffs.entry(bridge).or_default().extend(diffs);
    }
    assert_eq!(
        found.diffs.values().map(Vec::len).sum::<usize>(),
        2,
        "the reviewer's preview and its card hold !118's diff"
    );
    let bridges: Vec<&String> = found
        .events
        .keys()
        .chain(found.objects.keys())
        .chain(found.diffs.keys())
        .collect();
    assert!(
        found.events.values().map(Vec::len).sum::<usize>() >= 20,
        "the fixtures show the story's events"
    );
    assert!(
        !found.objects.is_empty(),
        "the fixtures hold the story's objects"
    );
    let mut wrong = Vec::new();
    let mut done = Vec::new();
    for bridge in bridges {
        if done.contains(&bridge) {
            continue;
        }
        done.push(bridge);
        wrong.extend(tie(bridge, &found).await);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Each bridge's settings in the fixtures (`bridges.settings_get`) are what its scenario starts
/// with: the revision, the values, the secrets set, and the schema (QA c8e71eb/02).
#[tokio::test]
async fn the_fixtures_settings_are_the_scenarios_starting_ones() {
    let methods = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api/methods");
    let mut tied = 0;
    for entry in std::fs::read_dir(&methods).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !name.starts_with("bridges.settings_get") {
            continue;
        }
        let fixture: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let bridge = fixture["request"]["params"]["id"].as_str().unwrap();
        let theirs = &fixture["response"]["result"];
        let daemon = FakeDaemon::accepting().await;
        let dir = tempfile::tempdir().unwrap();
        let (played, _clock) = story(bridge, &daemon, dir.path()).await;
        let (status, own) = call(http().get(played.url("/v1/settings"))).await;
        assert_eq!(status, 200, "{name}");
        for field in ["revision", "values", "secrets_set"] {
            assert_eq!(own[field], theirs["settings"][field], "{name}: {field}");
        }
        until("hello", || !hellos(&daemon).is_empty()).await;
        assert_eq!(
            hellos(&daemon)[0].body["settings_schema"],
            theirs["schema"],
            "{name}: the schema"
        );
        tied += 1;
    }
    assert!(tied >= 1, "slack's settings_get is tied");
}
