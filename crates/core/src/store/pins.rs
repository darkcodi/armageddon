//! The Pins page's pins (V48), as proto's `local_api::pins` says the store keeps them.
//!
//! - An agent's pin is its session's, named by the agent's own key. Each set and each press is
//!   its next version. A press is recorded at once ([`Pin::press`]) and kept in `pin_presses`
//!   for the owner until it is told ([`Store::presses_for`], [`Store::pending_presses`],
//!   [`Store::press_delivered`]).
//! - A built-in pin (V51) is no agent's: Today by you, or a bridge's My MRs, one row each kept
//!   across its rests. The daemon sets it ([`Store::set_builtin_pin`]) and rests it
//!   ([`Store::rest_builtin_pin`]); a bridge's leaves with the bridge. Your tick on Today
//!   keeps the promise it names (`commitments.done_at`), and an untick owes it again.
//! - A pin no agent owns (a built-in) takes only your ticks: each is its next version, yours
//!   alone, kept on the pin and told to no one. Any other press on it is refused at `press`.
//! - Its owner having ended is read from `agent_sessions` at each read and each press, never
//!   written on the pin: a session that ended takes no press (`unavailable`), and one queued
//!   again takes them again.
//! - A pin that leaves the page stays as a marker, its blocks emptied: `unpinned` by you (never
//!   set again), `expired` at its `until`, or `evicted` for room while its owner had ended. The
//!   last two may be set again.
//! - Room: [`MAX_AGENT_PINS`] a session, [`AGENT_ROOM`] for agents (the built-in pins keep the
//!   rest of [`MAX_PINS`]). A set that needs room evicts the resting pin set longest ago.
//! - Each pin is checked as it would be with every answer given, so no press can take it past
//!   `MAX_PIN_BYTES` and a [`PinList`] is never cut.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::hello::Account;
use armageddon_proto::local_api::pins::{
    Block, BlockId, MAX_AGENT_PINS, MAX_PINS, Pin, PinBy, PinKind, PinList, PinPressed, PinsChange,
    Press, PressError, PressPin, SetPin, UnpinPin,
};
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::workstreams::{Commitment, WorkstreamTitle};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, CommitmentId, IncidentMappingId, PinId, SessionId, WorkstreamId,
};
use armageddon_proto::{BridgeId, Event, Hello, Ref, ScopeId, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::proposals::invalid_all;
use super::time::from_ns;
use super::{CallError, Store, StoreError, now_ns};
use crate::effects::Executed;

/// Agents' pins on the page in all: the built-in pins keep the rest.
pub const AGENT_ROOM: usize = MAX_PINS - 4;

/// A tick you pressed since the agent last set its pin: the next set keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Ticked {
    block: BlockId,
    item: BlockId,
    done: bool,
}

/// What [`Store::set_pin`] did: the pin, and the page's changes in order (a pin evicted for
/// room, then the pin).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinSet {
    pub pin: PinId,
    pub changes: Vec<PinsChange>,
}

/// What [`Store::press_pin`] did: the pin as it is now, and what its owner is told, if it has
/// one. A pin no agent owns (a built-in) takes only your ticks, and tells no one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinPress {
    pub change: PinsChange,
    pub told: Option<PinTold>,
}

/// A press kept for the pin's owner until it is told ([`Store::presses_for`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinTold {
    pub owner: SessionId,
    pub pressed: PinPressed,
}

/// A press kept for its owner until [`Store::press_delivered`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPress {
    pub seq: i64,
    pub pin: PinId,
    pub pressed: PinPressed,
}

/// A press kept for its owner, and the owner: what [`Store::pending_presses`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwedPress {
    pub session: SessionId,
    pub press: PendingPress,
}

/// Which built-in pin a set or a rest names: Today, yours alone, or a bridge's My MRs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuiltinKind {
    Today,
    MyMrs(BridgeId),
}

/// What the daemon sets a built-in pin from ([`Store::set_builtin_pin`]).
#[derive(Clone, Debug)]
pub struct BuiltinPin {
    pub kind: BuiltinKind,
    pub title: String,
    pub wide: bool,
    pub blocks: Vec<Block>,
}

/// What Today shows of a promise ([`Store::todays_promises`]): the commitment, and whether
/// you kept it today.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodaysPromise {
    pub commitment: Commitment,
    pub kept: bool,
}

/// What a bridge holds for its built-in My MRs pin ([`Store::my_mrs_source`]): its account
/// from hello, its live `change.*` events for the current registration, the latest live
/// `pipeline.*` event referencing each subject, and which subjects have a live Coder job.
#[derive(Clone, Debug)]
pub struct MyMrsSource {
    pub account: Option<Account>,
    /// Live `change.*` events for the bridge's current `link_source`, ordered by
    /// `(subject, occurred_at, id)`.
    pub changes: Vec<Event>,
    /// Latest live `pipeline.*` event referencing each `subject`.
    pub pipelines: BTreeMap<Ref, Event>,
    /// Subjects with a live, non-stale Coder job (`coder_intake.stale_at IS NULL` and
    /// `coder_jobs.outcome IS NULL`).
    pub coder_active: BTreeSet<Ref>,
}

const MY_MRS_HELLO: &str = "SELECT h.hello
 FROM bridges b JOIN hellos h ON h.bridge_id = b.bridge_id
 WHERE b.bridge_id = ?1";

const MY_MRS_CHANGES: &str = "SELECT e.event
 FROM bridges b
 JOIN events e INDEXED BY events_by_thread
   ON e.bridge_id = b.bridge_id AND e.link_source = b.link_source
 WHERE b.bridge_id = ?1 AND e.bridge_id = ?1 AND e.deleted = 0 AND e.kind GLOB 'change.*'
 ORDER BY e.subject, e.occurred_at, e.id";

const MY_MRS_PIPELINE: &str = "SELECT e.event
 FROM event_refs r
 CROSS JOIN events e ON e.rowid = r.event
 CROSS JOIN bridges b ON b.bridge_id = e.bridge_id AND e.link_source = b.link_source
 WHERE r.ref = ?1 AND e.bridge_id = ?2 AND e.deleted = 0 AND e.kind GLOB 'pipeline.*'
 ORDER BY e.occurred_at DESC, e.rowid DESC
 LIMIT 1";

