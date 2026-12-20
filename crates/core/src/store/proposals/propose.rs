//! `dev.propose`'s core half, and later the agents' `propose_action`'s: a proposal at revision
//! 1, its preconditions fixed from what it rests on, at the level its kind and scope have.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::hello::PreconditionDecl;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::dev::{DevPropose, Proposed, Target};
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::proposals::{
    Author, Packet, PreconditionDisplay, check_preview_fields,
};
use armageddon_proto::local_api::{Approver, Context, ProposalId, ProposalState, WorkstreamId};
use armageddon_proto::text::cleaned;
use armageddon_proto::{
    ActionKind, Actor, BridgeId, Event, Hello, Location, PayloadHash, PreconditionName,
    Preconditions, Ref, Timestamp, jcs,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value};

use super::approve::reserve;
use super::autonomy::{never, readable_target, scoped_level};
use super::{
    CallError, PayloadCheck, checked, countdown, invalid, invalid_all, load_or_not_found,
    not_found, ns, set_state, state_str, workstreams,
};
use crate::basis;
use crate::effects::Executed;
use crate::store::events::{EVENT_COLUMNS, read_event};
use crate::store::rules::{self, RuleHit};
use crate::store::{Store, StoreError, StoredEvent};

/// An extra precondition attached to a proposal revision (same-bridge or cross-bridge).
#[derive(Clone, Debug, PartialEq)]
pub struct NewProposalPrecondition {
    pub bridge: BridgeId,
    pub name: PreconditionName,
    pub value: Value,
}

/// Optional open preconditions and dependent refs passed alongside a proposal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProposalExtras {
    pub preconditions: Vec<NewProposalPrecondition>,
    pub depends_on: Vec<Ref>,
}

impl Store {
    /// Makes a proposal from `params`, by `author`, at revision 1, and does what its level says
    /// ([`autonomy`](super::autonomy)): at *Ask* it is pending; at *Countdown* it is approved
    /// `by: countdown` and counts down, with its `WakeAt`; at *Auto* it is approved `by: auto`
    /// and sent, with its first `Post`. At *Never* it is not made: `invalid_params` at `kind`,
    /// "The person set this kind to Never", with the scope's label when an override set it.
    ///
    /// - `params.key` makes it safe to repeat: a key seen before answers the proposal made
    ///   then, `created: false`, and nothing else is read.
    /// - The bridge must be registered and not being removed (`not_found`), and its stored hello
    ///   must declare the kind (`invalid_params` at `kind`).
    /// - The workstream: an existing one (`not_found` otherwise), a new one with its links, which
    ///   take the events already stored that name them, or none.
    /// - Each event named in the context is embedded from the store, without `raw`.
    /// - The payload goes through `check`, then the packet and the context through theirs.
    /// - The preconditions are fixed from what the proposal's own bridge holds in the context
    ///   ([`basis::preconditions`]); "about whom" and "where" are derived from what the store
    ///   holds of that bridge, never taken from the proposer.
    pub fn propose(
        &mut self,
        params: &DevPropose,
        author: &Author,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<(Proposed, Executed), CallError> {
        self.propose_with_extras(params, author, &ProposalExtras::default(), check, now)
    }

    /// As [`Store::propose`], also attaching extra same-bridge or cross-bridge preconditions and
    /// explicit dependent refs.
    pub fn propose_with_extras(
        &mut self,
        params: &DevPropose,
        author: &Author,
        extras: &ProposalExtras,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<(Proposed, Executed), CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seen: Option<String> = tx
            .prepare_cached("SELECT id FROM proposals WHERE dev_key = ?1")?
            .query_row([params.key.as_str()], |row| row.get(0))
            .optional()?;
        if let Some(id) = seen {
            return Ok((
                Proposed {
                    proposal: checked("proposal id", id)?,
                    created: false,
                },
                Executed::default(),
            ));
        }

        let workstream = match &params.workstream {
            Target::Existing { id } => {
                let exists = tx
                    .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
                    .exists([id.as_str()])?;
                if !exists {
                    return Err(not_found(format!("no workstream {id}")));
                }
                Some(Workstream::Existing(id.clone()))
            }
            Target::New { title, links } => Some(Workstream::New(title.clone(), links.clone())),
            Target::None => None,
        };

        let made = match make_with_extras(&tx, params, extras, check) {
            Ok(made) => made,
            Err(e) => {
                // Nothing is written before it but a rule's count of what it stopped.
                tx.commit()?;
                return Err(e);
            }
        };

        let at = ns(Timestamp::from(now))?;
        let mut out = Executed::default();
        let workstream = match workstream {
            Some(Workstream::Existing(id)) => {
                workstreams::touch(&tx, &id, now)?;
                Some(id)
            }
            Some(Workstream::New(title, links)) => {
                let id = crate::ids::workstream_id(now)?;
                tx.prepare_cached(
                    "INSERT INTO workstreams (id, title, state, created_at, updated_at)
                     VALUES (?1, ?2, 'next', ?3, ?3)",
                )?
                .execute(params![id.as_str(), title, at])?;
                workstreams::link(&tx, &id, &links, now, &mut out)?;
                Some(id)
            }
            None => None,
        };
        let id = crate::ids::proposal_id(now)?;
        let pending = ProposalState::Pending;
        tx.prepare_cached(
            "INSERT INTO proposals
               (id, workstream_id, created_at, about, place, cause, why_now, bridge_id, kind,
                revision, state, state_name, state_at, needs_you, dev_key, target)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?3, ?12, ?13, ?14)",
        )?
        .execute(params![
            id.as_str(),
            workstream.as_ref().map(WorkstreamId::as_str),
            at,
            json(made.about.as_ref())?,
            json(made.place.as_ref())?,
            json(params.cause.as_deref())?,
            params.packet.why_now,
            params.bridge.as_str(),
            params.kind.as_str(),
            json(Some(&pending))?,
            state_str(pending.name()),
            pending.needs_you(),
            params.key.as_str(),
            made.target
        ])?;
        add_revision(&tx, &id, 1, &made, &params.packet, author, None, at)?;
        go(&tx, &id, &made, now, &mut out)?;
        tx.commit()?;
        Ok((
            Proposed {
                proposal: id,
                created: true,
            },
            out,
        ))
    }
}

