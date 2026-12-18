//! Each method is one transaction that compares the job's whole claim and its expected
//! phase. A lost reply may have committed, so each write either is idempotent or answers
//! false when its job moved meanwhile.

use std::time::Duration;

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::{Failure, Held, SessionState};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{AgentRole, Author};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    AcquireId, CoderAcquired, CoderClaim, CoderClaimed, CoderDraft, CoderEditor, CoderFacts,
    CoderFix, CoderKept, CoderKey, CoderMade, CoderObserved, CoderOutcome, CoderPhase,
    CoderProposed, CoderPushJob, CoderSettled, CoderSnapshot, SettleDone, corrupt, facts,
    generation, intake,
};
use crate::effects::Executed;
use crate::store::agents::{
    AgentsError, LedgerReservation, MayPropose, RunOutcome, Saved, SessionRecord, conflict,
    known_session, ns, runs, sessions,
};
use crate::store::{Store, StoreError, proposals, time::from_ns};

/// One job row, read with its whole claim matched.
struct Job {
    phase: String,
    run: Option<String>,
    cancelled: bool,
    outcome: Option<String>,
    settled: bool,
    editor: bool,
    finished_at: Option<i64>,
}

const JOB: &str = "SELECT j.phase,j.run,j.cancelled,j.outcome,j.settled,
 j.editor_pid IS NOT NULL,j.finished_at
 FROM coder_jobs j JOIN coder_intake i ON i.generation=j.generation
 WHERE j.generation=?1 AND j.session_id=?2 AND j.claude=?3 AND j.binding=?4
 AND i.bridge_id=?5 AND i.registration=?6 AND i.pipeline=?7 AND i.change=?8";

const DRAFT: &str = "SELECT j.draft,j.draft_refused,j.phase,j.outcome,j.result,
 i.stale_at IS NOT NULL,i.bridge_id,i.coder_id,i.workstream,i.project,i.change,i.pipeline,i.head
 FROM coder_jobs j JOIN coder_intake i ON i.generation=j.generation WHERE j.session_id=?1";

/// A job's draft as stored, and the failure its intake observed.
struct DraftRow {
    card: Option<String>,
    refused: Option<String>,
    phase: String,
    outcome: Option<String>,
    result: Option<String>,
    stale: bool,
    bridge: String,
    coder: String,
    workstream: String,
    project: String,
    change: String,
    pipeline: String,
    head: String,
}

/// The words a job keeps when its draft is not its own fix's push.
const DIFFERS: &str = "The push isn't the fix this job made.";
/// The words a job keeps when its draft is for another merge request than its failure's.
const MISMATCH: &str = "The fix's push doesn't match its merge request.";

/// The most of a refusal's words a job keeps (V47's `draft_refused`), cut on a character.
const REFUSAL_BYTES: usize = 300;

/// What a job's note says when its chance of a card ends without one; the reason follows.
const UNPROPOSED: &str = "No push was proposed.";

/// The job's own workstream, which its notes go on.
const WORKSTREAM: &str = "SELECT i.workstream FROM coder_jobs j
 JOIN coder_intake i ON i.generation=j.generation WHERE j.session_id=?1";

const CLAIM_OF: &str = "SELECT j.session_id,j.claude,j.binding,i.bridge_id,i.registration,
 i.pipeline,i.change FROM coder_jobs j JOIN coder_intake i ON i.generation=j.generation
 WHERE j.generation=?1";

const KEPT: &str = "SELECT j.generation,i.bridge_id,i.registration,i.pipeline,i.change,
 j.session_id,j.claude,j.binding,j.phase,j.owner,j.receipt,j.run,
 j.editor_boot,j.editor_pid,j.editor_started,j.outcome,j.settled,
 EXISTS(SELECT 1 FROM pushes p WHERE p.session=j.session_id),
 j.result,j.draft IS NOT NULL OR j.draft_refused IS NOT NULL,
 (SELECT c.directory FROM coder_projects c WHERE c.id=i.coder_id)
 FROM coder_jobs j INDEXED BY coder_kept JOIN coder_intake i ON i.generation=j.generation
 WHERE j.cleaned=0 AND j.session_id>?1 ORDER BY j.session_id LIMIT ?2";

/// One job by its session, cleaned or not, for [`Store::coder_push_job`].
const PUSH_JOB: &str = "SELECT j.generation,i.bridge_id,i.registration,i.pipeline,i.change,
 j.claude,j.binding,j.receipt,j.cleaned,
 (SELECT c.directory FROM coder_projects c WHERE c.id=i.coder_id)
 FROM coder_jobs j JOIN coder_intake i ON i.generation=j.generation WHERE j.session_id=?1";

/// A push that still needs its checkout: waiting for you, or approved and not started.
/// A Push that started (`pushed_at`) no longer does: in flight it holds push-git's own
/// lease on the checkout, and a lost answer is settled by reading the remote.
const NEEDED: &str = "SELECT 1 FROM pushes s JOIN proposals p ON p.id=s.proposal_id
 WHERE s.session=?1 AND s.stale_at IS NULL
 AND p.state_name IN ('pending','sending','unknown','deferred')
 AND NOT EXISTS(SELECT 1 FROM actions a JOIN local_calls l ON l.idempotency_key=a.idempotency_key
  WHERE a.proposal_id=p.id AND l.pushed_at IS NOT NULL) LIMIT 1";

const RESERVED: &str = "SELECT run_id,at FROM agent_ledger WHERE run_id=?1 AND role='coder'
 AND session=?2 AND most IS ?3 AND charged_at IS NULL";

