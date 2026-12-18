//! What the executor does on its own: when a wake comes due, when the daemon starts again, and
//! when a bridge comes back; and *Check*.

use armageddon_proto::local_api::recent::CheckAction;
use armageddon_proto::{BridgeId, IdempotencyKey, Timestamp};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::send::send;
use super::{ActionState, Calling, WakeFor, Why, ask, finish, keys, load, posts};
use crate::effects::Executed;
use crate::store::proposals::{CallError, countdown, not_found, workstreams};
use crate::store::{Store, StoreError};

pub(super) const CURRENT_CALL: &str = "SELECT 1 FROM actions a
    JOIN bridges b USING (bridge_id) JOIN hellos h USING (bridge_id)
    LEFT JOIN proposal_heads r ON r.proposal_id=a.proposal_id AND r.n=a.revision
    LEFT JOIN fix_intake f ON f.proposal=a.proposal_id
    WHERE a.idempotency_key = ?1 AND a.bridge_id = ?2 AND a.call = ?3
      AND a.orphaned_at IS NULL AND b.removing = 0 AND b.enabled = 1
      AND ((?4 AND a.calling = 'post' AND a.state = 'sent' AND a.acked_at IS NULL
            AND r.stale_at IS NULL AND (f.proposal IS NULL OR f.stage='proposed'))
        OR (NOT ?4 AND (a.calling = 'check' OR
            (a.calling IN ('get', 'deadline', 'resume') AND a.state IN ('sent', 'accepted')))))";

impl Store {
    /// Check a queued effect at dispatch, under the daemon’s registration
    /// permit. Only the exact outstanding call for a current sender can run.
    pub fn action_call_current(
        &self,
        bridge: &BridgeId,
        key: &IdempotencyKey,
        call: u32,
        post: bool,
    ) -> Result<bool, StoreError> {
        self.current_call(bridge, key, call, post, None)
    }

    /// Check a queued action immediately after obtaining capacity. The
    /// clockless method refuses incident POSTs. Checks of attempted work
    /// remain available after the incident or permission ends.
    pub fn action_call_current_at(
        &self,
        bridge: &BridgeId,
        key: &IdempotencyKey,
        call: u32,
        post: bool,
        now: jiff::Timestamp,
    ) -> Result<bool, StoreError> {
        self.current_call(bridge, key, call, post, Some(now))
    }