/// What a proposal's revision is made of, checked and fixed from its params: the same for a
/// proposal made by `dev.propose` and by an agent, and for an agent's revision.
pub(super) struct Made {
    pub payload: String,
    pub preconditions: String,
    pub precondition_displays: Vec<PreconditionDisplay>,
    pub depends_on: Vec<Ref>,
    pub hash: PayloadHash,
    pub context: Context,
    pub about: Option<Actor>,
    pub place: Option<Location>,
    pub level: Level,
    tracks_head: bool,
    pub target: Option<String>,
    /// Your `hide` rule that hides it as it arrives.
    pub hide: Option<RuleHit>,
    /// Your `ask` rule that holds it at *Ask*.
    pub held: Option<RuleHit>,
}

impl Made {
    /// A local kind's revision (SPEC §15.2): its preconditions the daemon's own, at *Ask*.
    pub(super) fn local(
        payload: String,
        preconditions: String,
        hash: PayloadHash,
        context: Context,
        target: String,
    ) -> Self {
        Self {
            payload,
            preconditions,
            precondition_displays: Vec::new(),
            depends_on: Vec::new(),
            hash,
            context,
            about: None,
            place: None,
            level: Level::Ask,
            tracks_head: false,
            target: Some(target),
            hide: None,
            held: None,
        }
    }
}

