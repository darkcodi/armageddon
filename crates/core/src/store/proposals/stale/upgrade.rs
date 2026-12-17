//! V19 did not order event writes against proposal writes. Only the current
//! revision can return or send. Use its own frozen event when we can prove
//! the match. Otherwise assume revision 1. This can require a fresh review
//! of a legacy card whose target had already been edited before drafting.

use armageddon_proto::local_api::{Context, ProposalId, ProposalState};
use rusqlite::{Connection, params};

use super::{Executed, StoreError, checked, load, mark, target_changed};
use crate::store::time::to_ns;

/// Only a target with replacements needs its context decoded. A manual
/// edit has no context of its own and may have changed the target.
const CURRENT: &str = "SELECT p.id, p.revision, p.bridge_id, p.target,
    CASE WHEN e.revision > 1 THEN r.context END
    FROM proposals p JOIN revisions r ON r.proposal_id=p.id AND r.n=p.revision
    LEFT JOIN events e ON e.bridge_id=p.bridge_id AND e.id=p.target
    WHERE p.target IS NOT NULL";

// Compare the fields that distinguish a new revision at ingest. A duplicate
// can refresh other metadata. Times here check identity, never order.
const MATCHES: &str = "SELECT 1 FROM events e
    LEFT JOIN event_revisions v ON v.event=e.rowid AND v.revision=?3
    WHERE e.bridge_id=?1 AND e.id=?2 AND e.received_at=?4 AND (
        (e.revision=?3 AND e.revised_at=?5 AND e.kind=?6 AND e.deleted=?7
         AND json_extract(e.event,'$.title') IS ?8 AND json_extract(e.event,'$.text') IS ?9)
     OR (e.revision>?3 AND v.received_at=?5 AND v.kind=?6 AND v.deleted=?7
         AND v.title IS ?8 AND v.text IS ?9))";

fn frozen(
    conn: &Connection,
    bridge: &str,
    target: &str,
    text: Option<String>,
) -> Result<u32, StoreError> {
    let Some(context) = text.and_then(|v| serde_json::from_str::<Context>(&v).ok()) else {
        return Ok(1);
    };
    if context.cut || context.check().is_err() {
        return Ok(1);
    }
    let mut matches = context
        .events
        .iter()
        .filter(|f| f.bridge.as_str() == bridge && f.event.id.as_str() == target);
    let Some(f) = matches.next() else {
        return Ok(1);
    };
    let e = &f.event;
    if f.revision <= 1
        || e.raw.is_some()
        || matches.any(|other| other != f)
        || !conn.prepare_cached(MATCHES)?.exists(params![
            bridge,
            target,
            f.revision,
            to_ns(f.received_at),
            to_ns(f.revised_at),
            e.kind.as_str(),
            e.deleted,
            e.title,
            e.text.as_ref().map(|t| t.as_str())
        ])?
    {
        return Ok(1);
    }
    Ok(f.revision)
}

pub(in crate::store) fn upgrade_targets(conn: &Connection) -> Result<(), StoreError> {
    let mut current = conn.prepare(CURRENT)?;
    let mut rows = current.query([])?;
    let mut insert = conn.prepare("INSERT INTO proposal_targets VALUES (?1,?2,?3,?4)")?;
    while let Some(row) = rows.next()? {
        let target: String = row.get(3)?;
        let revision = frozen(conn, &row.get::<_, String>(2)?, &target, row.get(4)?)?;
        insert.execute(params![
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            target,
            revision
        ])?;
    }

    // Repair missed changes before a reader can approve or a wake can
    // reserve an overdue countdown. Put-away cards use back() on return.
    let mut waiting = conn.prepare(
        "SELECT p.id FROM proposals p
        JOIN proposal_targets t ON t.proposal_id=p.id AND t.n=p.revision
        JOIN events e ON e.bridge_id=p.bridge_id AND e.id=t.target
        WHERE p.state_name IN ('pending','counting_down') AND p.orphaned=0
          AND e.revision>t.event_revision",
    )?;
    let ids = waiting
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        let id: ProposalId = checked("proposal id", id)?;
        let Some(row) = load(conn, &id)? else {
            continue;
        };
        let Some(stale @ ProposalState::Stale { since, .. }) = target_changed(conn, &row)? else {
            return Err(StoreError::decode("target revision", "missing replacement"));
        };
        mark(conn, &row, &stale, since.into(), &mut Executed::default())?;
    }
    Ok(())
}

#[test]
fn stale_migration_only_trusts_matching_frozen_event_evidence() {
    use crate::store::proposals::tests::{get, reply, t, world};
    use armageddon_proto::{Event, PerItem};
    use serde_json::json;
    let mut store = world();
    let proposal = reply(&mut store, "first");
    let a = get(&store, &proposal).action.unwrap();
    let mut e = a.context.events[1].event.clone();
    let id = e.id.clone();
    let bridge = &a.context.events[1].bridge;
    e.text = Some("changed".try_into().unwrap());
    let item: PerItem<Event> = serde_json::from_value(json!(e)).unwrap();
    store.ingest_events(bridge, &[item], t("11:20")).unwrap();
    let proposal = reply(&mut store, "new");
    let a = get(&store, &proposal).action.unwrap();
    let context = json!(a.context);
    let proof = |data: String| {
        frozen(store.connection(), bridge.as_str(), id.as_str(), Some(data)).unwrap()
    };
    assert_eq!(proof(context.to_string()), 2);
    assert_eq!(proof("{".into()), 1);
    for (pointer, value) in [
        ("/events/1/bridge", json!("jira")),
        ("/events/1/event/id", json!("slack:msg:other")),
        ("/events/1/event/text", json!("different")),
        ("/events/1/revised_at", json!(t("11:21"))),
        ("/events/1/revision", json!(3)),
        ("/events/1/revision", json!("2")),
    ] {
        let mut wrong = context.clone();
        *wrong.pointer_mut(pointer).unwrap() = value;
        assert_eq!(proof(wrong.to_string()), 1, "{pointer}");
    }
}
