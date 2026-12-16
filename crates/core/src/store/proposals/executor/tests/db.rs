//! The executor's rules, kept by the database too: raw SQL it refuses.

use armageddon_proto::ActionStatus;
use rusqlite::params;

use super::*;
use crate::effects::{GetAnswer, PostAnswer};

#[track_caller]
fn refused(store: &Store, sql: &str, args: impl rusqlite::Params, why: &str) {
    let result = store.connection().execute(sql, args);
    assert!(result.is_err(), "the database took {why}");
}

fn set_outcome(
    store: &Store,
    key: &IdempotencyKey,
    status: ActionStatus,
) -> rusqlite::Result<usize> {
    let o = serde_json::to_string(&outcome(key, status, t("11:30"))).unwrap();
    store.connection().execute(
        "UPDATE actions SET outcome = ?2, outcomes = outcomes + 1 WHERE idempotency_key = ?1",
        params![key.as_str(), o],
    )
}

#[test]
fn an_action_state_is_one_of_nine_and_a_final_one_stays() {
    let (store, _, key, _) = one();
    let k = key.as_str();
    refused(
        &store,
        "UPDATE actions SET state = 'done' WHERE idempotency_key = ?1",
        [k],
        "a state of no name",
    );
    refused(
        &store,
        "UPDATE actions SET state = 'reserved' WHERE idempotency_key = ?1",
        [k],
        "reserved again",
    );
    store
        .connection()
        .execute(
            "UPDATE actions SET state = 'succeeded' WHERE idempotency_key = ?1",
            [k],
        )
        .unwrap();
    for to in ["failed", "unknown", "sent", "expired"] {
        refused(
            &store,
            "UPDATE actions SET state = ?2 WHERE idempotency_key = ?1",
            [k, to],
            "a bridge's final outcome changed",
        );
    }
}

#[test]
fn an_action_is_reserved_first() {
    let (store, id, key, _) = one();
    let spare = "act_01JFK000000000000000000077";
    let approval: (i64, i64) = store
        .connection()
        .query_row(
            "SELECT at, deadline FROM approvals WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
             VALUES (?1, ?2, 1, 'you', ?3, ?4)",
            params![spare, id.as_str(), approval.0, approval.1],
        )
        .unwrap();
    refused(
        &store,
        "INSERT INTO actions (idempotency_key, proposal_id, revision, bridge_id, body, state,
           reserved_at) VALUES (?1, ?2, 1, 'slack', x'7b7d', 'succeeded', 0)",
        params![spare, id.as_str()],
        "an action born settled",
    );
}

#[test]
fn what_never_reached_the_bridge_never_happened() {
    let (mut store, _, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("refused".into()),
            at("11:24", 1),
        )
        .unwrap();
    store.wake(t("11:40")).unwrap();
    assert_eq!(state(&store, &key), ActionState::Expired);
    for to in ["succeeded", "unknown"] {
        refused(
            &store,
            "UPDATE actions SET state = ?2 WHERE idempotency_key = ?1",
            [key.as_str(), to],
            "an action that never connected made sent",
        );
    }
    // One whose Post may have arrived may be.
    let (mut store, _, key, call) = one();
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("reset".into()),
            at("11:24", 1),
        )
        .unwrap();
    store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, t("11:40"))
        .unwrap();
    assert_eq!(state(&store, &key), ActionState::Expired);
    store
        .connection()
        .execute(
            "UPDATE actions SET state = 'succeeded' WHERE idempotency_key = ?1",
            [key.as_str()],
        )
        .unwrap();
}

#[test]
fn an_outcome_changes_only_from_unknown_once() {
    let (store, _, key, _) = one();
    set_outcome(&store, &key, ActionStatus::Succeeded).unwrap();
    assert!(
        set_outcome(&store, &key, ActionStatus::Failed).is_err(),
        "succeeded replaced"
    );

    let (store, _, key, _) = one();
    set_outcome(&store, &key, ActionStatus::Unknown).unwrap();
    assert!(
        set_outcome(&store, &key, ActionStatus::Rejected).is_err(),
        "unknown by rejected"
    );
    set_outcome(&store, &key, ActionStatus::Succeeded).unwrap();
    assert!(
        set_outcome(&store, &key, ActionStatus::Failed).is_err(),
        "a third outcome"
    );
    refused(
        &store,
        "UPDATE actions SET outcome = NULL WHERE idempotency_key = ?1",
        [key.as_str()],
        "an outcome removed",
    );

    let (store, _, key, _) = one();
    let other: IdempotencyKey = "act_01JFK000000000000000000078".try_into().unwrap();
    let o = serde_json::to_string(&outcome(&other, ActionStatus::Succeeded, t("11:30"))).unwrap();
    refused(
        &store,
        "UPDATE actions SET outcome = ?2 WHERE idempotency_key = ?1",
        params![key.as_str(), o],
        "another key's outcome",
    );
}