const MY_MRS_CODER: &str = "SELECT 1
 FROM coder_intake i
 JOIN coder_jobs j ON j.generation = i.generation
 WHERE i.bridge_id = ?1 AND i.change = ?2 AND i.stale_at IS NULL AND j.outcome IS NULL
 LIMIT 1";

const ROW: &str = "SELECT p.seq, p.id, p.kind, p.session, p.key, p.by, p.title,
  p.workstream_id, p.workstream, p.bridge_id, p.wide, p.version, p.updated_at, p.until,
  p.blocks, p.ticked, p.gone, s.role, s.ended_at IS NOT NULL
 FROM pins p LEFT JOIN agent_sessions s ON s.id = p.session";

/// A pin as its row holds it.
struct Row {
    id: String,
    kind: String,
    session: Option<String>,
    key: Option<String>,
    by: Option<String>,
    title: String,
    workstream: Option<(String, String)>,
    bridge: Option<String>,
    wide: bool,
    version: i64,
    updated_at: i64,
    until: Option<i64>,
    blocks: String,
    ticked: String,
    gone: Option<String>,
    role: Option<String>,
    ended: bool,
}

impl Row {
    fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let workstream_id: Option<String> = r.get(7)?;
        let workstream: Option<String> = r.get(8)?;
        Ok(Self {
            id: r.get(1)?,
            kind: r.get(2)?,
            session: r.get(3)?,
            key: r.get(4)?,
            by: r.get(5)?,
            title: r.get(6)?,
            workstream: workstream_id.zip(workstream),
            bridge: r.get(9)?,
            wide: r.get(10)?,
            version: r.get(11)?,
            updated_at: r.get(12)?,
            until: r.get(13)?,
            blocks: r.get(14)?,
            ticked: r.get(15)?,
            gone: r.get(16)?,
            role: r.get(17)?,
            ended: r.get::<_, Option<bool>>(18)?.unwrap_or(false),
        })
    }

    fn blocks(&self) -> Result<Vec<Block>, StoreError> {
        serde_json::from_str(&self.blocks).map_err(|e| StoreError::decode("pin blocks", e))
    }

    fn ticked(&self) -> Result<Vec<Ticked>, StoreError> {
        serde_json::from_str(&self.ticked).map_err(|e| StoreError::decode("pin ticks", e))
    }

    fn owner(&self) -> Result<Option<SessionId>, StoreError> {
        self.session
            .as_deref()
            .map(|s| SessionId::try_from(s).map_err(|e| StoreError::decode("pin owner", e)))
            .transpose()
    }

    fn pin(&self) -> Result<Pin, StoreError> {
        let decode = |what, e: &dyn std::fmt::Display| StoreError::decode(what, e);
        let id = PinId::try_from(self.id.as_str()).map_err(|e| decode("pin id", &e))?;
        let kind: PinKind = serde_json::from_value(serde_json::Value::String(self.kind.clone()))
            .map_err(|e| decode("pin kind", &e))?;
        let by = match (self.owner()?, &self.role, &self.by) {
            (Some(session), Some(role), _) => PinBy::Agent {
                role: serde_json::from_value::<AgentRole>(serde_json::Value::String(role.clone()))
                    .map_err(|e| decode("pin owner's role", &e))?,
                session,
            },
            (None, _, Some(by)) => serde_json::from_str(by).map_err(|e| decode("pin by", &e))?,
            _ => return Err(StoreError::decode("pin by", "no owner and no byline")),
        };
        let workstream = self
            .workstream
            .as_ref()
            .map(|(id, title)| {
                Ok::<_, StoreError>(WorkstreamTitle {
                    id: WorkstreamId::try_from(id.as_str())
                        .map_err(|e| decode("pin workstream", &e))?,
                    title: title.clone(),
                })
            })
            .transpose()?;
        let bridge = self
            .bridge
            .as_deref()
            .map(|b| b.parse().map_err(|e| decode("pin bridge", &e)))
            .transpose()?;
        let mut pin = Pin {
            id,
            kind,
            title: self.title.clone(),
            by,
            bridge,
            workstream,
            wide: self.wide,
            version: u32::try_from(self.version).map_err(|e| decode("pin version", &e))?,
            updated_at: from_ns(self.updated_at),
            until: self.until.map(from_ns),
            waits_on_you: false,
            resting: self.session.is_some() && self.ended,
            blocks: self.blocks()?,
        };
        pin.waits_on_you = pin.waiting();
        Ok(pin)
    }
}

fn refused(code: ApiErrorCode, message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::new(code, message))
}

fn invalid(path: &str, message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::invalid_params(Some(path.to_owned()), message))
}

fn not_found() -> CallError {
    refused(ApiErrorCode::NotFound, "No such pin.")
}

fn json(value: &impl Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::decode("pin", e))
}

fn shown(conn: &Connection, id: &str) -> Result<Option<Row>, StoreError> {
    Ok(conn
        .prepare_cached(&format!("{ROW} WHERE p.id = ?1 AND p.gone IS NULL"))?
        .query_row([id], Row::read)
        .optional()?)
}

