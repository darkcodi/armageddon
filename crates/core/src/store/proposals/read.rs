//! The answers that read: `proposals.get`, `proposals.list` and the `inbox` snapshot, each
//! brought within its bound by proto's `fit`.

use crate::store::proposals::names_an_item;
use armageddon_proto::local_api::activity::Lag;
use armageddon_proto::local_api::inbox::{Counts, MAX_INBOX_ROWS, Watching};
use armageddon_proto::local_api::proposals::{
    ActionDetail, Draft, GetProposal, ListProposals, MAX_REVISIONS_SHOWN, Packet,
    PreconditionDisplay, ProposalFilter, ProposalPage, RevisionEntry, page_limit,
};
use armageddon_proto::local_api::triage::MAX_INBOX_EVENTS;
use armageddon_proto::local_api::{
    Behind, Context, Cursor, Inbox, Proposal, ProposalBrief, Summary,
};
use armageddon_proto::{BridgeId, PreconditionName, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    CallError, Kind, ROW_COLUMNS, brief, invalid, load_or_not_found, ns, read_revision, read_row,
};
use crate::attention::Calendar;
use crate::coverage::Health;
use crate::store::attention;
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};
use jiff::tz::TimeZone;

/// The states the Inbox carries: those waiting on you, and those counting down or sending.
pub(in crate::store) const IN_INBOX: &str = "('pending', 'stale', 'unknown', 'failed', 'not_sent', 'expired', \
                        'counting_down', 'sending')";

/// The states the *Decided* filter shows, and `decided_today` counts.
const DECIDED: &str = "('sent', 'rejected', 'dismissed', 'accepted')";

/// The Inbox's rows, at most `?1`: newest first, suggestions after the rest.
pub(super) fn inbox_rows() -> String {
    format!(
        "SELECT {ROW_COLUMNS} FROM proposals WHERE state_name IN {IN_INBOX}
         ORDER BY suggestion IS NOT NULL, seq DESC LIMIT ?1"
    )
}

/// Whether a cursor names a proposal, of the workstream `?2` when one is asked for: in the
/// filter or not, since a card leaves a filter between pages.
pub(super) const NAMED: &str =
    "SELECT 1 FROM proposals WHERE seq = ?1 AND (?2 IS NULL OR workstream_id IS ?2)";

pub(super) fn rules_at(
    conn: &Connection,
    now: jiff::Timestamp,
    zone: &TimeZone,
) -> Result<attention::Rules, StoreError> {
    let settings = attention::read(conn)?;
    attention::Rules::new(&settings, Calendar::new(&settings, zone).date(now))
}

fn card(
    conn: &Connection,
    row: &super::Row,
    rules: Option<&attention::Rules>,
) -> Result<ProposalBrief, StoreError> {
    let mut item = brief(conn, row)?;
    if let Some(rules) = rules {
        item.breaks_through = rules.reason(conn, &item.id)?;
    }
    Ok(item)
}

impl Store {
    /// `proposals.get`: the whole proposal, its current revision as it would be sent, then
    /// [`Proposal::fit`].
    pub fn proposal(&self, params: &GetProposal) -> Result<Proposal, CallError> {
        let row = load_or_not_found(&self.conn, &params.id)?;
        self.proposal_detail(&row, None)
    }

    /// The socket's proposal, with the Inbox's live evidence even outside Focus.
    pub fn proposal_in(
        &self,
        params: &GetProposal,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<Proposal, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let row = load_or_not_found(&tx, &params.id)?;
        let rules = rules_at(&tx, now, zone)?;
        let result = self.proposal_detail(&row, Some(&rules))?;
        tx.commit()?;
        Ok(result)
    }

    fn proposal_detail(
        &self,
        row: &super::Row,
        rules: Option<&attention::Rules>,
    ) -> Result<Proposal, CallError> {
        let brief = card(&self.conn, row, rules)?;
        let action = match &row.what {
            Kind::Action { revision, .. } => Some(detail(&self.conn, row, *revision)?),
            Kind::Suggestion(_) => None,
        };
        let mut proposal = Proposal { brief, action };
        proposal.fit();
        Ok(proposal)
    }

