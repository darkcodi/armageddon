//! Autonomy (plan §4 M4, I1): each kind's level per bridge, its overrides per scope, and the
//! level a proposal gets.
//!
//! - **A kind's level** is *Ask* until the person sets another. *Auto* is reached only through
//!   [`SetAutonomy::check`]'s confirmation; the database refuses it unconfirmed too.
//! - **The level a proposal gets** is its bridge and kind's, unless overrides apply: those of the
//!   kind whose scope the target is in. They are exceptions to the kind's level, and of several
//!   the most cautious wins: *Never* > *Ask* > the longest countdown > *Auto*.
//! - **The target's scopes** are every scope its own bridge reported an event under, by the ref
//!   the kind acts on ([`basis::target`]), from `target_scopes` (one index range a role):
//!
//! | Kind | Target | Its scopes are those of |
//! | --- | --- | --- |
//! | `message.reply` (`in`), `message.react` (`on`) | a message | the event with that id |
//! | `message.send` (`to`), `change.open` (`project`) | a place | the events at it |
//! | `ticket.*` (`ticket`), `change.comment`, `change.approve` (`change`) | a ticket, a change | the events about it, and the event with that id |
//! | `test.echo`, a vendor kind | none | none: the kind's level alone |
//!
//! Each registration starts with no evidence. V20 and earlier did not associate a membership
//! with a registration. Until confirmed by a new report, an old match can only restrict a
//! decision to Ask or Never. A deletion counts for the scope reported on that deletion.
//! A reply to a thread's root takes only the
//! root's scopes, never its replies'.
//!
//! - **A target its payload must name as a ref** (`in`, `to`, `on`, `ticket`, `change`,
//!   `project`) and doesn't is refused at propose and at edit_and_approve
//!   ([`readable_target`]); one stored before is decided as an unknown target, below.
//! - **A target no scope has reported yet** (a quiet channel, a ticket never seen) is in no
//!   scope we know. When the kind has an override, one may be meant for it, so the level is the
//!   more cautious of the kind's and *Ask*: the person decides, and *Never* stays *Never*. With
//!   no override of the kind, there is no exception to miss: the kind's level.
//! - **The limit of what the daemon knows.** A hello declares a scope's label, never the place
//!   it covers, so a target's scopes are those it was found through so far. An override applies
//!   to a target once an event of it is reported under the scope.

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::autonomy::{
    Autonomy, KindLevel, Level, Override, RemoveOverride, SetAutonomy,
};
use armageddon_proto::{ActionKind, BridgeId, Hello, ScopeId, StandardActionKind};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use super::{CallError, checked, countdown, invalid, invalid_all, not_found, ns};
use crate::basis;
use crate::effects::Executed;
use crate::store::{Store, StoreError};

/// Where a target's events carry its ref: as their own id, their subject, or their place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Id,
    Subject,
    Place,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Subject => "subject",
            Self::Place => "place",
        }
    }
}

/// The roles a kind's target is looked up under. Every standard kind is named, so a new one
/// says its own.
pub(super) fn roles(kind: &ActionKind) -> &'static [Role] {
    let Some(standard) = kind.standard() else {
        return &[];
    };
    match standard {
        StandardActionKind::MessageReply | StandardActionKind::MessageReact => &[Role::Id],
        StandardActionKind::MessageSend | StandardActionKind::ChangeOpen => &[Role::Place],
        StandardActionKind::TicketComment
        | StandardActionKind::TicketTransition
        | StandardActionKind::TicketAssign
        | StandardActionKind::ChangeComment
        | StandardActionKind::ChangeApprove => &[Role::Subject, Role::Id],
        StandardActionKind::TestEcho => &[],
    }
}

/// The level a proposal gets, and the override's scope when one decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Decided {
    pub level: Level,
    pub scope: Option<ScopeId>,
}

/// How cautious a level is: *Never* > *Ask* > the longest countdown > *Auto*.
fn caution(level: Level) -> (u8, u32) {
    match level {
        Level::Auto => (0, 0),
        Level::Countdown { seconds } => (1, seconds),
        Level::Ask => (2, 0),
        Level::Never => (3, 0),
    }
}

fn level_columns(level: Level) -> (&'static str, Option<u32>) {
    match level {
        Level::Ask => ("ask", None),
        Level::Countdown { seconds } => ("countdown", Some(seconds)),
        Level::Auto => ("auto", None),
        Level::Never => ("never", None),
    }
}

