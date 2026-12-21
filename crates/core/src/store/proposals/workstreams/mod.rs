//! Workstreams: what you're working on, granted write folders, M:N linked events, watches,
//! promises (commitments), notes, and timeline.

pub(super) mod create;
pub(in crate::store) mod done;
pub(in crate::store) mod line;
mod moves;
pub(super) mod read;
pub(super) mod timeline;

use armageddon_proto::local_api::ids::{CommitmentId, SessionId};
use armageddon_proto::local_api::proposals::{Author, Defer, Watch, WatchFor};
use armageddon_proto::local_api::workstreams::{
    AddCommitment, AddNote, AddWatch, Commitment, DeleteCommitment, DeleteWorkstream, MarkShown,
    Note, SetWorkstreamFolders, SetWorkstreamState, UpdateCommitment, UpdateWorkstream,
    WorkstreamHead, WorkstreamState,
};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalId, ProposalState, WatchId, WorkstreamId,
};
use armageddon_proto::{BridgeId, Event, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::activity::add_workstream_change_activity;
use super::{
    CallError, checked, countdown, invalid, invalid_all, load, not_found, now_ns, set_state,
};
use crate::effects::{Effect, Ended, Executed, WatchEnded};
use crate::store::agents::categorizer::priority_str;
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// How long a watch waits for its event: a workstream's own, and a deferral's until something
/// happens.
pub const WATCH_LIFE: jiff::SignedDuration = jiff::SignedDuration::from_hours(14 * 24);

/// How much older than its watch, by this machine's clock, an event may be by its source's and
/// still fire it.
pub const WATCH_GRACE: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);

pub(super) fn state_str(state: WorkstreamState) -> &'static str {
    match state {
        WorkstreamState::Next => "next",
        WorkstreamState::Doing => "doing",
        WorkstreamState::Waiting => "waiting",
        WorkstreamState::Done => "done",
        WorkstreamState::Archived => "archived",
    }
}

pub(super) fn read_state(text: &str) -> Result<WorkstreamState, StoreError> {
    Ok(match text {
        "next" => WorkstreamState::Next,
        "doing" => WorkstreamState::Doing,
        "waiting" => WorkstreamState::Waiting,
        "done" => WorkstreamState::Done,
        "archived" => WorkstreamState::Archived,
        other => return Err(StoreError::decode("workstream state", other)),
    })
}

fn json<T: serde::Serialize + ?Sized>(what: &'static str, value: &T) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::decode(what, e))
}

fn exists(conn: &Connection, id: &WorkstreamId) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
        .exists([id.as_str()])?)
}

fn must_exist(conn: &Connection, id: &WorkstreamId) -> Result<(), CallError> {
    if exists(conn, id)? {
        Ok(())
    } else {
        Err(not_found(format!("no workstream {id}")))
    }
}

pub(super) fn touch(
    conn: &Connection,
    id: &WorkstreamId,
    now: jiff::Timestamp,
) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE workstreams SET updated_at = max(updated_at, ?2) WHERE id = ?1")?
        .execute(params![id.as_str(), now_ns(now)?])?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Links & event membership

fn refs_of(event: &Event) -> Vec<&Ref> {
    let mut refs: Vec<&Ref> = Vec::with_capacity(1 + event.refs.len());
    for r in std::iter::once(&event.subject).chain(event.refs.iter()) {
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    refs
}

pub(super) const LINKED_TO: &str = "SELECT workstream_id FROM workstream_links WHERE ref = ?1";

fn link_event(
    conn: &Connection,
    workstream: &WorkstreamId,
    bridge: &BridgeId,
    event_id: &str,
    linked_at: i64,
    linked_by: &str,
) -> Result<bool, StoreError> {
    let added = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO workstream_events
               (workstream_id, bridge_id, event_id, linked_at, linked_by, delivered_to_lead)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
        )?
        .execute(params![
            workstream.as_str(),
            bridge.as_str(),
            event_id,
            linked_at,
            linked_by
        ])?;
    Ok(added == 1)
}

