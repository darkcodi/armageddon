//! Workstreams (plan §4 M4): what a piece of work is about, what came since you looked, what it
//! waits on, what you promised and your notes. The core half of `workstreams.*` and
//! `commitments.add`.
//!
//! - **Links are exact** (vision.md, principle 2). An event joins a workstream when its subject,
//!   or one of its `refs`, equals one of the workstream's links, byte for byte (SPEC §6.1):
//!   never by its text, title or likeness. One event may join several. It happens inside
//!   ingest's own transaction ([`ingested`]), so no event is stored unlinked, and a link given
//!   later finds the events already stored ([`link`]). A deleted event stays linked.
//! - **A watch** waits for the next event on a subject, of some kinds, by someone: "a reply in a
//!   thread", "a pipeline's result on a change". It fires at most once, at the first new event
//!   that matches it by the same exact refs, and ends at [`WATCH_LIFE`] with none. Only an event
//!   the store didn't have when the watch was made fires it, one the person hadn't seen, however
//!   late its bridge brings it; history brought later (a scan's backfill) doesn't: see
//!   [`matches`]. Review watches require the original bridge registration and change (see [`review`]).
//! - **A deferral comes back.** Until a time: at that time. Until something happens: when its
//!   watch fires, or after [`WATCH_LIFE`]. It keeps the latest revision, its outcome and any
//!   draft. Its return never approves, sends or adds an Activity item.
//! - **The state is yours**: only [`Store::set_workstream_state`] changes it.
//! - **Time is passed in**; every answer is bounded by proto's `fit`.

pub(super) mod create;
pub(in crate::store) mod done;
pub(in crate::store) mod line;
mod moves;
pub(super) mod read;
pub(super) mod timeline;

use armageddon_proto::local_api::proposals::{Author, Defer, Watch, WatchFor};
use armageddon_proto::local_api::workstreams::{
    AddCommitment, AddNote, AddWatch, Commitment, MarkLooked, MarkShown, Note, SetWorkstreamState,
    WorkstreamHead, WorkstreamState,
};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalId, ProposalState, WatchId, WorkstreamId,
};
use armageddon_proto::{BridgeId, Event, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{CallError, checked, invalid_all, load, not_found, now_ns, set_state};
use crate::effects::{Effect, Ended, Executed, WatchEnded};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// How long a watch waits for its event: a workstream's own, and a deferral's until something
/// happens. A deferral is "not now", never "never", so it comes back at the end either way.
pub const WATCH_LIFE: jiff::SignedDuration = jiff::SignedDuration::from_hours(14 * 24);

/// How much older than its watch, by this machine's clock, an event may be by its source's and
/// still fire it: a source whose scopes come at different paces (a comment brought before a
/// pipeline that ended earlier), or whose clock runs behind this machine's.
pub const WATCH_GRACE: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);

/// A workstream's state as stored.
pub(super) fn state_str(state: WorkstreamState) -> &'static str {
    match state {
        WorkstreamState::Next => "next",
        WorkstreamState::Doing => "doing",
        WorkstreamState::Waiting => "waiting",
        WorkstreamState::Done => "done",
        WorkstreamState::Archived => "archived",
    }
}

fn read_state(text: &str) -> Result<WorkstreamState, StoreError> {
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

/// `id` was updated at `now`: it moves up the list. The time never goes back.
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
// Links.

/// The refs an event can be linked or watched by: its subject, then each of its `refs`, once.
fn refs_of(event: &Event) -> Vec<&Ref> {
    let mut refs: Vec<&Ref> = Vec::with_capacity(1 + event.refs.len());
    for r in std::iter::once(&event.subject).chain(event.refs.iter()) {
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    refs
}

/// The workstreams linked to `ref`: one step of `workstream_links`' primary key.
pub(super) const LINKED_TO: &str = "SELECT workstream_id FROM workstream_links WHERE ref = ?1";

/// Links event `rowid` to `workstream`, at `now`; `true` if it wasn't yet. An update keeps
/// when it first came, and takes its new time.
fn link_event(
    conn: &Connection,
    workstream: &WorkstreamId,
    rowid: i64,
    occurred_at: i64,
    now: i64,
) -> Result<bool, StoreError> {
    let added = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO workstream_events (workstream_id, event, occurred_at, arrived_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![workstream.as_str(), rowid, occurred_at, now])?;
    if added == 0 {
        conn.prepare_cached(
            "UPDATE workstream_events SET occurred_at = ?3
             WHERE workstream_id = ?1 AND event = ?2 AND occurred_at <> ?3",
        )?
        .execute(params![workstream.as_str(), rowid, occurred_at])?;
    }
    Ok(added == 1)
}

/// The events whose subject is a ref: one range of `events_by_subject`.
pub(super) const BY_SUBJECT: &str = "INSERT OR IGNORE INTO workstream_events
    (workstream_id,event,occurred_at,arrived_at)
    SELECT ?2,rowid,occurred_at,?3 FROM events WHERE subject = ?1";
/// The events that carry a ref among their `refs`: one range of `event_refs`.
pub(super) const BY_REF: &str = "INSERT OR IGNORE INTO workstream_events
    (workstream_id,event,occurred_at,arrived_at)
    SELECT ?2,e.rowid,e.occurred_at,?3 FROM event_refs r
    JOIN events e ON e.rowid = r.event WHERE r.ref = ?1";
/// The deferrals due: one range of `proposals_deferred_until`.
pub(super) const DEFERRED_DUE: &str =
    "SELECT id FROM proposals WHERE deferred_until <= ?1 ORDER BY deferred_until, seq";
/// The live watches past their expiry: one range of `watches_live_by_expiry`.
pub(super) const EXPIRED: &str = "SELECT id, workstream_id, proposal_id, watch, created_at,
                                    newest_at
                                  FROM watches WHERE expires_at <= ?1 AND ended IS NULL
                                  ORDER BY expires_at, id";

/// Gives `workstream` the links `refs`, after those it has, each once, and links every event
/// already stored that names one: as its subject, or among its refs. A new workstream's links
/// (`dev.propose`, and a suggestion's "Start a workstream"). A ref linked here for the first
/// time withdraws a suggestion to start a workstream for it ([`super::suggest::linked`]).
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
    out: &mut Executed,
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
        super::suggest::linked(conn, r, now, out)?;
        // Copy each index range inside SQLite, even for very long threads.
        for query in [BY_SUBJECT, BY_REF] {
            conn.prepare_cached(query)?
                .execute(params![r.as_str(), workstream.as_str(), at])?;
        }
    }
    touch(conn, workstream, now)
}

