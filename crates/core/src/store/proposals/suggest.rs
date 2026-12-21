//! Suggestions: proposals the daemon runs itself when accepted (no bridge action leaves the
//! machine). Nothing approves a suggestion into a send.
//!
//! Supported variants:
//! - `subagent.launch`: marks accepted and emits [`SubagentLaunchRequest`] in `Executed`.
//! - `workstream.add_folder`: grants the local write folder and logs a `WorkstreamChange`.
//! - `workstream.archive`: archives the workstream, logs a `WorkstreamChange`, and resets Activity.
//! - `workstream.unlink_events`: unlinks unrelated events from the workstream and logs a `WorkstreamChange`.
//! - `playbook.create` / `playbook.update`: inserts or updates a plain-English playbook.
//! - `promise.add`: inserts a commitment on the workstream and logs a `WorkstreamChange`.
//! - `bridge.setup`: acknowledged so the app opens the bridge's settings.
//! - `rule.add`: records a learned `hide` rule and re-evaluates open proposals.

use std::collections::BTreeSet;

use armageddon_proto::local_api::bounds::MAX_GOAL_CHARS;
use armageddon_proto::local_api::ids::{PlaybookId, SessionId};
use armageddon_proto::local_api::playbooks::{CreatePlaybook, PlaybookBudget, UpdatePlaybook};
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Cause, MAX_UNLINK_EVENTS, Packet, ProposalOrigin, ProposalState, Suggestion,
    UnlinkEvent,
};
use armageddon_proto::local_api::rules::{
    FindingCategory, NewRule, RulePart, SUGGEST_AFTER, SUGGEST_WITHIN_DAYS,
};
use armageddon_proto::local_api::workstreams::{AddCommitment, WorkstreamState};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalBrief, ProposalId, StateName, WorkstreamId,
};
use armageddon_proto::{ActionKind, Actor, BridgeId, EventId, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::activity::add_workstream_change_activity;
use super::propose::json;
use super::workstreams::{add_commitment_in, add_workstream_folder_in};
use super::{
    CallError, Happened, Kind, Row, StoreError, add_activity, answer, conflict, invalid, load,
    load_or_not_found, ns, origin_str, set_state,
};
use crate::effects::{Executed, SubagentLaunchRequest};
use crate::store::playbooks::{insert_playbook_in, update_playbook_in};
use crate::store::rules;
use crate::store::time::from_ns;
use crate::store::{Store, now_ns};

pub(super) const HOLDING: &str = "SELECT id FROM proposals WHERE suggestion_key = ?1";

const UNDECIDED: [StateName; 3] = [StateName::Pending, StateName::Deferred, StateName::Hidden];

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
    playbook_id: Option<&PlaybookId>,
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
           (id, workstream_id, playbook_id, origin, created_at, about, cause,
            suggestion, state, state_name, state_at, needs_you, suggestion_key, agent_session)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?5, ?10, ?11, ?12)",
    )?
    .execute(params![
        id.as_str(),
        workstream.map(WorkstreamId::as_str),
        playbook_id.map(PlaybookId::as_str),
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

// ---------------------------------------------------------------------------------------------
// rule.add learning

const RULE_WINDOW_NS: i64 = SUGGEST_WITHIN_DAYS as i64 * 86_400 * 1_000_000_000;

pub(super) const FINDING_DISMISSALS_COUNT: &str = "SELECT count(*), min(at) FROM finding_dismissals
     WHERE bridge_id = ?1 AND kind = ?2 AND finding = ?3 AND at >= ?4";

fn finding_str(finding: &FindingCategory) -> Option<&'static str> {
    match finding {
        FindingCategory::Performance => Some("performance"),
        FindingCategory::Tests => Some("tests"),
        FindingCategory::Docs => Some("docs"),
        FindingCategory::Naming => Some("naming"),
        FindingCategory::Formatting => Some("formatting"),
        FindingCategory::Style => Some("style"),
        FindingCategory::Correctness | FindingCategory::Security | FindingCategory::Other(_) => {
            None
        }
    }
}

fn rule_key(bridge: &BridgeId, kind: &ActionKind, finding: &str) -> String {
    format!("rule.add:{}:{}:{finding}", bridge.as_str(), kind.as_str())
}

fn rule_suggestion_words(kind: &ActionKind, finding: &FindingCategory) -> (String, String) {
    let cat = finding_str(finding).unwrap_or("these");
    let cap = match finding {
        FindingCategory::Performance => "Performance",
        FindingCategory::Tests => "Tests",
        FindingCategory::Docs => "Docs",
        FindingCategory::Naming => "Naming",
        FindingCategory::Formatting => "Formatting",
        FindingCategory::Style => "Style",
        _ => "These",
    };
    if kind.as_str() == "change.comment" {
        (
            format!("{cap} review findings"),
            format!("Hide review findings about {cat}"),
        )
    } else {
        (format!("{cap} findings"), format!("Hide {cat} findings"))
    }
}

pub(super) fn clear_finding_dismissals(
    conn: &Connection,
    bridge: &BridgeId,
    kind: &ActionKind,
    findings: &[FindingCategory],
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(
        "DELETE FROM finding_dismissals WHERE bridge_id = ?1 AND kind = ?2 AND finding = ?3",
    )?;
    for finding in findings {
        if let Some(cat) = finding_str(finding) {
            stmt.execute(params![bridge.as_str(), kind.as_str(), cat])?;
        }
    }
    Ok(())
}

pub(super) fn on_dismiss(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    match &row.what {
        Kind::Action { .. } => record_finding_dismissal(conn, row, now, out),
        Kind::Suggestion(suggestion) => {
            if let Suggestion::RuleAdd {
                rule:
                    Some(NewRule {
                        does:
                            RulePart::Hide {
                                kind,
                                bridge: Some(bridge),
                                findings,
                            },
                        ..
                    }),
                ..
            } = suggestion.as_ref()
            {
                clear_finding_dismissals(conn, bridge, kind, findings)?;
            }
            Ok(())
        }
    }
}

pub(super) fn record_finding_dismissal(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let Kind::Action {
        bridge,
        kind,
        revision,
    } = &row.what
    else {
        return Ok(());
    };
    let packet_json: Option<String> = conn
        .prepare_cached(
            "SELECT packet FROM revisions
             WHERE proposal_id = ?1 AND n <= ?2 AND packet IS NOT NULL
             ORDER BY n DESC LIMIT 1",
        )?
        .query_row(params![row.id.as_str(), revision], |r| r.get(0))
        .optional()?;
    let Some(packet_json) = packet_json else {
        return Ok(());
    };
    let packet: Packet =
        serde_json::from_str(&packet_json).map_err(|e| StoreError::decode("packet", e))?;
    let Some(finding) = &packet.finding else {
        return Ok(());
    };
    let Some(cat) = finding_str(finding) else {
        return Ok(());
    };

    let at = now_ns(now)?;
    let cutoff = at.saturating_sub(RULE_WINDOW_NS);
    conn.prepare_cached(
        "INSERT INTO finding_dismissals (proposal_id, bridge_id, kind, finding, at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(proposal_id) DO NOTHING",
    )?
    .execute(params![
        row.id.as_str(),
        bridge.as_str(),
        kind.as_str(),
        cat,
        at
    ])?;
    conn.prepare_cached("DELETE FROM finding_dismissals WHERE at < ?1")?
        .execute([cutoff])?;

    if rules::hiding(conn, bridge, kind, finding)?.is_some() {
        return Ok(());
    }

    let key = rule_key(bridge, kind, cat);
    let held = holding(conn, &key)?;
    if let Some(held) = &held {
        if UNDECIDED.contains(&held.state.name()) {
            return Ok(());
        }
        if let ProposalState::Dismissed { at: dismissed_at } = held.state
            && at.saturating_sub(ns(dismissed_at)?) < RULE_WINDOW_NS
        {
            return Ok(());
        }
    }

    let (count, earliest): (i64, Option<i64>) = conn
        .prepare_cached(FINDING_DISMISSALS_COUNT)?
        .query_row(params![bridge.as_str(), kind.as_str(), cat, cutoff], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    if count < i64::from(SUGGEST_AFTER) {
        return Ok(());
    }
    let Some(earliest) = earliest else {
        return Ok(());
    };
    if let Some(held) = &held {
        conn.prepare_cached("UPDATE proposals SET suggestion_key = NULL WHERE id = ?1")?
            .execute([held.id.as_str()])?;
    }

    let dismissed = u32::try_from(count).unwrap_or(u32::MAX);
    let since = from_ns(earliest);
    let (name, rule_name) = rule_suggestion_words(kind, finding);
    let suggestion = Suggestion::RuleAdd {
        name,
        dismissed,
        since,
        rule: Some(NewRule {
            name: rule_name,
            does: RulePart::Hide {
                kind: kind.clone(),
                bridge: Some(bridge.clone()),
                findings: vec![finding.clone()],
            },
        }),
    };
    let cause = Cause::DismissedOften {
        count: dismissed,
        since,
    };
    let _ = suggest(
        conn,
        Some(&key),
        row.workstream.as_ref(),
        None,
        ProposalOrigin::System,
        &suggestion,
        None,
        Some(&cause),
        None,
        now,
        out,
    )?;
    Ok(())
}

pub(super) fn withdraw_covered_rule_suggestions(
    conn: &Connection,
    kind: &ActionKind,
    bridge: Option<&BridgeId>,
    findings: &[FindingCategory],
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let rows: Vec<(String, String)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT id, suggestion_key FROM proposals
             WHERE suggestion_key LIKE 'rule.add:%'
               AND state_name IN ('pending', 'deferred', 'hidden')
             ORDER BY seq",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    for (id, key) in rows {
        let Some(rest) = key.strip_prefix("rule.add:") else {
            continue;
        };
        let mut parts = rest.split(':');
        let (Some(br), Some(k), Some(f), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if k != kind.as_str()
            || bridge.is_some_and(|b| b.as_str() != br)
            || !findings.iter().any(|x| finding_str(x) == Some(f))
        {
            continue;
        }
        let id = super::checked("proposal id", id)?;
        if let Some(row) = load(conn, &id)? {
            withdraw(conn, &row, now, out)?;
            conn.prepare_cached("UPDATE proposals SET suggestion_key = NULL WHERE id = ?1")?
                .execute([row.id.as_str()])?;
        }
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
               AND state_name IN ('pending', 'deferred', 'hidden')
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
               AND state_name IN ('pending', 'deferred', 'hidden')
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
        playbook_id: Option<&PlaybookId>,
        cause: Option<&Cause>,
        now: jiff::Timestamp,
    ) -> Result<(ProposalId, Executed), CallError> {
        self.propose_suggestion_in(
            None,
            workstream,
            suggestion,
            origin,
            playbook_id,
            cause,
            now,
        )
    }

    /// Creates a new pending suggestion proposal attributed to `session`, recording
    /// `proposals.agent_session` so the session (and its workstream's Lead) can withdraw it.
    #[allow(clippy::too_many_arguments)]
    pub fn propose_suggestion_as_agent(
        &mut self,
        session: &SessionId,
        workstream: Option<&WorkstreamId>,
        suggestion: &Suggestion,
        origin: ProposalOrigin,
        playbook_id: Option<&PlaybookId>,
        cause: Option<&Cause>,
        now: jiff::Timestamp,
    ) -> Result<(ProposalId, Executed), CallError> {
        self.propose_suggestion_in(
            Some(session),
            workstream,
            suggestion,
            origin,
            playbook_id,
            cause,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn propose_suggestion_in(
        &mut self,
        session: Option<&SessionId>,
        workstream: Option<&WorkstreamId>,
        suggestion: &Suggestion,
        origin: ProposalOrigin,
        playbook_id: Option<&PlaybookId>,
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
                       AND state_name IN ('pending', 'deferred', 'hidden')
                     ORDER BY seq DESC LIMIT 1",
                )?
                .query_row([ws.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((raw_id, state_name)) = open {
                if state_name != "pending" {
                    return Err(CallError::Refused(ApiError::new(
                        ApiErrorCode::Conflict,
                        "an archive suggestion for this workstream is already deferred or hidden",
                    )));
                }
                let id: ProposalId = super::checked("proposal id", raw_id)?;
                tx.prepare_cached(
                    "UPDATE proposals
                     SET suggestion = ?2, playbook_id = coalesce(?3, playbook_id), origin = ?4
                     WHERE id = ?1",
                )?
                .execute(params![
                    id.as_str(),
                    json(Some(suggestion))?,
                    playbook_id.map(PlaybookId::as_str),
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
                       AND state_name IN ('pending', 'deferred', 'hidden')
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
                        "an unlink suggestion for these events is already deferred or hidden",
                    )));
                }
                let id: ProposalId = super::checked("proposal id", raw_id)?;
                tx.prepare_cached(
                    "UPDATE proposals
                     SET suggestion = ?2, playbook_id = coalesce(?3, playbook_id), origin = ?4
                     WHERE id = ?1",
                )?
                .execute(params![
                    id.as_str(),
                    json(Some(&enriched))?,
                    playbook_id.map(PlaybookId::as_str),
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
            playbook_id,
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
            Suggestion::PlaybookCreate {
                name,
                prompt,
                autonomy,
                model,
                ..
            } => {
                insert_playbook_in(
                    &tx,
                    &CreatePlaybook {
                        name: name.clone(),
                        enabled: true,
                        prompt: prompt.clone(),
                        autonomy: *autonomy,
                        model: model.clone(),
                        budget: PlaybookBudget::default(),
                        preset: None,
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
            Suggestion::PlaybookUpdate {
                playbook_id,
                name,
                prompt,
                autonomy,
                model,
                ..
            } => {
                let existing: Option<(bool, i64, i64, Option<i64>)> = tx
                    .prepare_cached(
                        "SELECT enabled, max_runs_per_hour, max_open_per_subject, per_run_micros
                         FROM playbooks WHERE id = ?1",
                    )?
                    .query_row([playbook_id.as_str()], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .optional()?;
                let Some((enabled, max_runs, max_open, per_run)) = existing else {
                    return Err(super::not_found(format!("no playbook {playbook_id}")));
                };
                update_playbook_in(
                    &tx,
                    &UpdatePlaybook {
                        id: playbook_id.clone(),
                        name: name.clone(),
                        enabled,
                        prompt: prompt.clone(),
                        autonomy: *autonomy,
                        model: model.clone(),
                        budget: PlaybookBudget {
                            max_runs_per_hour: u32::try_from(max_runs).unwrap_or(3),
                            max_open_per_subject: u32::try_from(max_open).unwrap_or(1),
                            per_run_micros: per_run.and_then(|v| u64::try_from(v).ok()),
                        },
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
            Suggestion::RuleAdd {
                dismissed, rule, ..
            } => {
                let Some(new_rule) = rule else {
                    return Err(invalid("id", "this suggestion has no rule to add"));
                };
                let hit = rules::insert_accepted_rule(&tx, &row.id, *dismissed, new_rule, now)?;
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: row.workstream.clone(),
                    },
                    now,
                )?;
                tx.prepare_cached("UPDATE proposals SET suggestion_key = NULL WHERE id = ?1")?
                    .execute([row.id.as_str()])?;
                if let RulePart::Hide {
                    kind,
                    bridge: Some(bridge),
                    findings,
                } = &new_rule.does
                {
                    clear_finding_dismissals(&tx, bridge, kind, findings)?;
                }
                super::reeval::on(&tx, &hit, &new_rule.does, now, &mut out)?;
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