pub(super) const BY_SUBJECT: &str = "INSERT OR IGNORE INTO workstream_events
    (workstream_id, bridge_id, event_id, linked_at, linked_by, delivered_to_lead)
    SELECT ?2, bridge_id, id, ?3, 'user', 0 FROM events WHERE subject = ?1";

pub(super) const BY_REF: &str = "INSERT OR IGNORE INTO workstream_events
    (workstream_id, bridge_id, event_id, linked_at, linked_by, delivered_to_lead)
    SELECT ?2, e.bridge_id, e.id, ?3, 'user', 0 FROM event_refs r
    JOIN events e ON e.rowid = r.event WHERE r.ref = ?1";

pub(super) const DEFERRED_DUE: &str =
    "SELECT id FROM proposals WHERE deferred_until <= ?1 ORDER BY deferred_until, seq";

pub(super) const EXPIRED: &str = "SELECT id, workstream_id, proposal_id, watch, created_at,
                                    newest_at
                                  FROM watches WHERE expires_at <= ?1 AND ended IS NULL
                                  ORDER BY expires_at, id";

pub(super) fn link(
    conn: &Connection,
    workstream: &WorkstreamId,
    refs: &[Ref],
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    link_sources(conn, workstream, refs.iter().map(|r| (r, None)), now, out)
}

fn link_sources<'a>(
    conn: &Connection,
    workstream: &WorkstreamId,
    refs: impl IntoIterator<Item = (&'a Ref, Option<&'a create::Source>)>,
    now: jiff::Timestamp,
    _out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let mut n: i64 = conn
        .prepare_cached(
            "SELECT coalesce(max(n) + 1, 0) FROM workstream_links WHERE workstream_id = ?1",
        )?
        .query_row([workstream.as_str()], |row| row.get(0))?;
    for (r, source) in refs {
        let added = conn
            .prepare_cached(
                "INSERT OR IGNORE INTO workstream_links
                 (workstream_id, ref, n, source_bridge, source_identity, source_label)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                workstream.as_str(),
                r.as_str(),
                n,
                source.map(|s| s.bridge.as_str()),
                source.map(|s| &s.identity),
                source.map(|s| &s.label)
            ])?;
        if added == 0 {
            continue;
        }
        n += 1;
        for query in [BY_SUBJECT, BY_REF] {
            conn.prepare_cached(query)?
                .execute(params![r.as_str(), workstream.as_str(), at])?;
        }
    }
    touch(conn, workstream, now)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::store) enum Arrived {
    New,
    Updated,
    Duplicate,
}

pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &Event,
    arrived: Arrived,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    for r in event.refs.iter() {
        conn.prepare_cached("INSERT OR IGNORE INTO event_refs (ref, event) VALUES (?1, ?2)")?
            .execute(params![r.as_str(), rowid])?;
    }
    let refs = refs_of(event);
    let mut linked: Vec<WorkstreamId> = Vec::new();
    for r in &refs {
        let mut stmt = conn.prepare_cached(LINKED_TO)?;
        let rows = stmt.query_map([r.as_str()], |row| row.get::<_, String>(0))?;
        for id in rows {
            let id: WorkstreamId = checked("workstream id", id?)?;
            if !linked.contains(&id) {
                linked.push(id);
            }
        }
    }
    for id in &linked {
        let added = link_event(conn, id, bridge, event.id.as_str(), at, "user")?;
        if added || arrived != Arrived::Duplicate {
            touch(conn, id, now)?;
            out.touched(id);
        }
    }
    if arrived == Arrived::New && !event.deleted && !super::results::is_result(conn, rowid)? {
        fire(conn, bridge, rowid, event, &refs, now, out)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Watches

struct Live {
    id: WatchId,
    workstream: Option<WorkstreamId>,
    proposal: Option<ProposalId>,
    watch: WatchFor,
    created_at: i64,
    newest: Option<i64>,
}

fn read_live(row: &rusqlite::Row<'_>) -> Result<Live, StoreError> {
    let workstream: Option<String> = row.get(1)?;
    let proposal: Option<String> = row.get(2)?;
    let watch: String = row.get(3)?;
    Ok(Live {
        id: checked("watch id", row.get(0)?)?,
        workstream: workstream
            .map(|w| checked("workstream id", w))
            .transpose()?,
        proposal: proposal.map(|p| checked("proposal id", p)).transpose()?,
        watch: serde_json::from_str(&watch).map_err(|e| StoreError::decode("watch", e))?,
        created_at: row.get(4)?,
        newest: row.get(5)?,
    })
}

pub(super) const WATCHING: &str =
    "SELECT id, workstream_id, proposal_id, watch, created_at, newest_at FROM watches
     WHERE subject = ?1 AND ended IS NULL AND expires_at > ?2";

fn matches(watch: &Live, event: &Event, occurred_at: i64) -> bool {
    let grace = watch
        .created_at
        .saturating_sub(i64::try_from(WATCH_GRACE.as_nanos()).unwrap_or(i64::MAX));
    let recent = watch.newest.is_some_and(|newest| occurred_at >= newest) || occurred_at >= grace;
    recent
        && (watch.watch.kinds.is_empty() || watch.watch.kinds.contains(&event.kind))
        && watch
            .watch
            .by
            .as_ref()
            .is_none_or(|by| event.actor.as_ref().is_some_and(|a| a.id == by.id))
}

fn fire(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &Event,
    refs: &[&Ref],
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let occurred_at = super::ns(event.occurred_at)?;
    let mut hits: Vec<Live> = Vec::new();
    for r in refs {
        let mut stmt = conn.prepare_cached(WATCHING)?;
        let mut rows = stmt.query(params![r.as_str(), at])?;
        while let Some(row) = rows.next()? {
            let live = read_live(row)?;
            if matches(&live, event, occurred_at) && !hits.iter().any(|h| h.id == live.id) {
                hits.push(live);
            }
        }
    }
    hits.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    for live in hits {
        fire_one(conn, live, bridge, rowid, &event.id, now, out)?;
    }
    Ok(())
}

fn fire_one(
    conn: &Connection,
    live: Live,
    bridge: &BridgeId,
    rowid: i64,
    event: &armageddon_proto::EventId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let ended = conn
        .prepare_cached(
            "UPDATE watches SET ended = 'fired', ended_at = ?2, fired_event = ?3
             WHERE id = ?1 AND ended IS NULL",
        )?
        .execute(params![live.id.as_str(), at, rowid])?;
    if ended == 1 {
        let how = Ended::Fired {
            bridge: bridge.clone(),
            event: event.clone(),
        };
        end(conn, live, how, now, out)?;
    }
    Ok(())
}

fn end(
    conn: &Connection,
    live: Live,
    how: Ended,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if let Some(proposal) = &live.proposal {
        undefer(conn, proposal, Some(&live.id), now, out)?;
    }
    if let Some(workstream) = &live.workstream {
        touch(conn, workstream, now)?;
        out.touched(workstream);
    }
    out.watches.push(WatchEnded {
        watch: live.id,
        workstream: live.workstream,
        proposal: live.proposal,
        ended: how,
    });
    Ok(())
}

fn undefer(
    conn: &Connection,
    id: &ProposalId,
    watch: Option<&WatchId>,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let Some(row) = load(conn, id)? else {
        return Ok(());
    };
    let deferred = matches!(
        (&row.state, watch),
        (
            ProposalState::Deferred {
                until: Defer::Time { .. }
            },
            None
        ) | (
            ProposalState::Deferred {
                until: Defer::Event(_)
            },
            Some(_)
        )
    );
    if !deferred {
        return Ok(());
    }
    let (mut state, orphaned) = super::stale::back(conn, &row, now)?;
    if orphaned
        && !matches!(
            state,
            ProposalState::Sent { .. } | ProposalState::Unknown { .. }
        )
    {
        state = ProposalState::Withdrawn {
            bridge_change: super::removed::bridge_change(conn, id)?,
            at: now.into(),
        };
    }
    set_state(conn, id, &state, now)?;
    if let Some(workstream) = &row.workstream {
        touch(conn, workstream, now)?;
        out.touched(workstream);
    }
    out.returned.push(id.clone());
    Ok(())
}

pub(super) const NEWEST_ON_SUBJECT: &str = "SELECT max(occurred_at) FROM events WHERE subject = ?1";
pub(super) const NEWEST_BY_REF: &str = "SELECT max(e.occurred_at) FROM event_refs r
                                        JOIN events e ON e.rowid = r.event WHERE r.ref = ?1";

fn add_live_watch(
    conn: &Connection,
    workstream: Option<&WorkstreamId>,
    proposal: Option<&ProposalId>,
    watch: &WatchFor,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<Watch, CallError> {
    let id = crate::ids::watch_id(now)?;
    let expires = now
        .checked_add(WATCH_LIFE)
        .map_err(|_| StoreError::Clock(Timestamp::from(now)))?;
    let mut newest: Option<i64> = None;
    for query in [NEWEST_ON_SUBJECT, NEWEST_BY_REF] {
        let at: Option<i64> = conn
            .prepare_cached(query)?
            .query_row([watch.subject.as_str()], |row| row.get(0))?;
        newest = newest.max(at);
    }
    conn.prepare_cached(
        "INSERT INTO watches
           (id, workstream_id, proposal_id, subject, watch, created_at, expires_at, newest_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![
        id.as_str(),
        workstream.map(WorkstreamId::as_str),
        proposal.map(ProposalId::as_str),
        watch.subject.as_str(),
        json("watch", watch)?,
        now_ns(now)?,
        now_ns(expires)?,
        newest
    ])?;
    out.effects.push(Effect::WakeAt {
        at: Timestamp::from(expires),
    });
    Ok(Watch {
        id,
        watch: watch.clone(),
        created_at: Timestamp::from(now),
    })
}

pub(super) fn defer_watch(
    conn: &Connection,
    id: &ProposalId,
    workstream: Option<&WorkstreamId>,
    watch: &WatchFor,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    add_live_watch(conn, workstream, Some(id), watch, now, out)?;
    if let Some(workstream) = workstream {
        touch(conn, workstream, now)?;
    }
    Ok(())
}

pub(super) fn withdraw_watch(
    conn: &Connection,
    id: &ProposalId,
    now: jiff::Timestamp,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE watches SET ended = 'withdrawn', ended_at = ?2
         WHERE proposal_id = ?1 AND ended IS NULL",
    )?
    .execute(params![id.as_str(), now_ns(now)?])?;
    Ok(())
}

pub(super) fn due(
    conn: &Connection,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let deferred: Vec<String> = {
        let mut stmt = conn.prepare_cached(DEFERRED_DUE)?;
        stmt.query_map([at], |row| row.get(0))?
            .collect::<Result<_, _>>()?
    };
    for id in deferred {
        let id: ProposalId = checked("proposal id", id)?;
        undefer(conn, &id, None, now, out)?;
    }
    let expired: Vec<Live> = {
        let mut stmt = conn.prepare_cached(EXPIRED)?;
        let mut rows = stmt.query([at])?;
        let mut expired = Vec::new();
        while let Some(row) = rows.next()? {
            expired.push(read_live(row)?);
        }
        expired
    };
    for live in expired {
        conn.prepare_cached(
            "UPDATE watches SET ended = 'expired', ended_at = ?2 WHERE id = ?1 AND ended IS NULL",
        )?
        .execute(params![live.id.as_str(), at])?;
        end(conn, live, Ended::Expired, now, out)?;
    }
    Ok(())
}

pub(super) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    let deferred: Option<i64> = conn
        .prepare_cached(
            "SELECT deferred_until FROM proposals WHERE deferred_until IS NOT NULL
             ORDER BY deferred_until LIMIT 1",
        )?
        .query_row([], |row| row.get(0))
        .optional()?;
    let expiry: Option<i64> = conn
        .prepare_cached(
            "SELECT expires_at FROM watches WHERE ended IS NULL ORDER BY expires_at LIMIT 1",
        )?
        .query_row([], |row| row.get(0))
        .optional()?;
    Ok(match (deferred, expiry) {
        (Some(d), Some(e)) => Some(d.min(e)),
        (d, e) => d.or(e),
    })
}

// ---------------------------------------------------------------------------------------------
// Mutations

pub(in crate::store) fn add_note_in(
    conn: &Connection,
    id: &WorkstreamId,
    text: &str,
    by: Author,
    now: jiff::Timestamp,
) -> Result<Note, StoreError> {
    let note = Note {
        id: crate::ids::note_id(now)?,
        text: text.to_owned(),
        by,
        at: Timestamp::from(now),
    };
    conn.prepare_cached(
        "INSERT INTO notes (id, workstream_id, text, author, at) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        note.id.as_str(),
        id.as_str(),
        note.text,
        json("author", &note.by)?,
        now_ns(now)?
    ])?;
    touch(conn, id, now)?;
    Ok(note)
}

