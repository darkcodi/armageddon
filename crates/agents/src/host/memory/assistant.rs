//! Transactional panel double. The question, run and provisional Words
//! number must all still belong to the same accepted submission.

use super::{Inner, MemoryStore, Write};
use crate::{
    host::{
        AskAdapter, AssistantFinish, AssistantOutcome, AssistantPending, AssistantPreview,
        HostSessionId, RunOutcome, StoreError, Submitted,
    },
    mcp::RunRef,
    playbook::ask::{Evidence, Mask, Walkthrough, request_digest},
};
use armageddon_proto::{
    Timestamp,
    local_api::agents::{
        assistant::{Ask, AskCitation, AskDetail, AskReceipt, AskTurn},
        transcript::{Entry, EntryWhat},
    },
};
use std::collections::BTreeMap;

#[derive(Clone, Default)]
pub(super) struct State {
    pub id: Option<HostSessionId>,
    receipts: BTreeMap<String, ([u8; 32], AskReceipt)>,
    pending: Option<(u64, [u8; 32], Mask)>,
    words: Option<u64>,
    details: Vec<AskDetail>,
    evidence: Option<(Vec<u8>, Vec<AskCitation>, Option<Walkthrough>)>,
}

impl MemoryStore {
    pub fn assistant_details(&self) -> Vec<AskDetail> {
        self.lock().panel.details.clone()
    }

    pub fn assistant_evidence(
        &self,
        json: Vec<u8>,
        citations: Vec<AskCitation>,
        walkthrough: Option<Walkthrough>,
    ) {
        self.lock().panel.evidence = Some((json, citations, walkthrough));
    }
}

fn conflict() -> StoreError {
    StoreError::Conflict("The Ask turn changed".into())
}

impl Inner {
    fn panel_entry(&mut self, id: &HostSessionId, at: Timestamp, what: EntryWhat) -> Entry {
        let list = self.entries.entry(id.clone()).or_default();
        let entry = Entry {
            n: list.len() as u64 + 1,
            at,
            what,
        };
        list.push(entry.clone());
        self.log.push(Write::Appended(id.clone(), entry.clone()));
        entry
    }

    pub(super) fn submit(
        &mut self,
        request: Ask,
        adapter: AskAdapter,
        at: Timestamp,
    ) -> Result<Submitted, StoreError> {
        let digest = request_digest(&request).map_err(|_| conflict())?;
        let key = request.key.as_str().to_owned();
        if let Some((prior, r)) = self.panel.receipts.get(&key) {
            return if prior == &digest {
                Ok(Submitted::Replay(r.clone()))
            } else {
                Err(conflict())
            };
        }
        if self.panel.pending.is_some() || request.expected_session != self.panel.id {
            return Err(conflict());
        }
        let session = match &self.panel.id {
            None => {
                self.next += 1;
                HostSessionId::try_from(format!("ses_{:026}", self.next)).map_err(|_| conflict())?
            }
            Some(id) => id.clone(),
        };
        let previous = self.sessions.get(&session).cloned();
        let n = self
            .entries
            .get(&session)
            .map_or(1, |entries| entries.len() as u64 + 1);
        let evidence = self.panel.evidence.as_ref().map_or(
            Evidence {
                json: b"{}",
                citations: &[],
                walkthrough: None,
            },
            |(json, citations, walkthrough)| Evidence {
                json,
                citations,
                walkthrough: *walkthrough,
            },
        );
        let record = adapter.prepare(&request, session.clone(), previous, n, evidence, at)?;
        self.save_in(&record, at)?;
        let text = match request.turn {
            AskTurn::Question { text, selection } => {
                self.panel
                    .details
                    .push(AskDetail::Question { n, selection });
                text
            }
            AskTurn::Walkthrough { proposal, revision } => {
                self.panel.details.push(AskDetail::Walkthrough {
                    n,
                    proposal,
                    revision,
                });
                "Walk me through".into()
            }
        };
        let entry = self.panel_entry(&session, at, EntryWhat::You { text });
        self.panel.id = Some(session.clone());
        self.panel.pending = Some((n, digest, adapter.mask));
        let receipt = AskReceipt { session, entry };
        self.panel.receipts.insert(key, (digest, receipt.clone()));
        Ok(Submitted::Accepted { receipt, record })
    }

    fn panel_run(&self, id: &HostSessionId) -> Option<RunRef> {
        self.runs
            .iter()
            .find(|r| r.session == *id && r.outcome.is_none())
            .map(|r| r.run.clone())
    }

    pub(super) fn pending(&self) -> Result<Option<AssistantPending>, StoreError> {
        let Some((question_n, request_digest, mask)) = self.panel.pending else {
            return Ok(None);
        };
        let id = self.panel.id.as_ref().ok_or_else(conflict)?;
        let session = self.sessions.get(id).cloned().ok_or_else(conflict)?;
        let run = self.panel_run(id);
        Ok(Some(AssistantPending {
            session,
            question_n,
            request_digest,
            unstarted: run.is_none(),
            run,
            words_n: self.panel.words,
            mask,
        }))
    }

    fn check_panel(
        &self,
        id: &HostSessionId,
        n: u64,
        run: Option<&RunRef>,
        words: Option<u64>,
    ) -> Result<(), StoreError> {
        if self.panel.id.as_ref() != Some(id)
            || self.panel.pending.map(|p| p.0) != Some(n)
            || self.panel_run(id).as_ref() != run
            || self.panel.words != words
        {
            return Err(conflict());
        }
        Ok(())
    }

    pub(super) fn preview(&mut self, p: AssistantPreview) -> Result<u64, StoreError> {
        self.check_panel(&p.session, p.question_n, Some(&p.run), p.words_n)?;
        let what = EntryWhat::Words { text: p.text };
        let n = if let Some(n) = p.words_n {
            let entry = self
                .entries
                .get_mut(&p.session)
                .and_then(|list| list.iter_mut().find(|e| e.n == n))
                .ok_or_else(conflict)?;
            entry.what = what;
            self.log.push(Write::Updated(p.session, entry.clone()));
            n
        } else {
            self.panel_entry(&p.session, p.at, what).n
        };
        self.panel.words = Some(n);
        Ok(n)
    }

    pub(super) fn finish(&mut self, f: AssistantFinish) -> Result<(), StoreError> {
        self.check_panel(&f.session, f.question_n, f.run.as_ref(), f.words_n)?;
        if f.record.id != f.session || !f.record.is_panel() || f.record.queued_turn.is_some() {
            return Err(conflict());
        }
        let outcome = match f.outcome {
            AssistantOutcome::Answer {
                text,
                citations,
                steps,
            } => {
                let n = self.preview(AssistantPreview {
                    session: f.session.clone(),
                    run: f.run.clone().ok_or_else(conflict)?,
                    question_n: f.question_n,
                    words_n: f.words_n,
                    at: f.at,
                    text,
                })?;
                self.panel.details.push(AskDetail::Answer {
                    n,
                    question_n: f.question_n,
                    citations,
                    steps,
                });
                RunOutcome::Rested
            }
            AssistantOutcome::Failed => RunOutcome::Failed,
            AssistantOutcome::Interrupted => RunOutcome::Interrupted,
            AssistantOutcome::Stopped => RunOutcome::Stopped,
        };
        if f.run.is_some() {
            self.end_run(&f.session, outcome, f.at, Some(&f.record))?;
        } else {
            self.save_in(&f.record, f.at)?;
        }
        self.panel.words = None;
        self.panel.pending = None;
        Ok(())
    }
}