/// Checks `params` against the store and fixes what the revision rests on:
/// - the bridge registered and not being removed (`not_found`), its stored hello declaring the
///   kind (`invalid_params` at `kind`);
/// - each event named in the context embedded from the store, without `raw`;
/// - the payload through `check`, then the packet and the context through theirs;
/// - the preconditions from what the proposal's own bridge holds in the context, and "about
///   whom" and "where" from what the store holds of that bridge;
/// - the level its kind and scope have, *Never* refused;
/// - your rules: a `never` rule on its target refuses it as *Never* does, naming the rule, and
///   counts it applied (the one write here: a caller that refuses commits it); a `hide` rule on
///   its finding, and an `ask` rule that holds it, are for [`go`] to apply.
pub(super) fn make(
    tx: &Connection,
    params: &DevPropose,
    check: &dyn PayloadCheck,
) -> Result<Made, CallError> {
    make_in_scope_with_extras(tx, params, &ProposalExtras::default(), check, None)
}
pub(super) fn make_with_extras(
    tx: &Connection,
    params: &DevPropose,
    extras: &ProposalExtras,
    check: &dyn PayloadCheck,
) -> Result<Made, CallError> {
    make_in_scope_with_extras(tx, params, extras, check, None)
}
pub(super) fn make_in_scope_with_extras(
    tx: &Connection,
    params: &DevPropose,
    extras: &ProposalExtras,
    check: &dyn PayloadCheck,
    exact: Option<&armageddon_proto::ScopeId>,
) -> Result<Made, CallError> {
    let registered = tx
        .prepare_cached("SELECT 1 FROM bridges WHERE bridge_id = ?1 AND removing = 0")?
        .exists([params.bridge.as_str()])?;
    if !registered {
        return Err(not_found(format!("no bridge {}", params.bridge)));
    }
    let hello = hello_of(tx, &params.bridge)?.ok_or_else(|| {
        invalid(
            "kind",
            format!(
                "{} doesn't declare {} in its hello",
                params.bridge, params.kind
            ),
        )
    })?;
    let declared: Vec<PreconditionName> = hello
        .action_kinds
        .iter()
        .find(|d| d.kind.as_str() == params.kind.as_str())
        .map(|d| d.preconditions.iter().cloned().collect())
        .ok_or_else(|| {
            invalid(
                "kind",
                format!(
                    "{} doesn't declare {} in its hello",
                    params.bridge, params.kind
                ),
            )
        })?;

    let mut events = Vec::with_capacity(params.context.events.len());
    for (i, id) in params.context.events.iter().enumerate() {
        events.push(context_event(tx, &params.bridge, id.as_str(), i)?);
    }
    // The preview binds what may be approved even with a permissive payload checker.
    check_preview_fields(&params.kind, &params.payload).map_err(|p| invalid_all(vec![p]))?;
    check
        .check(&params.bridge, &params.kind, &params.payload)
        .map_err(invalid_all)?;
    readable_target(&params.kind, &params.payload)?;
    let context = Context {
        events,
        objects: params.context.objects.clone(),
        diff: params.context.diff.as_deref().cloned(),
        charts: params.context.charts.clone(),
        push: None,
        cut: false,
    };
    context.check().map_err(invalid_all)?;
    let fixed = basis::preconditions(
        &params.bridge,
        &params.kind,
        &params.payload,
        &declared,
        &context,
    )
    .map_err(invalid_all)?;

    let (preconditions, precondition_displays) = resolve_preconditions(
        tx,
        &params.bridge,
        &params.kind,
        &params.payload,
        &context,
        &hello,
        &fixed,
        extras,
    )?;

    let hash = PayloadHash::of(
        params.kind.as_str(),
        &params.payload,
        preconditions.as_map(),
    )
    .map_err(|e| invalid("payload", e.to_string()))?;
    let payload = jcs::to_string(&params.payload).map_err(|e| invalid("payload", e.to_string()))?;
    let tracks_head = preconditions.change_head_sha().is_some();
    let preconditions_text = jcs::to_string(&Value::Object(preconditions.as_map().clone()))
        .map_err(|e| invalid("context", e.to_string()))?;
    let (about, place) = party(tx, &params.bridge, &params.kind, &params.payload, &context)?;
    let decided = scoped_level(tx, &params.bridge, &params.kind, &params.payload, exact)?;
    if decided.level == Level::Never {
        return Err(never(tx, &params.bridge, &decided));
    }
    let target = basis::target(&params.kind, &params.payload);
    if let Some(target) = &target
        && let Some(rule) = rules::never_to(tx, &params.bridge, target.as_str())?
    {
        rules::applied(tx, &rule)?;
        let field = basis::target_field(&params.kind).unwrap_or("target");
        return Err(invalid(
            &format!("payload.{field}"),
            format!("The person's rule \"{}\" stops this", rule.title.name),
        ));
    }
    let hide = match &params.packet.finding {
        Some(finding) => rules::hiding(tx, &params.bridge, &params.kind, finding)?,
        None => None,
    };

    let mut dep_refs = BTreeSet::new();
    if let Some(t) = &target {
        dep_refs.insert(t.clone());
    }
    for v in preconditions.as_map().values() {
        basis::extract_refs(v, &mut dep_refs);
    }
    for display in &precondition_displays {
        basis::extract_refs(&display.value, &mut dep_refs);
    }
    for r in &extras.depends_on {
        dep_refs.insert(r.clone());
    }
    let depends_on: Vec<Ref> = dep_refs.into_iter().collect();

    Ok(Made {
        payload,
        preconditions: preconditions_text,
        precondition_displays,
        depends_on,
        hash,
        context,
        about,
        place,
        level: decided.level,
        tracks_head,
        target: target.map(|r| r.as_str().to_owned()),
        hide,
        held: decided.held,
    })
}

