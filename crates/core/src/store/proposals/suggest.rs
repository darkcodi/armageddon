//! The daemon's own suggestions (plan §4 M4): deterministic playbooks, no model.
//!
//! A suggestion is a proposal with no bridge, kind or revision (the table's CHECK), so nothing
//! approves it into a send: the calls that send refuse it at `id`, no autonomy level applies to
//! it and it never counts down. It is accepted ([`Store::accept_suggestion`]) or dismissed.
//!
//! - **`workstream.start`** ("Start a workstream for PAY-57?"), at ingest ([`ingested`]): a new
//!   `ticket.assigned` event, not deleted, not by you, whose `assignee` is the bridge's account
//!   (its hello's `account.id` or `account.name`; with no `assignee`, SPEC §15.1's "assigned to
//!   the user"), for a ticket (its subject) no workstream links. Its title is the source's:
//!   `subject_title`, else the `summary` field, else the ref.
//! - **`bridge.setup`** ("Finish setting up Confluence"), from the daemon, which alone knows a
//!   bridge's status ([`Store::bridge_needs_settings`]).
//!
//! **Once.** Each playbook's suggestion holds a key (`proposals.suggestion_key`), and one is made
//! only while no proposal holds it. `workstream.start:<ticket ref>` is never released, so a
//! ticket is suggested once, whatever became of it. `bridge.setup:<bridge>` is released when the
//! bridge no longer needs settings, so dismissing it holds until then, and it comes again if the
//! bridge needs them later.
//!
//! **Withdrawn.** A suggestion whose facts went away before you decided leaves the Inbox,
//! neither dismissed nor accepted: a `bridge.setup` once its bridge no longer needs settings or
//! is removed, a `workstream.start` once its ticket is linked another way ([`linked`]). Only one
//! still undecided (pending, deferred or hidden) is withdrawn.
//!
//! The rule a frame suggests after five dismissals of one kind of finding waits for M9, keyed on
//! the categories M8a's reviewer brings: nothing in M4 names it honestly.

use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::bounds::cut_text;
use armageddon_proto::local_api::proposals::{AcceptSuggestion, Cause, ProposalState, Suggestion};
use armageddon_proto::local_api::workstreams::WorkstreamState;
use armageddon_proto::local_api::{ProposalBrief, StateName};
use armageddon_proto::{Actor, BridgeId, Event, FieldValue, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::propose::json;
use super::workstreams::{self, Arrived, LINKED_TO};
use super::{
    CallError, Happened, Kind, Row, StoreError, add_activity, answer, conflict, invalid, load,
    load_or_not_found, ns, set_state,
};
use crate::effects::Executed;
use crate::store::{Store, now_ns};

/// The proposal holding a suggestion's key: one step of `proposals_by_suggestion_key`.
pub(super) const HOLDING: &str = "SELECT id FROM proposals WHERE suggestion_key = ?1";
/// A bridge's account, from its hello: one step of the primary key of `hellos`.
pub(super) const ACCOUNT: &str = "SELECT json_extract(hello, '$.account.id'),
                                         json_extract(hello, '$.account.name')
                                  FROM hellos WHERE bridge_id = ?1";

/// The states a suggestion is withdrawn from: those you haven't decided.
const UNDECIDED: [StateName; 3] = [StateName::Pending, StateName::Deferred, StateName::Hidden];

fn ticket_key(ticket: &str) -> String {
    format!("workstream.start:{ticket}")
}

fn setup_key(bridge: &BridgeId) -> String {
    format!("bridge.setup:{bridge}")
}

/// The proposal holding `key`, if one does.
fn holding(conn: &Connection, key: &str) -> Result<Option<Row>, StoreError> {
    let id: Option<String> = conn
        .prepare_cached(HOLDING)?
        .query_row([key], |row| row.get(0))
        .optional()?;
    match id {
        Some(id) => load(conn, &super::checked("proposal id", id)?),
        None => Ok(None),
    }
}

/// Makes `suggestion`, pending, holding `key`, unless a proposal holds it: named in
/// [`Executed::suggested`].
fn suggest(
    conn: &Connection,
    key: &str,
    suggestion: &Suggestion,
    about: Option<&Actor>,
    cause: Option<&Cause>,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if conn.prepare_cached(HOLDING)?.exists([key])? {
        return Ok(());
    }
    let id = crate::ids::proposal_id(now)?;
    let pending = ProposalState::Pending;
    conn.prepare_cached(
        "INSERT INTO proposals (id, created_at, about, cause, suggestion, state, state_name,
           state_at, needs_you, suggestion_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?2, ?7, ?8)",
    )?
    .execute(params![
        id.as_str(),
        now_ns(now)?,
        json(about)?,
        json(cause)?,
        json(Some(suggestion))?,
        json(Some(&pending))?,
        pending.needs_you(),
        key
    ])?;
    out.suggested.push(id);
    Ok(())
}

/// `row`, if still undecided, withdrawn at `now`: named in [`Executed::withdrawn`].
fn withdraw(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if !UNDECIDED.contains(&row.state.name()) {
        return Ok(());
    }
    let withdrawn = ProposalState::Withdrawn {
        bridge_change: None,
        at: Timestamp::from(now),
    };
    set_state(conn, &row.id, &withdrawn, now)?;
    out.withdrawn.push(row.id.clone());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// workstream.start

/// An event `bridge` brought: a new assignment of a ticket to you suggests a workstream for it.
pub(super) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    arrived: Arrived,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if arrived != Arrived::New || event.deleted || event.kind.as_str() != "ticket.assigned" {
        return Ok(());
    }
    if event.actor.as_ref().is_some_and(|a| a.is_me) {
        // You assigned it yourself: you know of it.
        return Ok(());
    }
    if !to_you(conn, bridge, event)? {
        return Ok(());
    }
    let ticket = &event.subject;
    if conn.prepare_cached(LINKED_TO)?.exists([ticket.as_str()])? {
        return Ok(());
    }
    let suggestion = Suggestion::WorkstreamStart {
        title: title(event),
        goal: None,
        links: vec![ticket.clone()],
        state: WorkstreamState::Next,
    };
    // The cause names who assigned it; with no actor, the suggestion has none.
    let cause = event.actor.as_ref().map(|by| Cause::Assigned {
        by: by.clone(),
        at: event.occurred_at,
    });
    suggest(
        conn,
        &ticket_key(ticket.as_str()),
        &suggestion,
        event.actor.as_ref(),
        cause.as_ref(),
        now,
        out,
    )
}

