//! Autonomy (plan §4 M4, I1): each kind's level per bridge, its overrides per scope, and the
//! level a proposal gets.
//!
//! - **A kind's level** is *Ask* until the person sets another. *Auto* is reached only through
//!   confirmation. [`ApplyAutonomy::check_against`] also checks whether removing a rule
//!   could expose *Auto* in the current snapshot.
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
//! - **An Investigator post** has one additional source of proof on a quiet Slack
//!   channel. The saved route explicitly binds a channel ref to its declared
//!   `channel:<id>` scope on the same registration and account. This exact
//!   scope participates from publication through dispatch, alongside observed
//!   matches. Losing the binding invalidates the post. Other proposals never
//!   inherit the route as evidence.

use std::collections::BTreeMap;

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::autonomy::{
    AppliedAutonomy, ApplyAutonomy, ApplyError, Autonomy, AutonomyChange, AutonomyRevision,
    KindLevel, Level, Override, RemoveOverride, RequestKindLevel, RequestLevel, SetAutonomy,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::{
    ActionKind, BridgeId, Hello, RequestKind, ScopeId, StandardActionKind, StandardRequestKind,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use super::{CallError, checked, countdown, invalid, invalid_all, not_found, ns};
use crate::basis;
use crate::effects::Executed;
use crate::store::rules::RuleHit;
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

/// The level a proposal gets, the override's scope when one decided it, and the `ask` rule
/// that held it at *Ask* when it would otherwise have counted down or gone on its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Decided {
    pub level: Level,
    pub scope: Option<ScopeId>,
    pub held: Option<RuleHit>,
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

fn request_level_column(level: RequestLevel) -> &'static str {
    match level {
        RequestLevel::Auto => "auto",
        RequestLevel::Ask => "ask",
        RequestLevel::Never => "never",
    }
}

fn read_request_level(level: &str) -> Result<RequestLevel, StoreError> {
    Ok(match level {
        "auto" => RequestLevel::Auto,
        "ask" => RequestLevel::Ask,
        "never" => RequestLevel::Never,
        _ => return Err(StoreError::decode("request level", level)),
    })
}

const REQUEST_LEVEL: &str =
    "SELECT level FROM autonomy_request_levels WHERE bridge_id = ?1 AND kind = ?2";

fn request_level(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &RequestKind,
) -> Result<RequestLevel, StoreError> {
    let row: Option<String> = conn
        .prepare_cached(REQUEST_LEVEL)?
        .query_row(params![bridge.as_str(), kind.as_str()], |row| row.get(0))
        .optional()?;
    match row {
        Some(level) => read_request_level(&level),
        None => Ok(RequestLevel::Auto),
    }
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
    scoped_level(conn, bridge, kind, payload, None)
}

/// The level from autonomy alone, without your rules: what V21's repair of V20's countdowns
/// decides by, before rules existed.
pub(super) fn policy_level(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
) -> Result<Decided, StoreError> {
    decide(conn, bridge, kind, payload, None, false)
}

/// A saved incident route explicitly binds its Slack channel to a declared
/// scope even before the first message. Preserve stricter observed matches.
pub(super) fn scoped_level(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
    exact: Option<&ScopeId>,
) -> Result<Decided, StoreError> {
    decide(conn, bridge, kind, payload, exact, true)
}

/// The level, and with `rules` your `ask` rules' cap.
fn decide(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
    exact: Option<&ScopeId>,
    rules: bool,
) -> Result<Decided, StoreError> {
    let roles = roles(kind);
    let mut decision = Decided {
        level: kind_level(conn, bridge, kind)?,
        scope: None,
        held: None,
    };
    let (Some(first), Some(last)) = (roles.first(), roles.last()) else {
        return Ok(decision);
    };
    let target = basis::target(kind, payload);
    let (current, uncertain) = match &target {
        Some(target) => matching_overrides(conn, bridge, kind, target, *first, *last, exact)?,
        None => (None, None),
    };
    if let Some(best) = current {
        decision = best;
    } else if exact.is_none()
        && conn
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
    // Your `ask` rule holds what would otherwise count down or go on its own.
    if rules
        && caution(decision.level) < caution(Level::Ask)
        && let Some(target) = &target
        && let Some(rule) = asked(conn, bridge, kind, target, *first, *last, exact)?
    {
        decision.level = Level::Ask;
        decision.held = Some(rule);
    }
    Ok(decision)
}

/// Whether the target `?2` of bridge `?1` was reported in one of two roles (`?3`, `?4`) under
/// scope `?5`, proven or not.
const IN_SCOPE: &str = "SELECT 1 FROM target_scopes
     WHERE bridge_id = ?1 AND ref = ?2 AND role IN (?3, ?4) AND scope = ?5 LIMIT 1";

/// The first `ask` rule on `kind` of `bridge` whose scope `target` is in: the exact scope given,
/// one it was reported under, or any while no scope has reported it, as an override would be.
fn asked(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    target: &armageddon_proto::Ref,
    first: Role,
    last: Role,
    exact: Option<&ScopeId>,
) -> Result<Option<RuleHit>, StoreError> {
    let rules = crate::store::rules::asking(conn, bridge, kind)?;
    if rules.is_empty() {
        return Ok(None);
    }
    let unknown = exact.is_none()
        && !conn.prepare_cached(KNOWN)?.exists(params![
            bridge.as_str(),
            target.as_str(),
            first.as_str(),
            last.as_str()
        ])?;
    for (rule, scope) in rules {
        if unknown
            || exact.is_some_and(|e| e.as_str() == scope)
            || conn.prepare_cached(IN_SCOPE)?.exists(params![
                bridge.as_str(),
                target.as_str(),
                first.as_str(),
                last.as_str(),
                scope
            ])?
        {
            return Ok(Some(rule));
        }
    }
    Ok(None)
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
    exact: Option<&ScopeId>,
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
        let scope: String = row.get(0)?;
        let Some(proven) = (exact.is_some_and(|v| v.as_str() == scope))
            .then_some(true)
            .or(row.get::<_, Option<bool>>(3)?)
        else {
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
                held: None,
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

/// The request kinds a hello lists in Settings → Autonomy: every one it declares except
/// `test.ping` and `scan`.
fn listed_requests(hello: &Hello) -> impl Iterator<Item = &RequestKind> {
    hello.request_kinds.iter().map(|d| &d.kind).filter(|k| {
        !matches!(
            k.standard(),
            Some(StandardRequestKind::TestPing | StandardRequestKind::Scan)
        )
    })
}

/// The daemon's own kinds `bridge` has a level for.
/// No hello declares them (SPEC §15.2).
fn local_kinds(_conn: &Connection, _bridge: &BridgeId) -> Result<Vec<ActionKind>, StoreError> {
    Ok(Vec::new())
}

pub(super) const REVISION: &str =
    "SELECT hex(prefix) || '-' || counter FROM autonomy_revision WHERE singleton=1";

pub(in crate::store) fn revision(conn: &Connection) -> Result<AutonomyRevision, StoreError> {
    checked(
        "autonomy revision",
        conn.prepare_cached(REVISION)?
            .query_row([], |row| row.get(0))?,
    )
}

/// `autonomy.get`: each registered bridge not being removed, in the order they were added, each
/// kind of its latest hello in the hello's order, `test.echo` left out; then the overrides of
/// those kinds, in the same order, by scope.
/// The review covers an exact rule only. The current registration can never
/// inherit an old reminder after deletion and re-addition.
const PREVIOUS: &str = "SELECT level, seconds FROM autonomy_review
    WHERE bridge_id=?1 AND kind=?2 AND scope=?3 AND pending=1";

fn previous(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    scope: &str,
) -> Result<Option<Level>, StoreError> {
    let row: Option<(String, Option<u32>)> = conn
        .prepare_cached(PREVIOUS)?
        .query_row(params![bridge.as_str(), kind.as_str(), scope], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    row.map(|(level, seconds)| read_level(&level, seconds))
        .transpose()
}

/// Never drop active rules. The added optional hints yield first on a large
/// snapshot, and remain on disk for later reads as decisions are made.
fn fit_review(snapshot: &mut AppliedAutonomy, budget: usize) {
    use armageddon_proto::local_api::bounds::json_len;
    if !snapshot.kinds.iter().any(|k| k.previous_level.is_some())
        && !snapshot
            .overrides
            .iter()
            .any(|o| o.previous_level.is_some())
    {
        return;
    }
    let mut excess = json_len(snapshot).saturating_sub(budget);
    for hint in snapshot
        .overrides
        .iter_mut()
        .map(|o| &mut o.previous_level)
        .chain(snapshot.kinds.iter_mut().map(|k| &mut k.previous_level))
        .rev()
    {
        if excess == 0 {
            break;
        }
        if let Some(previous) = hint.take() {
            excess = excess.saturating_sub(r#","previous_level":"#.len() + json_len(&previous));
        }
    }
}

fn read(conn: &Connection) -> Result<AppliedAutonomy, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT b.bridge_id, h.hello FROM bridges b JOIN hellos h USING (bridge_id)
         WHERE b.removing = 0 ORDER BY b.created_at, b.bridge_id",
    )?;
    let bridges = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut autonomy = AppliedAutonomy {
        revision: revision(conn)?,
        kinds: Vec::new(),
        overrides: Vec::new(),
        requests: Vec::new(),
    };
    for (bridge, hello) in bridges {
        let bridge: BridgeId = checked("bridge id", bridge)?;
        let hello: Hello =
            serde_json::from_str(&hello).map_err(|e| StoreError::decode("hello", e))?;
        let mut overrides = Vec::new();
        let kinds: Vec<ActionKind> = listed(&hello)
            .cloned()
            .chain(local_kinds(conn, &bridge)?)
            .collect();
        for kind in &kinds {
            autonomy.kinds.push(KindLevel {
                bridge: bridge.clone(),
                kind: kind.clone(),
                level: kind_level(conn, &bridge, kind)?,
                previous_level: previous(conn, &bridge, kind, "")?,
            });
            let mut stmt = conn.prepare_cached(
                "SELECT scope, level, seconds FROM autonomy_overrides
                 WHERE bridge_id = ?1 AND kind = ?2 ORDER BY scope",
            )?;
            let mut rows = stmt.query(params![bridge.as_str(), kind.as_str()])?;
            while let Some(row) = rows.next()? {
                let scope: String = row.get(0)?;
                overrides.push(Override {
                    bridge: bridge.clone(),
                    kind: kind.clone(),
                    previous_level: previous(conn, &bridge, kind, &scope)?,
                    scope: checked("scope", scope)?,
                    level: read_level(&row.get::<_, String>(1)?, row.get(2)?)?,
                });
            }
        }
        autonomy.overrides.extend(overrides);
        for kind in listed_requests(&hello) {
            autonomy.requests.push(RequestKindLevel {
                bridge: bridge.clone(),
                kind: kind.clone(),
                level: request_level(conn, &bridge, kind)?,
            });
        }
    }
    fit_review(
        &mut autonomy,
        armageddon_proto::local_api::bounds::MAX_PAGE_BYTES,
    );
    Ok(autonomy)
}

impl Store {
    /// `autonomy.get`. Pin the registration, rules and revision to one snapshot.
    pub fn autonomy(&self) -> Result<Autonomy, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let snapshot = read(&tx)?;
        tx.commit()?;
        Ok(snapshot.into())
    }

    /// Explicit per-(bridge, request kind) autonomy levels for non-removing bridges.
    /// Absent entries default to [`RequestLevel::Auto`].
    pub fn request_autonomy(
        &self,
    ) -> Result<BTreeMap<(BridgeId, RequestKind), RequestLevel>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT r.bridge_id, r.kind, r.level
             FROM autonomy_request_levels r
             JOIN bridges b USING (bridge_id)
             WHERE b.removing = 0",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let bridge: BridgeId = checked("bridge id", row.get(0)?)?;
            let kind: RequestKind = checked("request kind", row.get(1)?)?;
            let level = read_request_level(&row.get::<_, String>(2)?)?;
            out.insert((bridge, kind), level);
        }
        Ok(out)
    }

    /// Apply exactly the choice confirmed against the current snapshot.
    /// Acquire the writer before reading even the revision. The returned
    /// revision, levels and countdown changes all belong to this commit.
    pub fn apply_autonomy(
        &mut self,
        params: &ApplyAutonomy,
        now: jiff::Timestamp,
    ) -> Result<(AppliedAutonomy, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read(&tx)?.into();
        params
            .check_against(&current)
            .map_err(|error| match error {
                ApplyError::Conflict => CallError::Refused(ApiError::new(
                    ApiErrorCode::Conflict,
                    "Autonomy settings changed. Review them again.",
                )),
                ApplyError::Invalid(problem) => invalid_all(vec![problem]),
            })?;
        let result = write(&tx, &params.change, true, now)?;
        tx.commit()?;
        Ok(result)
    }

    /// Legacy core writer. Validates the level and declaration but has no
    /// caller revision. The write still invalidates every prior snapshot.
    pub fn set_autonomy(
        &mut self,
        params: &SetAutonomy,
        now: jiff::Timestamp,
    ) -> Result<(Autonomy, Executed), CallError> {
        params.check().map_err(|p| invalid_all(vec![p]))?;
        self.legacy_change(
            AutonomyChange::Set {
                bridge: params.bridge.clone(),
                kind: params.kind.clone(),
                scope: params.scope.clone(),
                level: params.level,
                confirmed: params.confirmed,
            },
            now,
        )
    }

    /// Legacy core removal. As before, a stored override can be removed
    /// even if its kind has since disappeared.
    pub fn remove_override(
        &mut self,
        params: &RemoveOverride,
        now: jiff::Timestamp,
    ) -> Result<(Autonomy, Executed), CallError> {
        self.legacy_change(
            AutonomyChange::Remove {
                bridge: params.bridge.clone(),
                kind: params.kind.clone(),
                scope: params.scope.clone(),
                confirmed: false,
            },
            now,
        )
    }

    fn legacy_change(
        &mut self,
        change: AutonomyChange,
        now: jiff::Timestamp,
    ) -> Result<(Autonomy, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (answer, out) = write(&tx, &change, false, now)?;
        tx.commit()?;
        Ok((answer.into(), out))
    }
}