fn job(conn: &Connection, c: &CoderClaim) -> Result<Option<Job>, AgentsError> {
    let k = &c.key;
    Ok(conn
        .prepare_cached(JOB)?
        .query_row(
            params![
                generation(k)?,
                c.session.as_str(),
                c.claude,
                c.binding,
                k.bridge.as_str(),
                k.registration,
                k.pipeline.as_str(),
                k.change.as_str()
            ],
            |r| {
                Ok(Job {
                    phase: r.get(0)?,
                    run: r.get(1)?,
                    cancelled: r.get(2)?,
                    outcome: r.get(3)?,
                    settled: r.get(4)?,
                    editor: r.get(5)?,
                    finished_at: r.get(6)?,
                })
            },
        )
        .optional()?)
}

fn known(conn: &Connection, c: &CoderClaim) -> Result<Job, AgentsError> {
    job(conn, c)?.ok_or_else(|| conflict("different coder job"))
}

/// `text` up to `most` bytes, cut on a character.
fn cut(text: &str, most: usize) -> &str {
    let end = (0..=text.len().min(most))
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    text.get(..end).unwrap_or_default()
}

/// The Coder's one note on the job's workstream: no push was proposed, and `why`, a whole
/// sentence. Written in the transaction that ends the job's chance of a card, so it is never
/// lost or doubled.
fn unproposed(
    tx: &Transaction,
    c: &CoderClaim,
    why: &str,
    now: jiff::Timestamp,
) -> Result<(), AgentsError> {
    let workstream: String = tx
        .prepare_cached(WORKSTREAM)?
        .query_row([c.session.as_str()], |r| r.get(0))?;
    let text = format!("{UNPROPOSED} {}", why.trim());
    let most = armageddon_proto::local_api::workstreams::MAX_NOTE_CHARS;
    proposals::add_note_in(
        tx,
        &workstream.parse().map_err(|_| corrupt())?,
        cut(&text, most),
        Author::Agent {
            role: AgentRole::Coder,
        },
        now,
    )?;
    Ok(())
}

fn draft_row(tx: &Transaction, c: &CoderClaim) -> Result<DraftRow, AgentsError> {
    Ok(tx
        .prepare_cached(DRAFT)?
        .query_row([c.session.as_str()], |r| {
            Ok(DraftRow {
                card: r.get(0)?,
                refused: r.get(1)?,
                phase: r.get(2)?,
                outcome: r.get(3)?,
                result: r.get(4)?,
                stale: r.get(5)?,
                bridge: r.get(6)?,
                coder: r.get(7)?,
                workstream: r.get(8)?,
                project: r.get(9)?,
                change: r.get(10)?,
                pipeline: r.get(11)?,
                head: r.get(12)?,
            })
        })?)
}

fn open(phase: &str) -> bool {
    matches!(phase, "claimed" | "creating" | "prepared" | "started")
}

fn uncertain(j: &Job) -> bool {
    !j.settled && matches!(j.outcome.as_deref(), Some("unsettled" | "uncertain_exit"))
}

/// A mark the coder project's writers left becomes the failure's stale cause, at `now`.
fn invalidations(tx: &Transaction, now: Timestamp) -> Result<(), StoreError> {
    tx.prepare_cached(
        "UPDATE coder_intake SET stale_at=?1,stale_why=(SELECT why FROM coder_invalidations v
          WHERE v.generation=coder_intake.generation)
         WHERE stale_at IS NULL AND generation IN (SELECT generation FROM coder_invalidations)",
    )?
    .execute([ns(now)?])?;
    tx.prepare_cached("DELETE FROM coder_invalidations")?
        .execute([])?;
    Ok(())
}

fn claim_of(conn: &Connection, key: &CoderKey) -> Result<Option<CoderClaim>, AgentsError> {
    type Row = (String, String, String, String, [u8; 16], String, String);
    let row: Option<Row> = conn
        .prepare_cached(CLAIM_OF)?
        .query_row([generation(key)?], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;
    let Some((session, claude, binding, bridge, registration, pipeline, change)) = row else {
        return Ok(None);
    };
    Ok(Some(CoderClaim {
        key: CoderKey {
            bridge: bridge.try_into().map_err(|_| corrupt())?,
            registration,
            pipeline: pipeline.try_into().map_err(|_| corrupt())?,
            change: change.try_into().map_err(|_| corrupt())?,
            generation: key.generation,
        },
        session: session.parse().map_err(|_| corrupt())?,
        claude,
        binding,
    }))
}

// A Coder's record as claim_coder alone may write it: queued, on the failure's workstream,
// with the Coder's model, never a thread or a run.
fn valid_record(r: &SessionRecord, f: &CoderFacts, session: &SessionId, claude: &str) -> bool {
    r.id == *session
        && r.claude == claude
        && r.role == AgentRole::Coder
        && r.workstream.as_ref() == Some(&f.workstream)
        && r.thread.is_none()
        && r.proposes == MayPropose::Any
        && r.cwd == "coder"
        && r.model == f.settings.1.model
        && r.state
            == (SessionState::Queued {
                why: Held::AtOnce,
                since: r.started_at,
            })
        && r.ended_at.is_none()
        && r.running_since.is_none()
        && r.ran_ms == 0
        && r.cost_micros.is_none()
}

// The binding names this session, workstream and failure: core never parses it for more.
fn binding_names(binding: &str, f: &CoderFacts, key: &CoderKey, session: &SessionId) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(binding) else {
        return false;
    };
    let s = |p: &str| v.pointer(p).and_then(|x| x.as_str());
    s("/setup/session") == Some(session.as_str())
        && s("/setup/workstream") == Some(f.workstream.as_str())
        && s("/candidate/bridge") == Some(key.bridge.as_str())
        && s("/candidate/pipeline") == Some(key.pipeline.as_str())
        && s("/candidate/change") == Some(key.change.as_str())
}

