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
//! - **`rule.add`** ("Hide findings like these?"), after five dismissals or *Don't bring me this*
//!   feedback within seven days on one kind, bridge and hideable finding category (rule 4). One
//!   card per key at once; none while an enabled rule already hides it; none again within seven
//!   days of dismissing one. Accepting records its exact [`NewRule`], enabled, with
//!   `RuleOrigin::Learned`, and runs re-evaluation in the same transaction (rule 3).

use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::bounds::cut_text;
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Cause, Packet, ProposalState, Suggestion,
};
use armageddon_proto::local_api::rules::{
    FindingCategory, NewRule, RulePart, SUGGEST_AFTER, SUGGEST_WITHIN_DAYS,
};
use armageddon_proto::local_api::workstreams::WorkstreamState;
use armageddon_proto::local_api::{ProposalBrief, StateName};
use armageddon_proto::{ActionKind, Actor, BridgeId, Event, FieldValue, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::propose::json;
use super::workstreams::{self, Arrived, LINKED_TO};
use super::{
    CallError, Happened, Kind, Row, StoreError, add_activity, answer, conflict, invalid, load,
    load_or_not_found, ns, set_state,
};
use crate::effects::Executed;
use crate::store::rules;
use crate::store::time::from_ns;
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

/// Seven-day rolling window (and dismiss cooldown) for `rule.add` suggestions, in nanoseconds.
const RULE_WINDOW_NS: i64 = SUGGEST_WITHIN_DAYS as i64 * 86_400 * 1_000_000_000;

/// Rolling count and earliest dismissal time for one `(bridge_id, kind, finding)` key within the
/// window, via `finding_dismissals_by_key`.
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

/// Clears stored dismissals for `(bridge, kind, findings)` once answered by accepting or
/// dismissing a `rule.add` card.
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

/// Called inside `proposals.dismiss`'s transaction after moving `row` to `Dismissed`.
/// For an action with a hideable finding, records the dismissal and suggests a `rule.add` card
/// on the fifth within seven days; for a `rule.add` suggestion, clears its key's dismissals
/// while keeping `suggestion_key` on the dismissed card for the seven-day cooldown.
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

/// Counts one dismissed or *Don't bring me this* proposal against its `(bridge, kind, finding)`
/// key (once per proposal), prunes rows older than seven days, and suggests a `rule.add` card
/// at [`SUGGEST_AFTER`] within [`SUGGEST_WITHIN_DAYS`].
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

    // None while an enabled rule already hides it.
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
    suggest(conn, &key, &suggestion, None, Some(&cause), now, out)
}

/// Withdraws any undecided `rule.add` suggestion covered by a `hide` rule that just turned on,
/// releasing its `suggestion_key`.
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
                // Mark accepted before re-evaluation so this card isn't seen as undecided.
                set_state(
                    &tx,
                    &row.id,
                    &ProposalState::Accepted {
                        at,
                        workstream: None,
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
        add_activity(&tx, &row, Happened::Disposition, now)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok((brief, out))
    }
}
