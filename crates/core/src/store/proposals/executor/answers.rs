//! What the daemon reports back: how a Post or a Get ended. An answer quotes its call; one for
//! a call that isn't in flight changes nothing. An answer that comes after the action settled
//! (its outcome was pushed first) only ends the call: it never moves the state back.

use armageddon_proto::{ActionOutcome, ActionReply, ActionStatus, IdempotencyKey, Timestamp};
use rusqlite::{Connection, TransactionBehavior};

use super::outcomes::{record, valid};
use super::send::send;
use super::{
    Action, ActionState, Calling, UnknownBy, WakeFor, Why, acked, anomaly, ask, backoff, finish,
    holds, later, load, log_answer, never_began, posts, unknown_daemon, wait_deadline,
};
use crate::effects::{Executed, GetAnswer, PostAnswer, Pushed};
use crate::store::{Store, StoreError};

impl Store {
    /// How the Post `call` of `key` ended. The table in [`crate::effects`] maps the wire to
    /// `answer`.
    pub fn post_answered(
        &mut self,
        key: &IdempotencyKey,
        call: u32,
        answer: PostAnswer,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let Some(mut a) = load(&tx, key)? else {
            return Ok(out);
        };
        if a.calling != Some(Calling::Post) || a.call != call {
            return Ok(out);
        }
        a.calling = None;
        let open = a.state.open();
        match answer {
            PostAnswer::NotDelivered(_) => {
                log_answer(&tx, key, call, "not_delivered", now)?;
                super::super::workstreams::review::discard(&tx, key)?;
                if open {
                    not_delivered(&mut a, now);
                }
            }
            PostAnswer::NoAnswer(_) => {
                log_answer(&tx, key, call, "no_answer", now)?;
                if open {
                    ask(&tx, &mut a, Calling::Get, Why::Retry, now, &mut out)?;
                }
            }
            PostAnswer::Reply(ActionReply::Accepted | ActionReply::Pending) => {
                log_answer(&tx, key, call, "accepted", now)?;
                taken(&tx, &mut a, now, &mut out)?;
            }
            PostAnswer::Reply(ActionReply::Final { outcome }) => {
                log_answer(&tx, key, call, "final", now)?;
                if valid(&a, &outcome) {
                    final_answered(&tx, &mut a, *outcome, now, &mut out)?;
                } else {
                    anomaly(
                        &a,
                        format!("a final answer for {key} that isn't its own"),
                        &mut out,
                    );
                    // The bridge answered for the key, so it may hold it.
                    holds(&tx, &mut a, now, &mut out)?;
                    if a.state.open() {
                        ask(&tx, &mut a, Calling::Get, Why::Retry, now, &mut out)?;
                    }
                }
            }
            PostAnswer::Refused(error) => {
                log_answer(&tx, key, call, "refused", now)?;
                let outcome = ActionOutcome {
                    idempotency_key: key.clone(),
                    status: ActionStatus::Rejected,
                    at: now,
                    receipt: None,
                    error: Some(error),
                };
                record(&tx, &mut a, outcome, now, &mut out)?;
            }
            PostAnswer::Conflict(error) => {
                log_answer(&tx, key, call, "conflict", now)?;
                holds(&tx, &mut a, now, &mut out)?;
                anomaly(
                    &a,
                    format!(
                        "the bridge holds {key} with another body; ours was not sent again: {}",
                        error.message
                    ),
                    &mut out,
                );
                if open {
                    unknown_daemon(&mut a, now);
                }
            }
        }
        finish(&tx, &a, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// How the Get `call` of `key` ended.
    pub fn get_answered(
        &mut self,
        key: &IdempotencyKey,
        call: u32,
        answer: GetAnswer,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let Some(mut a) = load(&tx, key)? else {
            return Ok(out);
        };
        let Some(kind) = a.calling.filter(|c| *c != Calling::Post) else {
            return Ok(out);
        };
        if a.call != call {
            return Ok(out);
        }
        a.calling = None;
        match answer {
            GetAnswer::Reply(ActionReply::Final { outcome }) => {
                logged(&tx, &a, kind, call, "final", now)?;
                if valid(&a, &outcome) {
                    final_answered(&tx, &mut a, *outcome, now, &mut out)?;
                } else {
                    anomaly(
                        &a,
                        format!("a final answer for {key} that isn't its own"),
                        &mut out,
                    );
                    holds(&tx, &mut a, now, &mut out)?;
                    missed(&tx, &mut a, kind, now)?;
                }
            }
            GetAnswer::Reply(ActionReply::Accepted | ActionReply::Pending) => {
                logged(&tx, &a, kind, call, "pending", now)?;
                if kind == Calling::Deadline {
                    // Still nothing 15 minutes after the deadline (SPEC §12.6).
                    if holds(&tx, &mut a, now, &mut out)? && a.state.open() {
                        unknown_daemon(&mut a, now);
                    }
                } else {
                    taken(&tx, &mut a, now, &mut out)?;
                }
            }
            GetAnswer::NotFound => {
                logged(&tx, &a, kind, call, "not_found", now)?;
                a.heard_at.get_or_insert(now);
                not_found(&tx, &mut a, kind, now, &mut out)?;
            }
            GetAnswer::NoAnswer(_) => {
                logged(&tx, &a, kind, call, "no_answer", now)?;
                missed(&tx, &mut a, kind, now)?;
            }
        }
        finish(&tx, &a, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }
}

fn logged(
    conn: &Connection,
    a: &Action,
    kind: Calling,
    call: u32,
    answer: &'static str,
    now: Timestamp,
) -> Result<(), StoreError> {
    if kind.logged() {
        log_answer(conn, &a.key, call, answer, now)?;
    }
    Ok(())
}

/// A final answer that is the key's own: [`record`]'s rules decide, and only an outcome recorded
/// acknowledges the key. A duplicate or a conflict acknowledges nothing new.
fn final_answered(
    conn: &Connection,
    a: &mut Action,
    outcome: ActionOutcome,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if record(conn, a, outcome, now, out)? == Pushed::Recorded {
        acked(a, now);
    }
    Ok(())
}

/// The bridge has it (`202`, `pending`): its outcome will be pushed; ask 15 minutes after the
/// deadline if none comes.
fn taken(
    conn: &Connection,
    a: &mut Action,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if !holds(conn, a, now, out)? {
        return Ok(());
    }
    if matches!(a.state, ActionState::Sent | ActionState::Accepted) {
        a.state = ActionState::Accepted;
        a.misses = 0;
        wait_deadline(a);
    }
    Ok(())
}

/// A `404`: what it proves depends on whether the bridge took the key, and when.
fn not_found(
    conn: &Connection,
    a: &mut Action,
    kind: Calling,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let sent = posts(conn, &a.key)?;
    // What a 404 may settle: an action still open, or the executor's own unknown.
    let settles = a.state.open()
        || (a.state == ActionState::Unknown && a.unknown_by == Some(UnknownBy::Daemon));
    if sent.reached > 0 && !sent.remembered(now) {
        // Past the bridge's 7 days, a 404 proves nothing (SPEC §9.5).
        if a.state.open() {
            unknown_daemon(a, now);
        }
        return Ok(());
    }
    if a.acked_at.is_some() {
        // The bridge took it and must still hold it (SPEC §9.5): it lost its store. What it
        // did with the key can't be known now, and it may do it again if sent.
        anomaly(
            a,
            format!("the bridge took {}, then answered 404 for it", a.key),
            out,
        );
        if a.state.open() {
            unknown_daemon(a, now);
        }
        return Ok(());
    }
    if now >= a.approval.deadline {
        // It never arrived, and now it can't begin.
        if settles {
            never_began(a, now);
        }
        return Ok(());
    }
    // Before the deadline: a Post of the executor's own may still be on its way, so only the
    // executor's loop sends again; a Check or a hello changes nothing.
    if matches!(kind, Calling::Get | Calling::Resume) && a.state.open() {
        a.misses = 0;
        send(conn, a, Why::Retry, now, out)?;
    }
    Ok(())
}

/// A Post that couldn't connect. The deadline still bounds the wait.
pub(super) fn not_delivered(a: &mut Action, now: Timestamp) {
    a.misses += 1;
    let next = later(now, backoff(a.misses)).min(a.approval.deadline);
    a.wake = Some((next, WakeFor::Send));
}

/// A Get with no answer to go by, including one we can no longer make.
pub(super) fn missed(
    conn: &Connection,
    a: &mut Action,
    kind: Calling,
    now: Timestamp,
) -> Result<(), StoreError> {
    if !a.state.open() {
        return Ok(());
    }
    match kind {
        Calling::Get | Calling::Resume => {
            a.misses += 1;
            let sent = posts(conn, &a.key)?;
            if a.state == ActionState::Sent && sent.time_open(now) {
                a.wake = Some((later(now, backoff(a.misses)), WakeFor::Get));
            } else if a.heard_at.is_some() {
                wait_deadline(a);
            } else {
                unknown_daemon(a, now);
            }
        }
        Calling::Deadline => unknown_daemon(a, now),
        Calling::Check | Calling::Post => {}
    }
    Ok(())
}
