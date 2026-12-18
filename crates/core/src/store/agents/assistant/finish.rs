//! Streaming and completion both compare the original turn, run and Words identity inside
//! the write. Neither may discover the entry to overwrite by looking for the latest Words.
use super::super::{RunOutcome, entries, runs};
use super::*;
use armageddon_proto::local_api::agents::Failure;
use armageddon_proto::local_api::agents::assistant::{MAX_CITATIONS, MAX_STEPS, StepKind};
use armageddon_proto::local_api::agents::transcript::MAX_WORDS_CHARS;
use rusqlite::TransactionBehavior;

fn checked(
    tx: &Transaction,
    session: &SessionId,
    question: u64,
    run: Option<&str>,
    words: Option<u64>,
) -> Result<Active, AgentsError> {
    let turn = active(tx)?.ok_or_else(|| conflict("no outstanding turn"))?;
    if !is_panel(tx, session)?
        || turn.question_n != question
        || turn.run.as_deref() != run
        || turn.words_n != words
    {
        return Err(conflict("stale assistant turn, run or entry"));
    }
    Ok(turn)
}

fn words(tx: &Transaction, turn: &Active, at: Timestamp, text: &str) -> Result<Entry, AgentsError> {
    if text.chars().nth(MAX_WORDS_CHARS).is_some() {
        return Err(invalid("text", "answer too long"));
    }
    let what = EntryWhat::Words {
        text: text.to_owned(),
    };
    if let Some(n) = turn.words_n {
        return entries::replace_in(tx, turn.seq, n, &what);
    }
    let n = entries::append_in(tx, turn.seq, at, &what)?;
    if Some(n) != turn.question_n.checked_add(1) {
        return Err(corrupt().into());
    }
    tx.execute(
        "UPDATE assistant_pending SET words_n=?1 WHERE singleton=1",
        [u64_col(n, "words")?],
    )?;
    Ok(Entry { n, at, what })
}

fn validate(
    tx: &Transaction,
    text: &str,
    citations: &[AskCitation],
    steps: &[WalkthroughStep],
) -> Result<(), AgentsError> {
    if text.trim().is_empty()
        || text.chars().nth(MAX_WORDS_CHARS).is_some()
        || citations.len() > MAX_CITATIONS
        || steps.len() > MAX_STEPS
    {
        return Err(invalid("answer", "empty or oversized answer"));
    }
    let (mode, json): (String, String) = tx.query_row(
        "SELECT mode,citations FROM assistant_pending WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let allowed: Vec<AskCitation> = serde_json::from_str(&json).map_err(|_| corrupt())?;
    if !citations.iter().all(|c| allowed.contains(c)) {
        return Err(invalid("citations", "target outside the accepted evidence"));
    }
    let kinds = steps.iter().map(|step| step.kind);
    let valid = match mode.as_str() {
        "question" => steps.is_empty(),
        "review" => kinds.eq(StepKind::REVIEW),
        "simple" => {
            !steps.is_empty()
                && steps
                    .iter()
                    .map(|s| s.kind)
                    .all(|kind| StepKind::SIMPLE.contains(&kind))
        }
        _ => false,
    };
    if !valid {
        return Err(invalid("steps", "wrong walkthrough for the turn"));
    }
    Ok(())
}

fn outcome(f: &AssistantFinish) -> Result<RunOutcome, AgentsError> {
    if f.session != f.record.id {
        return Err(conflict("wrong assistant record"));
    }
    match (&f.outcome, &f.record.state) {
        (AssistantOutcome::Answer { .. }, SessionState::Idle | SessionState::Done { .. })
            if f.run.is_some() =>
        {
            Ok(RunOutcome::Rested)
        }
        (AssistantOutcome::Stopped, SessionState::Stopped) => Ok(RunOutcome::Stopped),
        (
            AssistantOutcome::Interrupted,
            SessionState::Failed {
                why: Failure::Interrupted,
                ..
            },
        ) => Ok(RunOutcome::Interrupted),
        (AssistantOutcome::Failed, SessionState::Failed { .. }) => Ok(RunOutcome::Failed),
        _ => Err(conflict("inconsistent assistant outcome")),
    }
}

impl Store {
    /// Append once, then replace exactly that preview. Never publish metadata for partial text.
    pub fn preview_assistant(&mut self, preview: &AssistantPreview) -> Result<Entry, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let turn = checked(
            &tx,
            &preview.session,
            preview.question_n,
            Some(&preview.run),
            preview.words_n,
        )?;
        if !turn.bound {
            return Err(conflict("unbound run"));
        }
        let entry = words(&tx, &turn, preview.at, &preview.text)?;
        tx.commit()?;
        Ok(entry)
    }

    /// Commit the final Words, metadata, run outcome and host record as a single change.
    pub fn finish_assistant(
        &mut self,
        finish: &AssistantFinish,
    ) -> Result<AssistantFinished, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let turn = checked(
            &tx,
            &finish.session,
            finish.question_n,
            finish.run.as_deref(),
            finish.words_n,
        )?;
        let outcome = outcome(finish)?;
        if turn.run.is_some() && !turn.bound && outcome != RunOutcome::Interrupted {
            return Err(conflict("unbound run"));
        }
        let entry = if let AssistantOutcome::Answer {
            text,
            citations,
            steps,
        } = &finish.outcome
        {
            validate(&tx, text, citations, steps)?;
            let entry = words(&tx, &turn, finish.at, text)?;
            let metadata = AskDetail::Answer {
                n: entry.n,
                question_n: turn.question_n,
                citations: citations.clone(),
                steps: steps.clone(),
            };
            // Proto checks distinct citations, ordered non-overlapping scalar ranges, their
            // sizes and the final text length before we inspect any range.
            if !metadata.matches_entry(&entry)
                || steps.iter().any(|s| {
                    text.chars()
                        .skip(s.start)
                        .take(s.end - s.start)
                        .all(char::is_whitespace)
                })
            {
                return Err(invalid("answer", "invalid citations or walkthrough spans"));
            }
            detail(&tx, turn.seq, &metadata)?;
            Some(entry)
        } else {
            None
        };
        let saved = if turn.run.is_some() {
            let ended = runs::end_in(&tx, turn.seq, outcome, finish.at, Some(&finish.record))?;
            Saved {
                brief: ended.session.ok_or_else(corrupt)?,
                asks: ended.asks,
                pins: ended.pins,
            }
        } else {
            save(&tx, &finish.record, finish.at)?
        };
        tx.execute("DELETE FROM assistant_pending WHERE singleton=1", [])?;
        tx.commit()?;
        Ok(AssistantFinished {
            saved,
            words: entry,
        })
    }
}