/// Adds revision `n` of `id`, as `made` fixed it, by `author`; `agent_key` is the MCP call that
/// made it, for an agent's.
#[allow(clippy::too_many_arguments)]
pub(super) fn add_revision(
    tx: &Connection,
    id: &ProposalId,
    n: u32,
    made: &Made,
    packet: &Packet,
    author: &Author,
    agent_key: Option<&str>,
    at: i64,
) -> Result<(), StoreError> {
    tx.prepare_cached(
        "INSERT INTO revisions
           (proposal_id, n, payload, preconditions, payload_hash, packet, context, author,
            created_at, agent_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        id.as_str(),
        n,
        made.payload,
        made.preconditions,
        made.hash.to_string(),
        json(Some(packet))?,
        json(Some(&made.context))?,
        json(Some(author))?,
        at,
        agent_key
    ])?;
    if made.tracks_head {
        super::stale::head::bind(tx, id, n)?;
    }
    for display in &made.precondition_displays {
        let value_json = serde_json::to_string(&display.value)
            .map_err(|e| StoreError::decode("precondition value", e))?;
        tx.prepare_cached(
            "INSERT OR REPLACE INTO proposal_preconditions
               (proposal_id, revision, bridge_id, name, about, value, is_default)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            id.as_str(),
            n,
            display.bridge.as_str(),
            display.name.as_str(),
            display.about,
            value_json,
            display.is_default,
        ])?;
    }
    tx.prepare_cached("DELETE FROM proposal_dependent_refs WHERE proposal_id = ?1")?
        .execute([id.as_str()])?;
    for dep in &made.depends_on {
        tx.prepare_cached(
            "INSERT OR IGNORE INTO proposal_dependent_refs (proposal_id, ref)
             VALUES (?1, ?2)",
        )?
        .execute(params![id.as_str(), dep.as_str()])?;
    }
    crate::store::attention::sources(tx, id, &made.context)
}

/// Does what `level` says with the pending proposal `id`: at *Ask* nothing; at *Countdown* it
/// is approved `by: countdown` and counts down; at *Auto* it is approved `by: auto` and sent.
/// First your rules: one that hides it makes it `hidden` by that rule, and nothing else; one
/// that holds it at *Ask* counts as applied. Once `recheck_requires_ask` is set on `id`, it
/// never auto-sends or starts a countdown.
pub(super) fn go(
    tx: &Connection,
    id: &ProposalId,
    made: &Made,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    if let Some(rule) = &made.hide {
        rules::applied(tx, rule)?;
        let hidden = ProposalState::Hidden {
            rule: rule.title.clone(),
        };
        set_state(tx, id, &hidden, now)?;
        super::reeval::record_agent_hide(tx, id, rule.seq)?;
        return Ok(());
    }
    if let Some(rule) = &made.held {
        rules::applied(tx, rule)?;
    }
    if made.tracks_head && super::stale::head::mark_if_needed(tx, id, now, out)? {
        return Ok(());
    }
    let requires_ask: bool = tx
        .prepare_cached("SELECT recheck_requires_ask FROM proposals WHERE id = ?1")?
        .query_row([id.as_str()], |row| row.get(0))?;
    if requires_ask {
        return Ok(());
    }
    match made.level {
        Level::Ask | Level::Never => {}
        Level::Countdown { seconds } => {
            let row = load_or_not_found(tx, id)?;
            countdown::start(tx, &row, Approver::Countdown, seconds, now, out)?;
        }
        Level::Auto => {
            let row = load_or_not_found(tx, id)?;
            reserve(tx, &row, Approver::Auto, now, out)?;
        }
    }
    Ok(())
}

