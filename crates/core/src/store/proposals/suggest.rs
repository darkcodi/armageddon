//! Suggestions: proposals the daemon runs itself when accepted (no bridge action leaves the
//! machine). Nothing approves a suggestion into a send.
//!
//! Supported variants:
//! - `subagent.launch`: marks accepted and emits [`SubagentLaunchRequest`] in `Executed`.
//! - `workstream.add_folder`: grants the local write folder and logs a `WorkstreamChange`.
//! - `workstream.archive`: archives the workstream, logs a `WorkstreamChange`, and resets Activity.
//! - `workstream.unlink_events`: unlinks unrelated events from the workstream and logs a `WorkstreamChange`.
//! - `guideline.create` / `guideline.update`: inserts or updates a plain-English guideline.
//! - `promise.add`: inserts a commitment on the workstream and logs a `WorkstreamChange`.
//! - `bridge.setup`: acknowledged so the app opens the bridge's settings.

use std::collections::BTreeSet;

use armageddon_proto::local_api::bounds::MAX_GOAL_CHARS;
use armageddon_proto::local_api::guidelines::{CreateGuideline, UpdateGuideline};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Cause, MAX_UNLINK_EVENTS, ProposalOrigin, ProposalState, Suggestion,
    UnlinkEvent,
};
use armageddon_proto::local_api::workstreams::{AddCommitment, WorkstreamState};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalBrief, ProposalId, StateName, WorkstreamId,
};
use armageddon_proto::{Actor, BridgeId, EventId, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::activity::add_workstream_change_activity;
use super::propose::json;
use super::workstreams::{add_commitment_in, add_workstream_folder_in};
use super::{
    CallError, Happened, Kind, Row, StoreError, add_activity, answer, conflict, invalid, load,
    load_or_not_found, origin_str, set_state,
};
use crate::effects::{Executed, SubagentLaunchRequest};
use crate::store::guidelines::{insert_guideline_in, update_guideline_in};
use crate::store::{Store, now_ns};

pub(super) const HOLDING: &str = "SELECT id FROM proposals WHERE suggestion_key = ?1";

const UNDECIDED: [StateName; 2] = [StateName::Pending, StateName::Deferred];

fn setup_key(bridge: &BridgeId) -> String {
    format!("bridge.setup:{bridge}")
}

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

#[allow(clippy::too_many_arguments)]
fn suggest(
    conn: &Connection,
    key: Option<&str>,
    workstream: Option<&WorkstreamId>,
    origin: ProposalOrigin,
    suggestion: &Suggestion,
    about: Option<&Actor>,
    cause: Option<&Cause>,
    agent_session: Option<i64>,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<Option<ProposalId>, StoreError> {
    if let Some(k) = key
        && conn.prepare_cached(HOLDING)?.exists([k])?
    {
        return Ok(None);
    }
    let id = crate::ids::proposal_id(now)?;
    let pending = ProposalState::Pending;
    conn.prepare_cached(
        "INSERT INTO proposals
           (id, workstream_id, origin, created_at, about, cause,
            suggestion, state, state_name, state_at, needs_you, suggestion_key, agent_session)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?4, ?9, ?10, ?11)",
    )?
    .execute(params![
        id.as_str(),
        workstream.map(WorkstreamId::as_str),
        origin_str(origin),
        now_ns(now)?,
        json(about)?,
        json(cause)?,
        json(Some(suggestion))?,
        json(Some(&pending))?,
        pending.needs_you(),
        key,
        agent_session
    ])?;
    out.suggested.push(id.clone());
    Ok(Some(id))
}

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
// bridge.setup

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
        let _ = suggest(
            conn,
            Some(&key),
            None,
            ProposalOrigin::System,
            &suggestion,
            None,
            Some(&cause),
            None,
            now,
            out,
        )?;
        return Ok(());
    }
    if let Some(row) = holding(conn, &key)? {
        withdraw(conn, &row, now, out)?;
        conn.prepare_cached("UPDATE proposals SET suggestion_key = NULL WHERE id = ?1")?
            .execute([row.id.as_str()])?;
    }
    Ok(())
}