fn save(tx: &Transaction, r: &SessionRecord, at: Timestamp) -> Result<Saved, AgentsError> {
    let mut saved = sessions::save_in(tx, r, at)?;
    if !saved.withdrawn.is_empty() {
        return Err(corrupt().into());
    }
    saved.brief.fit();
    Ok(Saved {
        brief: saved.brief,
        asks: Default::default(),
        pins: saved.pins,
    })
}

fn record(tx: &Transaction, c: &CoderClaim) -> Result<SessionRecord, AgentsError> {
    Ok(sessions::read(tx, &c.session)?.ok_or_else(corrupt)?.record)
}

/// The session's end for a job's outcome. The person reads these words.
fn ended(outcome: CoderOutcome) -> (SessionState, RunOutcome) {
    let failed = |text: &str| SessionState::Failed {
        why: Failure::Error { text: text.into() },
        retry: false,
    };
    match outcome {
        CoderOutcome::Unverified => (SessionState::Done { summary: None }, RunOutcome::Rested),
        CoderOutcome::Failed => (failed("Could not complete this fix."), RunOutcome::Failed),
        CoderOutcome::SandboxUnavailable => (
            failed("The Coder needs Claude Code's sandbox: bubblewrap and socat on Linux."),
            RunOutcome::Failed,
        ),
        CoderOutcome::Stale => (
            failed("The pipeline or its merge request changed before the fix was done."),
            RunOutcome::Stopped,
        ),
        CoderOutcome::Stopped => (SessionState::Stopped, RunOutcome::Stopped),
        CoderOutcome::Unsettled | CoderOutcome::UncertainExit | CoderOutcome::Interrupted => (
            SessionState::Failed {
                why: Failure::Interrupted,
                retry: false,
            },
            RunOutcome::Interrupted,
        ),
    }
}

/// Writes a job's one outcome and ends its session and run with it.
fn end(
    tx: &Transaction,
    c: &CoderClaim,
    j: &Job,
    outcome: CoderOutcome,
    result: Option<&str>,
    at: Timestamp,
) -> Result<Saved, AgentsError> {
    let (state, run) = ended(outcome);
    let mut r = record(tx, c)?;
    if let Some(since) = r.running_since.take() {
        let ran = (ns(at)? - ns(since)?).max(0) / 1_000_000;
        r.ran_ms = r.ran_ms.saturating_add(u64::try_from(ran).unwrap_or(0));
    }
    r.state = state;
    r.ended_at = Some(at);
    if j.phase == "started" {
        runs::end_in(tx, known_session(tx, &c.session)?, run, at, None)?;
    }
    tx.prepare_cached(
        "UPDATE coder_jobs SET phase='finished',outcome=?2,finished_at=?3,result=?4
         WHERE session_id=?1",
    )?
    .execute(params![
        c.session.as_str(),
        outcome.as_str(),
        ns(at)?,
        result
    ])?;
    save(tx, &r, at)
}

