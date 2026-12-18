//! The executor's own calls for `git.push` (SPEC §15.2): never a bridge's.
//!
//! | From | Answer | To |
//! | --- | --- | --- |
//! | approved | (approval refused a stale push) | `sent`, one [`Effect::Push`], recorded before it goes |
//! | Push not current when git is to start | `NotRun` | below |
//! | Push | `Pushed` at `new` | `succeeded`: Sent, confirmed by the remote |
//! | Push | `Pushed` elsewhere, or `Lost` | `unknown`, and a [`Effect::RemoteRef`] at once |
//! | Push | `StaleLease` | `not_sent`: `remote_ref_at`, the sha found, if any |
//! | Push | `Refused` | `failed`, the remote's words |
//! | Push | `NotRun` | `expired`, withdrawn, or `not_sent` with why |
//! | RemoteRef | at `new` | `succeeded`, even after your answer |
//! | RemoteRef | absent, or elsewhere | stays `unknown` until you answer |
//! | RemoteRef | no answer | read again after 1, 2, 4 … 60 s while unanswered, at most [`MAX_CALLS`] reads |
//!
//! **A Push is started once per approval**: `local_calls.pushed_at` is written with it and
//! never again (V45). A restart with a Push unanswered makes it `unknown` and reads the remote,
//! never pushes again. *Check* reads the remote too.

use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::text::cleaned;
use armageddon_proto::vocab::{REMOTE_REF_AT, RULE};
use armageddon_proto::{BridgeId, IdempotencyKey, PreconditionName, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    Action, ActionState, Finding, MAX_CALLS, backoff, check::cut, checked, finish, keys, later,
    load, never_began, settle, unknown_daemon,
};
use crate::effects::{Effect, Executed, NotRun, PushAnswer, RefAnswer};
use crate::store::rules;
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The local call in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LocalCall {
    Push,
    RemoteRef,
}

impl LocalCall {
    fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::RemoteRef => "remote_ref",
        }
    }

    fn parse(text: &str) -> Result<Self, StoreError> {
        Ok(match text {
            "push" => Self::Push,
            "remote_ref" => Self::RemoteRef,
            other => return Err(StoreError::decode("local call", other)),
        })
    }
}

/// A key's local calls, as `local_calls` holds them.
#[derive(Clone, Debug)]
pub(super) struct Local {
    pub n: u32,
    pub calling: Option<LocalCall>,
    pub wake_at: Option<Timestamp>,
    pub misses: u32,
    pub reads: u32,
}

/// A `local_calls` row as read: n, calling, wake_at, misses and reads.
type Row = (u32, Option<String>, Option<i64>, u32, u32);

