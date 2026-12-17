//! Sources falling behind, as Activity tells it ("Splunk is stale · Still stale", then
//! "Recovered"; "GitLab was rate-limited · 35 min · Recovered").
//!
//! A **lapse** is one episode of one source being behind (DESIGN, Source health):
//! - a **scope** of a bridge, stale or failing: core's own, worked out by
//!   [`coverage::health`](crate::coverage::health) as the Inbox's `behind` and `status` work it
//!   out, whenever it can change: a scan report stored, a hello, the bridge turned on or off, and
//!   the time a fresh scope goes stale by time alone (`scopes.stale_at`, in `next_wake`);
//! - the **bridge itself**, degraded or failed, as the daemon says ([`Store::bridge_behind`]).
//!
//! Its `lag` is the worst so far: stale then failing is one failing lapse, degraded then failed
//! one failed lapse. It ends when its source is fresh again, or, `unwatched`, when its source
//! stops being watched: its bridge turned off or removed, or its scope dropped by a hello. A
//! source that recovered and is behind again within [`FLAP_NS`] of the end is the same lapse,
//! reopened, so a flapping source is one line; a lapse that ended unwatched is never reopened.
//! A lapse never begins before its source was watched: its scope's declaration, or the
//! person's last turn-on of its bridge (`bridges.watched_since`).
//!
//! Each lapse has one Activity row, type `source`, appended when it opens; the item is read from
//! the lapse as it now stands. [`Executed::activity`] names it whenever it changes: opened,
//! worse, ended, reopened.

use armageddon_proto::local_api::ActivityId;
use armageddon_proto::local_api::ScopeHealth;
use armageddon_proto::local_api::activity::{Happened, Lag};
use armageddon_proto::{BridgeId, ScopeId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::report::{self, Declared, Place};
use super::scans::saturating_ns;
use super::time::from_ns;
use super::{Store, StoreError, now_ns};
use crate::effects::Executed;

/// A source behind again within this of its lapse's end, 2 minutes, is the same lapse.
pub const FLAP_NS: i64 = 2 * 60 * 1_000_000_000;

/// Why a bridge itself is behind, as the daemon tells it from the bridge's runtime state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeLag {
    Degraded,
    Failed,
}

impl From<BridgeLag> for Lag {
    fn from(lag: BridgeLag) -> Self {
        match lag {
            BridgeLag::Degraded => Lag::Degraded,
            BridgeLag::Failed => Lag::Failed,
        }
    }
}

/// A source's latest lapse: the open one, if any is.
pub(super) const LATEST: &str =
    "SELECT seq, activity_id, lag, from_at, until, unwatched FROM lapses
     WHERE bridge_id = ?1 AND scope IS ?2 ORDER BY seq DESC LIMIT 1";

/// A bridge's open lapses, its own and its scopes'.
pub(super) const OPEN_OF_BRIDGE: &str =
    "SELECT seq, activity_id, from_at FROM lapses WHERE bridge_id = ?1 AND until IS NULL";

/// The lapse an Activity item tells.
pub(super) const OF_ITEM: &str =
    "SELECT bridge_id, scope, lag, from_at, until, unwatched FROM lapses WHERE activity_id = ?1";

/// The scopes whose time to go stale has come, earliest first.
pub(super) const DUE: &str =
    "SELECT bridge_id, scope FROM scopes WHERE stale_at <= ?1 ORDER BY stale_at, bridge_id, scope";

/// The earliest time a scope goes stale.
pub(super) const NEXT: &str = "SELECT min(stale_at) FROM scopes WHERE stale_at IS NOT NULL";

/// A scope's watch: its interval and when it was declared, if its bridge is registered,
/// enabled and not being removed, and the bridge's hello declares it.
pub(super) const WATCHED: &str = "SELECT s.interval_seconds, s.declared_at, b.watched_since
     FROM scopes s
     JOIN bridges b ON b.bridge_id = s.bridge_id
     WHERE s.bridge_id = ?1 AND s.scope = ?2 AND b.enabled = 1 AND b.removing = 0";