impl Store {
    /// The job of `id`, when a Coder owns that session: its record is the Coder store's.
    pub fn coder_session(&self, id: &SessionId) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM coder_jobs WHERE session_id=?1")?
            .exists([id.as_str()])?)
    }

    /// Read only: the job of exactly this failure, in any phase.
    pub fn coder_existing(&self, key: &CoderKey) -> Result<Option<CoderClaim>, AgentsError> {
        Ok(claim_of(&self.conn, key)?.filter(|c| c.key == *key))
    }

    /// Reserves a fresh session for this failure, or returns its first owner. Refused when
    /// the key isn't the failure's, it may no longer be fixed, or `make` selects nothing
    /// from its facts. `make` runs in the writer and must not perform I/O; its record and
    /// binding are checked before they are kept.
    pub fn claim_coder(
        &mut self,
        key: &CoderKey,
        session: &SessionId,
        claude: &str,
        at: Timestamp,
        make: impl FnOnce(&CoderFacts) -> Result<Option<CoderMade>, AgentsError>,
    ) -> Result<CoderClaimed, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, at)?;
        if let Some(old) = claim_of(&tx, key)? {
            tx.commit()?;
            return Ok(if old.key == *key {
                CoderClaimed::Existing(old)
            } else {
                CoderClaimed::Refused
            });
        }
        let Some(f) = facts(&tx, key)? else {
            tx.commit()?;
            return Ok(CoderClaimed::Refused);
        };
        let Some(made) = make(&f)? else {
            tx.commit()?;
            return Ok(CoderClaimed::Refused);
        };
        if !valid_record(&made.record, &f, session, claude)
            || !binding_names(&made.binding, &f, key, session)
            || tx
                .prepare_cached("SELECT 1 FROM agent_sessions WHERE id=?1 OR claude=?2")?
                .exists(params![session.as_str(), claude])?
        {
            return Err(conflict("a fresh queued Coder is required"));
        }
        let saved = save(&tx, &made.record, at)?;
        tx.execute(
            "INSERT INTO coder_jobs(generation,session_id,claude,binding,claimed_at,phase)
             VALUES(?1,?2,?3,?4,?5,'claimed')",
            params![
                generation(key)?,
                session.as_str(),
                claude,
                made.binding,
                ns(at)?
            ],
        )?;
        tx.commit()?;
        Ok(CoderClaimed::New {
            claim: CoderClaim {
                key: key.clone(),
                session: session.clone(),
                claude: claude.to_owned(),
                binding: made.binding,
            },
            facts: Box::new(f),
            saved: Box::new(saved),
        })
    }

    /// Creating: the job is claimed, not cancelled and still fixable; its owner is kept.
    /// Prepared: the job is creating; its receipt is kept, so cleanup finds the checkout
    /// even when the failure went stale meanwhile.
    pub fn coder_checkpoint(
        &mut self,
        c: &CoderClaim,
        snapshot: CoderSnapshot,
        at: Timestamp,
    ) -> Result<bool, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, at)?;
        let j = known(&tx, c)?;
        let done = match snapshot {
            CoderSnapshot::Creating(owner) => {
                if j.phase != "claimed" || j.cancelled || facts(&tx, &c.key)?.is_none() {
                    false
                } else {
                    tx.execute(
                        "UPDATE coder_jobs SET phase='creating',owner=?2 WHERE session_id=?1",
                        params![c.session.as_str(), owner],
                    )?;
                    true
                }
            }
            CoderSnapshot::Prepared(receipt) => {
                if j.phase != "creating" {
                    false
                } else {
                    tx.execute(
                        "UPDATE coder_jobs SET phase='prepared',receipt=?2 WHERE session_id=?1",
                        params![c.session.as_str(), receipt],
                    )?;
                    true
                }
            }
        };
        tx.commit()?;
        Ok(done)
    }

    /// The job's facts while it may go on: prepared or started, not cancelled, not
    /// finished, and its failure still fixable. None otherwise.
    pub fn coder_fresh(
        &mut self,
        c: &CoderClaim,
        at: Timestamp,
    ) -> Result<Option<CoderFacts>, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, at)?;
        let j = known(&tx, c)?;
        let out = if matches!(j.phase.as_str(), "prepared" | "started") && !j.cancelled {
            facts(&tx, &c.key)?
        } else {
            None
        };
        tx.commit()?;
        Ok(out)
    }

    /// Starts a prepared job's one run under its open Coder reservation (`run`, unspent,
    /// for this session's Claude Code id, at most `most`). The reservation the first begin
    /// committed; None for any other.
    pub fn begin_coder(
        &mut self,
        c: &CoderClaim,
        run: &str,
        most: Option<u64>,
        at: Timestamp,
    ) -> Result<Option<(LedgerReservation, Saved)>, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, at)?;
        let j = known(&tx, c)?;
        let most_col = most
            .map(|n| i64::try_from(n).map_err(|_| conflict("budget too large")))
            .transpose()?;
        let reserved: Option<i64> = tx
            .prepare_cached(RESERVED)?
            .query_row(params![run, c.claude, most_col], |r| r.get(1))
            .optional()?;
        let (Some(reserved), "prepared", false) = (reserved, j.phase.as_str(), j.cancelled) else {
            tx.commit()?;
            return Ok(None);
        };
        if facts(&tx, &c.key)?.is_none() {
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO agent_runs(session_seq,n,run_id,started_at) VALUES(?1,1,?2,?3)",
            params![
                known_session(&tx, &c.session)?,
                format!("{}/{run}", c.session),
                ns(at)?
            ],
        )?;
        tx.execute(
            "UPDATE coder_jobs SET phase='started',run=?2 WHERE session_id=?1",
            params![c.session.as_str(), run],
        )?;
        let mut r = record(&tx, c)?;
        r.state = SessionState::Working { doing: None };
        r.running_since = Some(at);
        let saved = save(&tx, &r, at)?;
        tx.commit()?;
        Ok(Some((
            LedgerReservation {
                run: run.to_owned(),
                role: AgentRole::Coder,
                most,
                at: from_ns(reserved),
                session: Some(c.claude.clone()),
            },
            saved,
        )))
    }

    /// Sets the cancel bit unless the job has ended. Idempotent.
    pub fn cancel_coder(&mut self, c: &CoderClaim) -> Result<(), AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let j = known(&tx, c)?;
        if j.outcome.is_none() && !j.cancelled {
            tx.execute(
                "UPDATE coder_jobs SET cancelled=1 WHERE session_id=?1",
                [c.session.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Ends an open job of this run once. `decide` is given whether the failure is still
    /// fixable and whether the job was cancelled, inside this transaction, and names the
    /// outcome, its result, and why no push will come of it, if none will. Unverified needs
    /// the run charged. An Unverified end with a `why` leaves the Coder's note saying so on the
    /// job's workstream, in this transaction; any other end has its own words and leaves none.
    /// None when the job had already ended.
    pub fn finish_coder(
        &mut self,
        c: &CoderClaim,
        run: Option<&str>,
        at: Timestamp,
        decide: impl FnOnce(bool, bool) -> (CoderOutcome, Option<String>, Option<String>),
    ) -> Result<Option<(CoderOutcome, Saved)>, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, at)?;
        let j = known(&tx, c)?;
        if j.run.as_deref() != run {
            return Err(conflict("a different Coder run"));
        }
        if !open(&j.phase) {
            tx.commit()?;
            return Ok(None);
        }
        let current = facts(&tx, &c.key)?.is_some();
        let (outcome, result, why) = decide(current, j.cancelled);
        if (outcome == CoderOutcome::Unverified) != result.is_some() {
            return Err(conflict("a fix's result is its unverified review"));
        }
        if outcome == CoderOutcome::Unverified
            && (j.phase != "started"
                || !tx
                    .prepare_cached(
                        "SELECT 1 FROM agent_ledger WHERE run_id=?1 AND charged_at IS NOT NULL",
                    )?
                    .exists([run])?)
        {
            return Err(conflict("an unverified fix needs its run charged"));
        }
        let saved = end(&tx, c, &j, outcome, result.as_deref(), at)?;
        if let (CoderOutcome::Unverified, Some(why)) = (outcome, why) {
            unproposed(&tx, c, &why, at.into())?;
        }
        tx.commit()?;
        Ok(Some((outcome, saved)))
    }

    /// Proposes the push of a finished, current, Unverified job's fix, once. In one
    /// transaction core's `propose_push` makes the card, or refuses it, and the job keeps that
    /// answer; every later call for the same claim returns it and writes nothing.
    ///
    /// `check` reads the job's result as the daemon wrote it, against `draft`. Unready, or any
    /// job but a finished, current, Unverified one: Gone, with nothing written. A draft that
    /// isn't the recorded fix, or isn't for the job's own project, merge request, pipeline and
    /// head, is refused for good. The bridge, coder project, session and workstream are the
    /// job's, never the caller's.
    pub fn propose_coder_push(
        &mut self,
        c: &CoderClaim,
        draft: &CoderDraft,
        check: impl FnOnce(&str) -> CoderFix,
        now: jiff::Timestamp,
    ) -> Result<(CoderProposed, Executed), AgentsError> {
        let mut tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, now.into())?;
        known(&tx, c)?;
        let row = draft_row(&tx, c)?;
        let mut out = Executed::default();
        let answer = if let Some(card) = row.card {
            CoderProposed::Card(card.parse().map_err(|_| corrupt())?)
        } else if let Some(words) = row.refused {
            CoderProposed::Refused(words)
        } else if row.phase != "finished"
            || row.outcome.as_deref() != Some("unverified")
            || row.stale
        {
            CoderProposed::Gone
        } else {
            let p = &draft.payload;
            // Core is the authority on what may be proposed: the job's own failure, only.
            let theirs = p.project.as_str() == row.project
                && p.change.as_str() == row.change
                && draft.pipeline.as_str() == row.pipeline
                && p.base.as_str() == row.head;
            let proposed = match row.result.as_deref().map_or(CoderFix::Unready, check) {
                CoderFix::Unready => None,
                CoderFix::Differs => Some(Err(DIFFERS.to_owned())),
                CoderFix::Ready if !theirs => Some(Err(MISMATCH.to_owned())),
                CoderFix::Ready => {
                    let push = crate::store::PushDraft {
                        bridge: row.bridge.try_into().map_err(|_| corrupt())?,
                        coder: row.coder.try_into().map_err(|_| corrupt())?,
                        session: c.session.clone(),
                        workstream: row.workstream.parse().map_err(|_| corrupt())?,
                        payload: draft.payload.clone(),
                        push: draft.push.clone(),
                        packet: draft.packet.clone(),
                        pipeline: draft.pipeline.clone(),
                        evidence_at: draft.evidence_at,
                    };
                    let sp = tx.savepoint()?;
                    Some(
                        match proposals::propose_push_in(&sp, &push, now, &mut out) {
                            Ok(id) => {
                                sp.commit()?;
                                Ok(id)
                            }
                            // `propose_push_in` writes nothing before refusal except a `never`
                            // rule's `applied` count; keep that count.
                            Err(proposals::CallError::Refused(e)) => {
                                sp.commit()?;
                                Err(e.message)
                            }
                            Err(proposals::CallError::Store(e)) => return Err(e.into()),
                            Err(proposals::CallError::Random(e)) => {
                                return Err(StoreError::from(e).into());
                            }
                        },
                    )
                }
            };
            match proposed {
                None => CoderProposed::Gone,
                Some(Ok(id)) => {
                    tx.execute(
                        "UPDATE coder_jobs SET draft=?2 WHERE session_id=?1",
                        params![c.session.as_str(), id.as_str()],
                    )?;
                    CoderProposed::Card(id)
                }
                Some(Err(words)) => {
                    out = Executed::default();
                    let words = cut(&words, REFUSAL_BYTES);
                    tx.execute(
                        "UPDATE coder_jobs SET draft_refused=?2 WHERE session_id=?1",
                        params![c.session.as_str(), words],
                    )?;
                    unproposed(&tx, c, words, now)?;
                    CoderProposed::Refused(words.to_owned())
                }
            }
        };
        tx.commit()?;
        Ok((answer, out))
    }

    /// Refuses the push of a finished, current, Unverified job's fix for good, in `why`, when
    /// agents can't draft it. In one transaction the job keeps the refusal, as a refused
    /// proposal's, and the Coder's note on its workstream says so. A card or refusal already
    /// kept is returned with nothing written; any other job is Gone, with nothing written.
    pub fn refuse_coder_draft(
        &mut self,
        c: &CoderClaim,
        why: &str,
        now: jiff::Timestamp,
    ) -> Result<CoderProposed, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        invalidations(&tx, now.into())?;
        known(&tx, c)?;
        let row = draft_row(&tx, c)?;
        let answer = if let Some(card) = row.card {
            CoderProposed::Card(card.parse().map_err(|_| corrupt())?)
        } else if let Some(words) = row.refused {
            CoderProposed::Refused(words)
        } else if row.phase != "finished"
            || row.outcome.as_deref() != Some("unverified")
            || row.stale
        {
            CoderProposed::Gone
        } else {
            // The schema refuses an empty one: a refusal always says why.
            let words = cut(why.trim(), REFUSAL_BYTES);
            tx.execute(
                "UPDATE coder_jobs SET draft_refused=?2 WHERE session_id=?1",
                params![c.session.as_str(), words],
            )?;
            unproposed(&tx, c, words, now)?;
            CoderProposed::Refused(words.to_owned())
        };
        tx.commit()?;
        Ok(answer)
    }

    /// Jobs whose checkout was never reported cleaned, by session after `after`.
    pub fn coder_kept(
        &self,
        after: Option<&SessionId>,
        limit: usize,
    ) -> Result<Vec<CoderKept>, AgentsError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare_cached(KEPT)?;
        let rows = stmt.query_map(params![after.map_or("", |a| a.as_str()), limit], |r| {
            Ok((
                (
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, [u8; 16]>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ),
                (
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<Vec<u8>>>(9)?,
                    r.get::<_, Option<Vec<u8>>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, Option<[u8; 16]>>(12)?,
                    r.get::<_, Option<i64>>(13)?,
                    r.get::<_, Option<i64>>(14)?,
                    r.get::<_, Option<String>>(15)?,
                    r.get::<_, bool>(16)?,
                    r.get::<_, bool>(17)?,
                ),
                (
                    r.get::<_, Option<String>>(18)?,
                    r.get::<_, bool>(19)?,
                    r.get::<_, Option<String>>(20)?,
                ),
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (
                (g, bridge, registration, pipeline, change, session, claude, binding),
                (phase, owner, receipt, run, boot, pid, started, outcome, settled, commit),
                (result, drafted, directory),
            ) = row?;
            let uncertain =
                !settled && matches!(outcome.as_deref(), Some("unsettled" | "uncertain_exit"));
            let phase = match phase.as_str() {
                "claimed" | "creating" | "prepared" => CoderPhase::Open { started: false },
                "started" => CoderPhase::Open { started: true },
                "finished" => CoderPhase::Finished { uncertain },
                "cleanup" => CoderPhase::Cleanup,
                _ => return Err(corrupt().into()),
            };
            let editor = match (boot, pid, started) {
                (Some(boot), Some(pid), Some(started)) => Some(CoderEditor {
                    boot,
                    pid: u32::try_from(pid).map_err(|_| corrupt())?,
                    started: u64::try_from(started).map_err(|_| corrupt())?,
                }),
                (None, None, None) => None,
                _ => return Err(corrupt().into()),
            };
            out.push(CoderKept {
                claim: CoderClaim {
                    key: CoderKey {
                        bridge: bridge.try_into().map_err(|_| corrupt())?,
                        registration,
                        pipeline: pipeline.try_into().map_err(|_| corrupt())?,
                        change: change.try_into().map_err(|_| corrupt())?,
                        generation: u64::try_from(g).map_err(|_| corrupt())?,
                    },
                    session: session.parse().map_err(|_| corrupt())?,
                    claude,
                    binding,
                },
                snapshot: receipt
                    .map(CoderSnapshot::Prepared)
                    .or(owner.map(CoderSnapshot::Creating)),
                phase,
                commit,
                result,
                drafted,
                directory,
                run,
                editor,
            });
        }
        Ok(out)
    }

    /// The job of `session`, cleaned or not: the receipt a push runs from, and the claim and
    /// directory whose setup a push and a read of its branch use.
    pub fn coder_push_job(&self, session: &SessionId) -> Result<Option<CoderPushJob>, AgentsError> {
        let row = self
            .conn
            .prepare_cached(PUSH_JOB)?
            .query_row([session.as_str()], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, [u8; 16]>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<Vec<u8>>>(7)?,
                    r.get::<_, bool>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            })
            .optional()?;
        let Some((
            g,
            bridge,
            registration,
            pipeline,
            change,
            claude,
            binding,
            receipt,
            cleaned,
            directory,
        )) = row
        else {
            return Ok(None);
        };
        Ok(Some(CoderPushJob {
            claim: CoderClaim {
                key: CoderKey {
                    bridge: bridge.try_into().map_err(|_| corrupt())?,
                    registration,
                    pipeline: pipeline.try_into().map_err(|_| corrupt())?,
                    change: change.try_into().map_err(|_| corrupt())?,
                    generation: u64::try_from(g).map_err(|_| corrupt())?,
                },
                session: session.clone(),
                claude,
                binding,
            },
            receipt,
            directory,
            cleaned,
        }))
    }

    /// Restart only: an open job that never began ends interrupted. None when it began or
    /// ended meanwhile.
    pub fn interrupt_coder(
        &mut self,
        c: &CoderClaim,
        at: Timestamp,
    ) -> Result<Option<Saved>, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let j = known(&tx, c)?;
        if !matches!(j.phase.as_str(), "claimed" | "creating" | "prepared") {
            tx.commit()?;
            return Ok(None);
        }
        let saved = end(&tx, c, &j, CoderOutcome::Interrupted, None, at)?;
        tx.commit()?;
        Ok(Some(saved))
    }

    /// Restart only, once the run's editor is proven gone. A started job of this run ends
    /// interrupted; one that finished uncertain is settled, keeping its outcome. Either is
    /// then certain. None when it moved meanwhile.
    pub fn settle_coder(
        &mut self,
        c: &CoderClaim,
        run: Option<&str>,
        at: Timestamp,
    ) -> Result<Option<Option<Saved>>, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let j = known(&tx, c)?;
        if j.run.as_deref() != run {
            tx.commit()?;
            return Ok(None);
        }
        let out = if j.phase == "started" {
            Some(Some(end(&tx, c, &j, CoderOutcome::Interrupted, None, at)?))
        } else if j.phase == "finished" && uncertain(&j) {
            tx.execute(
                "UPDATE coder_jobs SET settled=1 WHERE session_id=?1",
                [c.session.as_str()],
            )?;
            Some(None)
        } else {
            None
        };
        tx.commit()?;
        Ok(out)
    }

    /// Moves a finished, certain job to cleanup when no push still needs its checkout, or
    /// once `retain` has passed since it finished. A push needs it while it waits for you or
    /// is approved and not started; such a push is withdrawn "Checkout gone" in the same
    /// transaction. A Push that started doesn't: push-git holds its own lease on the checkout
    /// while it runs, and a lost answer is settled by reading the remote. True when the job
    /// is in cleanup, now or already.
    pub fn retire_coder(
        &mut self,
        c: &CoderClaim,
        now: jiff::Timestamp,
        retain: Duration,
    ) -> Result<(bool, Executed), AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let j = known(&tx, c)?;
        let mut out = Executed::default();
        let retired = match j.phase.as_str() {
            "cleanup" | "closed" => true,
            "finished" if !uncertain(&j) => {
                let finished = j.finished_at.ok_or_else(corrupt)?;
                let retain = i64::try_from(retain.as_nanos()).unwrap_or(i64::MAX);
                let expired = ns(now.into())? >= finished.saturating_add(retain);
                if !expired && tx.prepare_cached(NEEDED)?.exists([c.session.as_str()])? {
                    false
                } else {
                    proposals::checkout_gone(&tx, &c.session, now, &mut out)?;
                    tx.execute(
                        "UPDATE coder_jobs SET phase='cleanup' WHERE session_id=?1",
                        [c.session.as_str()],
                    )?;
                    true
                }
            }
            _ => false,
        };
        tx.commit()?;
        Ok((retired, out))
    }

    /// The checkout is gone. Idempotent.
    pub fn coder_cleaned(&mut self, c: &CoderClaim) -> Result<(), AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let j = known(&tx, c)?;
        match j.phase.as_str() {
            "closed" => {}
            "cleanup" => {
                tx.execute(
                    "UPDATE coder_jobs SET phase='closed',cleaned=1 WHERE session_id=?1",
                    [c.session.as_str()],
                )?;
            }
            _ => return Err(conflict("a Coder checkout is cleaned only in cleanup")),
        }
        tx.commit()?;
        Ok(())
    }

    /// Records who this started run's editor is, once, before it can exec. False when the
    /// job isn't that started run or already has one.
    pub fn coder_spawned(
        &mut self,
        c: &CoderClaim,
        run: &str,
        editor: CoderEditor,
    ) -> Result<bool, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let j = known(&tx, c)?;
        if j.phase != "started" || j.run.as_deref() != Some(run) || j.editor {
            tx.commit()?;
            return Ok(false);
        }
        tx.execute(
            "UPDATE coder_jobs SET editor_boot=?2,editor_pid=?3,editor_started=?4
             WHERE session_id=?1",
            params![
                c.session.as_str(),
                editor.boot,
                i64::from(editor.pid),
                i64::try_from(editor.started).map_err(|_| conflict("editor start too large"))?
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Keeps one observed failure on its coder project, with its two committed reads. Its
    /// trigger is the pipeline event `generation`; the workstream must be active.
    pub fn coder_observed(&mut self, o: &CoderObserved) -> Result<(), AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        observe(&tx, o)?;
        tx.commit()?;
        Ok(())
    }

    /// Settles one acquisition: `decide` runs inside the transaction on its reads (the agents'
    /// offline selection), and an agreed failure is recorded on the merge request's active
    /// workstream, or a new one. A refusal ends the acquisition with its word; a superseded
    /// or unreadable one ends stale or failed. Nothing is offered. `None` when the row is no
    /// longer at `ready`.
    pub fn coder_settle(
        &mut self,
        id: AcquireId,
        now: jiff::Timestamp,
        decide: impl FnOnce(Option<&CoderAcquired>) -> CoderSettled,
    ) -> Result<Option<SettleDone>, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = settle(&tx, id, now, decide)?;
        tx.commit()?;
        Ok(out)
    }
}

