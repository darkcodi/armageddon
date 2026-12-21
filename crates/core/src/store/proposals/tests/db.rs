//! The database's own guards, by raw SQL: not only the Rust path keeps I1.

use super::*;

/// A world with Dana's reply approved: one approval and one action at revision 1.
fn approved() -> (Store, ProposalId, String) {
    let mut store = world();
    let ws = default_ws(&store);
    let mut params = dev(&previews()[0], "db");
    params.workstream = Target::Existing { id: ws };
    let id = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let params = approve_params(&store, &id);
    store.approve(&params, t("11:24")).unwrap();
    let key: String = store
        .connection()
        .query_row("SELECT idempotency_key FROM approvals", [], |r| r.get(0))
        .unwrap();
    (store, id, key)
}

#[track_caller]
fn refused_by_db(store: &Store, sql: &str, params: impl rusqlite::Params, why: &str) {
    let result = store.connection().execute(sql, params);
    let error = result.expect_err(why).to_string();
    assert!(
        error.contains("FOREIGN KEY") || error.contains("never") || error.contains("once"),
        "{why}: {error}"
    );
}

#[test]
fn the_database_refuses_an_action_without_its_approval_of_that_revision() {
    let (store, id, key) = approved();
    let insert = "INSERT INTO actions
        (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at)
        VALUES (?1, ?2, ?3, 'slack', x'7b7d', 'reserved', 0)";
    refused_by_db(
        &store,
        insert,
        rusqlite::params!["act_01JFK000000000000000000077", id.as_str(), 1],
        "a key no approval has",
    );
    // The approval's key, at another revision: the approval covers revision 1 only.
    store
        .connection()
        .execute(
            "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, author,
               created_at)
             SELECT proposal_id, 2, payload, preconditions, payload_hash, author, created_at
             FROM revisions WHERE proposal_id = ?1",
            [id.as_str()],
        )
        .unwrap();
    refused_by_db(
        &store,
        "UPDATE actions SET revision = 2",
        [],
        "an action moved to another revision",
    );
    // An approval of this proposal with no action yet: its key can't reserve another's.
    let mut store = store;
    let other = reply(&mut store, "db-other");
    let spare = "act_01JFK000000000000000000076";
    store
        .connection()
        .execute(
            "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
             VALUES (?1, ?2, 1, 'you', 0, 0)",
            rusqlite::params![spare, id.as_str()],
        )
        .unwrap();
    refused_by_db(
        &store,
        insert,
        rusqlite::params![spare, other.as_str(), 1],
        "the key of another proposal's approval",
    );
    assert_ne!(key, spare);
}

#[test]
fn the_database_refuses_an_approval_of_a_revision_that_doesnt_exist() {
    let (store, id, _) = approved();
    refused_by_db(
        &store,
        "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
         VALUES ('act_01JFK000000000000000000078', ?1, 7, 'you', 0, 0)",
        [id.as_str()],
        "an approval of revision 7",
    );
    refused_by_db(
        &store,
        "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
         VALUES ('act_01JFK000000000000000000079', 'prop_01JFP000000000000000000099', 1, 'you', 0,
           0)",
        [],
        "an approval of a proposal that doesn't exist",
    );
}

#[test]
fn what_was_approved_and_reserved_is_never_changed() {
    let (store, _, key) = approved();
    for (sql, why) in [
        (
            "UPDATE revisions SET payload = '{}'",
            "a revision's payload",
        ),
        (
            "UPDATE revisions SET preconditions = '{}'",
            "a revision's preconditions",
        ),
        ("DELETE FROM revisions", "a revision"),
        (
            "UPDATE approvals SET revision = 1",
            "an approval's revision",
        ),
        (
            "UPDATE approvals SET deadline = deadline + 1",
            "an approval's deadline",
        ),
        ("DELETE FROM approvals", "an approval"),
        ("UPDATE actions SET body = x'7b7d'", "an action's body"),
        ("DELETE FROM actions", "an action"),
        ("UPDATE activity SET at = 0", "Activity"),
    ] {
        refused_by_db(&store, sql, [], why);
    }
    // Withdrawn once is the countdowns' rule, in `autonomy::db`: one with its action is never.
    refused_by_db(
        &store,
        "UPDATE approvals SET withdrawn_at = 5 WHERE idempotency_key = ?1",
        [&key],
        "an approval with its action withdrawn",
    );
}

/// A proposal's current revision must exist when its transaction commits.
#[test]
fn a_proposal_names_a_revision_that_exists() {
    let (store, id, _) = approved();
    let error = store
        .connection()
        .execute(
            "UPDATE proposals SET revision = 9 WHERE id = ?1",
            [id.as_str()],
        )
        .unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
}

/// An action goes to its proposal's bridge, and what a proposal is never changes under its
/// revisions and approvals.
#[test]
fn an_action_goes_to_its_proposals_bridge_and_a_proposal_stays_what_it_is() {
    let (store, id, _) = approved();
    let spare = "act_01JFK000000000000000000075";
    store
        .connection()
        .execute(
            "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
             VALUES (?1, ?2, 1, 'you', 0, 0)",
            rusqlite::params![spare, id.as_str()],
        )
        .unwrap();
    refused_by_db(
        &store,
        "INSERT INTO actions
           (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at)
         VALUES (?1, ?2, 1, 'jira', x'7b7d', 'reserved', 0)",
        rusqlite::params![spare, id.as_str()],
        "an action to another bridge",
    );
    for (sql, why) in [
        (
            "UPDATE proposals SET bridge_id = 'jira'",
            "a proposal's bridge",
        ),
        (
            "UPDATE proposals SET kind = 'message.send'",
            "a proposal's kind",
        ),
        (
            "UPDATE proposals SET created_at = 1",
            "a proposal's creation",
        ),
        ("UPDATE proposals SET dev_key = 'other'", "a proposal's key"),
        (
            "UPDATE proposals SET id = 'prop_01JFP000000000000000000098'",
            "a proposal's id",
        ),
    ] {
        refused_by_db(&store, sql, [], why);
    }
    // Its state and revision move as the calls move them.
    store
        .connection()
        .execute("UPDATE proposals SET state_at = 1", [])
        .unwrap();
}
