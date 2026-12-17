//! Exactly one acceptance per key, including across a lost first response and transcript trim.
use super::super::{entries, known_session, ns};
use super::*;
use crate::store::CallError;
use crate::store::proposals::ask::ask_context_in;
use armageddon_proto::local_api::ApiErrorCode;
use armageddon_proto::local_api::agents::assistant::{Ask, AskSelection, AskTurn};
use armageddon_proto::local_api::proposals::AgentRole;
use rusqlite::TransactionBehavior;
use sha2::{Digest, Sha256};

pub(super) const RECEIPT: &str =
    "SELECT digest,question_n,accepted_at FROM assistant_receipts WHERE key_hash=?1";

struct Identity {
    key: [u8; 32],
    digest: [u8; 32],
}

impl Identity {
    fn of(request: &Ask) -> Result<Self, StoreError> {
        let bytes = serde_json::to_vec(request).map_err(|_| corrupt())?;
        Ok(Self {
            key: Sha256::digest(request.key.as_str().as_bytes()).into(),
            digest: Sha256::digest(bytes).into(),
        })
    }

    fn lookup(&self, conn: &Connection, request: &Ask) -> Result<Option<AskReceipt>, AgentsError> {
        let mut stmt = conn.prepare_cached(RECEIPT)?;
        let mut rows = stmt.query([self.key.as_slice()])?;
        let Some(r) = rows.next()? else {
            return Ok(None);
        };
        if r.get::<_, Vec<u8>>(0)? != self.digest {
            return Err(conflict("that key was used for another question"));
        }
        let session = panel(conn)?.ok_or_else(corrupt)?;
        let n = from_col(r.get(1)?, "question")?;
        Ok(Some(AskReceipt {
            session,
            entry: question(request, n, from_ns(r.get(2)?)),
        }))
    }
}

fn question(request: &Ask, n: u64, at: Timestamp) -> Entry {
    let text = match &request.turn {
        AskTurn::Question { text, .. } => text.clone(),
        AskTurn::Walkthrough { .. } => "Walk me through".to_owned(),
    };
    Entry {
        n,
        at,
        what: EntryWhat::You { text },
    }
}

fn selection_error(e: CallError) -> AgentsError {
    match e {
        CallError::Store(e) => e.into(),
        CallError::Random(e) => StoreError::from(e).into(),
        CallError::Refused(e) if e.code == ApiErrorCode::NotFound => {
            AgentsError::NotFound("selection")
        }
        CallError::Refused(_) => conflict("the selected proposal changed"),
    }
}

impl Store {
    /// Does not need the host, its record, or the current selection.
    pub fn ask_receipt(&self, request: &Ask) -> Result<Option<AskReceipt>, AgentsError> {
        Identity::of(request)?.lookup(&self.conn, request)
    }

    /// Prepare only after checking for replay and validating this exact snapshot. The synchronous
    /// callback must do no I/O. The caller may launch only after receiving Accepted.
    pub fn submit_assistant<T>(
        &mut self,
        request: &Ask,
        at: Timestamp,
        prepare: impl FnOnce(AssistantInput) -> Result<(SessionRecord, T), AgentsError>,
    ) -> Result<AssistantSubmit<T>, AgentsError> {
        let identity = Identity::of(request)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(receipt) = identity.lookup(&tx, request)? {
            return Ok(AssistantSubmit::Replay(receipt));
        }
        request
            .check()
            .map_err(|_| invalid("turn", "invalid Ask request"))?;
        let current = panel(&tx)?;
        if current != request.expected_session || active(&tx)?.is_some() {
            return Err(conflict(
                "the panel changed or still has an outstanding turn",
            ));
        }
        let previous = if let Some(id) = &current {
            let session = sessions::read(&tx, id)?.ok_or_else(corrupt)?;
            if session.record.role != AgentRole::Assistant
                || !(session.record.state.ended()
                    || matches!(session.record.state, SessionState::Idle))
                || tx
                    .prepare_cached(super::super::runs::OPEN_RUN)?
                    .exists([known_session(&tx, id)?])?
            {
                return Err(conflict("the assistant is not ready"));
            }
            Some(session)
        } else {
            None
        };
        let last = previous.as_ref().map_or(0, |s| s.entries_n);
        // Reserve room for both You and the eventual Words.
        u64_col(last.saturating_add(2), "entry")?;
        let n = last + 1;
        let (selection, metadata) = match &request.turn {
            AskTurn::Question { selection, .. } => (
                selection.clone(),
                AskDetail::Question {
                    n,
                    selection: selection.clone(),
                },
            ),
            AskTurn::Walkthrough { proposal, revision } => (
                AskSelection::Proposal {
                    id: proposal.clone(),
                    revision: *revision,
                },
                AskDetail::Walkthrough {
                    n,
                    proposal: proposal.clone(),
                    revision: *revision,
                },
            ),
        };
        let evidence = ask_context_in(&tx, &selection, at.as_jiff()).map_err(selection_error)?;
        let mode = match &request.turn {
            AskTurn::Question { .. } => "question",
            AskTurn::Walkthrough { .. }
                if evidence
                    .kind()
                    .is_some_and(|k| k.as_str() == "change.comment") =>
            {
                "review"
            }
            AskTurn::Walkthrough { .. } => "simple",
        };
        let citations = encode(evidence.citations())?;
        let first = current.is_none();
        let session = match current {
            Some(id) => id,
            None => crate::ids::session_id(at.as_jiff()).map_err(StoreError::from)?,
        };
        let (record, launch) = prepare(AssistantInput {
            session: session.clone(),
            previous,
            question_n: n,
            evidence,
        })?;
        if record.id != session
            || record.role != AgentRole::Assistant
            || record.workstream.is_some()
            || record.thread.is_some()
            || !matches!(record.state, SessionState::Queued { .. })
            || !matches!(record.proposes, super::super::MayPropose::Any)
            || (first && super::super::session_seq(&tx, &session)?.is_some())
        {
            return Err(conflict("invalid queued assistant record"));
        }
        let saved = save(&tx, &record, at)?;
        let seq = known_session(&tx, &session)?;
        if first {
            tx.execute(
                "INSERT INTO assistant_panel(singleton,session_seq) VALUES(1,?1)",
                [seq],
            )?;
        }
        let entry = question(request, n, at);
        if entries::append_in(&tx, seq, at, &entry.what)? != n {
            return Err(corrupt().into());
        }
        let key = u64_col(n, "entry")?;
        tx.execute("INSERT INTO assistant_receipts(key_hash,digest,question_n,accepted_at) VALUES(?1,?2,?3,?4)",
            params![identity.key.as_slice(),identity.digest.as_slice(),key,ns(at)?])?;
        detail(&tx, seq, &metadata)?;
        tx.execute(
            "INSERT INTO assistant_pending(singleton,question_n,mode,citations) VALUES(1,?1,?2,?3)",
            params![key, mode, citations],
        )?;
        tx.commit()?;
        Ok(AssistantSubmit::Accepted {
            receipt: AskReceipt { session, entry },
            launch,
            saved,
        })
    }
}