pub(super) fn withdraw_archive_suggestions(
    conn: &Connection,
    workstream: &WorkstreamId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let ids: Vec<String> = {
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM proposals
             WHERE workstream_id = ?1
               AND json_extract(suggestion, '$.suggestion') = 'workstream.archive'
               AND state_name IN ('pending', 'deferred')
             ORDER BY seq",
        )?;
        stmt.query_map([workstream.as_str()], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for raw in ids {
        let id = super::checked("proposal id", raw)?;
        if let Some(row) = load(conn, &id)? {
            withdraw(conn, &row, now, out)?;
        }
    }
    Ok(())
}

/// Withdraws open `workstream.unlink_events` suggestions on `workstream` whose events are all
/// already unlinked from `workstream`.
pub(in crate::store) fn withdraw_satisfied_unlink_suggestions(
    conn: &Connection,
    workstream: &WorkstreamId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let ids: Vec<String> = {
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM proposals
             WHERE workstream_id = ?1
               AND json_extract(suggestion, '$.suggestion') = 'workstream.unlink_events'
               AND state_name IN ('pending', 'deferred')
             ORDER BY seq",
        )?;
        stmt.query_map([workstream.as_str()], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for raw in ids {
        let id = super::checked("proposal id", raw)?;
        let Some(row) = load(conn, &id)? else {
            continue;
        };
        let Kind::Suggestion(suggestion) = &row.what else {
            continue;
        };
        let Suggestion::WorkstreamUnlinkEvents { events, .. } = suggestion.as_ref() else {
            continue;
        };
        let mut any_linked = false;
        let mut exists_stmt = conn.prepare_cached(
            "SELECT 1 FROM workstream_events
             WHERE workstream_id = ?1 AND bridge_id = ?2 AND event_id = ?3",
        )?;
        for ev in events {
            if exists_stmt.exists(params![
                workstream.as_str(),
                ev.bridge.as_str(),
                ev.event_id.as_str()
            ])? {
                any_linked = true;
                break;
            }
        }
        if !any_linked {
            withdraw(conn, &row, now, out)?;
            out.touched(workstream);
        }
    }
    Ok(())
}

fn unlink_event_key_set(events: &[UnlinkEvent]) -> BTreeSet<(&str, &str)> {
    events
        .iter()
        .map(|ev| (ev.bridge.as_str(), ev.event_id.as_str()))
        .collect()
}

impl Store {
    /// Creates a new pending suggestion proposal (used by tests and non-session callers).
    pub fn propose_suggestion(
        &mut self,
        workstream: Option<&WorkstreamId>,
        suggestion: &Suggestion,
        origin: ProposalOrigin,
        cause: Option<&Cause>,
        now: jiff::Timestamp,
    ) -> Result<(ProposalId, Executed), CallError> {
        self.propose_suggestion_in(None, workstream, suggestion, origin, cause, now)
    }

    /// Creates a new pending suggestion proposal attributed to `session`, recording
    /// `proposals.agent_session` so the session (and its workstream's Lead) can withdraw it.
    pub fn propose_suggestion_as_agent(
        &mut self,
        session: &SessionId,
        workstream: Option<&WorkstreamId>,
        suggestion: &Suggestion,
        origin: ProposalOrigin,
        cause: Option<&Cause>,
        now: jiff::Timestamp,
    ) -> Result<(ProposalId, Executed), CallError> {
        self.propose_suggestion_in(Some(session), workstream, suggestion, origin, cause, now)
    }

    fn propose_suggestion_in(
        &mut self,
        session: Option<&SessionId>,
        workstream: Option<&WorkstreamId>,
        suggestion: &Suggestion,
        origin: ProposalOrigin,
        cause: Option<&Cause>,
        now: jiff::Timestamp,
    ) -> Result<(ProposalId, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_seq = if let Some(sid) = session {
            let found: Option<(i64, Option<i64>)> = tx
                .prepare_cached("SELECT seq, ended_at FROM agent_sessions WHERE id = ?1")?
                .query_row([sid.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((seq, ended_at)) = found else {
                return Err(super::not_found(format!("no session {sid}")));
            };
            if ended_at.is_some() {
                return Err(CallError::Refused(ApiError::new(
                    ApiErrorCode::Conflict,
                    format!("{sid} has ended: it is resumed before it proposes"),
                )));
            }
            Some(seq)
        } else {
            None
        };
        let ws_state = if let Some(ws) = workstream {
            let state: Option<String> = tx
                .prepare_cached("SELECT state FROM workstreams WHERE id = ?1")?
                .query_row([ws.as_str()], |r| r.get(0))
                .optional()?;
            let Some(state) = state else {
                return Err(super::not_found(format!("no workstream {ws}")));
            };
            Some(super::workstreams::read_state(&state)?)
        } else {
            None
        };
        let mut out = Executed::default();
        let mut normalized_suggestion: Option<Suggestion> = None;
        if matches!(suggestion, Suggestion::WorkstreamArchive { .. }) {
            let Some(ws) = workstream else {
                return Err(invalid(
                    "workstream",
                    "workstream.archive requires a workstream",
                ));
            };
            if ws_state == Some(WorkstreamState::Archived) {
                return Err(CallError::Refused(ApiError::new(
                    ApiErrorCode::Conflict,
                    "this workstream is already archived",
                )));
            }
            let open: Option<(String, String)> = tx
                .prepare_cached(
                    "SELECT id, state_name FROM proposals
                     WHERE workstream_id = ?1
                       AND json_extract(suggestion, '$.suggestion') = 'workstream.archive'
                       AND state_name IN ('pending', 'deferred')
                     ORDER BY seq DESC LIMIT 1",
                )?
                .query_row([ws.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((raw_id, state_name)) = open {
                if state_name != "pending" {
                    return Err(CallError::Refused(ApiError::new(
                        ApiErrorCode::Conflict,
                        "an archive suggestion for this workstream is already deferred",
                    )));
                }
                let id: ProposalId = super::checked("proposal id", raw_id)?;
                tx.prepare_cached(
                    "UPDATE proposals SET suggestion = ?2, origin = ?3 WHERE id = ?1",
                )?
                .execute(params![
                    id.as_str(),
                    json(Some(suggestion))?,
                    origin_str(origin),
                ])?;
                super::workstreams::touch(&tx, ws, now)?;
                out.touched(ws);
                tx.commit()?;
                return Ok((id, out));
            }
        }
        if let Suggestion::WorkstreamUnlinkEvents { events, reason } = suggestion {
            let Some(ws) = workstream else {
                return Err(invalid(
                    "workstream",
                    "workstream.unlink_events requires a workstream",
                ));
            };
            if events.is_empty() {
                return Err(invalid("events", "at least one event is required"));
            }
            if events.len() > MAX_UNLINK_EVENTS {
                return Err(invalid(
                    "events",
                    format!("at most {MAX_UNLINK_EVENTS} events may be unlinked at once"),
                ));
            }
            let trimmed_reason = reason.trim();
            let reason_chars = trimmed_reason.chars().count();
            if reason_chars == 0 || reason_chars > MAX_GOAL_CHARS {
                return Err(invalid(
                    "reason",
                    format!("reason must be 1 to {MAX_GOAL_CHARS} characters"),
                ));
            }
            let mut seen = BTreeSet::new();
            let mut enriched_events = Vec::with_capacity(events.len());
            for ev in events {
                if !seen.insert((ev.bridge.as_str(), ev.event_id.as_str())) {
                    return Err(invalid("events", "duplicate event"));
                }
                let linked: bool = tx
                    .prepare_cached(
                        "SELECT 1 FROM workstream_events
                         WHERE workstream_id = ?1 AND bridge_id = ?2 AND event_id = ?3",
                    )?
                    .exists(params![
                        ws.as_str(),
                        ev.bridge.as_str(),
                        ev.event_id.as_str()
                    ])?;
                if !linked {
                    return Err(CallError::Refused(ApiError::new(
                        ApiErrorCode::Conflict,
                        format!(
                            "event {} on {} is not linked to this workstream",
                            ev.event_id, ev.bridge
                        ),
                    )));
                }
                let (label, occurred_at) = crate::store::agents::categorizer::event_unlink_summary(
                    &tx,
                    &ev.bridge,
                    &ev.event_id,
                )?
                .map_or((None, None), |(l, t)| (Some(l), Some(t)));
                enriched_events.push(UnlinkEvent {
                    bridge: ev.bridge.clone(),
                    event_id: ev.event_id.clone(),
                    label,
                    occurred_at,
                });
            }
            let enriched = Suggestion::WorkstreamUnlinkEvents {
                events: enriched_events,
                reason: trimmed_reason.to_owned(),
            };
            let open_rows: Vec<(String, String, String)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT id, state_name, suggestion FROM proposals
                     WHERE workstream_id = ?1
                       AND json_extract(suggestion, '$.suggestion') = 'workstream.unlink_events'
                       AND state_name IN ('pending', 'deferred')
                     ORDER BY seq DESC",
                )?;
                stmt.query_map([ws.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?
            };
            for (raw_id, state_name, raw_sug) in open_rows {
                let Ok(Suggestion::WorkstreamUnlinkEvents {
                    events: existing_events,
                    ..
                }) = serde_json::from_str::<Suggestion>(&raw_sug)
                else {
                    continue;
                };
                if unlink_event_key_set(&existing_events) != seen {
                    continue;
                }
                if state_name != "pending" {
                    return Err(CallError::Refused(ApiError::new(
                        ApiErrorCode::Conflict,
                        "an unlink suggestion for these events is already deferred",
                    )));
                }
                let id: ProposalId = super::checked("proposal id", raw_id)?;
                tx.prepare_cached(
                    "UPDATE proposals SET suggestion = ?2, origin = ?3 WHERE id = ?1",
                )?
                .execute(params![
                    id.as_str(),
                    json(Some(&enriched))?,
                    origin_str(origin),
                ])?;
                super::workstreams::touch(&tx, ws, now)?;
                out.touched(ws);
                tx.commit()?;
                return Ok((id, out));
            }
            normalized_suggestion = Some(enriched);
        }
        let suggestion_to_save = normalized_suggestion.as_ref().unwrap_or(suggestion);
        let id = suggest(
            &tx,
            None,
            workstream,
            origin,
            suggestion_to_save,
            None,
            cause,
            session_seq,
            now,
            &mut out,
        )?
        .ok_or_else(|| StoreError::decode("suggestion", "not inserted"))?;
        if let Some(ws) = workstream {
            super::workstreams::touch(&tx, ws, now)?;
            out.touched(ws);
        }
        tx.commit()?;
        Ok((id, out))
    }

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

    /// `suggestions.accept`: executes a pending suggestion.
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
            Suggestion::SubagentLaunch {
                title,
                task,
                capability,
                model,
                why,
            } => {
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: row.workstream.clone(),
                    },
                    now,
                )?;
                out.subagent_launches.push(SubagentLaunchRequest {
                    workstream: row.workstream.clone(),
                    proposal: row.id.clone(),
                    title: title.clone(),
                    task: task.clone(),
                    capability: *capability,
                    model: model.clone(),
                    why: why.clone(),
                });
                if let Some(ws) = &row.workstream {
                    out.touched(ws);
                }
            }
            Suggestion::WorkstreamAddFolder { path, .. } => {
                let Some(ws) = &row.workstream else {
                    return Err(invalid("id", "workstream.add_folder requires a workstream"));
                };
                add_workstream_folder_in(&tx, ws, path, now)?;
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: Some(ws.clone()),
                    },
                    now,
                )?;
                out.touched(ws);
            }
            Suggestion::WorkstreamArchive { reason } => {
                let Some(ws) = &row.workstream else {
                    return Err(invalid("id", "workstream.archive requires a workstream"));
                };
                let was_raw: Option<String> = tx
                    .prepare_cached("SELECT state FROM workstreams WHERE id = ?1")?
                    .query_row([ws.as_str()], |r| r.get(0))
                    .optional()?;
                let Some(was_raw) = was_raw else {
                    return Err(super::not_found(format!("no workstream {ws}")));
                };
                let was = super::workstreams::read_state(&was_raw)?;
                if was != WorkstreamState::Archived {
                    tx.prepare_cached(
                        "UPDATE workstreams SET state = 'archived', updated_at = max(updated_at, ?2) WHERE id = ?1",
                    )?
                    .execute(params![ws.as_str(), now_ns(now)?])?;
                    add_workstream_change_activity(
                        &tx,
                        ws,
                        &format!("Archived workstream: {reason}"),
                        now,
                    )?;
                    out.activity_reset = true;
                }
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: Some(ws.clone()),
                    },
                    now,
                )?;
                withdraw_archive_suggestions(&tx, ws, now, &mut out)?;
                out.touched(ws);
            }
            Suggestion::WorkstreamUnlinkEvents { events, reason } => {
                let Some(ws) = &row.workstream else {
                    return Err(invalid(
                        "id",
                        "workstream.unlink_events requires a workstream",
                    ));
                };
                let ws_title: Option<String> = tx
                    .prepare_cached("SELECT title FROM workstreams WHERE id = ?1")?
                    .query_row([ws.as_str()], |r| r.get(0))
                    .optional()?;
                let Some(ws_title) = ws_title else {
                    return Err(super::not_found(format!("no workstream {ws}")));
                };
                let pairs: Vec<(BridgeId, EventId)> = events
                    .iter()
                    .map(|ev| (ev.bridge.clone(), ev.event_id.clone()))
                    .collect();
                let (removed, intake_through) =
                    crate::store::agents::categorizer::unlink_workstream_events_in(
                        &tx, ws, &ws_title, &pairs, reason, now,
                    )?;
                if let Some(seq) = intake_through {
                    out.advance_intake(seq);
                }
                let count = if removed > 0 { removed } else { events.len() };
                let noun = if count == 1 { "event" } else { "events" };
                add_workstream_change_activity(
                    &tx,
                    ws,
                    &format!("Unlinked {count} {noun}: {reason}"),
                    now,
                )?;
                super::workstreams::touch(&tx, ws, now)?;
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: Some(ws.clone()),
                    },
                    now,
                )?;
                withdraw_satisfied_unlink_suggestions(&tx, ws, now, &mut out)?;
                out.touched(ws);
            }
            Suggestion::GuidelineCreate {
                scope, name, text, ..
            } => {
                insert_guideline_in(
                    &tx,
                    &CreateGuideline {
                        scope: *scope,
                        name: name.clone(),
                        text: text.clone(),
                        enabled: true,
                    },
                    at,
                )?;
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: row.workstream.clone(),
                    },
                    now,
                )?;
            }
            Suggestion::GuidelineUpdate {
                guideline_id,
                scope,
                name,
                text,
                ..
            } => {
                let enabled: Option<bool> = tx
                    .prepare_cached("SELECT enabled FROM guidelines WHERE id = ?1")?
                    .query_row([guideline_id.as_str()], |r| r.get(0))
                    .optional()?;
                let Some(enabled) = enabled else {
                    return Err(super::not_found(format!("no guideline {guideline_id}")));
                };
                update_guideline_in(
                    &tx,
                    &UpdateGuideline {
                        id: guideline_id.clone(),
                        scope: *scope,
                        name: name.clone(),
                        text: text.clone(),
                        enabled,
                    },
                    at,
                )?;
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: row.workstream.clone(),
                    },
                    now,
                )?;
            }
            Suggestion::PromiseAdd { to, text, due } => {
                let Some(ws) = &row.workstream else {
                    return Err(invalid("id", "promise.add requires a workstream"));
                };
                add_commitment_in(
                    &tx,
                    &AddCommitment {
                        workstream: ws.clone(),
                        to: to.clone(),
                        text: text.clone(),
                        due: *due,
                    },
                    now,
                )?;
                add_workstream_change_activity(&tx, ws, &format!("Added promise: {text}"), now)?;
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: Some(ws.clone()),
                    },
                    now,
                )?;
                out.touched(ws);
            }
            Suggestion::BridgeSetup { .. } => {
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
        if row.workstream.is_some() {
            add_activity(&tx, &row, Happened::Disposition, now)?;
        }
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok((brief, out))
    }
}