pub(in crate::store) fn add_workstream_folder_in(
    conn: &Connection,
    ws_id: &WorkstreamId,
    path: &str,
    now: jiff::Timestamp,
) -> Result<bool, CallError> {
    must_exist(conn, ws_id)?;
    let trimmed = path.trim();
    if trimmed.is_empty() || !trimmed.starts_with('/') || trimmed.contains('\0') {
        return Err(invalid("path", "must be an absolute local path"));
    }
    let added = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO workstream_folders (workstream_id, path, added_at)
             VALUES (?1, ?2, ?3)",
        )?
        .execute(params![ws_id.as_str(), trimmed, now_ns(now)?])?;
    if added > 0 {
        touch(conn, ws_id, now)?;
        add_workstream_change_activity(conn, ws_id, &format!("Added folder {trimmed}"), now)?;
    }
    Ok(added > 0)
}

pub(in crate::store) fn add_commitment_in(
    conn: &Connection,
    params: &AddCommitment,
    now: jiff::Timestamp,
) -> Result<Commitment, CallError> {
    params.check().map_err(invalid_all)?;
    must_exist(conn, &params.workstream)?;
    let at = now_ns(now)?;
    let commitment = Commitment {
        id: crate::ids::commitment_id(now)?,
        to: params.to.clone(),
        text: params.text.clone(),
        due: params.due,
        done_at: None,
        created_at: Timestamp::from(now),
    };
    conn.prepare_cached(
        "INSERT INTO commitments (id, workstream_id, to_json, text, due_date, done_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?6)",
    )?
    .execute(params![
        commitment.id.as_str(),
        params.workstream.as_str(),
        commitment
            .to
            .as_ref()
            .map(|a| json("actor", a))
            .transpose()?,
        commitment.text,
        commitment.due.map(|d| d.to_string()),
        at
    ])?;
    touch(conn, &params.workstream, now)?;
    Ok(commitment)
}