    fn current_call(
        &self,
        bridge: &BridgeId,
        key: &IdempotencyKey,
        call: u32,
        post: bool,
        now: Option<jiff::Timestamp>,
    ) -> Result<bool, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let current = tx.prepare_cached(CURRENT_CALL)?.exists(params![
            key.as_str(),
            bridge.as_str(),
            call,
            post
        ])?;
        if !current || !post {
            return Ok(current);
        }
        let Some(action) = load(&tx, key)? else {
            return Ok(false);
        };
        if let Some(now) = now
            && Timestamp::from(now) >= action.approval.deadline
        {
            return Ok(false);
        }
        if super::check::before_sending_read_only(&tx, &action, now.map(Timestamp::from))?.is_some()
        {
            return Ok(false);
        }
        let bound: Option<(String, String)> = tx
            .prepare_cached(
                "SELECT p.proposal,a.by FROM approvals a
 JOIN incident_posts p ON p.proposal=a.proposal_id WHERE a.idempotency_key=?1",
            )?
            .query_row([key.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((id, by)) = bound else {
            return Ok(true);
        };
        use armageddon_proto::local_api::Approver;
        let by = match by.as_str() {
            "you" => Approver::You,
            "auto" => Approver::Auto,
            "countdown" => Approver::Countdown,
            _ => return Ok(false),
        };
        super::super::incident::guard::allowed(
            &tx,
            &super::super::checked("incident proposal", id)?,
            by,
            now,
        )
    }

    /// The earliest wake of any action with no call in flight, a live countdown's end, a
    /// deferral's time, a live watch's expiry, a watched scope's time to go stale or the oldest
    /// triage record's end: when to call [`Store::wake`].
    pub fn next_wake(&self) -> Result<Option<Timestamp>, StoreError> {
        if self
            .conn
            .prepare_cached("SELECT 1 FROM fix_invalidations LIMIT 1")?
            .exists([])?
            || crate::store::proposals::push_invalidations(&self.conn)?
        {
            return Ok(Some(crate::store::time::from_ns(i64::MIN)));
        }
        let action: Option<i64> = self.conn.query_row(
            "SELECT min(wake_at) FROM actions WHERE wake_at IS NOT NULL AND calling IS NULL",
            [],
            |row| row.get(0),
        )?;
        let at = [
            action,
            super::local::next(&self.conn)?,
            countdown::next(&self.conn)?,
            workstreams::next(&self.conn)?,
            workstreams::done::next(&self.conn, &self.zone())?,
            crate::store::pins::next(&self.conn)?,
            crate::store::lapses::next(&self.conn)?,
            crate::store::agents::triage::next(&self.conn)?,
            if self.incident_intake_enabled
                || self
                    .conn
                    .prepare_cached("SELECT 1 FROM incident_posts LIMIT 1")?
                    .exists([])?
            {
                crate::store::agents::incident::next(&self.conn)?
            } else {
                None
            },
        ]
        .into_iter()
        .flatten()
        .min();
        Ok(at.map(crate::store::time::from_ns))
    }

    /// Drain retired moves before processing the next batch of timers. Each countdown whose `sends_at` has passed, the earliest
    /// first: it is reserved under its approval and sent, or `expired` past its deadline. Then
    /// each deferral whose time has come and each watch past its expiry. A deferral returns
    /// without sending. Then each scope whose time to go stale has come: its stale
    /// lapse opens. Then triage's records past their 30 days go, a batch at a time. Then the
    /// actions with no call in flight: Post again after one that never
    /// connected, ask again after a Get with no answer, or ask 15 minutes after the deadline.
    pub fn wake(&mut self, now: jiff::Timestamp) -> Result<Executed, CallError> {
        let zone = self.zone();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        if self.incident_intake_enabled
            || tx
                .prepare_cached("SELECT 1 FROM incident_posts LIMIT 1")?
                .exists([])?
        {
            crate::store::agents::incident::expire(&tx, now)?;
        }
        super::super::invalidated_fixes(&tx, now, &mut out)?;
        super::super::push::invalidated(&tx, now, &mut out)?;
        countdown::due(&tx, now, &mut out)?;
        workstreams::due(&tx, now, &mut out)?;
        workstreams::done::roll(&tx, now, &zone, &mut out)?;
        crate::store::pins::expire(&tx, now, &mut out)?;
        crate::store::lapses::due(&tx, now, &mut out)?;
        crate::store::agents::triage::due(&tx, now)?;

        let now = Timestamp::from(now);
        let due = keys(
            &tx,
            "SELECT idempotency_key FROM actions
             WHERE wake_at <= ?1 AND calling IS NULL ORDER BY wake_at, idempotency_key",
            [super::ns(now)?],
        )?;
        for key in due {
            let Some(mut a) = load(&tx, &key)? else {
                continue;
            };
            let Some((_, what)) = a.wake.take() else {
                continue;
            };
            if a.state.open() {
                match what {
                    WakeFor::Send => send(&tx, &mut a, Why::Retry, now, &mut out)?,
                    WakeFor::Get => ask(&tx, &mut a, Calling::Get, Why::Retry, now, &mut out)?,
                    WakeFor::Deadline => {
                        ask(&tx, &mut a, Calling::Deadline, Why::Deadline, now, &mut out)?
                    }
                }
            }
            finish(&tx, &a, now, &mut out)?;
        }
        super::local::wake(&tx, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// At the daemon's start: every call in flight died with it. An action with no Post that
    /// may have reached its bridge is sent (no Post can have gone); every other one still open
    /// begins with a Get.
    pub fn resume(&mut self, now: jiff::Timestamp) -> Result<Executed, StoreError> {
        let zone = self.zone();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        // The board counts from this week's Monday from the start.
        workstreams::done::roll(&tx, now, &zone, &mut out)?;
        crate::store::pins::expire(&tx, now, &mut out)?;
        let now = Timestamp::from(now);
        tx.execute(
            "UPDATE actions SET calling = NULL
             WHERE calling IS NOT NULL AND state NOT IN ('reserved', 'sent', 'accepted')",
            [],
        )?;
        // First: it leaves no local action reserved or sent for the bridges' loop below.
        super::local::resume(&tx, now, &mut out)?;
        let open = keys(
            &tx,
            "SELECT idempotency_key FROM actions
             WHERE state IN ('reserved', 'sent', 'accepted')
             ORDER BY reserved_at, idempotency_key",
            [],
        )?;
        for key in open {
            let Some(mut a) = load(&tx, &key)? else {
                continue;
            };
            a.calling = None;
            if posts(&tx, &a.key)?.reached == 0 {
                a.wake = None;
                send(&tx, &mut a, Why::Resume, now, &mut out)?;
            } else {
                ask(&tx, &mut a, Calling::Resume, Why::Resume, now, &mut out)?;
            }
            finish(&tx, &a, now, &mut out)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// `bridge` said hello: it is back. Its actions waiting to Post again after one that never
    /// connected are sent now, and each of its `unknown` actions you haven't answered is asked
    /// about again (never sent again), while a Post may still be within its 7 days.
    pub fn bridge_hello(
        &mut self,
        bridge: &BridgeId,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let waiting = keys(
            &tx,
            "SELECT idempotency_key FROM actions
             WHERE bridge_id = ?1 AND calling IS NULL
               AND (wake_for = 'send' OR (state = 'unknown' AND answered IS NULL))
             ORDER BY reserved_at, idempotency_key",
            [bridge.as_str()],
        )?;
        for key in waiting {
            let Some(mut a) = load(&tx, &key)? else {
                continue;
            };
            if matches!(a.wake, Some((_, WakeFor::Send))) && a.state.open() {
                a.wake = None;
                send(&tx, &mut a, Why::Retry, now, &mut out)?;
            } else if a.state == ActionState::Unknown && posts(&tx, &a.key)?.may_hold(now) {
                ask(&tx, &mut a, Calling::Check, Why::Retry, now, &mut out)?;
            }
            finish(&tx, &a, now, &mut out)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// `bridges.check_action`: *Check*. Asks the bridge about the key now, unless a call for it
    /// is already in flight; whatever the answer, it never sends the action again. `not_found`
    /// unless the key is an action of that bridge.
    pub fn check_action(
        &mut self,
        params: &CheckAction,
        now: jiff::Timestamp,
    ) -> Result<Executed, CallError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let a = load(&tx, &params.idempotency_key)?.filter(|a| a.bridge == params.bridge);
        let Some(mut a) = a else {
            return Err(not_found(format!(
                "no action {} on {}",
                params.idempotency_key, params.bridge
            )));
        };
        if a.local {
            super::local::check(&tx, &a, &mut out)?;
        } else if a.calling.is_none() {
            ask(&tx, &mut a, Calling::Check, Why::Retry, now, &mut out)?;
            finish(&tx, &a, now, &mut out)?;
        }
        tx.commit()?;
        Ok(out)
    }
}