fn read_level(level: &str, seconds: Option<u32>) -> Result<Level, StoreError> {
    Ok(match (level, seconds) {
        ("ask", None) => Level::Ask,
        ("countdown", Some(seconds)) => Level::Countdown { seconds },
        ("auto", None) => Level::Auto,
        ("never", None) => Level::Never,
        _ => return Err(StoreError::decode("level", level)),
    })
}

/// One indexed lookup per override. A target matching either role on this
/// registration proves that scope. Null means neither role has a match.
pub(super) const OVERRIDES: &str = "SELECT o.scope, o.level, o.seconds,
       (SELECT max(t.proven) FROM target_scopes t
        WHERE t.bridge_id = ?1 AND t.ref = ?3 AND t.role IN (?4, ?5) AND t.scope = o.scope)
     FROM autonomy_overrides o WHERE o.bridge_id = ?1 AND o.kind = ?2 ORDER BY o.scope";

/// Whether the kind (`?1`, `?2`) has any override.
pub(super) const ANY_OVERRIDE: &str =
    "SELECT 1 FROM autonomy_overrides WHERE bridge_id = ?1 AND kind = ?2 LIMIT 1";

/// Whether any scope has reported the target `?2` of bridge `?1` in one of two roles (`?3`,
/// `?4`).
pub(super) const KNOWN: &str = "SELECT 1 FROM target_scopes
     WHERE bridge_id = ?1 AND ref = ?2 AND role IN (?3, ?4) AND proven=1 LIMIT 1";

/// A kind's own level.
pub(super) const KIND_LEVEL: &str =
    "SELECT level, seconds FROM autonomy_levels WHERE bridge_id = ?1 AND kind = ?2";

/// The level `kind` of `bridge` gets with `payload`: the most cautious override its target's
/// scopes take, or else the kind's own.
pub(super) fn level_of(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
) -> Result<Decided, StoreError> {
    let roles = roles(kind);
    let mut decision = Decided {
        level: kind_level(conn, bridge, kind)?,
        scope: None,
    };
    let (Some(first), Some(last)) = (roles.first(), roles.last()) else {
        return Ok(decision);
    };
    let target = basis::target(kind, payload);
    let (current, uncertain) = match &target {
        Some(target) => matching_overrides(conn, bridge, kind, target, *first, *last)?,
        None => (None, None),
    };
    if let Some(best) = current {
        decision = best;
    } else if conn
        .prepare_cached(ANY_OVERRIDE)?
        .exists(params![bridge.as_str(), kind.as_str()])?
    {
        // Until a scope has reported this target on this registration,
        // any exception might apply. Never stays Never.
        let known = match &target {
            Some(target) => conn.prepare_cached(KNOWN)?.exists(params![
                bridge.as_str(),
                target.as_str(),
                first.as_str(),
                last.as_str()
            ])?,
            None => false,
        };
        if !known {
            decision.level = most_cautious(decision.level, Level::Ask);
        }
    }
    // Legacy matches never replace a more cautious decision.
    if let Some(limit) = uncertain
        && caution(limit.level) > caution(decision.level)
    {
        decision = limit;
    }
    Ok(decision)
}

/// Return the most cautious confirmed override and the strongest restriction
/// from uncertain evidence separately.
fn matching_overrides(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    target: &armageddon_proto::Ref,
    first: Role,
    last: Role,
) -> Result<(Option<Decided>, Option<Decided>), StoreError> {
    let mut stmt = conn.prepare_cached(OVERRIDES)?;
    let mut rows = stmt.query(params![
        bridge.as_str(),
        kind.as_str(),
        target.as_str(),
        first.as_str(),
        last.as_str()
    ])?;
    let mut current: Option<Decided> = None;
    let mut uncertain: Option<Decided> = None;
    while let Some(row) = rows.next()? {
        let Some(proven) = row.get::<_, Option<bool>>(3)? else {
            continue;
        };
        let level = read_level(&row.get::<_, String>(1)?, row.get(2)?)?;
        let (best, level) = if proven {
            (&mut current, level)
        } else {
            (&mut uncertain, most_cautious(level, Level::Ask))
        };
        if best
            .as_ref()
            .is_none_or(|m| caution(level) > caution(m.level))
        {
            *best = Some(Decided {
                level,
                scope: Some(checked("scope", row.get(0)?)?),
            });
        }
    }
    Ok((current, uncertain))
}