fn count(conn: &Connection, query: &str, session: &str) -> Result<usize, StoreError> {
    let n: i64 = conn
        .prepare_cached(query)?
        .query_row([session], |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// Gives the set's blocks your answers: a choice whose question and choices are the same keeps
/// what you chose, a row whose buttons are the same keeps what you pressed, and an item you
/// ticked since the agent's last set keeps your tick.
fn keep_answers(blocks: &mut [Block], old: &[Block], ticked: &[Ticked]) {
    for block in blocks {
        match block {
            Block::Choice(new) => {
                if let Some(Block::Choice(was)) = old.iter().find(|b| b.id() == Some(&new.id))
                    && was.question == new.question
                    && was.choices == new.choices
                {
                    new.chosen = was.chosen;
                }
            }
            Block::Buttons(new) => {
                if let Some(Block::Buttons(was)) = old.iter().find(|b| b.id() == Some(&new.id))
                    && was.buttons == new.buttons
                {
                    new.pressed.clone_from(&was.pressed);
                }
            }
            Block::Checklist(list) => {
                for item in &mut list.items {
                    if let Some(t) = ticked
                        .iter()
                        .find(|t| t.block == list.id && t.item == item.id)
                    {
                        item.done = t.done;
                    }
                }
            }
            _ => {}
        }
    }
}

/// `pin` as it would be with every answer given and its last version: the largest it can grow
/// by presses.
fn answered(pin: &Pin) -> Pin {
    let mut most = pin.clone();
    most.version = u32::MAX;
    for block in &mut most.blocks {
        match block {
            Block::Choice(c) => {
                c.chosen = u32::try_from(c.choices.len().saturating_sub(1)).ok();
            }
            Block::Buttons(b) => {
                b.pressed = b
                    .buttons
                    .iter()
                    .map(|b| &b.id)
                    .max_by_key(|id| id.as_str().len())
                    .cloned();
            }
            Block::Checklist(l) => l.items.iter_mut().for_each(|i| i.done = true),
            _ => {}
        }
    }
    most.waits_on_you = most.waiting();
    most
}

impl Store {
    /// `pin_set` for `session`: the pin of its `key`, new or its next version.
    ///
    /// Your answers are kept: a choice whose question and choices it keeps, a row whose
    /// buttons it keeps, and every tick you pressed since the agent last set it, which wins
    /// over the set's own `done` for that item (an agent untick needs one set more). A pin you
    /// unpinned is never set again (`invalid_params` at `key`), nor a 5th pin of the session.
    /// A set that needs room on the page evicts the resting pin set longest ago; with none
    /// resting, the page is full (`unavailable`). `unavailable` too when the session has
    /// ended, `not_found` for an unknown session or workstream, and `invalid_params` for a pin
    /// that, with every answer given, would be past its bounds.
    pub fn set_pin(
        &mut self,
        session: &SessionId,
        set: &SetPin,
        now: jiff::Timestamp,
    ) -> Result<PinSet, CallError> {
        set.check().map_err(invalid_all)?;
        let at = now_ns(now)?;
        if let Some(until) = set.until
            && jiff::Timestamp::from(until) <= now
        {
            return Err(invalid("until", "later than now"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owner: Option<(String, bool)> = tx
            .prepare_cached("SELECT role, ended_at IS NOT NULL FROM agent_sessions WHERE id = ?1")?
            .query_row([session.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((role, ended)) = owner else {
            return Err(refused(ApiErrorCode::NotFound, "No such session."));
        };
        if ended {
            return Err(refused(
                ApiErrorCode::Unavailable,
                "This session has ended.",
            ));
        }
        let workstream = set
            .workstream
            .as_ref()
            .map(|id| {
                tx.prepare_cached("SELECT title FROM workstreams WHERE id = ?1")?
                    .query_row([id.as_str()], |r| r.get::<_, String>(0))
                    .optional()?
                    .map(|title| (id.clone(), title))
                    .ok_or_else(|| refused(ApiErrorCode::NotFound, "No such workstream."))
            })
            .transpose()?;
        let old = tx
            .prepare_cached(&format!("{ROW} WHERE p.session = ?1 AND p.key = ?2"))?
            .query_row(params![session.as_str(), set.key.as_str()], Row::read)
            .optional()?;
        let mut changes = Vec::new();
        match old.as_ref().map(|o| o.gone.as_deref()) {
            Some(Some("unpinned")) => {
                return Err(invalid(
                    "key",
                    "the person unpinned this pin: it isn't set again",
                ));
            }
            Some(None) => {}
            // New, or back after it expired or was evicted: it needs room.
            _ => {
                let own = count(
                    &tx,
                    "SELECT count(*) FROM pins WHERE session = ?1 AND gone IS NULL",
                    session.as_str(),
                )?;
                if own >= MAX_AGENT_PINS {
                    return Err(invalid(
                        "key",
                        format!(
                            "this session already shows {MAX_AGENT_PINS} pins: set one of them \
                             again"
                        ),
                    ));
                }
                let (agents, all): (i64, i64) = tx.query_row(
                    "SELECT count(*) FILTER (WHERE session IS NOT NULL), count(*)
                     FROM pins WHERE gone IS NULL",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if usize::try_from(agents).unwrap_or(usize::MAX) >= AGENT_ROOM
                    || usize::try_from(all).unwrap_or(usize::MAX) >= MAX_PINS
                {
                    let resting: Option<String> = tx
                        .prepare_cached(
                            "SELECT p.id FROM pins p JOIN agent_sessions s ON s.id = p.session
                             WHERE p.gone IS NULL AND s.ended_at IS NOT NULL
                             ORDER BY p.updated_at, p.seq LIMIT 1",
                        )?
                        .query_row([], |r| r.get(0))
                        .optional()?;
                    let Some(resting) = resting else {
                        return Err(refused(
                            ApiErrorCode::Unavailable,
                            "The Pins page is full: the person can unpin one.",
                        ));
                    };
                    tx.prepare_cached(
                        "UPDATE pins SET gone = 'evicted', gone_at = ?2, blocks = '[]',
                         ticked = '[]' WHERE id = ?1",
                    )?
                    .execute(params![resting, at])?;
                    changes.push(PinsChange::Removed {
                        id: PinId::try_from(resting.as_str())
                            .map_err(|e| StoreError::decode("pin id", e))?,
                    });
                }
            }
        }
        let mut blocks = set.blocks.clone();
        if let Some(old) = &old {
            keep_answers(&mut blocks, &old.blocks()?, &old.ticked()?);
        }
        let version = old.as_ref().map_or(1, |o| o.version + 1);
        let id = match &old {
            Some(o) => {
                PinId::try_from(o.id.as_str()).map_err(|e| StoreError::decode("pin id", e))?
            }
            None => crate::ids::pin_id(now)?,
        };
        let mut pin = Pin {
            id: id.clone(),
            kind: PinKind::Agent,
            title: set.title.clone(),
            by: PinBy::Agent {
                role: serde_json::from_value(serde_json::Value::String(role))
                    .map_err(|e| StoreError::decode("session role", e))?,
                session: session.clone(),
            },
            bridge: None,
            workstream: workstream.as_ref().map(|(id, title)| WorkstreamTitle {
                id: id.clone(),
                title: title.clone(),
            }),
            wide: set.wide,
            version: u32::try_from(version).map_err(|e| StoreError::decode("pin version", e))?,
            updated_at: Timestamp::from(now),
            until: set.until,
            waits_on_you: false,
            resting: false,
            blocks,
        };
        pin.waits_on_you = pin.waiting();
        let mut most = answered(&pin);
        most.check().map_err(invalid_all)?;
        most.resting = true;
        most.waits_on_you = most.waiting();
        most.check().map_err(invalid_all)?;
        let blocks = json(&pin.blocks)?;
        let until = set
            .until
            .map(|u| super::time::to_ns(u).ok_or(StoreError::Clock(u)))
            .transpose()?;
        let (ws_id, ws_title) = workstream
            .map(|(id, title)| (Some(id.as_str().to_owned()), Some(title)))
            .unwrap_or_default();
        if old.is_some() {
            tx.prepare_cached(
                "UPDATE pins SET title = ?2, workstream_id = ?3, workstream = ?4, wide = ?5,
                 version = ?6, updated_at = ?7, until = ?8, blocks = ?9, ticked = '[]',
                 gone = NULL, gone_at = NULL WHERE id = ?1",
            )?
            .execute(params![
                id.as_str(),
                set.title,
                ws_id,
                ws_title,
                set.wide,
                version,
                at,
                until,
                blocks
            ])?;
        } else {
            tx.prepare_cached(
                "INSERT INTO pins (id, kind, session, key, title, workstream_id, workstream,
                 wide, version, updated_at, until, blocks)
                 VALUES (?1, 'agent', ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?10)",
            )?
            .execute(params![
                id.as_str(),
                session.as_str(),
                set.key.as_str(),
                set.title,
                ws_id,
                ws_title,
                set.wide,
                at,
                until,
                blocks
            ])?;
        }
        let row = shown(&tx, id.as_str())?.ok_or_else(not_found)?;
        changes.push(PinsChange::Changed {
            pin: Box::new(row.pin()?),
        });
        tx.commit()?;
        Ok(PinSet { pin: id, changes })
    }

    /// Sets a built-in pin ([`BuiltinPin`]): Today, yours alone, or a bridge's My MRs. New, or
    /// the next version of one shown or rested (a rested one comes back as its own next
    /// version), and your ticks are kept as a set keeps them. A set that needs room on the
    /// page evicts the resting agent pin set longest ago, its `Removed` first.
    ///
    /// Ok(None), nothing written, when you unpinned it (never set again) or the page is full
    /// with nothing resting to evict: the builder logs each once. `not_found` for a My MRs
    /// bridge that isn't registered, `invalid_params` for a pin that, with every answer
    /// given, would be past its bounds.
    pub fn set_builtin_pin(
        &mut self,
        built: &BuiltinPin,
        now: jiff::Timestamp,
    ) -> Result<Option<Vec<PinsChange>>, CallError> {
        let at = now_ns(now)?;
        let (kind, pin_kind, pin_by, bridge) = match &built.kind {
            BuiltinKind::Today => ("today", PinKind::Today, PinBy::You, None),
            BuiltinKind::MyMrs(id) => (
                "my_mrs",
                PinKind::MyMrs,
                PinBy::Bridge { bridge: id.clone() },
                Some(id.clone()),
            ),
        };
        let by = json(&pin_by)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let BuiltinKind::MyMrs(id) = &built.kind
            && tx
                .prepare_cached("SELECT 1 FROM bridges WHERE bridge_id = ?1")?
                .query_row([id.as_str()], |_| Ok(()))
                .optional()?
                .is_none()
        {
            return Err(refused(ApiErrorCode::NotFound, "No such bridge."));
        }
        let old = tx
            .prepare_cached(&format!(
                "{ROW} WHERE p.session IS NULL AND p.kind = ?1 AND p.bridge_id IS ?2"
            ))?
            .query_row(
                params![kind, bridge.as_ref().map(|b| b.as_str())],
                Row::read,
            )
            .optional()?;
        if old.as_ref().map(|o| o.gone.as_deref()) == Some(Some("unpinned")) {
            return Ok(None);
        }
        let mut changes = Vec::new();
        if old.as_ref().is_none_or(|o| o.gone.is_some()) {
            // New, or back after it expired or was evicted: it needs room.
            let all: i64 =
                tx.query_row("SELECT count(*) FROM pins WHERE gone IS NULL", [], |r| {
                    r.get(0)
                })?;
            if usize::try_from(all).unwrap_or(usize::MAX) >= MAX_PINS {
                let resting: Option<String> = tx
                    .prepare_cached(
                        "SELECT p.id FROM pins p JOIN agent_sessions s ON s.id = p.session
                         WHERE p.gone IS NULL AND s.ended_at IS NOT NULL
                         ORDER BY p.updated_at, p.seq LIMIT 1",
                    )?
                    .query_row([], |r| r.get(0))
                    .optional()?;
                let Some(resting) = resting else {
                    return Ok(None);
                };
                tx.prepare_cached(
                    "UPDATE pins SET gone = 'evicted', gone_at = ?2, blocks = '[]',
                     ticked = '[]' WHERE id = ?1",
                )?
                .execute(params![resting, at])?;
                changes.push(PinsChange::Removed {
                    id: PinId::try_from(resting.as_str())
                        .map_err(|e| StoreError::decode("pin id", e))?,
                });
            }
        }
        let mut blocks = built.blocks.clone();
        if let Some(old) = &old {
            keep_answers(&mut blocks, &old.blocks()?, &old.ticked()?);
        }
        let version = old.as_ref().map_or(1, |o| o.version + 1);
        let id = match &old {
            Some(o) => {
                PinId::try_from(o.id.as_str()).map_err(|e| StoreError::decode("pin id", e))?
            }
            None => crate::ids::pin_id(now)?,
        };
        let mut pin = Pin {
            id: id.clone(),
            kind: pin_kind,
            title: built.title.clone(),
            by: pin_by,
            bridge: bridge.clone(),
            workstream: None,
            wide: built.wide,
            version: u32::try_from(version).map_err(|e| StoreError::decode("pin version", e))?,
            updated_at: Timestamp::from(now),
            until: None,
            waits_on_you: false,
            resting: false,
            blocks,
        };
        pin.waits_on_you = pin.waiting();
        answered(&pin).check().map_err(invalid_all)?;
        let blocks = json(&pin.blocks)?;
        if old.is_some() {
            tx.prepare_cached(
                "UPDATE pins SET title = ?2, wide = ?3, version = ?4, updated_at = ?5,
                 blocks = ?6, ticked = '[]', gone = NULL, gone_at = NULL WHERE id = ?1",
            )?
            .execute(params![
                id.as_str(),
                built.title,
                built.wide,
                version,
                at,
                blocks
            ])?;
        } else {
            tx.prepare_cached(
                "INSERT INTO pins (id, kind, by, bridge_id, title, wide, version, updated_at,
                 blocks) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8)",
            )?
            .execute(params![
                id.as_str(),
                kind,
                by,
                bridge.as_ref().map(|b| b.as_str()),
                built.title,
                built.wide,
                at,
                blocks
            ])?;
        }
        let row = shown(&tx, id.as_str())?.ok_or_else(not_found)?;
        changes.push(PinsChange::Changed {
            pin: Box::new(row.pin()?),
        });
        tx.commit()?;
        Ok(Some(changes))
    }

    /// Puts a built-in pin to rest: it leaves the page, its blocks emptied, and comes back by
    /// a set as its own next version. Ok(None) when it isn't shown.
    pub fn rest_builtin_pin(
        &mut self,
        kind: &BuiltinKind,
        now: jiff::Timestamp,
    ) -> Result<Option<PinsChange>, StoreError> {
        let (kind, bridge) = match kind {
            BuiltinKind::Today => ("today", None),
            BuiltinKind::MyMrs(id) => ("my_mrs", Some(id.as_str())),
        };
        let id = self
            .conn
            .prepare_cached(
                "UPDATE pins SET gone = 'expired', gone_at = ?3, blocks = '[]', ticked = '[]'
                 WHERE session IS NULL AND kind = ?1 AND bridge_id IS ?2 AND gone IS NULL
                 RETURNING id",
            )?
            .query_row(params![kind, bridge, now_ns(now)?], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        Ok(match id {
            Some(id) => Some(PinsChange::Removed {
                id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
            }),
            None => None,
        })
    }

    /// `pins.list`: every pin on the page, in the order each was first set.
    pub fn pins(&self) -> Result<PinList, StoreError> {
        let rows = self
            .conn
            .prepare_cached(&format!("{ROW} WHERE p.gone IS NULL ORDER BY p.seq"))?
            .query_map([], Row::read)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PinList {
            pins: rows.iter().map(Row::pin).collect::<Result<_, _>>()?,
        })
    }

    /// The pins `session` shows, each as a change: what its end or its start again changes
    /// once a pin shows that its owner rests.
    pub fn pins_of_session(&self, session: &SessionId) -> Result<Vec<PinsChange>, StoreError> {
        of_session(&self.conn, session)
    }

    /// What Today shows ([`TodaysPromise`]): each promise still owed on or before `day`, and
    /// those kept since `since`, the day's start (kept, until the day ends, so an untick can
    /// owe one again). In the briefing's order, at most a hundred: the builder caps to its
    /// checklist's own bound.
    pub fn todays_promises(
        &self,
        day: jiff::civil::Date,
        since: jiff::Timestamp,
    ) -> Result<Vec<TodaysPromise>, StoreError> {
        let rows = self
            .conn
            .prepare_cached(
                "SELECT id, to_actor, text, due, created_at, done_at IS NOT NULL
                 FROM commitments
                 WHERE (due <= ?1 AND done_at IS NULL) OR done_at >= ?2
                 ORDER BY due IS NULL, due, created_at, id LIMIT 100",
            )?
            .query_map(params![day.to_string(), now_ns(since)?], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, to, text, due, created, kept)| {
                Ok(TodaysPromise {
                    commitment: Commitment {
                        id: CommitmentId::try_from(id.as_str())
                            .map_err(|e| StoreError::decode("commitment id", e))?,
                        to: to
                            .map(|a| serde_json::from_str(&a))
                            .transpose()
                            .map_err(|e| StoreError::decode("commitment actor", e))?,
                        text,
                        due: due
                            .map(|d| d.parse())
                            .transpose()
                            .map_err(|e| StoreError::decode("commitment due", e))?,
                        created_at: from_ns(created),
                    },
                    kept,
                })
            })
            .collect()
    }

    /// What a bridge holds for its built-in My MRs pin ([`MyMrsSource`]): `None` when the
    /// bridge isn't registered, has no hello, or its hello declares no `change.*` event kind.
    /// Scoped to the bridge's current `link_source` in one snapshot; no object reads.
    pub fn my_mrs_source(&self, bridge: &BridgeId) -> Result<Option<MyMrsSource>, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(hello_json): Option<String> = tx
            .prepare_cached(MY_MRS_HELLO)?
            .query_row([bridge.as_str()], |r| r.get(0))
            .optional()?
        else {
            tx.commit()?;
            return Ok(None);
        };
        let hello: Hello =
            serde_json::from_str(&hello_json).map_err(|e| StoreError::decode("hello", e))?;
        if !hello
            .event_kinds
            .iter()
            .any(|k| k.as_str().starts_with("change."))
        {
            tx.commit()?;
            return Ok(None);
        }
        let raw_changes: Vec<String> = tx
            .prepare_cached(MY_MRS_CHANGES)?
            .query_map([bridge.as_str()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut changes = Vec::with_capacity(raw_changes.len());
        let mut subjects = BTreeSet::new();
        for raw in raw_changes {
            let event: Event =
                serde_json::from_str(&raw).map_err(|e| StoreError::decode("change event", e))?;
            subjects.insert(event.subject.clone());
            changes.push(event);
        }
        let mut pipelines = BTreeMap::new();
        let mut coder_active = BTreeSet::new();
        let mut pipe_stmt = tx.prepare_cached(MY_MRS_PIPELINE)?;
        let mut coder_stmt = tx.prepare_cached(MY_MRS_CODER)?;
        for subject in subjects {
            if let Some(raw) = pipe_stmt
                .query_row(params![subject.as_str(), bridge.as_str()], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            {
                let event: Event = serde_json::from_str(&raw)
                    .map_err(|e| StoreError::decode("pipeline event", e))?;
                pipelines.insert(subject.clone(), event);
            }
            if coder_stmt.exists(params![bridge.as_str(), subject.as_str()])? {
                coder_active.insert(subject);
            }
        }
        drop((pipe_stmt, coder_stmt));
        tx.commit()?;
        Ok(Some(MyMrsSource {
            account: hello.account,
            changes,
            pipelines,
            coder_active,
        }))
    }

    /// `pins.unpin`: the pin leaves the page, and its agent never sets it again. `not_found`
    /// for a pin that isn't there.
    pub fn unpin_pin(
        &mut self,
        unpin: &UnpinPin,
        now: jiff::Timestamp,
    ) -> Result<PinsChange, CallError> {
        let gone = self
            .conn
            .prepare_cached(
                "UPDATE pins SET gone = 'unpinned', gone_at = ?2, blocks = '[]', ticked = '[]'
                 WHERE id = ?1 AND gone IS NULL",
            )?
            .execute(params![unpin.pin.as_str(), now_ns(now)?])?;
        if gone == 0 {
            return Err(not_found());
        }
        Ok(PinsChange::Removed {
            id: unpin.pin.clone(),
        })
    }

    /// `pins.press`: your press, recorded ([`Pin::press`]) as the pin's next version and kept
    /// for its owner. A pin no agent owns takes only a tick, yours alone, and tells no one.
    /// `not_found` for a pin that isn't there, `unavailable` when its owner has ended,
    /// `conflict` when it changed since the version pressed, `invalid_params` for what it
    /// doesn't have, and at `press` for any other press on a pin no agent owns.
    pub fn press_pin(
        &mut self,
        press: &PressPin,
        now: jiff::Timestamp,
    ) -> Result<PinPress, CallError> {
        press.check().map_err(invalid_all)?;
        let at = now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = shown(&tx, press.pin.as_str())?.ok_or_else(not_found)?;
        let owner = match (row.owner()?, row.key.as_deref()) {
            (Some(owner), Some(key)) => Some((owner, key)),
            (None, None) => None,
            _ => return Err(StoreError::decode("pin owner", "a session without its key").into()),
        };
        if owner.is_none() && !matches!(press.press, Press::Tick { .. }) {
            return Err(invalid("press", "This pin takes no answers."));
        }
        if row.ended {
            return Err(refused(
                ApiErrorCode::Unavailable,
                "Its agent has finished: nobody would read the answer.",
            ));
        }
        let mut pin = row.pin()?;
        pin.press(press).map_err(|e| match e {
            PressError::Resting => refused(
                ApiErrorCode::Unavailable,
                "Its agent has finished: nobody would read the answer.",
            ),
            PressError::Conflict => {
                refused(ApiErrorCode::Conflict, "The pin changed since you saw it.")
            }
            PressError::Invalid(problem) => invalid_all(vec![problem]),
        })?;
        // A tick on Today keeps the promise it names, and an untick owes it again: the item's
        // id is the commitment's. Its workstream is marked, so the view and the briefing read
        // again; an item that is no commitment ticks the pin alone.
        if row.kind == "today"
            && let Press::Tick { item, done } = &press.press
            && let Some(workstream) = tx
                .prepare_cached("SELECT workstream_id FROM commitments WHERE id = ?1")?
                .query_row([item.as_str()], |r| r.get::<_, String>(0))
                .optional()?
        {
            if *done {
                tx.prepare_cached("UPDATE commitments SET done_at = ?2 WHERE id = ?1")?
                    .execute(params![item.as_str(), at])?;
            } else {
                tx.prepare_cached("UPDATE commitments SET done_at = NULL WHERE id = ?1")?
                    .execute(params![item.as_str()])?;
            }
            tx.prepare_cached("INSERT INTO commitment_marks VALUES (?1) ON CONFLICT DO NOTHING")?
                .execute(params![workstream])?;
        }
        let mut ticked = row.ticked()?;
        if let Press::Tick { item, done } = &press.press {
            ticked.retain(|t| !(t.block == press.block && t.item == *item));
            ticked.push(Ticked {
                block: press.block.clone(),
                item: item.clone(),
                done: *done,
            });
        }
        tx.prepare_cached("UPDATE pins SET version = ?2, blocks = ?3, ticked = ?4 WHERE id = ?1")?
            .execute(params![
                press.pin.as_str(),
                i64::from(pin.version),
                json(&pin.blocks)?,
                json(&ticked)?
            ])?;
        let told = match owner {
            Some((owner, key)) => {
                let pressed = PinPressed {
                    key: BlockId::try_from(key).map_err(|e| StoreError::decode("pin key", e))?,
                    version: press.version,
                    block: press.block.clone(),
                    press: press.press.clone(),
                    at: Timestamp::from(now),
                };
                tx.prepare_cached(
                    "INSERT INTO pin_presses (pin_id, session, version, pressed)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![
                    press.pin.as_str(),
                    owner.as_str(),
                    press.version,
                    json(&pressed)?
                ])?;
                Some(PinTold { owner, pressed })
            }
            None => None,
        };
        tx.commit()?;
        Ok(PinPress {
            change: PinsChange::Changed { pin: Box::new(pin) },
            told,
        })
    }

    /// The presses kept for `session`, oldest first, until each is told.
    pub fn presses_for(&self, session: &SessionId) -> Result<Vec<PendingPress>, StoreError> {
        self.conn
            .prepare_cached(
                "SELECT seq, pin_id, pressed FROM pin_presses WHERE session = ?1 ORDER BY seq",
            )?
            .query_map([session.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .map(|r| pending(r?))
            .collect()
    }

    /// Up to `limit` presses kept for any owner, after the press `after`, oldest first: what
    /// a restart has still to tell.
    pub fn pending_presses(&self, after: i64, limit: usize) -> Result<Vec<OwedPress>, StoreError> {
        self.conn
            .prepare_cached(
                "SELECT seq, pin_id, pressed, session FROM pin_presses WHERE seq > ?1
                 ORDER BY seq LIMIT ?2",
            )?
            .query_map(
                params![after, i64::try_from(limit).unwrap_or(i64::MAX)],
                |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get::<_, String>(3)?)),
            )?
            .map(|r| {
                let (row, session) = r?;
                Ok(OwedPress {
                    session: SessionId::try_from(session.as_str())
                        .map_err(|e| StoreError::decode("pressed pin's session", e))?,
                    press: pending(row)?,
                })
            })
            .collect()
    }

    /// The press `seq` was told to its owner: it is no longer kept. False when it wasn't.
    pub fn press_delivered(&mut self, seq: i64) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached("DELETE FROM pin_presses WHERE seq = ?1")?
            .execute([seq])?
            != 0)
    }

    /// Whether press `seq` is still kept in `pin_presses` (not yet delivered and not cleared
    /// by its owning session ending).
    pub fn press_still_owed(&self, seq: i64) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM pin_presses WHERE seq = ?1")?
            .exists([seq])?)
    }
}

/// The pins `session` shows, each as a `Changed` push: called inside the transaction that
/// ends or resumes a session.
pub(in crate::store) fn of_session(
    conn: &Connection,
    session: &SessionId,
) -> Result<Vec<PinsChange>, StoreError> {
    let rows = conn
        .prepare_cached(&format!(
            "{ROW} WHERE p.session = ?1 AND p.gone IS NULL ORDER BY p.seq"
        ))?
        .query_map([session.as_str()], Row::read)?
        .collect::<Result<Vec<_>, _>>()?;
    rows.iter()
        .map(|r| {
            Ok(PinsChange::Changed {
                pin: Box::new(r.pin()?),
            })
        })
        .collect()
}

/// Deletes any untold `pin_presses` rows for an ended session: nobody will ever read them.
pub(in crate::store) fn clear_presses(
    conn: &Connection,
    session: &SessionId,
) -> Result<(), StoreError> {
    conn.prepare_cached("DELETE FROM pin_presses WHERE session = ?1")?
        .execute([session.as_str()])?;
    Ok(())
}

/// A `pin_presses` row's seq, pin and press, read.
fn pending((seq, pin, pressed): (i64, String, String)) -> Result<PendingPress, StoreError> {
    Ok(PendingPress {
        seq,
        pin: PinId::try_from(pin.as_str()).map_err(|e| StoreError::decode("pressed pin", e))?,
        pressed: serde_json::from_str(&pressed).map_err(|e| StoreError::decode("pin press", e))?,
    })
}

/// The bridge's built-in pins leave with it ([`Store::forget_bridge`]): each `Removed`, kept
/// as a rested marker, so its My MRs comes back by a set if the bridge registers again.
pub(in crate::store) fn rest_bridge(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let ids = conn
        .prepare_cached(
            "UPDATE pins SET gone = 'expired', gone_at = ?2, blocks = '[]', ticked = '[]'
             WHERE session IS NULL AND bridge_id = ?1 AND gone IS NULL RETURNING id",
        )?
        .query_map(params![bridge.as_str(), at], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        out.pins.push(PinsChange::Removed {
            id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    Ok(())
}

/// Key of the On-call pin for one saved search: `oncall.<mapping_id>`.
pub(in crate::store) fn oncall_key(mapping: &IncidentMappingId) -> Result<BlockId, StoreError> {
    BlockId::try_from(format!("oncall.{}", mapping.as_str()))
        .map_err(|e| StoreError::decode("oncall pin key", e))
}

/// Sets the Investigator's On-call pin inside an incident settlement transaction, before the
/// generation's session closes. Rests any earlier generation's shown pin for the same saved
/// search first; best-effort when the page is full with no resting pin to evict (never fails
/// the report or proposal).
pub(in crate::store) fn set_oncall_in(
    tx: &Connection,
    session: &SessionId,
    set: &SetPin,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    // Rest any earlier generation's shown pin for this saved search first, freeing its slot.
    let prior = tx
        .prepare_cached(
            "UPDATE pins SET gone = 'expired', gone_at = ?2, blocks = '[]', ticked = '[]'
             WHERE gone IS NULL AND key = ?1 RETURNING id",
        )?
        .query_map(params![set.key.as_str(), at], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in prior {
        out.pins.push(PinsChange::Removed {
            id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    let owner: Option<(String, bool)> = tx
        .prepare_cached("SELECT role, ended_at IS NOT NULL FROM agent_sessions WHERE id = ?1")?
        .query_row([session.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((role, false)) = owner else {
        return Err(StoreError::decode("oncall pin", "session missing or ended"));
    };
    let workstream = set
        .workstream
        .as_ref()
        .map(|id| {
            tx.prepare_cached("SELECT title FROM workstreams WHERE id = ?1")?
                .query_row([id.as_str()], |r| r.get::<_, String>(0))
                .optional()?
                .map(|title| (id.clone(), title))
                .ok_or_else(|| StoreError::decode("oncall pin", "workstream missing"))
        })
        .transpose()?;
    let (agents, all): (i64, i64) = tx.query_row(
        "SELECT count(*) FILTER (WHERE session IS NOT NULL), count(*)
         FROM pins WHERE gone IS NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if usize::try_from(agents).unwrap_or(usize::MAX) >= AGENT_ROOM
        || usize::try_from(all).unwrap_or(usize::MAX) >= MAX_PINS
    {
        let resting: Option<String> = tx
            .prepare_cached(
                "SELECT p.id FROM pins p JOIN agent_sessions s ON s.id = p.session
                 WHERE p.gone IS NULL AND s.ended_at IS NOT NULL
                 ORDER BY p.updated_at, p.seq LIMIT 1",
            )?
            .query_row([], |r| r.get(0))
            .optional()?;
        let Some(resting) = resting else {
            return Ok(());
        };
        tx.prepare_cached(
            "UPDATE pins SET gone = 'evicted', gone_at = ?2, blocks = '[]',
             ticked = '[]' WHERE id = ?1",
        )?
        .execute(params![resting, at])?;
        out.pins.push(PinsChange::Removed {
            id: PinId::try_from(resting.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    let id = crate::ids::pin_id(now).map_err(|e| StoreError::decode("oncall pin id", e))?;
    let mut pin = Pin {
        id: id.clone(),
        kind: PinKind::Agent,
        title: set.title.clone(),
        by: PinBy::Agent {
            role: serde_json::from_value(serde_json::Value::String(role))
                .map_err(|e| StoreError::decode("session role", e))?,
            session: session.clone(),
        },
        bridge: None,
        workstream: workstream.as_ref().map(|(id, title)| WorkstreamTitle {
            id: id.clone(),
            title: title.clone(),
        }),
        wide: set.wide,
        version: 1,
        updated_at: Timestamp::from(now),
        until: None,
        waits_on_you: false,
        resting: false,
        blocks: set.blocks.clone(),
    };
    pin.waits_on_you = pin.waiting();
    let mut most = answered(&pin);
    most.check()
        .map_err(|_| StoreError::decode("oncall pin", "invalid pin bounds"))?;
    most.resting = true;
    most.waits_on_you = most.waiting();
    most.check()
        .map_err(|_| StoreError::decode("oncall pin", "invalid pin bounds"))?;
    let blocks = json(&pin.blocks)?;
    let (ws_id, ws_title) = workstream
        .map(|(id, title)| (Some(id.as_str().to_owned()), Some(title)))
        .unwrap_or_default();
    tx.prepare_cached(
        "INSERT INTO pins (id, kind, session, key, title, workstream_id, workstream,
         wide, version, updated_at, until, blocks)
         VALUES (?1, 'agent', ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, NULL, ?9)",
    )?
    .execute(params![
        id.as_str(),
        session.as_str(),
        set.key.as_str(),
        set.title,
        ws_id,
        ws_title,
        set.wide,
        at,
        blocks
    ])?;
    let row = shown(tx, id.as_str())?
        .ok_or_else(|| StoreError::decode("oncall pin", "inserted pin missing"))?;
    out.pins.push(PinsChange::Changed {
        pin: Box::new(row.pin()?),
    });
    Ok(())
}

/// Rests any shown On-call pin for `mapping` (search removed/replaced, or search refused at
/// `max_alert_at` so a stale refusal never wipes a newer alert's pin).
pub(in crate::store) fn rest_oncall_key(
    tx: &Connection,
    mapping: &IncidentMappingId,
    max_alert_at: Option<i64>,
    now: jiff::Timestamp,
    out: &mut Vec<PinsChange>,
) -> Result<(), StoreError> {
    let key = oncall_key(mapping)?;
    let at = now_ns(now)?;
    let ids = match max_alert_at {
        None => tx
            .prepare_cached(
                "UPDATE pins SET gone = 'expired', gone_at = ?2, blocks = '[]', ticked = '[]'
                 WHERE gone IS NULL AND key = ?1 RETURNING id",
            )?
            .query_map(params![key.as_str(), at], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?,
        Some(limit) => tx
            .prepare_cached(
                "UPDATE pins SET gone = 'expired', gone_at = ?2, blocks = '[]', ticked = '[]'
                 WHERE gone IS NULL AND key = ?1
                   AND session IN (
                     SELECT s.session_id FROM incident_sessions s
                     JOIN incident_intake i ON i.seq = s.generation
                     WHERE i.occurred_at <= ?3
                   )
                 RETURNING id",
            )?
            .query_map(params![key.as_str(), at, limit], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?,
    };
    for id in ids {
        out.push(PinsChange::Removed {
            id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    Ok(())
}

/// Rests any shown On-call pin whose triggering alert on `(bridge, subject, scope)` was
/// strictly before a valid `alert.resolved` at `resolved_at`.
pub(in crate::store) fn rest_oncall_resolved(
    tx: &Connection,
    bridge: &BridgeId,
    subject: &Ref,
    scope: &ScopeId,
    resolved_at: i64,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let ids = tx
        .prepare_cached(
            "UPDATE pins SET gone = 'expired', gone_at = ?5, blocks = '[]', ticked = '[]'
             WHERE gone IS NULL AND key LIKE 'oncall.%'
               AND session IN (
                 SELECT s.session_id FROM incident_sessions s
                 JOIN incident_intake i ON i.seq = s.generation
                 WHERE i.bridge_id = ?1 AND i.subject = ?2 AND i.scope = ?3
                   AND i.occurred_at < ?4
               )
             RETURNING id",
        )?
        .query_map(
            params![
                bridge.as_str(),
                subject.as_str(),
                scope.as_str(),
                resolved_at,
                at
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        out.pins.push(PinsChange::Removed {
            id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    Ok(())
}

/// Rests any shown On-call pin belonging to a Splunk bridge that is being removed
/// (`forget_bridge`).
pub(in crate::store) fn rest_oncall_bridge(
    tx: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let ids = tx
        .prepare_cached(
            "UPDATE pins SET gone = 'expired', gone_at = ?2, blocks = '[]', ticked = '[]'
             WHERE gone IS NULL AND key LIKE 'oncall.%'
               AND session IN (
                 SELECT s.session_id FROM incident_sessions s
                 JOIN incident_intake i ON i.seq = s.generation
                 WHERE i.bridge_id = ?1
               )
             RETURNING id",
        )?
        .query_map(params![bridge.as_str(), at], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        out.pins.push(PinsChange::Removed {
            id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    Ok(())
}

/// When the next pin's `until` comes.
pub(in crate::store) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT min(until) FROM pins WHERE gone IS NULL AND until IS NOT NULL")?
        .query_row([], |r| r.get(0))?)
}

/// Pins whose `until` has come leave the page.
pub(in crate::store) fn expire(
    conn: &Connection,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let at = now_ns(now)?;
    let ids = conn
        .prepare_cached(
            "UPDATE pins SET gone = 'expired', gone_at = ?1, blocks = '[]', ticked = '[]'
             WHERE gone IS NULL AND until <= ?1 RETURNING id",
        )?
        .query_map([at], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        out.pins.push(PinsChange::Removed {
            id: PinId::try_from(id.as_str()).map_err(|e| StoreError::decode("pin id", e))?,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
