//! Read totals independently of the bounded page. The queries that decode
//! event bodies and cards never walk the omitted rows.

use armageddon_proto::local_api::ProposalBrief;
use armageddon_proto::local_api::briefings::{
    Briefing, BriefingKind, Changed, Listed, MAX_BRIEFING_ROWS, NeedsYou, Promise, Waiting,
};
use armageddon_proto::local_api::proposals::Watch;
use armageddon_proto::local_api::workstreams::{Commitment, WorkstreamTitle};
use jiff::civil::Date;
use rusqlite::{Connection, Row, params};
use std::cmp::Reverse;

use super::{StoreError, from_ns, now_ns, proposals};
use crate::store::{agents, attention::Rules};

fn page<T>(rows: Vec<T>, total: i64) -> Listed<T> {
    let more = total
        .saturating_sub(rows.len() as i64)
        .clamp(0, i64::from(u32::MAX)) as u32;
    Listed { rows, more }
}

fn list<T, P: rusqlite::Params + Copy>(
    conn: &Connection,
    cols: &str,
    from: &str,
    order: &str,
    args: P,
    read: impl Fn(&Row<'_>) -> Result<T, StoreError>,
) -> Result<Listed<T>, StoreError> {
    let total = conn
        .prepare_cached(&format!("SELECT count(*) {from}"))?
        .query_row(args, |r| r.get(0))?;
    let sql = format!("SELECT {cols} {from} ORDER BY {order} LIMIT {MAX_BRIEFING_ROWS}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut records = stmt.query(args)?;
    let mut rows = Vec::new();
    while let Some(row) = records.next()? {
        rows.push(read(row)?);
    }
    Ok(page(rows, total))
}

fn parse<T: std::str::FromStr>(row: &Row<'_>, col: usize) -> Result<T, StoreError>
where
    T::Err: std::fmt::Display,
{
    row.get::<_, String>(col)?
        .parse()
        .map_err(|e| StoreError::decode("briefing field", e))
}

fn card(conn: &Connection, rules: &Rules, row: &Row<'_>) -> Result<ProposalBrief, StoreError> {
    let mut card = proposals::answer(conn, &parse(row, 0)?)?;
    card.breaks_through = rules.reason(conn, &card.id)?;
    Ok(card)
}

fn needs(conn: &Connection, rules: &Rules) -> Result<Listed<NeedsYou>, StoreError> {
    let proposals = list(
        conn,
        "id",
        "FROM proposals WHERE needs_you = 1",
        "created_at DESC, seq DESC",
        [],
        |r| {
            Ok(NeedsYou::Proposal {
                proposal: Box::new(card(conn, rules, r)?),
            })
        },
    )?;
    let (asks, waiting) = agents::asks::waiting(conn, MAX_BRIEFING_ROWS)?;
    let total = proposals.total() as i64 + i64::from(waiting);
    let mut rows = proposals.rows;
    rows.extend(
        asks.into_iter()
            .map(|ask| NeedsYou::Ask { ask: Box::new(ask) }),
    );
    // Stable on ties: proposals before asks, newest sequence first within each.
    rows.sort_by_key(|r| {
        Reverse(match r {
            NeedsYou::Proposal { proposal } => proposal.created_at,
            NeedsYou::Ask { ask } => ask.asked_at,
        })
    });
    rows.truncate(MAX_BRIEFING_ROWS);
    Ok(page(rows, total))
}

const CHANGED: &str = "FROM workstream_events w JOIN events e ON e.rowid=w.event
    JOIN workstreams t ON t.id=w.workstream_id
    WHERE w.arrived_at > ?1 AND w.arrived_at <= ?2 AND e.deleted=0
      AND NOT EXISTS (SELECT 1 FROM action_results a WHERE a.event=w.event)";
const CHANGE_FIELDS: &str = "e.bridge_id, e.event, e.received_at, e.revised_at, e.seen_at,
    e.observed_at, e.revision, e.late, t.id, t.title,
    (SELECT role FROM agent_sessions s WHERE s.workstream_id=t.id AND s.state_name='working'
       AND s.ended_at IS NULL ORDER BY s.seq DESC LIMIT 1)";

fn title(row: &Row<'_>, column: usize) -> Result<WorkstreamTitle, StoreError> {
    Ok(WorkstreamTitle {
        id: parse(row, column)?,
        title: row.get(column + 1)?,
    })
}

fn changed(conn: &Connection, since: i64, now: i64) -> Result<Listed<Changed>, StoreError> {
    list(
        conn,
        CHANGE_FIELDS,
        CHANGED,
        "w.arrived_at, w.event, w.workstream_id",
        [since, now],
        |r| {
            let role: Option<String> = r.get(10)?;
            Ok(Changed {
                workstream: title(r, 8)?,
                event: proposals::found(r)?,
                agent: role.as_deref().map(agents::role_of).transpose()?,
            })
        },
    )
}

fn promises(conn: &Connection, today: Date, morning: bool) -> Result<Listed<Promise>, StoreError> {
    let tomorrow = today
        .tomorrow()
        .map_err(|e| StoreError::decode("tomorrow", e))?
        .to_string();
    let cmp = if morning { "<=" } else { "=" };
    let from = format!(
        "FROM commitments c JOIN workstreams w ON w.id=c.workstream_id WHERE c.due {cmp} ?1 AND c.done_at IS NULL"
    );
    list(
        conn,
        "w.id,w.title,c.id,c.to_actor,c.text,c.due,c.created_at",
        &from,
        "c.due,c.created_at,c.id",
        [tomorrow.as_str()],
        |r| {
            let who: Option<String> = r.get(3)?;
            Ok(Promise {
                workstream: Some(title(r, 0)?),
                commitment: Commitment {
                    id: parse(r, 2)?,
                    to: who
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()
                        .map_err(|e| StoreError::decode("commitment actor", e))?,
                    text: r.get(4)?,
                    due: Some(parse(r, 5)?),
                    created_at: from_ns(r.get(6)?),
                },
            })
        },
    )
}

const WAITING: &str = "FROM watches a JOIN workstreams w ON w.id=a.workstream_id
    WHERE a.ended IS NULL AND a.workstream_id IS NOT NULL
      AND json_type(a.watch, '$.by') = 'object' AND a.expires_at > ?1";
fn waits(conn: &Connection, now: i64) -> Result<Listed<Waiting>, StoreError> {
    list(
        conn,
        "w.id,w.title,a.id,a.watch,a.created_at",
        WAITING,
        "a.created_at,a.id",
        [now],
        |r| {
            Ok(Waiting {
                workstream: title(r, 0)?,
                watch: Watch {
                    id: parse(r, 2)?,
                    watch: serde_json::from_str(&r.get::<_, String>(3)?)
                        .map_err(|e| StoreError::decode("watch", e))?,
                    created_at: from_ns(r.get(4)?),
                },
            })
        },
    )
}

// Otherwise SQLite selects proposals_by_state and sorts all sent cards.
const SENT: &str = "FROM proposals INDEXED BY briefing_sent WHERE state_name='sent'
    AND rtrim(json_extract(state, '$.at'), 'Z') > ?1
    AND rtrim(json_extract(state, '$.at'), 'Z') <= ?2";
const SENT_ORDER: &str = "rtrim(json_extract(state, '$.at'), 'Z'), seq";

pub(super) fn fill(
    conn: &Connection,
    b: &mut Briefing,
    now: i64,
    today: Date,
    rules: &Rules,
) -> Result<(), StoreError> {
    let morning = b.kind == BriefingKind::Morning;
    b.promises = promises(conn, today, morning)?;
    b.waiting_on = waits(conn, now)?;
    if morning {
        let since = now_ns(b.since.as_jiff())?;
        b.needs_you = needs(conn, rules)?;
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM events
            WHERE received_at > ?1 AND received_at <= ?2 AND deleted=0",
            params![since, now],
            |r| r.get(0),
        )?;
        b.new_events = u32::try_from(n).unwrap_or(u32::MAX);
        b.changed = changed(conn, since, now)?;
        b.gaps = super::gaps::read(conn, since, now)?;
    } else {
        let low = b.since.to_string();
        let high = from_ns(now).to_string();
        b.done = list(
            conn,
            "id",
            SENT,
            SENT_ORDER,
            [low.trim_end_matches('Z'), high.trim_end_matches('Z')],
            |r| card(conn, rules, r),
        )?;
    }
    Ok(())
}

#[test]
fn the_calendar_and_bounded_lists_use_their_indexes_in_display_order() {
    let store = crate::store::Store::open_in_memory().unwrap();
    let plan = |sql: &str| -> String {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let args = rusqlite::params_from_iter(vec![""; stmt.parameter_count()]);
        stmt.query_map(args, |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    };
    let check = |sql: &str, index: &str| {
        let found = plan(sql);
        assert!(
            found.contains(index) && !found.contains("TEMP B-TREE"),
            "{sql}\n{found}"
        );
    };
    check(super::PREVIOUS, "INTEGER PRIMARY KEY");
    check(super::LAST, "sqlite_autoindex_briefing_slots");
    check(super::gaps::COVERED, "briefing_coverage");
    check(
        &format!(
            "SELECT {CHANGE_FIELDS} {CHANGED} ORDER BY w.arrived_at,w.event,w.workstream_id LIMIT 100"
        ),
        "briefing_changes",
    );
    check(
        &format!("SELECT a.id {WAITING} ORDER BY a.created_at,a.id LIMIT 100"),
        "briefing_waits",
    );
    check(
        &format!("SELECT id {SENT} ORDER BY {SENT_ORDER} LIMIT 100"),
        "briefing_sent",
    );
    check(
        "SELECT id FROM proposals WHERE needs_you=1 ORDER BY created_at DESC, seq DESC LIMIT 100",
        "briefing_needs",
    );
    check(
        "SELECT c.id FROM commitments c JOIN workstreams w ON w.id=c.workstream_id WHERE c.due<=?1 AND c.done_at IS NULL ORDER BY c.due,c.created_at,c.id LIMIT 100",
        "briefing_promises",
    );
    // The kept promises are outside the index: a query that doesn't say so can't use it.
    let kept = plan(
        "SELECT c.id FROM commitments c JOIN workstreams w ON w.id=c.workstream_id WHERE c.due<=?1 ORDER BY c.due,c.created_at,c.id LIMIT 100",
    );
    assert!(!kept.contains("briefing_promises"), "{kept}");
    check(
        "SELECT count(*) FROM events WHERE received_at>?1 AND received_at<=?2 AND deleted=0",
        "briefing_arrivals",
    );
}