fn read_commitment(row: &rusqlite::Row<'_>) -> Result<Commitment, StoreError> {
    let to_json: Option<String> = row.get(1)?;
    let due: Option<String> = row.get(3)?;
    let done_at: Option<i64> = row.get(4)?;
    Ok(Commitment {
        id: checked("commitment id", row.get(0)?)?,
        to: to_json
            .map(|s| serde_json::from_str(&s).map_err(|e| StoreError::decode("actor", e)))
            .transpose()?,
        text: row.get(2)?,
        due: due
            .map(|d| d.parse().map_err(|e| StoreError::decode("due", e)))
            .transpose()?,
        done_at: done_at.map(at),
        created_at: at(row.get(5)?),
    })
}

impl Store {
    pub fn update_workstream(
        &mut self,
        params: &UpdateWorkstream,
        now: jiff::Timestamp,
    ) -> Result<WorkstreamHead, CallError> {
        params.check().map_err(invalid_all)?;
        let zone = self.zone();
        let at_ns = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.id)?;
        let mut changes = Vec::new();
        if let Some(title) = &params.title {
            let trimmed = title.trim();
            tx.prepare_cached(
                "UPDATE workstreams SET title = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), trimmed, at_ns])?;
            changes.push(format!("Renamed to {trimmed}"));
        }
        if let Some(goal_opt) = &params.goal {
            let goal = goal_opt.as_deref().map(str::trim).filter(|s| !s.is_empty());
            tx.prepare_cached(
                "UPDATE workstreams SET goal = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), goal, at_ns])?;
            changes.push("Updated goal".to_owned());
        }
        if let Some(state) = params.state {
            tx.prepare_cached(
                "UPDATE workstreams SET state = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), state_str(state), at_ns])?;
            changes.push(format!("Moved to {}", state_str(state)));
            if state == WorkstreamState::Archived {
                super::suggest::withdraw_archive_suggestions(
                    &tx,
                    &params.id,
                    now,
                    &mut Executed::default(),
                )?;
            }
        }
        if let Some(priority) = params.priority {
            tx.prepare_cached(
                "UPDATE workstreams SET priority = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), priority_str(priority), at_ns])?;
            changes.push(format!("Set priority to {}", priority_str(priority)));
        }
        if !changes.is_empty() {
            add_workstream_change_activity(&tx, &params.id, &changes.join("; "), now)?;
        }
        let mut head = read::head_in(&tx, &params.id, &zone)?
            .ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        tx.commit()?;
        Ok(head)
    }

    /// `workstreams.delete`: refuses with `Conflict` if any action in the workstream is currently
    /// `sending` or `unknown`. Otherwise withdraws pending/deferred/countdown proposals, detaches
    /// historical sent proposals (`workstream_id = NULL`), deletes folders/commitments/pins/
    /// activity/event links/watches/notes, and returns all `SessionId`s owned by the workstream
    /// so the daemon can stop them and clean leftovers.
    pub fn delete_workstream(
        &mut self,
        params: &DeleteWorkstream,
        now: jiff::Timestamp,
    ) -> Result<Vec<SessionId>, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.id)?;
        let ws = params.id.as_str();

        let in_flight: bool = tx
            .prepare_cached(
                "SELECT 1 FROM proposals
                 WHERE workstream_id = ?1 AND state_name IN ('sending', 'unknown')
                 LIMIT 1",
            )?
            .exists([ws])?;
        if in_flight {
            return Err(CallError::Refused(ApiError::new(
                ApiErrorCode::Conflict,
                "cannot delete workstream while an action is sending or awaiting confirmation",
            )));
        }

        // Withdraw pending, deferred, stale, hidden, and counting_down proposals.
        let withdrawable: Vec<(String, String)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT id, state FROM proposals
                 WHERE workstream_id = ?1
                   AND state_name IN ('pending', 'counting_down', 'deferred', 'stale', 'hidden')",
            )?;
            stmt.query_map([ws], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut dummy_out = Executed::default();
        let withdrawn = ProposalState::Withdrawn {
            bridge_change: None,
            at: Timestamp::from(now),
        };
        for (raw_id, state_json) in withdrawable {
            let id: ProposalId = checked("proposal id", raw_id)?;
            let state: ProposalState =
                serde_json::from_str(&state_json).map_err(|e| StoreError::decode("state", e))?;
            if let ProposalState::CountingDown { approval, .. } = state {
                countdown::withdraw(
                    &tx,
                    &id,
                    &approval.idempotency_key,
                    &withdrawn,
                    now,
                    &mut dummy_out,
                )?;
            } else {
                set_state(&tx, &id, &withdrawn, now)?;
            }
        }

        // Collect all agent sessions belonging to this workstream (including Lead).
        let mut session_ids: Vec<SessionId> = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT id FROM agent_sessions WHERE workstream_id = ?1 ORDER BY seq",
            )?;
            for raw in stmt.query_map([ws], |r| r.get::<_, String>(0))? {
                session_ids.push(checked("session id", raw?)?);
            }
        }

