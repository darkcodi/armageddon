//! The panel's host record is opaque to core. Translate inside the writer, using only
//! the evidence from the acceptance transaction. No queued packet reaches the hubs.

use armageddon_agents::host::{self, AskAdapter, SessionRecord, Submitted};
use armageddon_agents::mcp::RunRef;
use armageddon_agents::playbook::ask::{Evidence, Walkthrough};
use armageddon_core::store::{self, AgentsError, AssistantSubmit, Store, StoreError};
use armageddon_core::token::mask_all;
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::assistant::{Ask, AskTurn};

use super::record::{from_core, to_core};
use crate::changes::Changes;

fn inconsistent() -> AgentsError {
    StoreError::Decode {
        what: "Ask session",
        message: "inconsistent panel record".into(),
    }
    .into()
}

/// A marker alone never confers panel identity, and a lost marker must not let
/// a generic command load the panel as an ordinary Assistant.
pub(super) fn check_marker(record: &SessionRecord, panel: bool) -> Result<(), AgentsError> {
    if record.is_panel() != panel {
        return Err(inconsistent());
    }
    Ok(())
}

fn panel_record(session: store::StoredSession) -> Result<SessionRecord, AgentsError> {
    let record = from_core(session).map_err(|_| inconsistent())?;
    check_marker(&record, true)?;
    Ok(record)
}

pub(super) fn pending(s: &Store) -> Result<Option<host::AssistantPending>, AgentsError> {
    let Some(p) = s.pending_assistant()? else {
        return Ok(None);
    };
    Ok(Some(host::AssistantPending {
        session: panel_record(p.session)?,
        question_n: p.question_n,
        request_digest: p.request_digest,
        run: p.run.map(RunRef),
        words_n: p.words_n,
        unstarted: p.unstarted,
        mask: mask_all,
    }))
}

pub(super) fn submit(
    s: &mut Store,
    changes: &Changes,
    request: Ask,
    adapter: AskAdapter,
    at: Timestamp,
) -> Result<Submitted, AgentsError> {
    let result = s.submit_assistant(&request, at, |input| {
        let previous = input.previous.map(panel_record).transpose()?;
        let json = serde_json::to_vec(input.evidence.facts()).map_err(|_| inconsistent())?;
        let walkthrough = match request.turn {
            AskTurn::Question { .. } => None,
            AskTurn::Walkthrough { .. } => Some(
                match input.evidence.kind().ok_or_else(inconsistent)?.as_str() {
                    "change.comment" => Walkthrough::Review,
                    _ => Walkthrough::Simple,
                },
            ),
        };
        let evidence = Evidence {
            json: &json,
            citations: input.evidence.citations(),
            walkthrough,
        };
        let record = adapter
            .prepare(
                &request,
                input.session,
                previous,
                input.question_n,
                evidence,
                at,
            )
            .map_err(|_| inconsistent())?;
        Ok((to_core(&record).map_err(|_| inconsistent())?, record))
    })?;
    match result {
        AssistantSubmit::Replay(receipt) => Ok(Submitted::Replay(receipt)),
        AssistantSubmit::Accepted {
            receipt,
            launch,
            saved,
        } => {
            changes.entry(&receipt.session, receipt.entry.clone());
            changes.session(&saved.asks);
            changes.pins(saved.pins);
            Ok(Submitted::Accepted {
                receipt,
                record: launch,
            })
        }
    }
}

pub(super) fn preview(
    s: &mut Store,
    changes: &Changes,
    p: host::AssistantPreview,
) -> Result<u64, AgentsError> {
    let preview = store::AssistantPreview {
        session: p.session,
        question_n: p.question_n,
        run: p.run.0,
        words_n: p.words_n,
        at: p.at,
        text: p.text,
    };
    let entry = s.preview_assistant(&preview)?;
    let n = entry.n;
    changes.entry(&preview.session, entry);
    Ok(n)
}

pub(super) fn finish(
    s: &mut Store,
    changes: &Changes,
    f: host::AssistantFinish,
) -> Result<(), AgentsError> {
    check_marker(&f.record, true)?;
    let outcome = match f.outcome {
        host::AssistantOutcome::Answer {
            text,
            citations,
            steps,
        } => store::AssistantOutcome::Answer {
            text,
            citations,
            steps,
        },
        host::AssistantOutcome::Stopped => store::AssistantOutcome::Stopped,
        host::AssistantOutcome::Failed => store::AssistantOutcome::Failed,
        host::AssistantOutcome::Interrupted => store::AssistantOutcome::Interrupted,
    };
    let finish = store::AssistantFinish {
        session: f.session,
        question_n: f.question_n,
        run: f.run.map(|r| r.0),
        words_n: f.words_n,
        record: to_core(&f.record).map_err(|_| inconsistent())?,
        at: f.at,
        outcome,
    };
    let done = s.finish_assistant(&finish)?;
    if let Some(entry) = done.words {
        changes.entry(&finish.session, entry);
    }
    changes.session(&done.saved.asks);
    changes.pins(done.saved.pins);
    Ok(())
}
