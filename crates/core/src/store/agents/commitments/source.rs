//! The original change sequence is the only admission ticket. Resolve
//! permissions and workstream ownership again under the claim lock.
use super::{CommitmentInput, settings};
use crate::store::{
    StoreError,
    events::{EVENT_COLUMNS, last_change},
    proposals::found,
    time::from_ns,
};
use armageddon_proto::{Event, Hello, TextFormat, local_api::workstreams::MAX_COMMITMENT_CHARS};
use rusqlite::{Connection, params};

const SOURCE:&str="SELECT {EVENT_COLUMNS}, e.rowid, b.link_source, h.hello,
 max(b.watched_since,s.declared_at), CASE WHEN length(b.link_source)=0 THEN a.registration ELSE b.link_source END
 FROM events e JOIN bridges b ON b.bridge_id=e.bridge_id AND b.link_source=e.link_source
 JOIN hellos h ON h.bridge_id=b.bridge_id
 JOIN scopes s ON s.bridge_id=b.bridge_id AND s.scope=e.scope
 LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 WHERE e.change_seq=?1 AND e.revision=1 AND b.enabled=1 AND b.removing=0
 AND NOT EXISTS(SELECT 1 FROM awaiting_hello WHERE bridge_id=b.bridge_id)
 AND e.occurred_at>=max(b.watched_since,s.declared_at)";

// Count all active matches, even those linked by passing refs. Only
// an exact subject on the current registration may win the sole match.
const LINK: &str = "SELECT m.workstream_id,
 (l.source_bridge=?3 AND l.source_identity=?4) OR
 (l.source_bridge IS NULL AND a.bridge_id=?3 AND a.registration=?5)
 FROM workstream_events m JOIN workstreams w ON w.id=m.workstream_id
 LEFT JOIN workstream_links l ON l.workstream_id=m.workstream_id AND l.ref=?2
 LEFT JOIN commitment_legacy a ON a.workstream_id=l.workstream_id AND a.ref=l.ref
 WHERE m.event=?1 AND w.state NOT IN ('done','archived') LIMIT 2";

fn eligible(e: &Event) -> bool {
    !e.deleted
        && !e.truncated
        && e.request_id.is_none()
        && e.scope.is_some()
        && e.text_format.unwrap_or_default() == TextFormat::Plain
        && e.actor.as_ref().is_some_and(|a| a.is_me && !a.is_bot)
        && e.text.as_ref().is_some_and(|t| {
            let text = t.as_str();
            text.len() <= 4096
                && !text.trim().is_empty()
                && text.chars().count() <= MAX_COMMITMENT_CHARS
        })
        && e.id.system() == e.subject.system()
        && matches!(
            (
                e.id.system(),
                e.id.ref_type(),
                e.subject.ref_type(),
                e.kind.as_str()
            ),
            (
                "slack",
                "msg",
                "msg",
                "message.dm" | "message.mention" | "message.channel" | "message.thread_reply"
            ) | ("jira", "comment", "issue", "ticket.commented")
        )
}

