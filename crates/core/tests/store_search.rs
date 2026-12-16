//! Full-text search over events.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::store::{SearchQuery, Store};
use armageddon_proto::{EventKind, ScopeId};
use common::*;
use serde_json::json;

fn ids(store: &Store, query: &SearchQuery) -> Vec<String> {
    store
        .search(query)
        .unwrap()
        .into_iter()
        .map(|e| e.event.id.as_str().rsplit(':').next().unwrap().to_owned())
        .collect()
}

fn find(store: &Store, text: &str) -> Vec<String> {
    ids(store, &SearchQuery::new(text))
}

/// Three messages with words of their own, from two bridges.
fn corpus() -> Store {
    let mut store = Store::open_in_memory().unwrap();
    let mut one = message(1, "channel:C0123", "10:00", "The release is Thursday");
    one["title"] = json!("PAY-42 rollout");
    one["actor"] = json!({"id": "U1", "name": "dana", "display_name": "Dana Whitfield"});
    let mut two = message(
        2,
        "channel:C0123",
        "10:05",
        "Checkout latency doubled after the deploy",
    );
    two["location"] = json!({"label": "#team-payments"});
    two["subject_title"] = json!("Café incident");
    let mut three = message(3, "mentions", "10:10", "Can you review the rollout plan?");
    three["kind"] = json!("message.mention");
    store
        .ingest_events(&bridge("slack"), &events([one, two, three]), now("10:11"))
        .unwrap();
    let four = message(4, "alerts", "10:15", "Checkout latency alert");
    store
        .ingest_events(&bridge("splunk"), &events([four]), now("10:16"))
        .unwrap();
    store
}

#[test]
fn finds_words_in_each_searched_field_newest_first() {
    let store = corpus();
    assert_eq!(find(&store, "Thursday"), ["1"]); // text
    assert_eq!(find(&store, "pay-42"), ["1"]); // title, as a phrase
    assert_eq!(find(&store, "Whitfield"), ["1"]); // actor's display name
    assert_eq!(find(&store, "dana"), ["1"]); // actor's name
    assert_eq!(find(&store, "team-payments"), ["2"]); // location
    assert_eq!(find(&store, "cafe"), ["2"]); // subject title, without its accent
    assert_eq!(find(&store, "rollout"), ["3", "1"]);
    assert_eq!(find(&store, "checkout latency"), ["4", "2"]);
    assert_eq!(find(&store, "checkout thursday"), Vec::<String>::new());
}

#[test]
fn filters_narrow_and_limit_cuts() {
    let store = corpus();
    let q = |f: &dyn Fn(&mut SearchQuery)| {
        let mut query = SearchQuery::new("latency");
        f(&mut query);
        ids(&store, &query)
    };
    assert_eq!(q(&|_| {}), ["4", "2"]);
    assert_eq!(q(&|s| s.bridge = Some(bridge("slack"))), ["2"]);
    assert_eq!(
        q(&|s| s.scope = Some(ScopeId::try_from("alerts").unwrap())),
        ["4"]
    );
    assert_eq!(q(&|s| s.limit = 1), ["4"]);
    assert_eq!(q(&|s| s.limit = 0), Vec::<String>::new());
    assert_eq!(q(&|s| s.to = Some(at("10:15"))), ["2"]);
    assert_eq!(q(&|s| s.from = Some(at("10:15"))), ["4"]);
    let mut rollout = SearchQuery::new("rollout");
    rollout.kind = Some(EventKind::try_from("message.mention").unwrap());
    assert_eq!(ids(&store, &rollout), ["3"]);
}

#[test]
fn an_edit_moves_the_match_and_a_deletion_drops_out_unless_asked() {
    let mut store = corpus();
    let b = bridge("slack");
    store
        .ingest_events(
            &b,
            &events([message(1, "channel:C0123", "10:00", "Moved to Friday")]),
            now("10:20"),
        )
        .unwrap();
    assert_eq!(find(&store, "thursday"), Vec::<String>::new());
    assert_eq!(find(&store, "friday"), ["1"]);

    let tombstone = json!({
        "id": "slack:msg:C0123:1", "kind": "message.channel",
        "occurred_at": "2026-12-15T10:00:00Z", "subject": "slack:msg:C0123:1", "deleted": true
    });
    store
        .ingest_events(&b, &events([tombstone]), now("10:21"))
        .unwrap();
    assert_eq!(find(&store, "friday"), Vec::<String>::new());
    let mut deleted = SearchQuery::new("friday");
    deleted.include_deleted = true;
    assert_eq!(ids(&store, &deleted), ["1"]);
}

#[test]
fn hostile_input_neither_errors_nor_matches_everything() {
    let store = corpus();
    for text in [
        "\"",
        "\"\"",
        "*",
        "OR",
        "AND",
        "NOT",
        "NEAR(",
        "NEAR(checkout latency)",
        "checkout OR thursday",
        "NOT checkout",
        "checkout*",
        "-checkout",
        "^checkout",
        "text:checkout",
        "{text title}: checkout",
        "checkout\"latency",
        "(",
        ")",
        "+",
        "'",
        "",
        "   \t\n ",
        "\u{0}",
        "\u{301}",
        "Ⅻ",
    ] {
        let found = store
            .search(&SearchQuery::new(text))
            .unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert!(found.len() < 4, "{text:?} matched everything");
    }
    // Operators are words: "OR" must be in the event itself.
    assert_eq!(find(&store, "checkout OR thursday"), Vec::<String>::new());
    // A word with a quote in it is still the word.
    assert_eq!(find(&store, "\"checkout"), ["4", "2"]);
    assert_eq!(find(&store, "checkout*"), ["4", "2"]);
}