enum Workstream {
    Existing(WorkstreamId),
    New(String, Vec<Ref>),
}

pub(super) fn json<T: serde::Serialize + ?Sized>(
    value: Option<&T>,
) -> Result<Option<String>, StoreError> {
    value
        .map(|v| serde_json::to_string(v).map_err(|e| StoreError::decode("proposal", e)))
        .transpose()
}

fn hello_of(conn: &Connection, bridge: &BridgeId) -> Result<Option<Hello>, StoreError> {
    let hello: Option<String> = conn
        .prepare_cached("SELECT hello FROM hellos WHERE bridge_id = ?1")?
        .query_row([bridge.as_str()], |row| row.get(0))
        .optional()?;
    hello
        .map(|raw| serde_json::from_str(&raw).map_err(|e| StoreError::decode("hello", e)))
        .transpose()
}

fn precondition_about(decl: Option<&PreconditionDecl>, name: &PreconditionName) -> String {
    if let Some(d) = decl {
        let trimmed = cleaned(&d.about, 300);
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    name.as_str().replace(['.', '_'], " ")
}

#[allow(clippy::too_many_arguments)]
fn resolve_preconditions(
    tx: &Connection,
    action_bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
    context: &Context,
    action_hello: &Hello,
    fixed: &Preconditions,
    extras: &ProposalExtras,
) -> Result<(Preconditions, Vec<PreconditionDisplay>), CallError> {
    let mut same_bridge_map: Map<String, Value> = fixed.as_map().clone();
    let mut displays: BTreeMap<(String, String), PreconditionDisplay> = BTreeMap::new();

    // 1. Seed from standard basis preconditions.
    for (name_str, val) in fixed.as_map() {
        let name = PreconditionName::try_from(name_str.as_str())
            .map_err(|e| invalid("preconditions", e.to_string()))?;
        let decl = action_hello.preconditions.iter().find(|d| d.name == name);
        let key = (action_bridge.as_str().to_owned(), name_str.clone());
        displays.insert(
            key,
            PreconditionDisplay {
                bridge: action_bridge.clone(),
                about: precondition_about(decl, &name),
                name,
                value: val.clone(),
                is_default: decl.is_some_and(|d| d.default),
            },
        );
    }

    // 2. Enforce every default precondition declared by the action bridge for `kind`.
    for decl in action_hello.preconditions.iter() {
        if !decl.default || !decl.for_actions.iter().any(|k| k == kind) {
            continue;
        }
        let agent_val = extras
            .preconditions
            .iter()
            .find(|e| e.bridge == *action_bridge && e.name == decl.name && !e.value.is_null())
            .map(|e| &e.value);
        let value = match agent_val {
            Some(v) => v.clone(),
            None => basis::default_precondition_value(
                &decl.name,
                action_bridge,
                kind,
                payload,
                context,
                fixed,
            ),
        };
        same_bridge_map.insert(decl.name.as_str().to_owned(), value.clone());
        let key = (
            action_bridge.as_str().to_owned(),
            decl.name.as_str().to_owned(),
        );
        displays.insert(
            key,
            PreconditionDisplay {
                bridge: action_bridge.clone(),
                name: decl.name.clone(),
                about: precondition_about(Some(decl), &decl.name),
                value,
                is_default: true,
            },
        );
    }

    // 3. Attach extra same-bridge or cross-bridge preconditions (never removing a default).
    let mut other_hellos: BTreeMap<String, Option<Hello>> = BTreeMap::new();
    for extra in &extras.preconditions {
        let decl = if extra.bridge == *action_bridge {
            action_hello
                .preconditions
                .iter()
                .find(|d| d.name == extra.name)
                .cloned()
        } else {
            let registered = tx
                .prepare_cached("SELECT 1 FROM bridges WHERE bridge_id = ?1 AND removing = 0")?
                .exists([extra.bridge.as_str()])?;
            if !registered {
                return Err(not_found(format!("no bridge {}", extra.bridge)));
            }
            let bridge_key = extra.bridge.as_str().to_owned();
            if !other_hellos.contains_key(&bridge_key) {
                other_hellos.insert(bridge_key.clone(), hello_of(tx, &extra.bridge)?);
            }
            other_hellos.get(&bridge_key).and_then(|h| {
                h.as_ref().and_then(|h| {
                    h.preconditions
                        .iter()
                        .find(|d| d.name == extra.name)
                        .cloned()
                })
            })
        };

        let key = (
            extra.bridge.as_str().to_owned(),
            extra.name.as_str().to_owned(),
        );
        let already_default = displays.get(&key).is_some_and(|d| d.is_default);
        let is_default = already_default || decl.as_ref().is_some_and(|d| d.default);
        if extra.bridge == *action_bridge {
            same_bridge_map.insert(extra.name.as_str().to_owned(), extra.value.clone());
        }
        displays.insert(
            key,
            PreconditionDisplay {
                bridge: extra.bridge.clone(),
                name: extra.name.clone(),
                about: precondition_about(decl.as_ref(), &extra.name),
                value: extra.value.clone(),
                is_default,
            },
        );
    }

    let preconditions = Preconditions::try_from(same_bridge_map)
        .map_err(|e| invalid("preconditions", e.to_string()))?;
    let mut list: Vec<PreconditionDisplay> = displays.into_values().collect();
    list.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.bridge.as_str().cmp(b.bridge.as_str()))
            .then_with(|| a.name.as_str().cmp(b.name.as_str()))
    });
    Ok((preconditions, list))
}