pub(super) fn read_local(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<Local>, StoreError> {
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT n,calling,wake_at,misses,reads FROM local_calls WHERE idempotency_key=?1",
        )?
        .query_row([key.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    row.map(|(n, calling, wake, misses, reads)| {
        Ok(Local {
            n,
            calling: calling.as_deref().map(LocalCall::parse).transpose()?,
            wake_at: wake.map(from_ns),
            misses,
            reads,
        })
    })
    .transpose()
}

/// Writes what the executor changes and announces its wake: every write that sets one sets it
/// anew.
pub(super) fn save_local(
    conn: &Connection,
    key: &IdempotencyKey,
    l: &Local,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let wake = l.wake_at.map(super::super::ns).transpose()?;
    conn.prepare_cached(
        "INSERT INTO local_calls(idempotency_key,n,calling,wake_at,misses,reads)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(idempotency_key) DO UPDATE SET n=excluded.n,calling=excluded.calling,
           wake_at=excluded.wake_at,misses=excluded.misses,reads=excluded.reads",
    )?
    .execute(params![
        key.as_str(),
        l.n,
        l.calling.map(LocalCall::as_str),
        wake,
        l.misses,
        l.reads
    ])?;
    if let Some(at) = l.wake_at {
        out.effects.push(Effect::WakeAt { at });
    }
    Ok(())
}

/// What a push is: where it goes and what lands.
struct Target {
    session: String,
    remote: String,
    branch: String,
    new: String,
    change: String,
    project: String,
}

fn target(conn: &Connection, a: &Action) -> Result<Target, StoreError> {
    conn.prepare_cached(
        "SELECT session,remote,branch,new,change,project FROM pushes WHERE proposal_id=?1",
    )?
    .query_row([a.proposal.as_str()], |r| {
        Ok(Target {
            session: r.get(0)?,
            remote: r.get(1)?,
            branch: r.get(2)?,
            new: r.get(3)?,
            change: r.get(4)?,
            project: r.get(5)?,
        })
    })
    .optional()?
    .ok_or_else(|| StoreError::decode("git.push", "an action without its push"))
}

fn name(text: &str) -> Result<PreconditionName, StoreError> {
    checked("precondition", text)
}

/// The finding for a push that may no longer go, if any: the first stale cause, or the
/// consent behind it gone. Its precondition is the daemon's own, never a bridge's.
pub(super) fn refusal(conn: &Connection, a: &Action) -> Result<Option<Finding>, StoreError> {
    let Some(cause) = super::super::push::cause(conn, &a.proposal)? else {
        return Ok(None);
    };
    Ok(Some(Finding {
        precondition: name(super::super::push::LOCAL_FIX)?,
        found: Some(cause.to_owned()),
        changed_at: None,
    }))
}

/// Begins an approved push, in its approval's own transaction (which refused a stale one): the
/// one Push, recorded before it goes, unless an enabled `never` rule covers its change or
/// project. [`Store::push_call_current`] is asked again just before git starts.
pub(super) fn start(
    conn: &Connection,
    a: &mut Action,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let t = target(conn, a)?;
    if let Some((rule, _)) = super::super::push::never_rule(conn, &a.bridge, &t.change, &t.project)?
    {
        rules::applied(conn, &rule)?;
        a.finding = Some(Finding {
            precondition: name(RULE)?,
            found: Some(cut(&rule.title.name)),
            changed_at: None,
        });
        settle(a, ActionState::NotSent, now);
        return Ok(());
    }
    let body: Vec<u8> = conn
        .prepare_cached("SELECT body FROM actions WHERE idempotency_key = ?1")?
        .query_row([a.key.as_str()], |row| row.get(0))?;
    conn.prepare_cached(
        "INSERT INTO local_calls(idempotency_key,n,calling,pushed_at) VALUES(?1,1,'push',?2)",
    )?
    .execute(params![a.key.as_str(), super::super::ns(now)?])?;
    a.state = ActionState::Sent;
    out.effects.push(Effect::Push {
        key: a.key.clone(),
        session: t.session,
        body,
        call: 1,
    });
    Ok(())
}

/// Reads the remote's branch for a push whose answer is lost, within the bound.
fn read(
    conn: &Connection,
    a: &Action,
    l: &mut Local,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if l.reads as usize >= MAX_CALLS {
        return Ok(());
    }
    let t = target(conn, a)?;
    l.n += 1;
    l.reads += 1;
    l.calling = Some(LocalCall::RemoteRef);
    l.wake_at = None;
    out.effects.push(Effect::RemoteRef {
        key: a.key.clone(),
        session: t.session,
        remote: t.remote,
        branch: t.branch,
        call: l.n,
    });
    Ok(())
}

/// Nothing ran: the deadline passed, the bridge went, a `never` rule stopped it, or the push
/// may no longer go.
fn not_current(conn: &Connection, a: &mut Action, now: Timestamp) -> Result<(), StoreError> {
    if now >= a.approval.deadline {
        a.finding = None;
        never_began(a, now);
    } else if a.orphaned {
        settle(a, ActionState::NotSent, now);
    } else {
        let t = target(conn, a)?;
        if let Some((rule, _)) =
            super::super::push::never_rule(conn, &a.bridge, &t.change, &t.project)?
        {
            rules::applied(conn, &rule)?;
            a.finding = Some(Finding {
                precondition: name(RULE)?,
                found: Some(cut(&rule.title.name)),
                changed_at: None,
            });
            settle(a, ActionState::NotSent, now);
            return Ok(());
        }
        a.finding = Some(refusal(conn, a)?.unwrap_or(Finding {
            precondition: name(super::super::push::LOCAL_FIX)?,
            found: None,
            changed_at: None,
        }));
        settle(a, ActionState::NotSent, now);
    }
    Ok(())
}

/// Cleaned non-empty text recorded on `local_calls` for `a`, if any.
pub(super) fn text(conn: &Connection, a: &Action) -> Result<Option<String>, StoreError> {
    let text: Option<Option<String>> = conn
        .prepare_cached("SELECT text FROM local_calls WHERE idempotency_key=?1")?
        .query_row([a.key.as_str()], |r| r.get(0))
        .optional()?;
    Ok(text
        .flatten()
        .map(|t| cleaned(&t, MAX_LABEL_CHARS))
        .filter(|t| !t.is_empty()))
}

/// The card of a settled local action that a bridge's outcome would give otherwise.
pub(super) fn failed_text(conn: &Connection, a: &Action) -> Result<String, StoreError> {
    Ok(text(conn, a)?.unwrap_or_default())
}

/// At the daemon's start: a Push unanswered may have landed, so it is `unknown` and the
/// remote is read; a read in flight is made again. Approval starts its Push in its own
/// transaction, so none is left reserved.
pub(super) fn resume(
    conn: &Connection,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let open = keys(
        conn,
        "SELECT a.idempotency_key FROM actions a LEFT JOIN local_calls l USING (idempotency_key)
         WHERE l.calling IN ('push','remote_ref')
         ORDER BY a.reserved_at, a.idempotency_key",
        [],
    )?;
    for key in open {
        let (Some(mut a), Some(mut l)) = (load(conn, &key)?, read_local(conn, &key)?) else {
            continue;
        };
        if l.calling.take() == Some(LocalCall::Push) {
            answer(conn, &a.key, "lost", None, None)?;
            unknown_daemon(&mut a, now);
        }
        if a.state == ActionState::Unknown {
            read(conn, &a, &mut l, out)?;
        }
        save_local(conn, &key, &l, out)?;
        finish(conn, &a, now, out)?;
    }
    Ok(())
}

/// Each local wake that is due: a read with no answer is made again.
pub(super) fn wake(
    conn: &Connection,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let due = keys(
        conn,
        "SELECT idempotency_key FROM local_calls INDEXED BY local_wakes
         WHERE wake_at <= ?1 AND calling IS NULL ORDER BY wake_at, idempotency_key",
        [super::super::ns(now)?],
    )?;
    for key in due {
        let (Some(a), Some(mut l)) = (load(conn, &key)?, read_local(conn, &key)?) else {
            continue;
        };
        l.wake_at = None;
        // A wake is set only while unknown, and a read or settling clears it.
        if a.answered.is_none() {
            read(conn, &a, &mut l, out)?;
        }
        save_local(conn, &key, &l, out)?;
        finish(conn, &a, now, out)?;
    }
    Ok(())
}

/// The earliest local wake.
pub(super) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn.query_row(
        "SELECT min(wake_at) FROM local_calls WHERE wake_at IS NOT NULL AND calling IS NULL",
        [],
        |r| r.get(0),
    )?)
}