/// One settle's end, with the word the row keeps.
fn conclude(
    tx: &Connection,
    id: AcquireId,
    stage: &str,
    why: Option<&'static str>,
) -> Result<Option<SettleDone>, AgentsError> {
    tx.prepare_cached(
        "UPDATE coder_acquire SET stage=?2,why=?3,waiting=NULL
         WHERE seq=?1 AND stage='ready'",
    )?
    .execute(params![id.0, stage, why])?;
    Ok(Some(match stage {
        "refused" | "stale" => SettleDone::Word(why.unwrap_or("refused")),
        _ => SettleDone::Failed,
    }))
}

fn settle(
    tx: &Connection,
    id: AcquireId,
    now: jiff::Timestamp,
    decide: impl FnOnce(Option<&CoderAcquired>) -> CoderSettled,
) -> Result<Option<SettleDone>, AgentsError> {
    let Some(row) = intake::settle_row(tx, id.0)? else {
        return Ok(None);
    };
    // The trigger, by the row's pipeline column: a tombstone or a revision ends stale.
    if !intake::live(tx, id.0, &row.pipeline)? {
        return conclude(tx, id, "stale", Some("pipeline"));
    }
    // The MR ended or ran another pipeline at or after the trigger, even if that cause
    // arrived before the trigger was stamped or before this settle: a superseded failure is
    // never observed.
    if let Some(why) = intake::ended_after(tx, id.0, &row.bridge, &row.change)? {
        return conclude(tx, id, "stale", Some(why));
    }
    if intake::pipeline_after(tx, id.0, &row.bridge, &row.change)? {
        return conclude(tx, id, "stale", Some("pipeline"));
    }
    let bad = || StoreError::decode("coder acquisition", "invalid row");
    let acquired = intake::acquired(tx, id.0)?;
    match decide(acquired.as_ref()) {
        CoderSettled::Agrees { head, failed } => {
            // The merge request's active workstream, or a new one.
            let linked: Vec<String> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT l.workstream_id FROM workstream_links l
                     JOIN workstreams w ON w.id=l.workstream_id
                     WHERE l.ref=?1 AND w.state NOT IN ('done','archived')
                     ORDER BY l.workstream_id LIMIT 2",
                )?;
                let mut rows = stmt.query([&row.change])?;
                let mut ids = Vec::new();
                while let Some(r) = rows.next()? {
                    ids.push(r.get(0)?);
                }
                ids
            };
            let bridge: armageddon_proto::BridgeId = row.bridge.parse().map_err(|_| bad())?;
            let change = row.change.parse().map_err(|_| bad())?;
            let mut out = Executed::default();
            let workstream = match linked.as_slice() {
                [one] => one.clone(),
                [] => {
                    let trigger = acquired.as_ref().ok_or_else(&bad)?.trigger.event.clone();
                    let made = proposals::coder_workstream(
                        tx,
                        &bridge,
                        &change,
                        &row.registration,
                        &trigger,
                        now,
                        &mut out,
                    )?;
                    made.as_str().to_owned()
                }
                _ => return conclude(tx, id, "stale", Some("workstream")),
            };
            let observed = CoderObserved {
                generation: id.sequence(),
                bridge,
                registration: row.registration,
                coder: row.coder.parse().map_err(|_| bad())?,
                workstream: workstream.parse().map_err(|_| bad())?,
                change,
                pipeline: row.pipeline.parse().map_err(|_| bad())?,
                head,
                failed,
                observed_at: now.into(),
                change_read: row.change_read.parse().map_err(|_| bad())?,
                pipeline_read: row.pipeline_read.parse().map_err(|_| bad())?,
            };
            observe(tx, &observed)?;
            tx.prepare_cached(
                "UPDATE coder_acquire SET stage='observed' WHERE seq=?1 AND stage='ready'",
            )?
            .execute([id.0])?;
            Ok(Some(SettleDone::Observed(Box::new(out))))
        }
        CoderSettled::Refused(why) => conclude(tx, id, "refused", Some(why)),
        CoderSettled::Stale(why) => conclude(tx, id, "stale", Some(why)),
        CoderSettled::Failed => conclude(tx, id, "failed", None),
    }
}

