//! Every example of SPEC §8, sent to the daemon as written, with the answers checked against
//! the examples SPEC gives for them: the same fields, the same values where they are the
//! daemon's to decide.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use armageddon_proto::BridgeState;
use common::{config, id, spec_inline, spec_json, start};
use serde_json::{Value, json};

/// The field names of `value`, and of each object inside it, as paths.
fn shape(value: &Value) -> BTreeSet<String> {
    fn walk(value: &Value, at: &str, out: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    let path = format!("{at}.{key}");
                    out.insert(path.clone());
                    walk(value, &path, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, &format!("{at}[]"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    walk(value, "", &mut out);
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn section_8_s_examples() {
    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config()).await;
    let hello = spec_json("8.1").remove(0);
    let token = d
        .register_url("slack", hello["base_url"].as_str().unwrap())
        .await;

    // §8.1, with the vendor kind its response's warning names.
    let mut sent = hello.clone();
    sent["event_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!("x.slack.huddle"));
    let answer = d.post("/v1/hello", &token, &sent).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    let mut expected = spec_json("8.1").remove(1);
    expected["daemon"]["version"] = json!(env!("CARGO_PKG_VERSION"));
    assert_eq!(answer.json, expected);
    // SPEC's hello as written has no warnings, and proto leaves an empty list out.
    let answer = d.post("/v1/hello", &token, &hello).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert!(answer.json.get("warnings").is_none(), "{answer:?}");

    // §8.2, with §10.1's event: new, then a duplicate.
    let event = spec_json("10.1").remove(0);
    let example = spec_json("8.2").remove(0);
    let answer = d
        .post("/v1/events", &token, &json!({ "events": [event.clone()] }))
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(
        answer.json,
        json!({"accepted": 1, "duplicates": 0, "updated": 0, "rejected": []})
    );
    // An item that is rejected, so the answer's every field can be compared with SPEC's.
    let mut bad = event.clone();
    bad["occurred_at"] = json!("yesterday");
    let answer = d
        .post("/v1/events", &token, &json!({ "events": [event, bad] }))
        .await;
    assert_eq!(
        (&answer.json["accepted"], &answer.json["duplicates"]),
        (&json!(0), &json!(1))
    );
    assert_eq!(shape(&answer.json), shape(&example));
    assert_eq!(answer.json["rejected"][0]["error"]["field"], "occurred_at");

    // §8.3, with §11.1's report.
    let report = spec_json("11.1").remove(0);
    let answer = d
        .post("/v1/scans", &token, &json!({ "scans": [report, {}] }))
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["accepted"], 1);
    assert_eq!(
        shape(&answer.json),
        shape(
            &json!({"accepted": 1, "rejected": [{"index": 1, "error": {"code": "x", "field": "x", "message": "x"}}]})
        )
    );

    // §8.4, with §12.5's and §13.3's outcomes: nothing waits for them yet.
    let outcomes =
        json!({ "outcomes": [spec_json("12.5").remove(0), spec_json("13.3").remove(0)] });
    let answer = d.post("/v1/outcomes", &token, &outcomes).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["accepted"], 0);
    for i in 0..2 {
        assert_eq!(answer.json["rejected"][i]["index"], i);
        assert_eq!(answer.json["rejected"][i]["error"]["code"], "not_found");
    }

    // §8.5.
    let status = spec_inline("8.5", "Request");
    let answer = d.post("/v1/status", &token, &status).await;
    assert_eq!((answer.status, answer.bytes.len()), (204, 0));
    let kept = d.status.get(&id("slack")).unwrap();
    assert_eq!(kept.state, BridgeState::Degraded);
    assert_eq!(kept.message.as_deref(), status["message"].as_str());

    // §8.6: §11.1's report shows in it, in the example's shape.
    let answer = d.get("/v1/coverage", &token).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    let example = spec_json("8.6").remove(0);
    assert_eq!(shape(&answer.json), shape(&example));
    let mentions = answer.json["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "mentions")
        .unwrap();
    assert_eq!(mentions["complete_until"], "2026-12-15T10:00:00Z");
    assert_eq!(mentions["last_report"]["status"], "complete");
    d.close().await;
}