/// *Check* on a push: read the remote, never push. Nothing while its Push or a read is out.
pub(super) fn check(conn: &Connection, a: &Action, out: &mut Executed) -> Result<(), StoreError> {
    let Some(mut l) = read_local(conn, &a.key)? else {
        return Ok(());
    };
    if l.calling.is_some() {
        return Ok(());
    }
    read(conn, a, &mut l, out)?;
    save_local(conn, &a.key, &l, out)
}

/// Records the Push's one answer.
fn answer(
    conn: &Connection,
    key: &IdempotencyKey,
    word: &str,
    found: Option<&str>,
    text: Option<&str>,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE local_calls SET answer=?2,found=?3,text=?4 WHERE idempotency_key=?1",
    )?
    .execute(params![key.as_str(), word, found, text])?;
    Ok(())
}

impl Store {
    /// Whether the Push `call` of `key` may start now: asked just before git starts. Only the
    /// open push at that call, before its deadline, of an enabled registration not removed, not
    /// stale, with its coder project still the one it was drafted under (its id names its
    /// selection) and clean, and with no enabled `never` rule covering its change or project.
    pub fn push_call_current(
        &self,
        key: &IdempotencyKey,
        call: u32,
        now: jiff::Timestamp,
    ) -> Result<bool, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let row: Option<(String, String, String)> = tx
            .prepare_cached(
                "SELECT s.bridge_id, s.change, s.project
                 FROM actions a JOIN local_calls l USING (idempotency_key)
                 JOIN approvals p USING (idempotency_key)
                 JOIN pushes s ON s.proposal_id=a.proposal_id
                 JOIN bridges b ON b.bridge_id=a.bridge_id
                 JOIN coder_projects c ON c.bridge_id=s.bridge_id AND c.id=s.coder_id
                 LEFT JOIN proposal_heads h ON h.proposal_id=a.proposal_id AND h.n=a.revision
                 WHERE a.idempotency_key=?1 AND a.orphaned_at IS NULL
                   AND b.removing=0 AND b.enabled=1
                   AND l.calling='push' AND l.n=?2 AND p.deadline>?3
                   AND s.stale_at IS NULL AND h.stale_at IS NULL AND c.problem IS NULL",
            )?
            .query_row(
                params![key.as_str(), call, super::super::ns(Timestamp::from(now))?],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((bridge, change, project)) = row else {
            return Ok(false);
        };
        let bridge: BridgeId = checked("bridge", &bridge)?;
        let blocked = super::super::push::never_rule(&tx, &bridge, &change, &project)?.is_some();
        Ok(!blocked)
    }

