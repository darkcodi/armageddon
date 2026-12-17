//! V25 on a direct upgrade from before V24. At that boundary even a
//! matching hello cannot establish which sender a previous approval covered.
//! Run once, atomically, before either resume or the first due wake.

use rusqlite::Connection;

use super::{checked, removed};
use crate::effects::Executed;
use crate::store::{StoreError, time::from_ns};

pub(in crate::store) fn review_legacy_approvals(conn: &Connection) -> Result<(), StoreError> {
    // Keep the prior choice, including its confirmation and original time.
    // Nothing outside Settings reads this archive to decide a level.
    conn.execute_batch(
        "INSERT INTO autonomy_review
         SELECT a.bridge_id, kind, '', level, seconds, confirmed, set_at, b.bridge_id IS NOT NULL
         FROM autonomy_levels a LEFT JOIN bridges b USING (bridge_id)
         WHERE level IN ('countdown','auto')
         UNION ALL
         SELECT a.bridge_id, kind, scope, level, seconds, confirmed, set_at, b.bridge_id IS NOT NULL
         FROM autonomy_overrides a LEFT JOIN bridges b USING (bridge_id)
         WHERE level IN ('countdown','auto');",
    )?;
    let grants = conn
        .prepare("SELECT DISTINCT bridge_id FROM autonomy_review")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in grants {
        removed::limit_authority(conn, &checked("bridge id", id)?)?;
    }
    // Also cover a scope which might otherwise authorize a future rule.
    conn.execute("UPDATE target_scopes SET proven = 0 WHERE proven = 1", [])?;

    // Even an old, still-pending draft needs up-to-date declaration facts
    // before the person approves it. Do not reset unrelated registrations.
    conn.execute_batch(
        "INSERT INTO awaiting_hello (bridge_id, system, account)
         SELECT h.bridge_id, json_extract(h.hello, '$.system'), json_extract(h.hello, '$.account.id')
         FROM hellos h JOIN bridges b USING (bridge_id)
         WHERE EXISTS (SELECT 1 FROM autonomy_review r WHERE r.bridge_id = h.bridge_id)
            OR EXISTS (SELECT 1 FROM proposals p WHERE p.bridge_id = h.bridge_id AND p.orphaned = 0
                       AND p.state_name <> 'withdrawn');
         DELETE FROM hellos WHERE bridge_id IN (SELECT bridge_id FROM awaiting_hello);"
    )?;

    // As in V17, stamp the migration itself. Time never decides ownership.
    let at: i64 = conn.query_row(
        "SELECT CAST(unixepoch('now','subsec') * 1000000000 AS INTEGER)",
        [],
        |r| r.get(0),
    )?;
    conn.execute(
        "UPDATE actions SET orphaned_at = ?1 WHERE orphaned_at IS NULL",
        [at],
    )?;
    conn.execute(
        "UPDATE proposals SET orphaned = 1, upgrade_review = 1
         WHERE orphaned = 0 AND bridge_id IS NOT NULL
           AND EXISTS (SELECT 1 FROM approvals a WHERE a.proposal_id = proposals.id)",
        [],
    )?;
    // Do not rewrite settled outcomes or Unknown. V17 stops a proven miss,
    // and leaves any possibly delivered call to normal settlement or expiry.
    let mut last = 0;
    let mut batch = conn.prepare(
        "SELECT seq, id FROM proposals WHERE upgrade_review = 1 AND seq > ?1
         AND state_name IN ('pending','stale','hidden','deferred','counting_down','sending')
         ORDER BY seq LIMIT 128",
    )?;
    loop {
        let cards = batch
            .query_map([last], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if cards.is_empty() {
            break;
        }
        for (seq, id) in cards {
            removed::withdraw(
                conn,
                &checked("proposal id", id)?,
                from_ns(at).as_jiff(),
                &mut Executed::default(),
            )?;
            last = seq;
        }
    }
    Ok(())
}