fn input(conn: &Connection, seq: i64) -> Result<Option<(i64, CommitmentInput)>, StoreError> {
    let mut stmt = conn.prepare_cached(&SOURCE.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
    let mut rows = stmt.query([seq])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut message = found(row)?;
    let e = &mut message.event;
    if !eligible(e) {
        return Ok(None);
    }
    let hello: Hello = serde_json::from_str(&row.get::<_, String>(10)?)
        .map_err(|err| StoreError::decode("commitment declaration", err))?;
    let Some(account) = hello.account else {
        return Ok(None);
    };
    if hello.system.as_str() != e.id.system()
        || !e.actor.as_ref().is_some_and(|a| a.id == account.id)
        || !hello.event_kinds.contains(&e.kind)
        || !hello.scopes.iter().any(|s| Some(&s.id) == e.scope.as_ref())
    {
        return Ok(None);
    }
    let event: i64 = row.get(8)?;
    let source: Vec<u8> = row.get(9)?;
    let registration: [u8; 16] = row.get(12)?;
    let mut links = conn.prepare_cached(LINK)?;
    let mut linked = links.query(params![
        event,
        e.subject.as_str(),
        message.bridge.as_str(),
        source,
        &registration
    ])?;
    let Some(first) = linked.next()? else {
        return Ok(None);
    };
    if first.get::<_, Option<bool>>(1)? != Some(true) {
        return Ok(None);
    }
    let workstream = first
        .get::<_, String>(0)?
        .parse()
        .map_err(|err| StoreError::decode("commitment workstream", err))?;
    if linked.next()?.is_some() {
        return Ok(None);
    }
    // Keep unrelated context and extension fields out of the projection.
    e.context = Default::default();
    e.fields = Default::default();
    e.attachments = Default::default();
    e.refs = Default::default();
    e.location = None;
    e.title = None;
    e.subject_title = None;
    e.url = None;
    Ok(Some((
        event,
        CommitmentInput {
            seq,
            message,
            registration,
            system: hello.system,
            account: account.id,
            watched: hello.scopes.iter().map(|s| s.id.clone()).collect(),
            kinds: hello.event_kinds.to_vec(),
            watched_since: from_ns(row.get(11)?),
            workstream,
        },
    )))
}

pub(in crate::store) fn ingested(conn: &Connection, e: &Event) -> Result<(), StoreError> {
    if !eligible(e)
        || settings::summarizer(conn)?.is_none()
        || !conn
            .prepare_cached("SELECT 1 FROM agent_intake WHERE only=1")?
            .exists([])?
    {
        return Ok(());
    }
    let seq = last_change(conn)?;
    if let Some((event, i)) = input(conn, seq)? {
        conn.prepare_cached(
            "INSERT INTO commitment_intake(seq,event,bridge_id,event_id,scope,kind,registration,workstream,stage)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'intake')"
        )?.execute(params![
            seq,event,i.message.bridge.as_str(),e.id.as_str(),e.scope.as_ref().map(|s|s.as_str()),
            e.kind.as_str(),&i.registration,i.workstream.as_str()
        ])?;
    }
    Ok(())
}

pub(super) fn read(conn: &Connection, seq: i64) -> Result<Option<CommitmentInput>, StoreError> {
    let Some((event, i)) = input(conn, seq)? else {
        return Ok(None);
    };
    let current=conn.prepare_cached(
        "SELECT 1 FROM commitment_intake WHERE seq=?1 AND event=?2 AND registration=?3 AND workstream=?4"
    )?
        .exists(params![seq,event,&i.registration,i.workstream.as_str()])?;
    Ok(current.then_some(i))
}

#[test]
fn commitments_use_bounded_indexed_pages_members_and_recovery() {
    let s = crate::store::tests::blank();
    let source = SOURCE.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
    for (sql, expected) in [
        (source.as_str(), "events_by_change"),
        (LINK, "workstream_events_by_event"),
        (super::PAGE, "commitment_page"),
        (super::finish::SETTLED, "sqlite_autoindex_commitment_runs"),
        (super::finish::LIVE, "sqlite_autoindex_commitment_intake"),
        (super::recipient::ACTION, "actions_by_receipt"),
        (super::recipient::PROOF, "sqlite_autoindex_actions"),
        (
            super::recipient::POSTED,
            "sqlite_autoindex_commitment_intake",
        ),
        (super::MEMBER, "sqlite_autoindex_commitment_intake"),
        (super::RESERVED, "sqlite_autoindex_agent_ledger"),
        (super::OUTSTANDING, "commitment_open"),
    ] {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let values = vec![0; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains(expected)
                && plan
                    .lines()
                    .all(|l| !l.starts_with("SCAN ") || l.contains("commitment_open"))
                && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