    /// How the Push `call` of `key` ended (the table in this module). An answer for any other
    /// call changes nothing.
    pub fn push_answered(
        &mut self,
        key: &IdempotencyKey,
        call: u32,
        answer: PushAnswer,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let (Some(mut a), Some(mut l)) = (load(&tx, key)?, read_local(&tx, key)?) else {
            return Ok(out);
        };
        if l.calling != Some(LocalCall::Push) || l.n != call {
            return Ok(out);
        }
        l.calling = None;
        let new = target(&tx, &a)?.new;
        match answer {
            PushAnswer::Pushed { at } => {
                self::answer(&tx, key, "pushed", Some(at.as_str()), None)?;
                if at.as_str() == new {
                    settle(&mut a, ActionState::Succeeded, now);
                } else {
                    unknown_daemon(&mut a, now);
                    read(&tx, &a, &mut l, &mut out)?;
                }
            }
            PushAnswer::StaleLease { found } => {
                let found = found.map(|f| f.as_str().to_owned());
                self::answer(&tx, key, "stale_lease", found.as_deref(), None)?;
                a.finding = Some(Finding {
                    precondition: name(REMOTE_REF_AT)?,
                    found,
                    changed_at: None,
                });
                settle(&mut a, ActionState::NotSent, now);
            }
            PushAnswer::Refused(text) => {
                self::answer(&tx, key, "refused", None, Some(&cut(&text)))?;
                settle(&mut a, ActionState::Failed, now);
            }
            PushAnswer::Lost(text) => {
                let text = cleaned(&text, MAX_LABEL_CHARS);
                let text = (!text.is_empty()).then_some(text);
                self::answer(&tx, key, "lost", None, text.as_deref())?;
                unknown_daemon(&mut a, now);
                read(&tx, &a, &mut l, &mut out)?;
            }
            PushAnswer::NotRun(why) => {
                self::answer(&tx, key, "not_run", None, None)?;
                let local = match why {
                    NotRun::NotCurrent => None,
                    NotRun::Commit => Some(super::super::push::LOCAL_COMMIT),
                    NotRun::Checkout => Some(super::super::push::CHECKOUT),
                };
                match local {
                    None => not_current(&tx, &mut a, now)?,
                    Some(precondition) => {
                        a.finding = Some(Finding {
                            precondition: name(precondition)?,
                            found: None,
                            changed_at: None,
                        });
                        settle(&mut a, ActionState::NotSent, now);
                    }
                }
            }
        }
        save_local(&tx, key, &l, &mut out)?;
        finish(&tx, &a, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// How the read `call` of `key` ended (the table in this module). An answer for any other
    /// call changes nothing.
    pub fn remote_ref_answered(
        &mut self,
        key: &IdempotencyKey,
        call: u32,
        answer: RefAnswer,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let now = Timestamp::from(now);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let (Some(mut a), Some(mut l)) = (load(&tx, key)?, read_local(&tx, key)?) else {
            return Ok(out);
        };
        if l.n != call {
            return Ok(out);
        }
        match l.calling.take() {
            Some(LocalCall::RemoteRef) => {
                let new = target(&tx, &a)?.new;
                match answer {
                    RefAnswer::At(at) if at.as_str() == new => {
                        if a.state == ActionState::Unknown {
                            settle(&mut a, ActionState::Succeeded, now);
                        }
                    }
                    RefAnswer::At(_) | RefAnswer::Absent => l.misses = 0,
                    RefAnswer::NoAnswer(_) => {
                        if a.state == ActionState::Unknown && a.answered.is_none() {
                            l.misses += 1;
                            l.wake_at = Some(later(now, backoff(l.misses)));
                        }
                    }
                }
            }
            _ => return Ok(out),
        }
        save_local(&tx, key, &l, &mut out)?;
        finish(&tx, &a, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }
}