/// The observed failure's row, with every check its writer makes: the project still granted,
/// the trigger live, both reads committed and valid, the workstream active.
pub(in crate::store) fn observe(conn: &Connection, o: &CoderObserved) -> Result<(), AgentsError> {
    let g = i64::try_from(o.generation)
        .ok()
        .filter(|g| *g > 0)
        .ok_or_else(|| conflict("no such failure"))?;
    let project: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT project,scope FROM coder_projects
                 WHERE bridge_id=?1 AND id=?2 AND registration=?3 AND problem IS NULL",
        )?
        .query_row(
            params![o.bridge.as_str(), o.coder.as_str(), o.registration],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((project, scope)) = project else {
        return Err(conflict("Local fixes are no longer enabled here."));
    };
    let trigger = conn
        .prepare_cached(
            "SELECT 1 FROM events WHERE change_seq=?1 AND bridge_id=?2
                 AND kind='pipeline.failed' AND deleted=0",
        )?
        .exists(params![g, o.bridge.as_str()])?;
    let reads = conn
        .prepare_cached(
            "SELECT count(*) FROM requests WHERE request_id IN (?1,?2) AND bridge_id=?3
                 AND state='completed' AND result_valid=1",
        )?
        .query_row(
            params![
                o.change_read.as_str(),
                o.pipeline_read.as_str(),
                o.bridge.as_str()
            ],
            |r| r.get::<_, i64>(0),
        )?;
    let active = conn
        .prepare_cached(super::ACTIVE)?
        .exists([o.workstream.as_str()])?;
    if !trigger || reads != 2 || !active || o.change_read == o.pipeline_read {
        return Err(conflict("not an observed failure"));
    }
    conn.execute(
        "INSERT INTO coder_intake(generation,bridge_id,registration,coder_id,project,scope,
               change,pipeline,head,workstream,failed,observed_at,change_read,pipeline_read)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            g,
            o.bridge.as_str(),
            o.registration,
            o.coder.as_str(),
            project,
            scope,
            o.change.as_str(),
            o.pipeline.as_str(),
            o.head.as_str(),
            o.workstream.as_str(),
            o.failed,
            ns(o.observed_at)?,
            o.change_read.as_str(),
            o.pipeline_read.as_str()
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_refusals_words_are_cut_on_a_character_to_what_the_job_keeps() {
        let long = format!("é{}", "x".repeat(400));
        assert_eq!(super::cut(&long, 2), "é");
        assert_eq!(super::cut(&long, 1), "");
        assert_eq!(super::cut(&long, super::REFUSAL_BYTES).len(), 300);
        assert_eq!(super::cut("short", super::REFUSAL_BYTES), "short");
    }
}