/// `invalid_params` at `payload.<field>` when a kind that acts on something names it in a form
/// that isn't a ref: its level couldn't be decided from its scopes, so it is never made. What
/// the daemon's payload check said doesn't matter here.
pub(super) fn readable_target(kind: &ActionKind, payload: &Value) -> Result<(), CallError> {
    match basis::target_field(kind) {
        Some(field) if basis::target(kind, payload).is_none() => Err(invalid(
            &format!("payload.{field}"),
            format!("{kind} needs a ref in {field}"),
        )),
        _ => Ok(()),
    }
}

/// The more cautious of two levels.
fn most_cautious(a: Level, b: Level) -> Level {
    if caution(b) > caution(a) { b } else { a }
}

/// The kind's own level, *Ask* with no row.
fn kind_level(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
) -> Result<Level, StoreError> {
    let row: Option<(String, Option<u32>)> = conn
        .prepare_cached(KIND_LEVEL)?
        .query_row(params![bridge.as_str(), kind.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    match row {
        Some((level, seconds)) => read_level(&level, seconds),
        None => Ok(Level::Ask),
    }
}

/// The refusal of a proposal at *Never*, in words the daemon passes on: it names the scope when
/// an override made it so, so an agent knows it is the place and not the kind.
pub(super) fn never(conn: &Connection, bridge: &BridgeId, decided: &Decided) -> CallError {
    let Some(scope) = &decided.scope else {
        return invalid("kind", "The person set this kind to Never");
    };
    let label = conn
        .prepare_cached("SELECT label FROM scopes WHERE bridge_id = ?1 AND scope = ?2")
        .and_then(|mut stmt| {
            stmt.query_row(params![bridge.as_str(), scope.as_str()], |row| {
                row.get::<_, String>(0)
            })
            .optional()
        });
    match label {
        Ok(label) => {
            let place = label.unwrap_or_else(|| scope.as_str().to_owned());
            invalid(
                "kind",
                format!("The person set this kind to Never in {place}"),
            )
        }
        Err(error) => error.into(),
    }
}

/// The hello `bridge` last said, if it is registered, not being removed, and has said one.
fn hello(conn: &Connection, bridge: &BridgeId) -> Result<Option<Hello>, StoreError> {
    let text: Option<String> = conn
        .prepare_cached(
            "SELECT h.hello FROM bridges b JOIN hellos h USING (bridge_id)
             WHERE b.bridge_id = ?1 AND b.removing = 0",
        )?
        .query_row([bridge.as_str()], |row| row.get(0))
        .optional()?;
    text.map(|t| serde_json::from_str(&t).map_err(|e| StoreError::decode("hello", e)))
        .transpose()
}

/// The kinds a hello lists in Settings → Autonomy: every one it declares but `test.echo`.
fn listed(hello: &Hello) -> impl Iterator<Item = &ActionKind> {
    hello
        .action_kinds
        .iter()
        .map(|d| &d.kind)
        .filter(|k| k.standard() != Some(StandardActionKind::TestEcho))
}

/// `autonomy.get`: each registered bridge not being removed, in the order they were added, each
/// kind of its latest hello in the hello's order, `test.echo` left out; then the overrides of
/// those kinds, in the same order, by scope.
fn read(conn: &Connection) -> Result<Autonomy, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT b.bridge_id, h.hello FROM bridges b JOIN hellos h USING (bridge_id)
         WHERE b.removing = 0 ORDER BY b.created_at, b.bridge_id",
    )?;
    let bridges = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut autonomy = Autonomy::default();
    for (bridge, hello) in bridges {
        let bridge: BridgeId = checked("bridge id", bridge)?;
        let hello: Hello =
            serde_json::from_str(&hello).map_err(|e| StoreError::decode("hello", e))?;
        let mut overrides = Vec::new();
        for kind in listed(&hello) {
            autonomy.kinds.push(KindLevel {
                bridge: bridge.clone(),
                kind: kind.clone(),
                level: kind_level(conn, &bridge, kind)?,
            });
            let mut stmt = conn.prepare_cached(
                "SELECT scope, level, seconds FROM autonomy_overrides
                 WHERE bridge_id = ?1 AND kind = ?2 ORDER BY scope",
            )?;
            let mut rows = stmt.query(params![bridge.as_str(), kind.as_str()])?;
            while let Some(row) = rows.next()? {
                overrides.push(Override {
                    bridge: bridge.clone(),
                    kind: kind.clone(),
                    scope: checked("scope", row.get(0)?)?,
                    level: read_level(&row.get::<_, String>(1)?, row.get(2)?)?,
                });
            }
        }
        autonomy.overrides.extend(overrides);
    }
    Ok(autonomy)
}