/// How an event came to ingest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::store) enum Arrived {
    New,
    Updated,
    Duplicate,
}

/// What ingest does with each event it stores, inside its own transaction: its refs kept, the
/// event linked to every workstream one of them is a link of, and, for a new event, each watch
/// it matches fired. A workstream is touched by an event new to it, or new or changed.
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
    let occurred_at = super::ns(event.occurred_at)?;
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
        let added = link_event(conn, id, rowid, occurred_at, at)?;
        // A duplicate already linked changes nothing on the page.
        if added || arrived != Arrived::Duplicate {
            touch(conn, id, now)?;
            out.touched(id);
        }
    }
    // Your own event that is an action's result is no news (`results`).
    if arrived == Arrived::New && !event.deleted && !super::results::is_result(conn, rowid)? {
        fire(conn, bridge, rowid, event, &refs, now, out)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Watches.

/// A live watch as stored.
struct Live {
    id: WatchId,
    workstream: Option<WorkstreamId>,
    proposal: Option<ProposalId>,
    watch: WatchFor,
    created_at: i64,
    /// The newest `occurred_at` stored on the watch's subject when it was made, by subject or
    /// ref: the source's own time.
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

/// The live watches on `ref` that haven't expired at `?2`: one step of their partial index.
pub(super) const WATCHING: &str =
    "SELECT id, workstream_id, proposal_id, watch, created_at, newest_at FROM watches
                        WHERE subject = ?1 AND ended IS NULL AND expires_at > ?2 AND review_bridge IS NULL";

/// Whether the new `event` is what `watch` waits for: of one of its kinds (any when none), by
/// its actor (anyone when none), and not history. Its subject was matched by the index.
///
/// Not history is either of two, so a reply sent just before the watch and brought after it
/// still fires it, and a scan's backfill of an earlier one doesn't:
/// - no older than the newest event stored on the subject when the watch was made: the
///   source's time against the source's, whatever lag or sleep brought it late;
/// - or no older than the watch less [`WATCH_GRACE`]: scopes at different paces, and skew.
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

/// Fires each live watch that the new event `rowid` matches, the oldest first.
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

/// What follows a watch's end: its deferral back, its workstream touched, and its news.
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

/// `id` back from a deferral: its time came (`watch` None), or its watch ended. A
/// proposal that has left that deferral since is left as it is.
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
    // Removal withdraws live deferrals. A send still in flight at removal can
    // fail and be deferred afterwards. Never offer its retry on a new registration.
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

/// The newest event stored with `?1` as its subject: one step of `events_by_subject`.
pub(super) const NEWEST_ON_SUBJECT: &str = "SELECT max(occurred_at) FROM events WHERE subject = ?1";
/// The newest event stored with `?1` among its refs: one range of `event_refs`.
pub(super) const NEWEST_BY_REF: &str = "SELECT max(e.occurred_at) FROM event_refs r
                                        JOIN events e ON e.rowid = r.event WHERE r.ref = ?1";

/// Writes a live watch for `watch`, expiring [`WATCH_LIFE`] after `now`, with the newest event
/// then stored on its subject, and the `WakeAt` of its expiry.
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

/// A deferral until something happens: `id`'s watch, of its workstream if it has one. Its
/// state is set by the caller first, which withdrew any watch it had.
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

/// `id` left its deferral until something happens, or never had one: its live watch, if any,
/// ends `withdrawn`, with no news.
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

/// Everything due at `now`: each deferral whose time has come, then each watch past its
/// expiry, the earliest first.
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

/// The earliest deferral's time or watch's expiry, in the store's nanoseconds.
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
// The calls that write.

/// A note on an existing workstream, inside the caller's transaction, as `workstreams.note`
/// writes it: newest first on its page, and the workstream touched.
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

/// A row can become an action result after the page was read. It then
/// disappears from unread arrivals without needing an acknowledgment.
pub(super) const SHOWN: &str = "SELECT w.event, w.looked_revision IS NULL AND
            NOT EXISTS (SELECT 1 FROM action_results r WHERE r.event = w.event)
     FROM events e JOIN workstream_events w ON w.event = e.rowid
     WHERE w.workstream_id = ?1 AND e.bridge_id = ?2 AND e.id = ?3 AND e.revision = ?4";

pub(super) const ACKNOWLEDGE: &str =
    "UPDATE workstream_events SET looked_revision = ?3 WHERE workstream_id = ?1 AND event = ?2";

impl Store {
    /// `workstreams.note`: your note, newest first on the page. `not_found` for an unknown id.
    pub fn add_note(&mut self, params: &AddNote, now: jiff::Timestamp) -> Result<Note, CallError> {
        self.add_note_as(params, Author::You, now)
    }

    /// The author is determined by the caller's authenticated run.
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

    /// `workstreams.watch`: wait for the next event on a subject. It shows under *Waiting on*
    /// until it fires or, after [`WATCH_LIFE`], expires: the `WakeAt` of its expiry comes with
    /// it. `not_found` for an unknown id.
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

    /// An id alone says nothing about what was displayed. Fail closed for old callers.
    pub fn mark_looked(
        &mut self,
        params: &MarkLooked,
        _now: jiff::Timestamp,
    ) -> Result<(), CallError> {
        must_exist(&self.conn, &params.id)?;
        Err(CallError::Refused(ApiError::new(
            ApiErrorCode::Unavailable,
            "Read the workstream and use workstreams.mark_shown",
        )))
    }

    /// `workstreams.mark_shown`: acknowledge only the displayed arrivals.
    /// Their revisions must still match. Once acknowledged, an edit of an
    /// existing link isn't a new arrival. Other links remain independent.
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
        let id = params.id.as_str();
        let mut unread = Vec::new();
        for row in &params.shown {
            let link: Option<(i64, bool)> = tx
                .prepare_cached(SHOWN)?
                .query_row(
                    params![id, row.bridge.as_str(), row.id.as_str(), row.revision],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((event, needs_mark)) = link else {
                return Err(CallError::Refused(ApiError::new(
                    ApiErrorCode::Conflict,
                    "The displayed events have changed. Read the workstream again.",
                )));
            };
            if needs_mark {
                unread.push((event, row.revision));
            }
        }
        if !unread.is_empty() {
            let mut mark = tx.prepare_cached(ACKNOWLEDGE)?;
            for (event, revision) in unread {
                mark.execute(params![id, event, revision])?;
            }
            tx.prepare_cached(
                "UPDATE workstreams SET looked_at = ?2
                 WHERE id = ?1 AND (looked_at IS NULL OR looked_at < ?2)",
            )?
            .execute(params![id, now_ns(now)?])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// `workstreams.set_state`: the column you put it in, the only way it changes. `not_found`
    /// for an unknown id.
    pub fn set_workstream_state(
        &mut self,
        params: &SetWorkstreamState,
        now: jiff::Timestamp,
    ) -> Result<WorkstreamHead, CallError> {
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
        if matches!(
            params.state,
            WorkstreamState::Done | WorkstreamState::Archived
        ) {
            tx.prepare_cached(
                "UPDATE watches SET ended='withdrawn',ended_at=?2
                 WHERE workstream_id=?1 AND ended IS NULL AND review_bridge IS NOT NULL",
            )?
            .execute(params![params.id.as_str(), now_ns(now)?])?;
        }
        let mut head =
            read::head(&tx, &params.id)?.ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        tx.commit()?;
        Ok(head)
    }

    /// `commitments.add`: something you promised, by hand. `not_found` for an unknown
    /// workstream.
    pub fn add_commitment(
        &mut self,
        params: &AddCommitment,
        now: jiff::Timestamp,
    ) -> Result<Commitment, CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_exist(&tx, &params.workstream)?;
        let commitment = Commitment {
            id: crate::ids::commitment_id(now)?,
            to: params.to.clone(),
            text: params.text.clone(),
            due: params.due,
            created_at: Timestamp::from(now),
        };
        tx.prepare_cached(
            "INSERT INTO commitments (id, workstream_id, to_actor, text, due, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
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
            now_ns(now)?
        ])?;
        touch(&tx, &params.workstream, now)?;
        tx.commit()?;
        Ok(commitment)
    }

    /// Inserts `refs` into `workstream_links` for an existing workstream without requiring a
    /// Search-issued `LinkRevision`, linking any already-stored matching events as well. Returns
    /// `Ok(false)` if `workstream` does not exist.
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

/// A stored time, read back.
fn at(ns: i64) -> Timestamp {
    from_ns(ns)
}
