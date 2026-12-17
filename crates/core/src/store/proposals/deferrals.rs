//! A reviewed group of Pending suggestions. No action revision, agent session,
//! or Activity retention is needed to determine whether the group can be undone.

use super::{
    CallError, Happened, add_activity, checked, invalid, invalid_all, load_or_not_found, not_found,
    ns, read, set_state,
};
use crate::effects::{Effect, Executed};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError, now_ns};
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::bounds::{MAX_LABEL_CHARS, cut_text};
use armageddon_proto::local_api::ids::DeferralId;
use armageddon_proto::local_api::proposals::{
    Defer, DeferSuggestions, DeferralStatus, GetSuggestionDeferral, MAX_GROUP, Suggestion,
    SuggestionItem, SuggestionPreview, SuggestionReceipt, UndoDefer,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, ProposalState};
use jiff::ToSpan;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const PENDING: &str = "SELECT id,suggestion,suggestion_key,suggestion_generation,state
    FROM proposals INDEXED BY pending_suggestions
    WHERE state_name='pending' AND suggestion IS NOT NULL ORDER BY seq DESC LIMIT ?1";
const FOCUS: &str = "SELECT focus_start,focus_end FROM attention
    WHERE singleton=1 AND focus_start<=?1 AND focus_end>?1";
const REPLAY: &str = "SELECT id,digest FROM suggestion_deferrals WHERE key_hash=?1";
const LATEST: &str =
    "SELECT id FROM suggestion_deferrals WHERE seq=(SELECT max(seq) FROM suggestion_deferrals)";
const HEADER: &str = "SELECT seq,at,until,members,status FROM suggestion_deferrals WHERE id=?1";
const MEMBERS: &str = "SELECT m.item,m.proposal_id,m.generation,p.suggestion_generation,
    p.state_name,p.deferred_until,p.state FROM suggestion_members m
    JOIN proposals p ON p.id=m.proposal_id WHERE m.receipt=?1 ORDER BY m.position";