impl Store {
    /// `autonomy.get`.
    pub fn autonomy(&self) -> Result<Autonomy, StoreError> {
        read(&self.conn)
    }

    /// `autonomy.set`: a kind's level, or with `scope` an override's. Answers the whole
    /// [`Autonomy`], and withdraws each countdown the levels started that its kind and scope no
    /// longer allow ([`countdown::recheck`]): `changed` names them.
    ///
    /// - What [`SetAutonomy::check`] refuses is `invalid_params` at its path.
    /// - A bridge not registered, or being removed, is `not_found`.
    /// - A kind its latest hello doesn't declare, or `test.echo`, is `invalid_params` at `kind`;
    ///   a scope it doesn't declare, at `scope`.
    pub fn set_autonomy(
        &mut self,
        params: &SetAutonomy,
        now: jiff::Timestamp,
    ) -> Result<(Autonomy, Executed), CallError> {
        params.check().map_err(|p| invalid_all(vec![p]))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hello = hello(&tx, &params.bridge)?
            .ok_or_else(|| not_found(format!("no bridge {}", params.bridge)))?;
        if !listed(&hello).any(|k| *k == params.kind) {
            return Err(invalid_all(vec![Problem::new(
                "kind",
                format!(
                    "{} declares no {} with a level of its own",
                    params.bridge, params.kind
                ),
            )]));
        }
        let at = ns(now.into())?;
        let (level, seconds) = level_columns(params.level);
        match &params.scope {
            None => {
                tx.prepare_cached(
                    "INSERT INTO autonomy_levels (bridge_id, kind, level, seconds, confirmed, set_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (bridge_id, kind) DO UPDATE SET level = excluded.level,
                       seconds = excluded.seconds, confirmed = excluded.confirmed,
                       set_at = excluded.set_at",
                )?
                .execute(params![
                    params.bridge.as_str(),
                    params.kind.as_str(),
                    level,
                    seconds,
                    params.confirmed,
                    at
                ])?;
            }
            Some(scope) => {
                let declared = tx
                    .prepare_cached("SELECT 1 FROM scopes WHERE bridge_id = ?1 AND scope = ?2")?
                    .exists(params![params.bridge.as_str(), scope.as_str()])?;
                if !declared {
                    return Err(invalid(
                        "scope",
                        format!("{} declares no scope {scope}", params.bridge),
                    ));
                }
                tx.prepare_cached(
                    "INSERT INTO autonomy_overrides
                       (bridge_id, kind, scope, level, seconds, confirmed, set_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (bridge_id, kind, scope) DO UPDATE SET level = excluded.level,
                       seconds = excluded.seconds, confirmed = excluded.confirmed,
                       set_at = excluded.set_at",
                )?
                .execute(params![
                    params.bridge.as_str(),
                    params.kind.as_str(),
                    scope.as_str(),
                    level,
                    seconds,
                    params.confirmed,
                    at
                ])?;
            }
        }
        let mut out = Executed::default();
        countdown::recheck(&tx, &params.bridge, &params.kind, now, &mut out)?;
        let autonomy = read(&tx)?;
        tx.commit()?;
        Ok((autonomy, out))
    }

    /// `autonomy.remove_override`: the kind in that scope follows the kind's level again.
    /// Answers the whole [`Autonomy`] and withdraws as [`Store::set_autonomy`] does; an override
    /// that isn't there is `not_found`.
    pub fn remove_override(
        &mut self,
        params: &RemoveOverride,
        now: jiff::Timestamp,
    ) -> Result<(Autonomy, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx
            .prepare_cached(
                "DELETE FROM autonomy_overrides WHERE bridge_id = ?1 AND kind = ?2 AND scope = ?3",
            )?
            .execute(params![
                params.bridge.as_str(),
                params.kind.as_str(),
                params.scope.as_str()
            ])?;
        if removed == 0 {
            return Err(not_found(format!(
                "no override of {} in {} on {}",
                params.kind, params.scope, params.bridge
            )));
        }
        let mut out = Executed::default();
        countdown::recheck(&tx, &params.bridge, &params.kind, now, &mut out)?;
        let autonomy = read(&tx)?;
        tx.commit()?;
        Ok((autonomy, out))
    }
}