        // Detach historical proposals so sent/failed/etc. survive workstream deletion cleanly.
        tx.prepare_cached("UPDATE proposals SET workstream_id = NULL WHERE workstream_id = ?1")?
            .execute([ws])?;
        tx.prepare_cached("UPDATE pushes SET workstream_id = NULL WHERE workstream_id = ?1")?
            .execute([ws])?;
        tx.prepare_cached(
            "UPDATE agent_sessions SET workstream_id = NULL WHERE workstream_id = ?1",
        )?
        .execute([ws])?;

        // Delete watches referencing this workstream's proposals explicitly? Only workstream_id ones cascade.
        // Deleting the workstream cascades: workstream_folders, workstream_links,
        // workstream_events, commitments, notes, watches, pins (+ pin_presses), activity, agent_rules.
        tx.prepare_cached("DELETE FROM workstreams WHERE id = ?1")?
            .execute([ws])?;

        tx.commit()?;
        Ok(session_ids)
    }

    pub fn set_workstream_folders(
        &mut self,
        params: &SetWorkstreamFolders,
        now: jiff::Timestamp,
    ) -> Result<WorkstreamHead, CallError> {
        params.check().map_err(invalid_all)?;
        let zone = self.zone();
        let at_ns = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.id)?;
        tx.prepare_cached("DELETE FROM workstream_folders WHERE workstream_id = ?1")?
            .execute([params.id.as_str()])?;
        for folder in &params.folders {
            tx.prepare_cached(
                "INSERT INTO workstream_folders (workstream_id, path, added_at)
                 VALUES (?1, ?2, ?3)",
            )?
            .execute(params![params.id.as_str(), folder, at_ns])?;
        }
        touch(&tx, &params.id, now)?;
        add_workstream_change_activity(
            &tx,
            &params.id,
            &format!("Updated write folders ({})", params.folders.len()),
            now,
        )?;
        let mut head = read::head_in(&tx, &params.id, &zone)?
            .ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        tx.commit()?;
        Ok(head)
    }

    pub fn add_workstream_folder(
        &mut self,
        ws_id: &WorkstreamId,
        path: &str,
        now: jiff::Timestamp,
    ) -> Result<bool, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let added = add_workstream_folder_in(&tx, ws_id, path, now)?;
        tx.commit()?;
        Ok(added)
    }

    pub fn remove_workstream_folder(
        &mut self,
        ws_id: &WorkstreamId,
        path: &str,
        now: jiff::Timestamp,
    ) -> Result<bool, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, ws_id)?;
        let removed = tx
            .prepare_cached(
                "DELETE FROM workstream_folders WHERE workstream_id = ?1 AND path = ?2",
            )?
            .execute(params![ws_id.as_str(), path.trim()])?;
        if removed > 0 {
            touch(&tx, ws_id, now)?;
            add_workstream_change_activity(
                &tx,
                ws_id,
                &format!("Removed folder {}", path.trim()),
                now,
            )?;
        }
        tx.commit()?;
        Ok(removed > 0)
    }

    pub fn set_workstream_lead_session(
        &mut self,
        ws_id: &WorkstreamId,
        session: Option<&SessionId>,
    ) -> Result<(), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, ws_id)?;
        tx.prepare_cached("UPDATE workstreams SET lead_session_id = ?2 WHERE id = ?1")?
            .execute(params![ws_id.as_str(), session.map(SessionId::as_str)])?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_note(&mut self, params: &AddNote, now: jiff::Timestamp) -> Result<Note, CallError> {
        self.add_note_as(params, Author::You, now)
    }

    pub fn add_note_as(
        &mut self,
        params: &AddNote,
        by: Author,
        now: jiff::Timestamp,
    ) -> Result<Note, CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.id)?;
        let note = add_note_in(&tx, &params.id, &params.text, by, now)?;
        tx.commit()?;
        Ok(note)
    }

    pub fn add_watch(
        &mut self,
        params: &AddWatch,
        now: jiff::Timestamp,
    ) -> Result<(Watch, Executed), CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.id)?;
        let mut out = Executed::default();
        let watch = add_live_watch(&tx, Some(&params.id), None, &params.watch, now, &mut out)?;
        touch(&tx, &params.id, now)?;
        tx.commit()?;
        Ok((watch, out))
    }

    pub fn mark_shown(
        &mut self,
        params: &MarkShown,
        now: jiff::Timestamp,
    ) -> Result<(), CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.id)?;
        tx.prepare_cached(
            "UPDATE workstreams SET looked_at = ?2
             WHERE id = ?1 AND (looked_at IS NULL OR looked_at < ?2)",
        )?
        .execute(params![params.id.as_str(), now_ns(now)?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_workstream_state(
        &mut self,
        params: &SetWorkstreamState,
        now: jiff::Timestamp,
    ) -> Result<WorkstreamHead, CallError> {
        let zone = self.zone();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx
            .prepare_cached(
                "UPDATE workstreams SET state = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
            )?
            .execute(params![
                params.id.as_str(),
                state_str(params.state),
                now_ns(now)?
            ])?;
        if changed == 0 {
            return Err(not_found(format!("no workstream {}", params.id)));
        }
        if params.state == WorkstreamState::Archived {
            super::suggest::withdraw_archive_suggestions(
                &tx,
                &params.id,
                now,
                &mut Executed::default(),
            )?;
        }
        let mut head = read::head_in(&tx, &params.id, &zone)?
            .ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        tx.commit()?;
        Ok(head)
    }

    pub fn add_commitment(
        &mut self,
        params: &AddCommitment,
        now: jiff::Timestamp,
    ) -> Result<Commitment, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let commitment = add_commitment_in(&tx, params, now)?;
        tx.commit()?;
        Ok(commitment)
    }

    pub fn update_commitment(
        &mut self,
        params: &UpdateCommitment,
        now: jiff::Timestamp,
    ) -> Result<Commitment, CallError> {
        params.check().map_err(invalid_all)?;
        let at_ns = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ws_id: Option<String> = tx
            .prepare_cached("SELECT workstream_id FROM commitments WHERE id = ?1")?
            .query_row([params.id.as_str()], |r| r.get(0))
            .optional()?;
        let Some(ws_raw) = ws_id else {
            return Err(not_found(format!("no commitment {}", params.id)));
        };
        let ws_id: WorkstreamId = checked("workstream id", ws_raw)?;

        if let Some(to_opt) = &params.to {
            let encoded = to_opt.as_ref().map(|a| json("actor", a)).transpose()?;
            tx.prepare_cached(
                "UPDATE commitments SET to_json = ?2, updated_at = ?3 WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), encoded, at_ns])?;
        }
        if let Some(text) = &params.text {
            tx.prepare_cached("UPDATE commitments SET text = ?2, updated_at = ?3 WHERE id = ?1")?
                .execute(params![params.id.as_str(), text, at_ns])?;
        }
        if let Some(due_opt) = &params.due {
            let due_str = due_opt.map(|d| d.to_string());
            tx.prepare_cached(
                "UPDATE commitments SET due_date = ?2, updated_at = ?3 WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), due_str, at_ns])?;
        }
        if let Some(done) = params.done {
            let done_at = done.then_some(at_ns);
            tx.prepare_cached(
                "UPDATE commitments SET done_at = ?2, updated_at = ?3 WHERE id = ?1",
            )?
            .execute(params![params.id.as_str(), done_at, at_ns])?;
        }
        touch(&tx, &ws_id, now)?;
        let updated = tx
            .prepare_cached(
                "SELECT id, to_json, text, due_date, done_at, created_at FROM commitments WHERE id = ?1",
            )?
            .query_row([params.id.as_str()], |r| Ok(read_commitment(r)))?
            ?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn delete_commitment(
        &mut self,
        params: &DeleteCommitment,
        now: jiff::Timestamp,
    ) -> Result<CommitmentId, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ws_raw: Option<String> = tx
            .prepare_cached("SELECT workstream_id FROM commitments WHERE id = ?1")?
            .query_row([params.id.as_str()], |r| r.get(0))
            .optional()?;
        let Some(ws_raw) = ws_raw else {
            return Err(not_found(format!("no commitment {}", params.id)));
        };
        let ws_id: WorkstreamId = checked("workstream id", ws_raw)?;
        tx.prepare_cached("DELETE FROM commitments WHERE id = ?1")?
            .execute([params.id.as_str()])?;
        touch(&tx, &ws_id, now)?;
        tx.commit()?;
        Ok(params.id.clone())
    }

    pub fn link_workstream_refs(
        &mut self,
        workstream: &WorkstreamId,
        refs: &[Ref],
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !exists(&tx, workstream)? {
            return Ok(false);
        }
        let mut out = Executed::default();
        link(&tx, workstream, refs, now.as_jiff(), &mut out)?;
        if !refs.is_empty() {
            touch(&tx, workstream, now.as_jiff())?;
        }
        tx.commit()?;
        Ok(true)
    }
}

fn at(ns: i64) -> Timestamp {
    from_ns(ns)
}