#[test]
fn a_post_goes_in_time_unsettled_and_at_most_five_reach() {
    let (store, _, key, _) = one();
    let k = key.as_str();
    let deadline: i64 = store
        .connection()
        .query_row(
            "SELECT deadline FROM approvals WHERE idempotency_key = ?1",
            [k],
            |r| r.get(0),
        )
        .unwrap();
    let insert = "INSERT INTO action_calls (idempotency_key, n, call, why, at)
                  VALUES (?1, ?2, ?3, 'retry', ?4)";
    refused(
        &store,
        insert,
        params![k, 50, "post", deadline],
        "a Post at the deadline",
    );
    for n in 2..=5 {
        store
            .connection()
            .execute(insert, params![k, n, "post", deadline - 1])
            .unwrap();
    }
    refused(
        &store,
        insert,
        params![k, 6, "post", deadline - 1],
        "a sixth Post that may reach",
    );
    store
        .connection()
        .execute(
            "UPDATE action_calls SET answer = 'not_delivered', answered_at = 0
             WHERE idempotency_key = ?1 AND n = 5",
            [k],
        )
        .unwrap();
    store
        .connection()
        .execute(insert, params![k, 6, "post", deadline - 1])
        .unwrap();
    store
        .connection()
        .execute(insert, params![k, 7, "get", deadline + 1])
        .unwrap();
    refused(
        &store,
        "UPDATE action_calls SET answer = 'accepted' WHERE idempotency_key = ?1 AND n = 5",
        [k],
        "a call answered twice",
    );
    refused(
        &store,
        "UPDATE action_calls SET at = 0 WHERE idempotency_key = ?1 AND n = 6",
        [k],
        "a call moved",
    );
    refused(
        &store,
        "DELETE FROM action_calls WHERE idempotency_key = ?1",
        [k],
        "a call removed",
    );
    store
        .connection()
        .execute(
            "UPDATE actions SET state = 'failed' WHERE idempotency_key = ?1",
            [k],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE action_calls SET answer = 'not_delivered' WHERE idempotency_key = ?1 AND n = 6",
            [k],
        )
        .unwrap();
    refused(
        &store,
        insert,
        params![k, 8, "post", deadline - 1],
        "a Post for a settled action",
    );
}

#[test]
fn a_key_the_bridge_acknowledged_stays_so() {
    let (mut store, _, key, call) = one();
    let k = key.as_str();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(armageddon_proto::ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let acked: Option<i64> = store
        .connection()
        .query_row(
            "SELECT acked_at FROM actions WHERE idempotency_key = ?1",
            [k],
            |r| r.get(0),
        )
        .unwrap();
    assert!(acked.is_some(), "a 202 acknowledges the key");
    refused(
        &store,
        "UPDATE actions SET acked_at = NULL WHERE idempotency_key = ?1",
        [k],
        "an acknowledgement cleared",
    );
    refused(
        &store,
        "UPDATE actions SET acked_at = 1 WHERE idempotency_key = ?1",
        [k],
        "an acknowledgement moved",
    );
    for to in ["expired", "not_sent"] {
        refused(
            &store,
            "UPDATE actions SET state = ?2 WHERE idempotency_key = ?1",
            [k, to],
            "an acknowledged key expired unsent",
        );
    }
    refused(
        &store,
        "INSERT INTO action_calls (idempotency_key, n, call, why, at) VALUES (?1, 50, 'post', 'retry', ?2)",
        params![k, at("11:24", 2).as_nanosecond() as i64],
        "a Post for a key the bridge acknowledged",
    );
    // A Get is fine.
    store
        .connection()
        .execute(
            "INSERT INTO action_calls (idempotency_key, n, call, why, at) VALUES (?1, 50, 'get', 'retry', ?2)",
            params![k, at("11:24", 2).as_nanosecond() as i64],
        )
        .unwrap();
}