/// Whether the assignment is to the bridge's account: its `assignee` is the account's id or
/// name, or absent (the kind says "assigned to the user"). With no hello, an assignee can't be
/// told to be you.
fn to_you(conn: &Connection, bridge: &BridgeId, event: &Event) -> Result<bool, StoreError> {
    let assignee = match event.fields.get("assignee") {
        None => return Ok(true),
        Some(FieldValue::String(text)) => text.as_str().to_owned(),
        Some(_) => return Ok(false),
    };
    let account: Option<(Option<String>, Option<String>)> = conn
        .prepare_cached(ACCOUNT)?
        .query_row([bridge.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((id, name)) = account else {
        return Ok(false);
    };
    Ok(id.as_deref() == Some(assignee.as_str()) || name.as_deref() == Some(assignee.as_str()))
}

/// The source's words for the ticket: its `subject_title`, else its `summary`, else its ref.
fn title(event: &Event) -> String {
    let summary = match event.fields.get("summary") {
        Some(FieldValue::String(text)) => Some(text.as_str()),
        _ => None,
    };
    let mut title = [event.subject_title.as_deref(), summary]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|t| !t.is_empty())
        .unwrap_or(event.subject.as_str())
        .to_owned();
    cut_text(&mut title, MAX_LABEL_CHARS);
    title
}

/// `ticket` was just linked to a workstream, by any road: a suggestion to start one for it,
/// still undecided, is withdrawn. Its key stays held, so it never comes again.
pub(super) fn linked(
    conn: &Connection,
    ticket: &Ref,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if let Some(row) = holding(conn, &ticket_key(ticket.as_str()))? {
        withdraw(conn, &row, now, out)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// bridge.setup

/// `bridge` needs settings, or no longer does; also when it is removed (`false`).
pub(in crate::store) fn needs_settings(
    conn: &Connection,
    bridge: &BridgeId,
    needs: bool,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let key = setup_key(bridge);
    if needs {
        let known = conn
            .prepare_cached("SELECT 1 FROM bridges WHERE bridge_id = ?1")?
            .exists([bridge.as_str()])?;
        if !known {
            return Ok(());
        }
        let suggestion = Suggestion::BridgeSetup {
            bridge: bridge.clone(),
        };
        let cause = Cause::NeedsSettings {
            bridge: bridge.clone(),
        };
        return suggest(conn, &key, &suggestion, None, Some(&cause), now, out);
    }
    if let Some(row) = holding(conn, &key)? {
        withdraw(conn, &row, now, out)?;
        conn.prepare_cached("UPDATE proposals SET suggestion_key = NULL WHERE id = ?1")?
            .execute([row.id.as_str()])?;
    }
    Ok(())
}

impl Store {
    /// The daemon saw `bridge`'s status enter `needs_settings` (`needs`), or leave it: a
    /// suggestion to finish setting it up is made, unless one is held, or withdrawn if
    /// undecided and its key released. A bridge not registered changes nothing.
    pub fn bridge_needs_settings(
        &mut self,
        bridge: &BridgeId,
        needs: bool,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        needs_settings(&tx, bridge, needs, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// `suggestions.accept`: runs a pending suggestion. Starting a workstream makes it, in the
    /// suggested state, with its links, linking every event already stored that names one, and
    /// answers `accepted` with it; a bridge's setup is accepted as seen (the app opens its
    /// settings). An action is `invalid_params` at `id`; any state but pending is `conflict`,
    /// so accepting twice never makes a second workstream.
    pub fn accept_suggestion(
        &mut self,
        params: &AcceptSuggestion,
        now: jiff::Timestamp,
    ) -> Result<(ProposalBrief, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        let Kind::Suggestion(suggestion) = &row.what else {
            return Err(invalid(
                "id",
                "an action is approved, not accepted: only a suggestion is accepted",
            ));
        };
        if row.state != ProposalState::Pending {
            return Err(conflict(vec![row.conflict()]));
        }
        let mut out = Executed::default();
        let at = Timestamp::from(now);
        match &**suggestion {
            Suggestion::WorkstreamStart {
                title,
                links,
                state,
                ..
            } => {
                let id = crate::ids::workstream_id(now)?;
                tx.prepare_cached(
                    "INSERT INTO workstreams (id, title, state, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)",
                )?
                .execute(params![
                    id.as_str(),
                    title,
                    workstreams::state_str(*state),
                    ns(at)?
                ])?;
                // Accepted first, so the link it makes doesn't withdraw it.
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: Some(id.clone()),
                    },
                    now,
                )?;
                workstreams::link(&tx, &id, links, now, &mut out)?;
                out.touched(&id);
            }
            // No playbook makes a rule before M9; one accepted is taken as seen.
            Suggestion::BridgeSetup { .. } | Suggestion::RuleAdd { .. } => {
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: None,
                    },
                    now,
                )?;
            }
        }
        add_activity(&tx, &row, Happened::Disposition, now)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok((brief, out))
    }
}
