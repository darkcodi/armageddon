//! One completion per automatic review. No successful run end can be
//! committed independently of its ordered cards and transcript.
use super::*;
use crate::store::{PayloadCheck, agents::entries};
use armageddon_proto::local_api::{
    ProposalId,
    agents::transcript::{Entry, EntryWhat, Outcome, ToolCall},
    proposals::Packet,
};
use armageddon_proto::payloads::ChangeComment;
use sha2::{Digest, Sha256};

#[derive(Clone, Serialize)]
pub struct ReviewCard {
    pub comment: ChangeComment,
    pub packet: Packet,
}

#[derive(Clone, Serialize)]
pub struct ReviewBatch {
    pub bridge: BridgeId,
    pub request: EventId,
    pub object_read: RequestId,
    pub diff_read: RequestId,
    pub head: CommitSha,
    pub change: Ref,
    pub held: usize,
    pub findings: Vec<ReviewCard>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewResult {
    /// First successful finish, possibly with no material findings.
    Published,
    /// Review ended as Failed because the evidence or authority changed.
    Stale,
    /// The same terminal result has already been committed. No new marks.
    Replay,
}

pub struct ReviewFinished {
    pub result: ReviewResult,
    pub saved: Option<Saved>,
    pub proposals: Vec<ProposalId>,
    pub entries: Vec<Entry>,
    pub executed: Executed,
    pub cleanup: bool,
}

const COMPLETION: &str = "SELECT digest,proposals FROM review_completions WHERE generation=?1";
// V33 checked and froze the ledger id during begin. The governor's
// successful first-run charge either quotes a cost and total, or charges
// the reservation's maximum when no cost was reported.
const SETTLED: &str = "SELECT 1 FROM review_sessions j
 JOIN agent_runs r ON r.run_id=j.run JOIN agent_ledger l ON l.run_id=j.ledger
 WHERE j.generation=?1 AND j.phase='started' AND j.receipt IS NOT NULL
 AND j.run=?2 AND j.run=j.session_id||'/'||l.run_id AND r.session_seq=?3
 AND r.n=1 AND r.ended_at IS NULL AND l.session=?4 AND l.role='reviewer'
 AND l.most IS json_extract(j.settings,'$.per_run_micros')
 AND l.charged_at IS NOT NULL AND l.failed=0 AND l.session_total IS ?5
 AND ((?5 IS NULL AND l.estimated=1 AND l.usd=coalesce(l.most,0))
 OR (?5 IS NOT NULL AND l.estimated=0 AND l.usd=?5))";

// V32 checks the current SHA. V30 also remembers contrary observations.
// A source clock ahead of the object read can make an apparently matching
// SHA stale even before this generation was acquired.
const CONTRARY: &str = "SELECT 1 FROM change_heads
 WHERE bridge_id=?1 AND subject=?2 AND link_source=?3 AND last_other_at>=?4";

const CLOSED: &str = "SELECT 1 FROM events
 WHERE bridge_id=?1 AND subject=?2 AND link_source=?3 AND occurred_at>=?4
 AND deleted=0 AND kind GLOB 'change.*' AND (kind IN ('change.closed','change.merged')
 OR json_extract(event,'$.fields.state') IN ('closed','merged'))";

fn summary(batch: &ReviewBatch) -> String {
    let findings = match batch.findings.len() {
        1 => "1 finding".to_owned(),
        n => format!("{n} findings"),
    };
    match batch.held {
        0 => findings,
        1 => format!("{findings}, 1 nitpick held back"),
        n => format!("{findings}, {n} nitpicks held back"),
    }
}

fn verify(c: &ReviewClaim, b: &ReviewBatch, r: &SessionRecord) -> Result<Timestamp, AgentsError> {
    if b.findings.len().saturating_add(b.held) > 20
        || b.bridge != c.key.bridge
        || b.change != c.key.change
        || b.request != c.trigger
        || b.object_read != c.object_read
        || b.diff_read != c.diff_read
        || b.head != c.head
        || r.id != c.session
        || r.claude != c.claude
        || r.workstream != c.workstream
        || r.role != AgentRole::Reviewer
        || r.cwd != "review"
        || r.thread.is_some()
        || r.proposes != MayPropose::Any
        || r.running_since.is_some()
        || r.state
            != (SessionState::Done {
                summary: Some(summary(b)),
            })
        || r.host.len() > MAX_RECORD_BYTES
    {
        return Err(conflict("review completion does not match the claim"));
    }
    // Bound the serialized receipt input even on an exact-replay lookup.
    for card in &b.findings {
        let p = &card.packet;
        if !(1..=2).contains(&p.sources.len())
            || p.checked.len() != 1
            || !p.alternatives.is_empty()
            || p.check().is_err()
        {
            return Err(invalid("review", "invalid review packet"));
        }
    }
    r.ended_at.ok_or_else(|| conflict("review has no end"))
}

// The receipt binds the whole ordered result including held count and the
// terminal host record. The host bytes themselves stay private.
fn digest(b: &ReviewBatch, r: &SessionRecord) -> Result<[u8; 32], StoreError> {
    let bytes = serde_json::to_vec(&(
        b,
        &r.model,
        r.started_at,
        r.ended_at,
        r.ran_ms,
        r.cost_micros,
        &r.host,
    ))
    .map_err(|_| corrupt())?;
    Ok(Sha256::digest(bytes).into())
}

impl Store {
    /// Finish a verified driver result. Only Published carries new entries
    /// and executor effects. Replay returns the original proposal ids.
    pub fn finish_review(
        &mut self,
        c: &ReviewClaim,
        run: &str,
        record: &SessionRecord,
        batch: &ReviewBatch,
        check: &dyn PayloadCheck,
    ) -> Result<ReviewFinished, AgentsError> {
        let at = verify(c, batch, record)?;
        let generation = sequence(&c.key)?;
        let fingerprint = digest(batch, record)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let phase: String = tx
            .prepare_cached(END)?
            .query_row(params![generation, encode(c)?, run], |r| r.get(0))
            .optional()?
            .ok_or_else(|| conflict("different review or run"))?;
        let old: Option<([u8; 32], String)> = tx
            .prepare_cached(COMPLETION)?
            .query_row([generation], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((expected, ids)) = old {
            if expected != fingerprint {
                return Err(conflict("different review completion"));
            }
            return Ok(ReviewFinished {
                result: ReviewResult::Replay,
                saved: None,
                proposals: serde_json::from_str(&ids).map_err(|_| corrupt())?,
                entries: vec![],
                executed: Executed::default(),
                cleanup: phase == "cleanup",
            });
        }
        let seq = known_session(&tx, &c.session)?;
        let cost = record
            .cost_micros
            .map(|n| crate::store::agents::u64_col(n, "cost"))
            .transpose()?;
        if !tx
            .prepare_cached(SETTLED)?
            .exists(params![generation, run, seq, c.claude, cost])?
        {
            return Err(conflict("review run or charge does not match"));
        }
        let working = sessions::read(&tx, &c.session)?.ok_or_else(corrupt)?.record;
        if working.started_at != record.started_at || working.model != record.model {
            return Err(conflict("review record changed"));
        }
        let mut published = None;
        if let Some(job) = live(&tx, c, "started")?
            && !tx.prepare_cached(CLOSED)?.exists(params![
                c.key.bridge.as_str(),
                c.key.change.as_str(),
                c.source,
                ns(job.evidence.trigger.event.event.occurred_at)?
            ])?
            && !tx.prepare_cached(CONTRARY)?.exists(params![
                c.key.bridge.as_str(),
                c.key.change.as_str(),
                c.source,
                ns(job.evidence.object.outcome.at)?
            ])?
        {
            published = proposals::review::publish(&tx, &job, batch, &summary(batch), at, check)?;
        }
        let (result, ids, executed, terminal, outcome) = match published {
            Some((ids, out)) => (
                ReviewResult::Published,
                ids,
                out,
                record.clone(),
                RunOutcome::Rested,
            ),
            None => {
                // Keep the last working host JSON. The daemon overlays these terminal
                // columns on reload. Never retain a stale success summary in either.
                let failed = SessionRecord {
                    state: SessionState::Failed {
                        why: Failure::Error {
                            text: "Could not complete this review.".into(),
                        },
                        retry: false,
                    },
                    ended_at: Some(at),
                    running_since: None,
                    ran_ms: record.ran_ms,
                    cost_micros: record.cost_micros,
                    ..working
                };
                (
                    ReviewResult::Stale,
                    vec![],
                    Executed::default(),
                    failed,
                    RunOutcome::Failed,
                )
            }
        };
        let mut entries = Vec::with_capacity(ids.len());
        for id in &ids {
            let what = EntryWhat::Tool {
                call: ToolCall::ProposeAction {
                    proposal: Some(id.clone()),
                },
                outcome: Some(Outcome::default()),
                took_ms: None,
            };
            let n = entries::append_in(&tx, seq, at, &what)?;
            entries.push(Entry { n, at, what });
        }
        runs::end_in(&tx, seq, outcome, at, None)?;
        let saved = save(&tx, &terminal, at)?;
        tx.execute(
            "INSERT INTO review_completions(generation,digest,proposals) VALUES(?1,?2,?3)",
            params![generation, fingerprint, encode(&ids)?],
        )?;
        tx.execute(
            "UPDATE review_sessions SET phase='cleanup' WHERE generation=?1",
            [generation],
        )?;
        tx.commit()?;
        Ok(ReviewFinished {
            result,
            saved: Some(saved),
            proposals: ids,
            entries,
            executed,
            cleanup: true,
        })
    }
}

#[test]
fn finish_uses_the_generation_run_and_subject_indexes() {
    let s = crate::store::tests::blank();
    for sql in [SETTLED, COMPLETION, CLOSED, CONTRARY] {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let values = vec![0; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{plan}"
        );
        if sql == CLOSED {
            assert!(plan.contains("review_closed"), "{plan}");
        }
    }
}