/// The preconditions `bridge`'s stored hello declares for `kind`; `None` when it doesn't
/// declare the kind, or has no hello.
pub(super) fn declared(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
) -> Result<Option<Vec<armageddon_proto::PreconditionName>>, StoreError> {
    let Some(hello) = hello_of(conn, bridge)? else {
        return Ok(None);
    };
    Ok(hello
        .action_kinds
        .into_iter()
        .find(|d| d.kind.as_str() == kind.as_str())
        .map(|d| d.preconditions.into_vec()))
}

/// Every stored event with this id, on any bridge (ids are unique per bridge, SPEC §6.2).
fn events_with_id(conn: &Connection, id: &str) -> Result<Vec<StoredEvent>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {EVENT_COLUMNS} FROM events e WHERE e.id = ?1 ORDER BY e.bridge_id"
    ))?;
    let mut rows = stmt.query([id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(read_event(row)?);
    }
    Ok(out)
}

/// The event `id` named at `context.events[i]`, embedded without `raw`. Held by one bridge, it
/// is that one's; by several, the proposal's bridge's, or else it is ambiguous.
fn context_event(
    conn: &Connection,
    bridge: &BridgeId,
    id: &str,
    i: usize,
) -> Result<FoundEvent, CallError> {
    let found = events_with_id(conn, id)?;
    let held = found.len();
    let stored = if held == 1 {
        found.into_iter().next()
    } else {
        found.into_iter().find(|e| e.bridge == *bridge)
    };
    let Some(stored) = stored else {
        let message = if held == 0 {
            format!("no stored event {id}")
        } else {
            format!("{id} is held by more than one bridge, none of them {bridge}")
        };
        return Err(invalid(&format!("context.events[{i}]"), message));
    };
    let mut event = stored.event;
    event.raw = None;
    Ok(FoundEvent {
        bridge: stored.bridge,
        event,
        observed_at: stored.observed_at,
        received_at: stored.received_at,
        revised_at: stored.revised_at,
        revision: stored.revision,
        late: stored.late,
    })
}