fn lag_str(lag: Lag) -> &'static str {
    match lag {
        Lag::Degraded => "degraded",
        Lag::Stale => "stale",
        Lag::Failing => "failing",
        Lag::Failed => "failed",
    }
}

fn lag_of(text: &str) -> Result<Lag, StoreError> {
    Ok(match text {
        "degraded" => Lag::Degraded,
        "stale" => Lag::Stale,
        "failing" => Lag::Failing,
        "failed" => Lag::Failed,
        other => return Err(StoreError::decode("lag", other)),
    })
}

/// The worse of two lags of one source: failing over stale, failed over degraded.
fn worse(a: Lag, b: Lag) -> Lag {
    let rank = |lag: Lag| match lag {
        Lag::Degraded | Lag::Stale => 0,
        Lag::Failing | Lag::Failed => 1,
    };
    if rank(b) > rank(a) { b } else { a }
}

fn activity_id(text: String) -> Result<ActivityId, StoreError> {
    ActivityId::try_from(text).map_err(|e| StoreError::decode("activity id", e))
}

struct Latest {
    seq: i64,
    activity: ActivityId,
    lag: Lag,
    from: i64,
    until: Option<i64>,
    unwatched: bool,
}

fn latest(
    conn: &Connection,
    bridge: &BridgeId,
    scope: Option<&str>,
) -> Result<Option<Latest>, StoreError> {
    let row: Option<(i64, String, String, i64, Option<i64>, bool)> = conn
        .prepare_cached(LATEST)?
        .query_row(params![bridge.as_str(), scope], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .optional()?;
    row.map(|(seq, activity, lag, from, until, unwatched)| {
        Ok(Latest {
            seq,
            activity: activity_id(activity)?,
            lag: lag_of(&lag)?,
            from,
            until,
            unwatched,
        })
    })
    .transpose()
}

struct Behind {
    lag: Lag,
    from: i64,
    watched_from: i64,
}

/// Keep the worst lag of the open lapse, reopen a recent recovery within the same watch,
/// or start a new lapse with its own Activity row. A turn-off can follow a recovery, so
/// even a lapse that ended without the `unwatched` flag can belong to an earlier watch.
fn open(
    conn: &Connection,
    bridge: &BridgeId,
    scope: Option<&str>,
    behind: Behind,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let Behind {
        lag,
        from,
        watched_from,
    } = behind;
    match latest(conn, bridge, scope)? {
        Some(open) if open.until.is_none() => {
            let lag = worse(open.lag, lag);
            if lag != open.lag {
                conn.prepare_cached("UPDATE lapses SET lag = ?2 WHERE seq = ?1")?
                    .execute(params![open.seq, lag_str(lag)])?;
                out.activity.push(open.activity);
            }
        }
        Some(ended)
            if !ended.unwatched
                && ended.from >= watched_from
                && ended
                    .until
                    .is_some_and(|until| from <= until.saturating_add(FLAP_NS)) =>
        {
            conn.prepare_cached("UPDATE lapses SET until = NULL, lag = ?2 WHERE seq = ?1")?
                .execute(params![ended.seq, lag_str(worse(ended.lag, lag))])?;
            out.activity.push(ended.activity);
        }
        _ => {
            let id = crate::ids::activity_id(now)?;
            conn.prepare_cached("INSERT INTO activity (id, at, type) VALUES (?1, ?2, 'source')")?
                .execute(params![id.as_str(), now_ns(now)?])?;
            conn.prepare_cached(
                "INSERT INTO lapses (activity_id, bridge_id, scope, lag, from_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                id.as_str(),
                bridge.as_str(),
                scope,
                lag_str(lag),
                from
            ])?;
            out.activity.push(id);
        }
    }
    Ok(())
}

/// The source's open lapse ends at `now` (never before it began): recovered, or `unwatched`.
fn close(
    conn: &Connection,
    bridge: &BridgeId,
    scope: Option<&str>,
    unwatched: bool,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if let Some(open) = latest(conn, bridge, scope)?
        && open.until.is_none()
    {
        conn.prepare_cached("UPDATE lapses SET until = ?2, unwatched = ?3 WHERE seq = ?1")?
            .execute(params![open.seq, now_ns(now)?.max(open.from), unwatched])?;
        out.activity.push(open.activity);
    }
    Ok(())
}

