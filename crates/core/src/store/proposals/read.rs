//! The answers that read: `proposals.get`, `proposals.list` and the `inbox` snapshot, each
//! brought within its bound by proto's `fit`.

use crate::store::proposals::names_an_item;
use armageddon_proto::local_api::activity::Lag;
use armageddon_proto::local_api::inbox::{Counts, MAX_INBOX_ROWS, Watching};
use armageddon_proto::local_api::proposals::{
    ActionDetail, Draft, GetProposal, ListProposals, MAX_REVISIONS_SHOWN, Packet, ProposalFilter,
    ProposalPage, RevisionEntry, page_limit,
};
use armageddon_proto::local_api::{Behind, Context, Cursor, Inbox, Proposal, ProposalId, Summary};
use armageddon_proto::{BridgeId, Timestamp};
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

impl Store {
    /// `proposals.get`: the whole proposal, its current revision as it would be sent, then
    /// [`Proposal::fit`].
    pub fn proposal(&self, params: &GetProposal) -> Result<Proposal, CallError> {
        let row = load_or_not_found(&self.conn, &params.id)?;
        let brief = brief(&self.conn, &row)?;
        let action = match &row.what {
            Kind::Action { revision, .. } => Some(detail(&self.conn, &row.id, *revision)?),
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
        while let Some(row) = rows.next()? {
            let row = read_row(row)?;
            seqs.push(row.seq);
            briefs.push(brief(&self.conn, &row)?);
        }
        let more = briefs.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        if more {
            briefs.pop();
        }
        let mut page = ProposalPage {
            rows: briefs,
            next: None,
        };
        let dropped = page.fit();
        if more || dropped > 0 {
            page.next = page
                .rows
                .len()
                .checked_sub(1)
                .and_then(|last| seqs.get(last))
                .map(|seq| cursor(*seq))
                .transpose()?;
        }
        Ok(page)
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
            let mut item = brief(&tx, &read_row(row)?)?;
            item.breaks_through = rules.reason(&tx, &item.id)?;
            briefs.push(item);
        }
        let total = self.count(&format!("state_name IN {IN_INBOX}"), [])?;
        let shown = u32::try_from(briefs.len()).unwrap_or(u32::MAX);
        let (asks, waiting) = crate::store::agents::asks::inbox(&self.conn)?;
        if let Some(active) = &mut focus {
            active.held = rules.held(&tx, waiting)?;
        }
        let asks_shown = u32::try_from(asks.len()).unwrap_or(u32::MAX);
        let mut inbox = Inbox::new(
            briefs,
            total.saturating_sub(shown),
            Summary {
                needs_you: self.count("needs_you = 1", [])?.saturating_add(waiting),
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

/// A page's cursor: the last row's place in the newest-first order.
fn cursor(seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(seq.to_string().as_str()).map_err(|e| StoreError::decode("cursor", e))
}

/// An action's current revision and what it rests on: `proposals.get`'s `action`.
fn detail(conn: &Connection, id: &ProposalId, n: u32) -> Result<ActionDetail, StoreError> {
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
    Ok(ActionDetail {
        payload: current.payload,
        preconditions: current.preconditions,
        payload_hash: current.payload_hash,
        draft,
        packet,
        context,
        revisions,
        revisions_more: n.saturating_sub(shown),
    })
}