/// One stored, undeleted event of `bridge`, by a query over `events` taking `?1` the bridge and
/// `?2` a ref.
fn one_event(
    conn: &Connection,
    query: &str,
    bridge: &BridgeId,
    r#ref: &Ref,
) -> Result<Option<Event>, StoreError> {
    let text: Option<String> = conn
        .prepare_cached(query)?
        .query_row(params![bridge.as_str(), r#ref.as_str()], |row| row.get(0))
        .optional()?;
    text.map(|t| serde_json::from_str(&t).map_err(|e| StoreError::decode("event", e)))
        .transpose()
}

/// "About whom" and "where", from what the store holds about the action's target:
/// - the target as an event, in the context or stored: its actor and its location (a reply's,
///   a reaction's);
/// - else, for the place, an event at the target (the context's, or the latest stored): a
///   channel posted in;
/// - else the target itself, labelled with its key and linked as the context's object is;
/// - for whom, else the change's author, as an event on the change names them.
///
/// Only the proposal's own bridge says what its target is: another bridge's event with the same
/// id, or in a place with the same ref, stays context (ids are unique per bridge, SPEC §6.2).
/// Neither for a kind with no target.
fn party(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    payload: &Value,
    context: &Context,
) -> Result<(Option<Actor>, Option<Location>), StoreError> {
    let Some(target) = basis::target(kind, payload) else {
        return Ok((None, None));
    };
    let own = || context.events.iter().filter(|e| e.bridge == *bridge);
    let as_event = match basis::event(context, bridge, &target) {
        Some(found) => Some(found.event.clone()),
        None => one_event(
            conn,
            "SELECT event FROM events WHERE bridge_id = ?1 AND id = ?2 AND deleted = 0",
            bridge,
            &target,
        )?,
    };
    let mut about = as_event.as_ref().and_then(|e| e.actor.clone());
    let mut place = as_event.and_then(|e| e.location);
    if place.is_none() {
        place = match own().find(|e| {
            e.event
                .location
                .as_ref()
                .and_then(|l| l.r#ref.as_ref())
                .is_some_and(|r| r.as_str() == target.as_str())
        }) {
            Some(found) => found.event.location.clone(),
            None => one_event(
                conn,
                "SELECT event FROM events
                 WHERE bridge_id = ?1 AND json_extract(event, '$.location.ref') = ?2
                   AND deleted = 0
                 ORDER BY occurred_at DESC LIMIT 1",
                bridge,
                &target,
            )?
            .and_then(|e| e.location),
        };
    }
    let place = place.unwrap_or_else(|| basis::target_place(bridge, &target, context));
    if about.is_none() {
        about = author_of(conn, bridge, &target, context)?;
    }
    Ok((about, Some(place)))
}

/// The change's author, as an event on the change names them: the context's, or the latest
/// stored.
fn author_of(
    conn: &Connection,
    bridge: &BridgeId,
    target: &Ref,
    context: &Context,
) -> Result<Option<Actor>, StoreError> {
    let Some(name) = basis::author(bridge, target, context) else {
        return Ok(None);
    };
    if let Some(found) = context.events.iter().find(|e| {
        e.bridge == *bridge
            && e.event.subject.as_str() == target.as_str()
            && e.event.actor.as_ref().is_some_and(|a| a.name == name)
    }) {
        return Ok(found.event.actor.clone());
    }
    let text: Option<String> = conn
        .prepare_cached(
            "SELECT event FROM events
             WHERE bridge_id = ?1 AND subject = ?2 AND deleted = 0
               AND json_extract(event, '$.actor.name') = ?3
             ORDER BY occurred_at DESC LIMIT 1",
        )?
        .query_row(params![bridge.as_str(), target.as_str(), name], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(text
        .map(|t| serde_json::from_str::<Event>(&t).map_err(|e| StoreError::decode("event", e)))
        .transpose()?
        .and_then(|e| e.actor))
}