fn conflict(message: &'static str) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

fn corrupt() -> StoreError {
    StoreError::decode("suggestion deferral", "inconsistent receipt or suggestion")
}

fn bytes(value: &impl serde::Serialize) -> Result<Vec<u8>, StoreError> {
    serde_json::to_vec(value).map_err(|_| corrupt())
}

// Like the Inbox command, Monday on a Monday means next week. Reject clock
// overflow rather than accidentally scheduling an immediate return.
fn monday(now: jiff::Timestamp, zone: &TimeZone) -> Result<Timestamp, StoreError> {
    let today = now.to_zoned_datetime(zone.clone()).date();
    let days = 7 - i64::from(today.weekday().to_monday_zero_offset());
    let day = today
        .checked_add(days.days())
        .map_err(|_| StoreError::Clock(now.into()))?;
    let deadline = day
        .at(9, 0, 0, 0)
        .to_zoned_datetime(zone.clone())
        .map_err(|_| StoreError::Clock(now.into()))?;
    let at = deadline.timestamp();
    if deadline.date() != day || at <= now {
        return Err(StoreError::Clock(now.into()));
    }
    now_ns(at)?;
    Ok(at.into())
}

fn shorten(suggestion: &mut Suggestion) {
    match suggestion {
        Suggestion::WorkstreamStart {
            title, goal, links, ..
        } => {
            cut_text(title, MAX_LABEL_CHARS);
            *goal = None;
            links.clear();
        }
        Suggestion::RuleAdd { name, .. } => {
            cut_text(name, MAX_LABEL_CHARS);
        }
        Suggestion::BridgeSetup { .. } => {}
    }
}

fn preview(
    conn: &Connection,
    now: jiff::Timestamp,
    zone: &TimeZone,
) -> Result<SuggestionPreview, StoreError> {
    let until = monday(now, zone)?;
    // Preview cannot retire a Focus interval. Its active bounds distinguish
    // replacements even if every suggestion is still held.
    let focus: Option<(i64, i64)> = conn
        .prepare_cached(FOCUS)?
        .query_row([now_ns(now)?], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let rules = focus.map(|_| read::rules_at(conn, now, zone)).transpose()?;
    let mut digest = Sha256::new();
    digest.update(bytes(&(
        "defer-suggestions-v1",
        zone.iana_name(),
        until,
        focus,
    ))?);
    let mut stmt = conn.prepare_cached(PENDING)?;
    let mut rows = stmt.query([i64::try_from(MAX_GROUP + 1).map_err(|_| corrupt())?])?;
    let mut items = Vec::new();
    let mut too_many = false;
    while let Some(row) = rows.next()? {
        if items.len() == MAX_GROUP {
            items.clear();
            too_many = true;
            break;
        }
        let id = checked("proposal", row.get(0)?)?;
        let raw: String = row.get(1)?;
        let key: Option<String> = row.get(2)?;
        let generation: i64 = row.get(3)?;
        let state: String = row.get(4)?;
        if serde_json::from_str::<ProposalState>(&state).map_err(|_| corrupt())?
            != ProposalState::Pending
        {
            return Err(corrupt());
        }
        let held = match &rules {
            Some(rules) => rules.reason(conn, &id)?.is_none(),
            None => false,
        };
        // Bind complete local evidence before cutting anything for display.
        digest.update(bytes(&(&id, &raw, key, generation, state, held))?);
        let mut suggestion = serde_json::from_str(&raw).map_err(|_| corrupt())?;
        shorten(&mut suggestion);
        items.push(SuggestionItem {
            id,
            suggestion,
            held,
        });
    }
    digest.update(bytes(&(items.len(), too_many))?);
    let revision = checked(
        "suggestion revision",
        crate::token::base64url(&digest.finalize()),
    )?;
    let result = SuggestionPreview {
        revision,
        until,
        items,
        too_many,
    };
    result.check().map_err(|_| corrupt())?;
    Ok(result)
}

fn deferred(until: Timestamp) -> ProposalState {
    ProposalState::Deferred {
        until: Defer::Time { at: until },
    }
}

// One primary-key lookup per member. A replaced state never becomes the same
// decision again, even if it has identical JSON and timestamps.
fn receipt(
    tx: &Transaction,
    id: &DeferralId,
    now: jiff::Timestamp,
) -> Result<Option<SuggestionReceipt>, StoreError> {
    let mut header = tx.prepare_cached(HEADER)?;
    let mut rows = header.query([id.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let seq: i64 = row.get(0)?;
    let at = from_ns(row.get(1)?);
    let deadline: i64 = row.get(2)?;
    let until = from_ns(deadline);
    let count = usize::from(row.get::<_, u8>(3)?);
    let status: String = row.get(4)?;
    drop(rows);
    let mut items = Vec::new();
    let mut changed = false;
    let mut stmt = tx.prepare_cached(MEMBERS)?;
    let mut members = stmt.query([seq])?;
    while let Some(member) = members.next()? {
        let item: SuggestionItem =
            serde_json::from_str(&member.get::<_, String>(0)?).map_err(|_| corrupt())?;
        if item.id.as_str() != member.get::<_, String>(1)? {
            return Err(corrupt());
        }
        changed |= member.get::<_, i64>(2)? != member.get::<_, i64>(3)?
            || member.get::<_, String>(4)? != "deferred"
            || member.get::<_, Option<i64>>(5)? != Some(deadline)
            || serde_json::from_str::<ProposalState>(&member.get::<_, String>(6)?)
                .map_err(|_| corrupt())?
                != deferred(until);
        items.push(item);
    }
    if items.len() != count || !(1..=MAX_GROUP).contains(&count) {
        return Err(corrupt());
    }
    let status = match status.as_str() {
        "undone" => DeferralStatus::Undone,
        "expired" => DeferralStatus::Expired,
        "active" if now >= until.as_jiff() => {
            // Like Focus, an observed expiry must survive a clock rollback.
            tx.execute(
                "UPDATE suggestion_deferrals SET status='expired' WHERE seq=?1",
                [seq],
            )?;
            DeferralStatus::Expired
        }
        "active" if changed => DeferralStatus::Changed,
        "active" => DeferralStatus::Active,
        _ => return Err(corrupt()),
    };
    let result = SuggestionReceipt {
        id: id.clone(),
        at,
        until,
        items,
        status,
    };
    result.check().map_err(|_| corrupt())?;
    Ok(Some(result))
}

impl Store {
    /// The entire review, including suggestions held by Focus or omitted from the Inbox.
    pub fn preview_defer_suggestions(
        &self,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<SuggestionPreview, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let answer = preview(&tx, now, zone)?;
        tx.commit()?;
        Ok(answer)
    }

    /// Exact by receipt id or command key. Only an empty selector requests
    /// the latest receipt in commit order. Use the writer for the
    /// expiry latch. Reading the receipt never returns the proposals early.
    pub fn suggestion_deferral(
        &self,
        p: &GetSuggestionDeferral,
        now: jiff::Timestamp,
    ) -> Result<Option<SuggestionReceipt>, CallError> {
        p.check().map_err(invalid_all)?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let id = if let Some(id) = &p.id {
            id.clone()
        } else {
            let raw = if let Some(key) = &p.key {
                let hash = Sha256::digest(key.as_str().as_bytes());
                tx.prepare_cached(REPLAY)?
                    .query_row([&hash[..]], |r| r.get::<_, String>(0))
                    .optional()?
            } else {
                tx.prepare_cached(LATEST)?
                    .query_row([], |r| r.get::<_, String>(0))
                    .optional()?
            };
            let Some(raw) = raw else { return Ok(None) };
            checked("deferral id", raw)?
        };
        let result = receipt(&tx, &id, now)?;
        tx.commit()?;
        Ok(result)
    }

    /// Replay before rechecking Focus, calendar and all candidates. On fresh
    /// success the caller marks the Inbox and each member's Activity and
    /// carries a single WakeAt. A replay carries no changes.
    pub fn defer_suggestions(
        &mut self,
        p: &DeferSuggestions,
        now: jiff::Timestamp,
        zone: &TimeZone,
    ) -> Result<(SuggestionReceipt, Executed), CallError> {
        if p.key.as_str().trim().is_empty() {
            return Err(invalid("key", "a nonempty command key"));
        }
        let key = Sha256::digest(p.key.as_str().as_bytes());
        let digest = Sha256::digest(bytes(p)?);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<(String, Vec<u8>)> = tx
            .prepare_cached(REPLAY)?
            .query_row([&key[..]], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((id, original)) = previous {
            if original != digest[..] {
                return Err(conflict("This key already deferred a different selection."));
            }
            let result = receipt(&tx, &checked("deferral id", id)?, now)?.ok_or_else(corrupt)?;
            tx.commit()?;
            return Ok((result, Executed::default()));
        }
        let review = preview(&tx, now, zone)?;
        if review.too_many
            || review.items.is_empty()
            || p.until != review.until
            || p.revision != review.revision
        {
            return Err(conflict(
                "Review the current suggestions and return time again.",
            ));
        }
        let id = crate::ids::deferral_id(now)?;
        let result = SuggestionReceipt {
            id,
            at: now.into(),
            until: review.until,
            items: review.items,
            status: DeferralStatus::Active,
        };
        result.check().map_err(|_| corrupt())?;
        tx.execute(
            "INSERT INTO suggestion_deferrals(id,key_hash,digest,at,until,members)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                result.id.as_str(),
                &key[..],
                &digest[..],
                now_ns(now)?,
                ns(result.until)?,
                i64::try_from(result.items.len()).map_err(|_| corrupt())?
            ],
        )?;
        let seq = tx.last_insert_rowid();
        let mut out = Executed::default();
        for (position, item) in result.items.iter().enumerate() {
            let row = load_or_not_found(&tx, &item.id)?;
            if !row.is_suggestion() || row.state != ProposalState::Pending {
                return Err(corrupt().into());
            }
            set_state(&tx, &row.id, &deferred(result.until), now)?;
            out.activity
                .push(add_activity(&tx, &row, Happened::Disposition, now)?);
            let saved = tx
                .prepare_cached(
                    "INSERT INTO suggestion_members(receipt,position,proposal_id,item,generation)
                SELECT ?1,?2,id,?3,suggestion_generation FROM proposals WHERE id=?4",
                )?
                .execute(params![
                    seq,
                    i64::try_from(position).map_err(|_| corrupt())?,
                    serde_json::to_string(item).map_err(|_| corrupt())?,
                    row.id.as_str()
                ])?;
            if saved != 1 {
                return Err(corrupt().into());
            }
        }
        out.effects.push(Effect::WakeAt { at: result.until });
        tx.commit()?;
        Ok((result, out))
    }

    /// A changed member invalidates the whole group. Only Pending suggestions
    /// can enter this command, so the exact previous state needs no history scan.
    pub fn undo_defer(
        &mut self,
        p: &UndoDefer,
        now: jiff::Timestamp,
    ) -> Result<(SuggestionReceipt, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut result =
            receipt(&tx, &p.id, now)?.ok_or_else(|| not_found("Unknown suggestion deferral."))?;
        let mut out = Executed::default();
        if result.status == DeferralStatus::Active {
            for item in &result.items {
                set_state(&tx, &item.id, &ProposalState::Pending, now)?;
                out.returned.push(item.id.clone());
            }
            tx.execute(
                "UPDATE suggestion_deferrals SET status='undone' WHERE id=?1",
                [p.id.as_str()],
            )?;
            result.status = DeferralStatus::Undone;
        }
        tx.commit()?;
        Ok((result, out))
    }
}

#[test]
fn deferral_queries_visit_one_bounded_index_range_in_order() {
    let store = crate::store::tests::blank();
    for (sql, index) in [
        (PENDING, "pending_suggestions"),
        (FOCUS, "INTEGER PRIMARY KEY"),
        (REPLAY, "sqlite_autoindex_suggestion_deferrals"),
        (HEADER, "sqlite_autoindex_suggestion_deferrals"),
        (LATEST, "INTEGER PRIMARY KEY"),
        (MEMBERS, "PRIMARY KEY"),
        (MEMBERS, "sqlite_autoindex_proposals"),
    ] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let params = rusqlite::params_from_iter(vec![0; stmt.parameter_count()]);
        let plan = stmt
            .query_map(params, |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains(index) && !plan.contains("SCAN") && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
