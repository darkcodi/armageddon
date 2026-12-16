//! One action of a bridge's Recent, by its key: `bridges.check_action`'s answer.

use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::recent::{GetRecent, RecentCall};
use rusqlite::types::Value as Sql;

use super::results::{approved, succeed};
use super::*;

fn key_of(item: &armageddon_proto::local_api::recent::RecentItem) -> &str {
    match &item.call {
        RecentCall::Action {
            idempotency_key, ..
        } => idempotency_key.as_str(),
        RecentCall::Request { .. } => "",
    }
}

/// The item is exactly the one the bridge's Recent lists for that key.
#[test]
fn an_action_by_its_key_is_the_item_recent_lists() {
    let mut store = world();
    let (_, ok, call) = approved(&mut store, "ok");
    succeed(&mut store, &ok, call);
    let (_, other, _) = approved(&mut store, "other");
    let page = store
        .recent(&GetRecent {
            bridge: bridge("slack"),
            before: None,
            limit: None,
        })
        .unwrap();
    for key in [&ok, &other] {
        let listed = page
            .items
            .iter()
            .find(|i| key_of(i) == key.as_str())
            .unwrap();
        let one = store.recent_action(&bridge("slack"), key).unwrap();
        assert_eq!(one.as_ref(), Some(listed), "{key}");
    }
}

/// None for a key that isn't an action, one of another bridge, and one Recent leaves out.
#[test]
fn an_unknown_key_or_one_recent_leaves_out_is_none() {
    let mut store = world();
    let (_, ok, _) = approved(&mut store, "ok");
    let unknown = IdempotencyKey::try_from("act_00000000000000000000000000").unwrap();
    assert_eq!(
        store.recent_action(&bridge("slack"), &unknown).unwrap(),
        None
    );
    assert_eq!(store.recent_action(&bridge("jira"), &ok).unwrap(), None);
    for state in ["expired", "not_sent"] {
        let (_, key, _) = approved(&mut store, state);
        store
            .connection()
            .execute(
                "UPDATE actions SET state = ?2 WHERE idempotency_key = ?1",
                rusqlite::params![key.as_str(), state],
            )
            .unwrap();
        assert_eq!(
            store.recent_action(&bridge("slack"), &key).unwrap(),
            None,
            "{state}"
        );
    }
}

/// The lookup is a SEARCH on an index, never a SCAN.
#[test]
fn the_lookup_uses_its_index() {
    let store = world();
    let conn = store.connection();
    let mut stmt = conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            super::super::recent::ACTION
        ))
        .unwrap();
    let params = [Sql::Text("slack".into()), Sql::Text("act_x".into())];
    let plan: Vec<String> = stmt
        .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!plan.is_empty());
    for step in &plan {
        assert!(!step.contains("SCAN"), "{plan:?}");
    }
}