fn set_stale_at(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &str,
    at: Option<i64>,
) -> Result<(), StoreError> {
    conn.prepare_cached("UPDATE scopes SET stale_at = ?3 WHERE bridge_id = ?1 AND scope = ?2")?
        .execute(params![bridge.as_str(), scope, at])?;
    Ok(())
}

/// The scope's health at `now`, kept: its lapse opened, worse or ended, and its time to go
/// stale by time alone set when it is fresh and cleared otherwise. A scope not watched ends its
/// lapse, `unwatched`.
pub(super) fn sync_scope(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &str,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let watched: Option<Declared> = conn
        .prepare_cached(WATCHED)?
        .query_row(params![bridge.as_str(), scope], |row| {
            Ok(Declared {
                interval_seconds: row.get(0)?,
                declared_at: row.get(1)?,
                watched_since: row.get(2)?,
            })
        })
        .optional()?;
    let Some(declared) = watched else {
        set_stale_at(conn, bridge, scope, None)?;
        return close(conn, bridge, Some(scope), true, now, out);
    };
    let watched_from = declared.declared_at.max(declared.watched_since);
    let place = Place {
        scope: ScopeId::try_from(scope).map_err(|e| StoreError::decode("scope", e))?,
        declared: Some(declared),
    };
    let found = report::summary(conn, bridge, &place, now_ns(now)?)?;
    match found.summary.health {
        ScopeHealth::Fresh | ScopeHealth::Archived => {
            set_stale_at(conn, bridge, scope, found.stale_at.map(saturating_ns))?;
            close(conn, bridge, Some(scope), false, now, out)
        }
        ScopeHealth::Stale { since } => {
            set_stale_at(conn, bridge, scope, None)?;
            open(
                conn,
                bridge,
                Some(scope),
                Behind {
                    lag: Lag::Stale,
                    from: saturating_ns(since),
                    watched_from,
                },
                now,
                out,
            )
        }
        ScopeHealth::Broken => {
            set_stale_at(conn, bridge, scope, None)?;
            let since = report::failing_since(conn, bridge, scope)?.max(watched_from);
            open(
                conn,
                bridge,
                Some(scope),
                Behind {
                    lag: Lag::Failing,
                    from: since,
                    watched_from,
                },
                now,
                out,
            )
        }
    }
}