/// Both writers share the same mutation and countdown consequences.
/// Guarded removals require a listed kind so the confirmation check
/// could see all of its overrides. Only a set needs a declared scope.
fn write(
    conn: &Connection,
    change: &AutonomyChange,
    guarded: bool,
    now: jiff::Timestamp,
) -> Result<(AppliedAutonomy, Executed), CallError> {
    let prefix = if guarded { "change." } else { "" };
    let (bridge, kind, scope) = match change {
        AutonomyChange::SetRequest {
            bridge,
            kind,
            level,
        } => {
            let hello =
                hello(conn, bridge)?.ok_or_else(|| not_found(format!("no bridge {bridge}")))?;
            if !listed_requests(&hello).any(|k| k == kind) {
                return Err(invalid_all(vec![Problem::new(
                    format!("{prefix}kind"),
                    format!("{bridge} declares no {kind} request with a level of its own"),
                )]));
            }
            let at = ns(now.into())?;
            conn.prepare_cached(
                "INSERT INTO autonomy_request_levels (bridge_id, kind, level, set_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (bridge_id, kind) DO UPDATE SET level = excluded.level,
                   set_at = excluded.set_at",
            )?
            .execute(params![
                bridge.as_str(),
                kind.as_str(),
                request_level_column(*level),
                at
            ])?;
            return Ok((read(conn)?, Executed::default()));
        }
        AutonomyChange::Set {
            bridge,
            kind,
            scope,
            level,
            confirmed,
        } => {
            let hello =
                hello(conn, bridge)?.ok_or_else(|| not_found(format!("no bridge {bridge}")))?;
            if !listed(&hello).any(|k| k == kind) && !local_kinds(conn, bridge)?.contains(kind) {
                return Err(invalid_all(vec![Problem::new(
                    format!("{prefix}kind"),
                    format!("{bridge} declares no {kind} with a level of its own"),
                )]));
            }
            if let Some(scope) = scope {
                if roles(kind).is_empty() {
                    return Err(invalid(
                        &format!("{prefix}scope"),
                        format!("{kind} has no scoped target"),
                    ));
                }
                if !hello.scopes.iter().any(|s| &s.id == scope) {
                    return Err(invalid(
                        &format!("{prefix}scope"),
                        format!("{bridge} declares no scope {scope}"),
                    ));
                }
            }
            let at = ns(now.into())?;
            let (level, seconds) = level_columns(*level);
            if let Some(scope) = scope {
                conn.prepare_cached(
                    "INSERT INTO autonomy_overrides
                       (bridge_id, kind, scope, level, seconds, confirmed, set_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (bridge_id, kind, scope) DO UPDATE SET level = excluded.level,
                       seconds = excluded.seconds, confirmed = excluded.confirmed,
                       set_at = excluded.set_at",
                )?
                .execute(params![
                    bridge.as_str(),
                    kind.as_str(),
                    scope.as_str(),
                    level,
                    seconds,
                    confirmed,
                    at
                ])?;
            } else {
                conn.prepare_cached(
                    "INSERT INTO autonomy_levels (bridge_id, kind, level, seconds, confirmed, set_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (bridge_id, kind) DO UPDATE SET level = excluded.level,
                       seconds = excluded.seconds, confirmed = excluded.confirmed,
                       set_at = excluded.set_at",
                )?
                .execute(params![
                    bridge.as_str(),
                    kind.as_str(),
                    level,
                    seconds,
                    confirmed,
                    at
                ])?;
            }
            (bridge, kind, scope.as_ref())
        }
        AutonomyChange::Remove {
            bridge,
            kind,
            scope,
            ..
        } => {
            if guarded {
                let hello =
                    hello(conn, bridge)?.ok_or_else(|| not_found(format!("no bridge {bridge}")))?;
                if !listed(&hello).any(|k| k == kind) && !local_kinds(conn, bridge)?.contains(kind)
                {
                    return Err(invalid_all(vec![Problem::new(
                        format!("{prefix}kind"),
                        format!("{bridge} declares no {kind} with a level of its own"),
                    )]));
                }
            }
            let removed = conn
                .prepare_cached(
                    "DELETE FROM autonomy_overrides WHERE bridge_id = ?1 AND kind = ?2 AND scope = ?3",
                )?
                .execute(params![bridge.as_str(), kind.as_str(), scope.as_str()])?;
            if removed == 0 {
                return Err(not_found(format!(
                    "no override of {kind} in {scope} on {bridge}"
                )));
            }
            (bridge, kind, Some(scope))
        }
    };
    // V22 already rotates on the write, including a same-level Set.
    conn.prepare_cached(
        "UPDATE autonomy_review SET pending=0
        WHERE bridge_id=?1 AND kind=?2 AND scope=?3 AND pending=1",
    )?
    .execute(params![
        bridge.as_str(),
        kind.as_str(),
        scope.map_or("", ScopeId::as_str)
    ])?;
    let mut out = Executed::default();
    countdown::recheck(conn, bridge, kind, now, &mut out)?;
    Ok((read(conn)?, out))
}

#[test]
fn review_hints_fit_without_shedding_a_current_rule_or_changing_consent() {
    use armageddon_proto::local_api::bounds::json_len;
    let mut snapshot: AppliedAutonomy = serde_json::from_value(serde_json::json!({
        "revision":"v1",
        "kinds":[{"bridge":"jira","kind":"ticket.transition","level":"ask",
                    "previous_level":{"level":"auto"}}],
        "overrides":[{"bridge":"jira","kind":"ticket.transition","scope":"d","level":"never",
                    "previous_level":{"level":"countdown","seconds":3600}}]
    }))
    .unwrap();
    let full = snapshot.clone();
    fit_review(&mut snapshot, json_len(&full));
    assert_eq!(snapshot, full);
    let mut less = full.clone();
    less.kinds[0].previous_level = None;
    fit_review(&mut snapshot, json_len(&less));
    assert_eq!(snapshot, less);
    less.overrides[0].previous_level = None;
    fit_review(&mut snapshot, json_len(&less));
    assert_eq!(snapshot, less);
    let s = crate::store::tests::blank();
    let plan: String = s
        .connection()
        .query_row(
            &format!("EXPLAIN QUERY PLAN {PREVIOUS}"),
            ["jira", "ticket.transition", "d"],
            |r| r.get(3),
        )
        .unwrap();
    assert!(
        plan.contains("SEARCH autonomy_review USING PRIMARY KEY"),
        "{plan}"
    );
}
