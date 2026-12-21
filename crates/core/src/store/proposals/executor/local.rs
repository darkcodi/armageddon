//! The executor's own calls for `git.push` (SPEC §15.2): never a bridge's.
//!
//! **A Push is started once per approval**: `local_calls.pushed_at` is written with it and
//! never again. A restart with a Push unanswered makes it `unknown` and reads the remote,
//! never pushes again. *Check* reads the remote too.

use armageddon_proto::local_api::WorkstreamId;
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

#[derive(Clone, Debug)]
pub(super) struct Local {
    pub n: u32,
    pub calling: Option<LocalCall>,
    pub wake_at: Option<Timestamp>,
    pub misses: u32,
    pub reads: u32,
}

type Row = (u32, Option<String>, Option<i64>, u32, u32);

pub(super) fn read_local(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<Local>, StoreError> {
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT n, calling, wake_at, misses, reads FROM local_calls WHERE idempotency_key = ?1",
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

pub(super) fn save_local(
    conn: &Connection,
    key: &IdempotencyKey,
    l: &Local,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let wake = l.wake_at.map(super::super::ns).transpose()?;
    conn.prepare_cached(
        "INSERT INTO local_calls (idempotency_key, n, calling, wake_at, misses, reads)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (idempotency_key) DO UPDATE SET
           n = excluded.n, calling = excluded.calling, wake_at = excluded.wake_at,
           misses = excluded.misses, reads = excluded.reads",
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

struct Target {
    workstream: Option<WorkstreamId>,
    folder: String,
    remote: String,
    branch: String,
    new: String,
}

fn target(conn: &Connection, a: &Action) -> Result<Target, StoreError> {
    let (ws, folder, remote, branch, new): (Option<String>, String, String, String, String) = conn
        .prepare_cached(
            "SELECT workstream_id, folder, remote, branch, new FROM pushes WHERE proposal_id = ?1",
        )?
        .query_row([a.proposal.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?
        .ok_or_else(|| StoreError::decode("git.push", "an action without its push"))?;
    let workstream = ws.map(|w| checked("workstream id", &w)).transpose()?;
    Ok(Target {
        workstream,
        folder,
        remote,
        branch,
        new,
    })
}

fn name(text: &str) -> Result<PreconditionName, StoreError> {
    checked("precondition", text)
}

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

pub(super) fn start(
    conn: &Connection,
    a: &mut Action,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let t = target(conn, a)?;
    if let Some((rule, _)) = super::super::push::never_rule(conn, &a.bridge, None, &t.branch)? {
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
        "INSERT INTO local_calls (idempotency_key, n, calling, pushed_at)
         VALUES (?1, 1, 'push', ?2)",
    )?
    .execute(params![a.key.as_str(), super::super::ns(now)?])?;
    a.state = ActionState::Sent;
    out.effects.push(Effect::Push {
        key: a.key.clone(),
        workstream: t.workstream,
        folder: t.folder,
        body,
        call: 1,
    });
    Ok(())
}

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
        workstream: t.workstream,
        folder: t.folder,
        remote: t.remote,
        branch: t.branch,
        call: l.n,
    });
    Ok(())
}

fn not_current(conn: &Connection, a: &mut Action, now: Timestamp) -> Result<(), StoreError> {
    if now >= a.approval.deadline {
        a.finding = None;
        never_began(a, now);
    } else if a.orphaned {
        settle(a, ActionState::NotSent, now);
    } else {
        let t = target(conn, a)?;
        if let Some((rule, _)) = super::super::push::never_rule(conn, &a.bridge, None, &t.branch)? {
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

pub(super) fn text(conn: &Connection, a: &Action) -> Result<Option<String>, StoreError> {
    let text: Option<Option<String>> = conn
        .prepare_cached("SELECT text FROM local_calls WHERE idempotency_key = ?1")?
        .query_row([a.key.as_str()], |r| r.get(0))
        .optional()?;
    Ok(text
        .flatten()
        .map(|t| cleaned(&t, MAX_LABEL_CHARS))
        .filter(|t| !t.is_empty()))
}

pub(super) fn failed_text(conn: &Connection, a: &Action) -> Result<String, StoreError> {
    Ok(text(conn, a)?.unwrap_or_default())
}

pub(super) fn resume(
    conn: &Connection,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let open = keys(
        conn,
        "SELECT a.idempotency_key FROM actions a LEFT JOIN local_calls l USING (idempotency_key)
         WHERE l.calling IN ('push', 'remote_ref')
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
        if a.answered.is_none() {
            read(conn, &a, &mut l, out)?;
        }
        save_local(conn, &key, &l, out)?;
        finish(conn, &a, now, out)?;
    }
    Ok(())
}

pub(super) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn.query_row(
        "SELECT min(wake_at) FROM local_calls WHERE wake_at IS NOT NULL AND calling IS NULL",
        [],
        |r| r.get(0),
    )?)
}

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

fn answer(
    conn: &Connection,
    key: &IdempotencyKey,
    word: &str,
    found: Option<&str>,
    text: Option<&str>,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE local_calls SET answer = ?2, found = ?3, text = ?4 WHERE idempotency_key = ?1",
    )?
    .execute(params![key.as_str(), word, found, text])?;
    Ok(())
}

impl Store {
    /// Checks whether the approved `git.push` call is still current before invoking `git`.
    pub fn push_call_current(
        &self,
        key: &IdempotencyKey,
        call: u32,
        now: jiff::Timestamp,
    ) -> Result<bool, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let row: Option<(String, Option<String>, String, String)> = tx
            .prepare_cached(
                "SELECT a.bridge_id, s.workstream_id, s.folder, s.branch
                 FROM actions a
                 JOIN local_calls l USING (idempotency_key)
                 JOIN approvals p USING (idempotency_key)
                 JOIN pushes s ON s.proposal_id = a.proposal_id
                 LEFT JOIN proposal_heads h ON h.proposal_id = a.proposal_id AND h.n = a.revision
                 WHERE a.idempotency_key = ?1 AND a.orphaned_at IS NULL
                   AND l.calling = 'push' AND l.n = ?2 AND p.deadline > ?3
                   AND s.stale_at IS NULL AND h.stale_at IS NULL",
            )?
            .query_row(
                params![key.as_str(), call, super::super::ns(Timestamp::from(now))?],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((bridge, ws_id, folder, branch)) = row else {
            return Ok(false);
        };
        if let Some(ws_raw) = ws_id {
            let granted: bool = tx
                .prepare_cached(
                    "SELECT 1 FROM workstream_folders WHERE workstream_id = ?1 AND path = ?2 LIMIT 1",
                )?
                .exists(params![ws_raw, folder])?;
            if !granted {
                return Ok(false);
            }
        }
        let bridge: BridgeId = checked("bridge", &bridge)?;
        let blocked = super::super::push::never_rule(&tx, &bridge, None, &branch)?.is_some();
        Ok(!blocked)
    }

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