/// Each scope the bridge's hello declares, synced.
pub(super) fn sync_bridge(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let scopes: Vec<String> = conn
        .prepare_cached("SELECT scope FROM scopes WHERE bridge_id = ?1 ORDER BY scope")?
        .query_map([bridge.as_str()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for scope in scopes {
        sync_scope(conn, bridge, &scope, now, out)?;
    }
    Ok(())
}

/// The person turned the bridge on: each scope its hello declares, synced, each in a savepoint
/// of its own. One whose lapse can't be read ([`StoreError::Decode`]) is left as it was and
/// named in [`Executed::unread`], so a damaged Activity row never keeps a bridge off; any other
/// error fails the turn-on.
pub(super) fn turned_on(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let scopes: Vec<String> = conn
        .prepare_cached("SELECT scope FROM scopes WHERE bridge_id = ?1 ORDER BY scope")?
        .query_map([bridge.as_str()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for scope in scopes {
        conn.execute_batch("SAVEPOINT turned_on")?;
        let before = out.activity.len();
        match sync_scope(conn, bridge, &scope, now, out) {
            Ok(()) => conn.execute_batch("RELEASE turned_on")?,
            Err(e @ StoreError::Decode { .. }) => {
                conn.execute_batch("ROLLBACK TO turned_on; RELEASE turned_on")?;
                out.activity.truncate(before);
                out.unread.push(format!("lapses: {bridge}/{scope}: {e}"));
            }
            Err(e) => {
                conn.execute_batch("ROLLBACK TO turned_on; RELEASE turned_on")?;
                return Err(e);
            }
        }
    }
    Ok(())
}

/// The bridge stopped being watched: each of its open lapses, its own and its scopes', ends
/// `unwatched`, and none of its scopes goes stale by time.
pub(super) fn close_bridge(
    conn: &Connection,
    bridge: &BridgeId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let open: Vec<(i64, String, i64)> = conn
        .prepare_cached(OPEN_OF_BRIDGE)?
        .query_map([bridge.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let now_at = now_ns(now)?;
    for (seq, activity, from) in open {
        conn.prepare_cached("UPDATE lapses SET until = ?2, unwatched = 1 WHERE seq = ?1")?
            .execute(params![seq, now_at.max(from)])?;
        out.activity.push(activity_id(activity)?);
    }
    conn.prepare_cached("UPDATE scopes SET stale_at = NULL WHERE bridge_id = ?1")?
        .execute([bridge.as_str()])?;
    Ok(())
}

/// The scope dropped by the bridge's hello: its lapse ends, `unwatched`.
pub(super) fn dropped(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &str,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    close(conn, bridge, Some(scope), true, now, out)
}

/// Each scope whose time to go stale has come, synced: its stale lapse opens.
pub(super) fn due(
    conn: &Connection,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let due: Vec<(String, String)> = conn
        .prepare_cached(DUE)?
        .query_map([now_ns(now)?], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (bridge, scope) in due {
        let bridge = BridgeId::try_from(bridge).map_err(|e| StoreError::decode("bridge id", e))?;
        sync_scope(conn, &bridge, &scope, now, out)?;
    }
    Ok(())
}

/// When the next scope goes stale by time alone.
pub(super) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn.prepare_cached(NEXT)?.query_row([], |row| row.get(0))?)
}

/// The `source` item of Activity row `activity`, as its lapse now stands.
pub(super) fn item(conn: &Connection, activity: &ActivityId) -> Result<Happened, StoreError> {
    let (bridge, scope, lag, from, until, unwatched): (
        String,
        Option<String>,
        String,
        i64,
        Option<i64>,
        bool,
    ) = conn
        .prepare_cached(OF_ITEM)?
        .query_row([activity.as_str()], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .optional()?
        .ok_or_else(|| StoreError::decode("activity", "a source item with no lapse"))?;
    Ok(Happened::Source {
        bridge: BridgeId::try_from(bridge).map_err(|e| StoreError::decode("bridge id", e))?,
        scope: scope
            .map(ScopeId::try_from)
            .transpose()
            .map_err(|e| StoreError::decode("scope", e))?,
        lag: lag_of(&lag)?,
        from: from_ns(from),
        until: until.map(from_ns),
        unwatched,
    })
}

impl Store {
    /// The daemon's word on a bridge itself: behind with `lag` since `since` (never after
    /// `now`, nor before the person last turned the bridge on), or, `None`, not behind.
    /// The daemon calls it when the bridge's runtime state
    /// enters a behind state, moves between two, or leaves one, and on the bridge's first
    /// settled state after the daemon starts, so a lapse left open when it stopped ends, or
    /// carries on, then. A bridge that isn't registered, is turned off or is being removed
    /// isn't watched: nothing changes. `None` with no lapse open changes nothing either.
    pub fn bridge_behind(
        &mut self,
        bridge: &BridgeId,
        lag: Option<BridgeLag>,
        since: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let watched: Option<i64> = tx
            .prepare_cached(
                "SELECT watched_since FROM bridges
                 WHERE bridge_id = ?1 AND enabled = 1 AND removing = 0",
            )?
            .query_row([bridge.as_str()], |row| row.get(0))
            .optional()?;
        if let Some(watched_since) = watched {
            match lag {
                Some(lag) => {
                    let now_at = now_ns(now)?;
                    let from = now_ns(since)?.max(watched_since).min(now_at);
                    open(
                        &tx,
                        bridge,
                        None,
                        Behind {
                            lag: lag.into(),
                            from,
                            watched_from: watched_since,
                        },
                        now,
                        &mut out,
                    )?;
                }
                None => close(&tx, bridge, None, false, now, &mut out)?,
            }
        }
        tx.commit()?;
        Ok(out)
    }
}