    /// `proposals.list`: a filter's proposals, newest first, a page at a time. `before` is the
    /// `next` of the page before; one this store didn't make, or that names no proposal of the
    /// workstream asked for, is `invalid_params` at `before`.
    pub fn proposal_page(&self, params: &ListProposals) -> Result<ProposalPage, CallError> {
        self.proposal_rows(params, None)
    }

    /// One local date and one snapshot of settings and evidence for the whole page.
    pub fn proposal_page_in(
        &self,
        params: &ListProposals,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<ProposalPage, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let result = self.proposal_rows(params, Some((now, zone)))?;
        tx.commit()?;
        Ok(result)
    }

    fn proposal_rows(
        &self,
        params: &ListProposals,
        at: Option<(jiff::Timestamp, &TimeZone)>,
    ) -> Result<ProposalPage, CallError> {
        let before = match &params.before {
            Some(cursor) => cursor
                .as_str()
                .parse::<i64>()
                .map_err(|_| invalid("before", "not a cursor this daemon gave"))?,
            None => i64::MAX,
        };
        if params.before.is_some() {
            names_an_item(
                &self.conn,
                NAMED,
                params![before, params.workstream.as_ref().map(|w| w.as_str())],
            )?;
        }
        let rules = at
            .map(|(now, zone)| rules_at(&self.conn, now, zone))
            .transpose()?;
        let filter = match params.filter {
            ProposalFilter::NeedsYou => "needs_you = 1".to_owned(),
            ProposalFilter::Deferred => "state_name = 'deferred'".to_owned(),
            ProposalFilter::Hidden => "state_name = 'hidden'".to_owned(),
            ProposalFilter::Decided => format!("state_name IN {DECIDED}"),
        };
        let limit = page_limit(params.limit);
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ROW_COLUMNS} FROM proposals
             WHERE {filter} AND seq < ?1 AND (?2 IS NULL OR workstream_id = ?2)
             ORDER BY seq DESC LIMIT ?3"
        ))?;
        let mut rows = stmt.query(params![
            before,
            params.workstream.as_ref().map(|w| w.as_str()),
            i64::from(limit) + 1
        ])?;
        let mut seqs = Vec::new();
        let mut briefs = Vec::new();
        let mut more = false;
        while let Some(row) = rows.next()? {
            if briefs.len() == limit as usize {
                more = true;
                break;
            }
            let row = read_row(row)?;
            seqs.push(row.seq);
            briefs.push(card(&self.conn, &row, rules.as_ref())?);
        }
        Ok(finish_page(briefs, &seqs, more)?)
    }

    /// Compatibility for callers supplying the machine's midnight for decided_today.
    /// Use [`Store::inbox_in`] to supply one zone for the entire snapshot.
    pub fn inbox(&self, now: jiff::Timestamp, midnight: Timestamp) -> Result<Inbox, StoreError> {
        self.snapshot(now, &TimeZone::system(), Some(midnight))
    }

    /// The `inbox` snapshot at `now`, newest first, suggestions last. Compute the
    /// full counts before fitting rows and asks to their wire bounds.
    ///
    /// `behind` holds the scopes coverage finds stale or failing; the daemon adds the bridges
    /// its runtime finds degraded or failed (I5).
    ///
    /// The agents' asks waiting for you, newest first, beside the rows; `needs_you` counts
    /// them with the proposals that need you.
    pub fn inbox_in(&self, now: jiff::Timestamp, zone: &TimeZone) -> Result<Inbox, StoreError> {
        self.snapshot(now, zone, None)
    }

    fn snapshot(
        &self,
        now: jiff::Timestamp,
        zone: &TimeZone,
        midnight: Option<Timestamp>,
    ) -> Result<Inbox, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let mut focus = attention::observe(&tx, now)?.0;
        let settings = attention::read(&tx)?;
        let calendar = Calendar::new(&settings, zone);
        let today = calendar.date(now);
        let midnight = midnight
            .or_else(|| calendar.start_of_day(today).map(Timestamp::from))
            .ok_or(StoreError::Clock(now.into()))?;
        let rules = attention::Rules::new(&settings, today)?;
        let mut stmt = self.conn.prepare_cached(&inbox_rows())?;
        let mut rows = stmt.query([i64::try_from(MAX_INBOX_ROWS).unwrap_or(i64::MAX)])?;
        let mut briefs = Vec::new();
        while let Some(row) = rows.next()? {
            briefs.push(card(&tx, &read_row(row)?, Some(&rules))?);
        }
        let total = self.count(&format!("state_name IN {IN_INBOX}"), [])?;
        let shown = u32::try_from(briefs.len()).unwrap_or(u32::MAX);
        let (asks, waiting) = crate::store::agents::asks::inbox(&tx)?;
        let (events, total_events) =
            crate::store::agents::triage::inbox_events(&tx, MAX_INBOX_EVENTS)?;
        if let Some(active) = &mut focus {
            active.held = rules.held(&tx, waiting.saturating_add(total_events))?;
        }
        let asks_shown = u32::try_from(asks.len()).unwrap_or(u32::MAX);
        let events_shown = u32::try_from(events.len()).unwrap_or(u32::MAX);
        let mut inbox = Inbox::new(
            briefs,
            total.saturating_sub(shown),
            Summary {
                needs_you: self
                    .count("needs_you = 1", [])?
                    .saturating_add(waiting)
                    .saturating_add(total_events),
                counts: Counts {
                    deferred: self.count("state_name = 'deferred'", [])?,
                    hidden: self.count("state_name = 'hidden'", [])?,
                    decided_today: self.count(
                        &format!("state_name IN {DECIDED} AND state_at >= ?1"),
                        [ns(midnight)?],
                    )?,
                },
                behind: self.behind(now)?,
                watching: self.watching()?,
                focus,
            },
        );
        inbox.asks = asks;
        inbox.asks_more = waiting.saturating_sub(asks_shown);
        inbox.events = events;
        inbox.events_more = total_events.saturating_sub(events_shown);
        tx.commit()?;
        inbox.fit();
        Ok(inbox)
    }

    fn count<P: rusqlite::Params>(&self, filter: &str, params: P) -> Result<u32, StoreError> {
        let n: i64 = self
            .conn
            .prepare_cached(&format!("SELECT count(*) FROM proposals WHERE {filter}"))?
            .query_row(params, |row| row.get(0))?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Each scope of an enabled bridge that coverage finds stale or failing (I3).
    fn behind(&self, now: jiff::Timestamp) -> Result<Vec<Behind>, StoreError> {
        let mut out = Vec::new();
        for bridge in self.bridges()?.into_iter().filter(|b| b.enabled) {
            for coverage in self.coverage_all(&bridge.id, now)? {
                match coverage.health {
                    Health::Fresh => {}
                    Health::Stale { since } => out.push(Behind {
                        bridge: bridge.id.clone(),
                        lag: Lag::Stale,
                        scope: Some(coverage.scope),
                        complete_until: coverage.complete_until,
                        since,
                    }),
                    Health::Broken => {
                        let since = self.failing_since(&bridge.id, coverage.scope.as_str())?;
                        out.push(Behind {
                            bridge: bridge.id.clone(),
                            lag: Lag::Failing,
                            scope: Some(coverage.scope),
                            complete_until: None,
                            since,
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// When a broken scope's run of failed reports began: the oldest of its latest three, which
    /// are all `failed` when it is broken.
    fn failing_since(&self, bridge: &BridgeId, scope: &str) -> Result<Timestamp, StoreError> {
        Ok(from_ns(crate::store::report::failing_since(
            &self.conn, bridge, scope,
        )?))
    }

    /// "Watching 5 sources · checked 2 min ago": the enabled bridges, and when the latest
    /// complete scan of any of them arrived.
    fn watching(&self) -> Result<Watching, StoreError> {
        let (bridges, checked): (i64, Option<i64>) = self.conn.query_row(
            "SELECT (SELECT count(*) FROM bridges WHERE enabled = 1),
                    (SELECT max(s.received_at) FROM scan_reports s
                       JOIN bridges b ON b.bridge_id = s.bridge_id
                     WHERE s.status = 'complete' AND b.enabled = 1)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(Watching {
            bridges: u32::try_from(bridges).unwrap_or(u32::MAX),
            checked_at: checked.map(from_ns),
        })
    }
}

/// Reserve space for the widest sequence before fitting a continued page.
/// A final page can use its whole budget unless fitting itself drops rows.
fn finish_page(
    rows: Vec<ProposalBrief>,
    seqs: &[i64],
    more: bool,
) -> Result<ProposalPage, StoreError> {
    let mut page = ProposalPage { rows, next: None };
    if !more && page.fit() == 0 {
        return Ok(page);
    }
    page.next = Some(cursor(i64::MAX)?);
    page.fit();
    page.next = page
        .rows
        .len()
        .checked_sub(1)
        .and_then(|last| seqs.get(last))
        .copied()
        .map(cursor)
        .transpose()?;
    Ok(page)
}

/// A page's cursor is the last retained row's sequence.
fn cursor(seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(seq.to_string().as_str()).map_err(|e| StoreError::decode("cursor", e))
}

/// An action's current revision and what it rests on: `proposals.get`'s `action`.
fn detail(conn: &Connection, row: &super::Row, n: u32) -> Result<ActionDetail, StoreError> {
    use armageddon_proto::local_api::wire::BridgeChange;

    let id = &row.id;
    let bridge_change = if row.orphaned {
        Some(super::removed::bridge_change(conn, id)?.unwrap_or(BridgeChange::Removed))
    } else {
        None
    };
    let current = super::revision(conn, id, n)?;
    let (packet, context): (String, String) = conn
        .prepare_cached(
            "SELECT packet, context FROM revisions
             WHERE proposal_id = ?1 AND n <= ?2 AND packet IS NOT NULL
             ORDER BY n DESC LIMIT 1",
        )?
        .query_row(params![id.as_str(), n], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let packet: Packet =
        serde_json::from_str(&packet).map_err(|e| StoreError::decode("packet", e))?;
    let context: Context =
        serde_json::from_str(&context).map_err(|e| StoreError::decode("context", e))?;
    let draft: Option<(u32, String, i64)> = conn
        .prepare_cached(
            "SELECT base_revision, payload, saved_at FROM drafts WHERE proposal_id = ?1",
        )?
        .query_row([id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let draft = draft
        .map(|(base_revision, payload, saved_at)| {
            Ok::<_, StoreError>(Draft {
                base_revision,
                payload: serde_json::from_str(&payload)
                    .map_err(|e| StoreError::decode("draft", e))?,
                saved_at: from_ns(saved_at),
            })
        })
        .transpose()?;

    let mut stmt = conn.prepare_cached(
        "SELECT n, payload, preconditions, payload_hash, author, created_at FROM revisions
         WHERE proposal_id = ?1 ORDER BY n DESC LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![
        id.as_str(),
        i64::try_from(MAX_REVISIONS_SHOWN).unwrap_or(i64::MAX)
    ])?;
    let mut revisions = Vec::new();
    while let Some(row) = rows.next()? {
        let n: u32 = row.get(0)?;
        let hash: String = row.get(3)?;
        let author: String = row.get(4)?;
        let r = read_revision(row.get(1)?, row.get(2)?, &hash, &author, row.get(5)?)?;
        revisions.push(RevisionEntry {
            revision: n,
            payload: r.payload,
            preconditions: r.preconditions,
            payload_hash: r.payload_hash,
            by: r.author,
            at: r.at,
        });
    }
    let shown = u32::try_from(revisions.len()).unwrap_or(u32::MAX);
    let (recheck_count, recheck_requires_ask) = super::recheck_state(conn, id)?;
    let mut precondition_displays = read_precondition_displays(conn, id, n)?;
    if precondition_displays.is_empty()
        && let Kind::Action { bridge, .. } = &row.what
    {
        for (name_str, val) in current.preconditions.as_map() {
            if let Ok(name) = PreconditionName::try_from(name_str.as_str()) {
                precondition_displays.push(PreconditionDisplay {
                    bridge: bridge.clone(),
                    about: name.as_str().replace(['.', '_'], " "),
                    name,
                    value: val.clone(),
                    is_default: false,
                });
            }
        }
    }
    let mut depends_on = read_dependent_refs(conn, id)?;
    if depends_on.is_empty() {
        let target: Option<String> = conn
            .prepare_cached("SELECT target FROM proposals WHERE id = ?1")?
            .query_row([id.as_str()], |r| r.get(0))?;
        if let Some(t) = target
            && let Ok(r) = Ref::try_from(t.as_str())
        {
            depends_on.push(r);
        }
    }
    Ok(ActionDetail {
        bridge_change,
        payload: current.payload,
        preconditions: current.preconditions,
        precondition_displays,
        depends_on,
        recheck_count,
        recheck_requires_ask,
        payload_hash: current.payload_hash,
        draft,
        packet,
        context,
        revisions,
        revisions_more: n.saturating_sub(shown),
    })
}

pub(super) fn read_precondition_displays(
    conn: &Connection,
    id: &armageddon_proto::local_api::ProposalId,
    revision: u32,
) -> Result<Vec<PreconditionDisplay>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT bridge_id, name, about, value, is_default
         FROM proposal_preconditions
         WHERE proposal_id = ?1 AND revision = ?2
         ORDER BY is_default DESC, bridge_id ASC, name ASC",
    )?;
    let mut rows = stmt.query(params![id.as_str(), revision])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let bridge = BridgeId::try_from(row.get::<_, String>(0)?)
            .map_err(|e| StoreError::decode("bridge id", e))?;
        let name = PreconditionName::try_from(row.get::<_, String>(1)?)
            .map_err(|e| StoreError::decode("precondition name", e))?;
        let about: String = row.get(2)?;
        let value_json: String = row.get(3)?;
        let value = serde_json::from_str(&value_json)
            .map_err(|e| StoreError::decode("precondition value", e))?;
        let is_default: bool = row.get(4)?;
        out.push(PreconditionDisplay {
            bridge,
            name,
            about,
            value,
            is_default,
        });
    }
    Ok(out)
}

pub(super) fn read_dependent_refs(
    conn: &Connection,
    id: &armageddon_proto::local_api::ProposalId,
) -> Result<Vec<Ref>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT ref FROM proposal_dependent_refs WHERE proposal_id = ?1 ORDER BY ref ASC",
    )?;
    let mut rows = stmt.query([id.as_str()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let r = Ref::try_from(row.get::<_, String>(0)?)
            .map_err(|e| StoreError::decode("dependent ref", e))?;
        out.push(r);
    }
    Ok(out)
}

#[test]
fn proposal_page_reserves_the_cursor_at_the_exact_byte_boundary() {
    use armageddon_proto::local_api::BreakThrough;
    use armageddon_proto::local_api::bounds::{MAX_PAGE_BYTES, json_len};
    use serde_json::json;

    // Two hundred real briefs always fit. Feed the finisher a bounded larger
    // set of already decorated rows to exercise byte shedding independently.
    let mut row = super::tests::fixture_states().remove(0);
    row.why_now = Some(String::new());
    row.breaks_through = Some(BreakThrough::DirectMessage {
        from: serde_json::from_value(
            json!({"id":"U","name":"\u{1}".repeat(200),"display_name":"\u{1}".repeat(200)}),
        )
        .unwrap(),
    });
    row.fit();
    let mut page = ProposalPage {
        rows: vec![],
        next: Some(cursor(i64::MAX).unwrap()),
    };
    let count = (MAX_PAGE_BYTES - json_len(&page) + 1) / (json_len(&row) + 1);
    assert!((200..5000).contains(&count));
    page.rows = vec![row; count];
    let seqs: Vec<_> = (0..count).map(|n| i64::MAX - 1 - n as i64).collect();
    let mut pad = MAX_PAGE_BYTES - json_len(&page);
    for (n, row) in page.rows.iter_mut().enumerate() {
        row.id = format!("prop_01JFP0000000000000000{n:05}").parse().unwrap();
        row.why_now = Some("x".repeat(pad.min(199)));
        pad = pad.saturating_sub(199);
    }
    assert_eq!(json_len(&page), MAX_PAGE_BYTES);
    let full = finish_page(page.rows, &seqs, true).unwrap();
    assert_eq!(json_len(&full), MAX_PAGE_BYTES);
    assert_eq!(full.next, Some(cursor(seqs[count - 1]).unwrap()));
    let mut rows = full.rows;
    rows[0].why_now.as_mut().unwrap().push('x');
    let last = rows.last().unwrap().clone();
    let first = finish_page(rows, &seqs, true).unwrap();
    assert_eq!(first.rows.len(), count - 1);
    assert_eq!(first.next, Some(cursor(seqs[count - 2]).unwrap()));
    assert!(json_len(&first) <= MAX_PAGE_BYTES);
    let end = finish_page(vec![last.clone()], &seqs[count - 1..], false).unwrap();
    assert_eq!(end.rows, [last]);
    assert_eq!(end.next, None);
}
