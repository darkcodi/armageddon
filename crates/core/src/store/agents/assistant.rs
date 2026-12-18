//! The dedicated Ask panel. A single accepted turn owns the only run and streaming entry
//! it can finish. Host JSON (including the masked queued turn) remains opaque to core.
mod finish;
mod submit;

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::assistant::{
    AskCitation, AskDetail, AskDetails, AskReceipt, Assistant, GetAskDetails, WalkthroughStep,
};
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};
use armageddon_proto::local_api::ids::SessionId;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    AgentsError, AskChanges, Saved, SessionRecord, StoredSession, conflict, from_col, invalid,
    sessions, u64_col,
};
use crate::store::time::from_ns;
use crate::store::{AskContext, Store, StoreError};

/// Private input to the synchronous preparation callback. Keep out of logs and snapshots.
pub struct AssistantInput {
    pub session: SessionId,
    pub previous: Option<StoredSession>,
    pub question_n: u64,
    pub evidence: AskContext,
}

/// Only a fresh acceptance carries work for the host to launch.
#[allow(
    clippy::large_enum_variant,
    reason = "One result per submission, consumed immediately. Keep Saved by value for the host."
)]
pub enum AssistantSubmit<T> {
    Replay(AskReceipt),
    Accepted {
        receipt: AskReceipt,
        launch: T,
        saved: Saved,
    },
}

/// Read before generic recovery. The adapter must also verify the panel marker and masked
/// queued packet against the request digest before admitting an unstarted turn.
pub struct AssistantPending {
    pub session: StoredSession,
    pub question_n: u64,
    pub request_digest: [u8; 32],
    pub run: Option<String>,
    pub words_n: Option<u64>,
    pub unstarted: bool,
}

/// The latest plain words of a particular run. First append has no entry number yet.
pub struct AssistantPreview {
    pub session: SessionId,
    pub question_n: u64,
    pub run: String,
    pub words_n: Option<u64>,
    pub at: Timestamp,
    pub text: String,
}

/// Complete one outstanding turn. Pre-launch exits have no run.
pub struct AssistantFinish {
    pub session: SessionId,
    pub question_n: u64,
    pub run: Option<String>,
    pub words_n: Option<u64>,
    pub record: SessionRecord,
    pub at: Timestamp,
    pub outcome: AssistantOutcome,
}

pub enum AssistantOutcome {
    Answer {
        text: String,
        citations: Vec<AskCitation>,
        steps: Vec<WalkthroughStep>,
    },
    Failed,
    Stopped,
    Interrupted,
}

/// Publish a returned Words entry even if the last preview had the same text.
pub struct AssistantFinished {
    pub saved: Saved,
    pub words: Option<Entry>,
}

fn corrupt() -> StoreError {
    StoreError::decode("assistant turn", "inconsistent stored data")
}

fn encode(value: &(impl serde::Serialize + ?Sized)) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|_| corrupt())
}

fn panel(conn: &Connection) -> Result<Option<SessionId>, StoreError> {
    let id: Option<String> = conn
        .query_row(
            "SELECT s.id FROM assistant_panel p
        JOIN agent_sessions s ON s.seq=p.session_seq WHERE p.singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|s| s.parse().map_err(|_| corrupt())).transpose()
}

pub(in crate::store) fn is_panel(conn: &Connection, id: &SessionId) -> Result<bool, StoreError> {
    Ok(panel(conn)?.as_ref() == Some(id))
}

pub(in crate::store) fn ordinary(conn: &Connection, seq: i64) -> Result<(), AgentsError> {
    super::review::session::ordinary(conn, seq)?;
    super::incident::session::ordinary(conn, seq)?;
    if conn
        .prepare_cached("SELECT 1 FROM assistant_panel WHERE session_seq=?1")?
        .exists([seq])?
    {
        return Err(conflict("use the dedicated Ask panel operation"));
    }
    Ok(())
}

// This runs inside the very transaction that creates the run, before the process may start.
// A crash before the session changes from Queued to Working is therefore distinguishable.
pub(super) fn bind_run(tx: &Transaction, seq: i64, run: i64) -> Result<(), AgentsError> {
    if tx
        .prepare_cached("SELECT 1 FROM assistant_panel WHERE session_seq=?1")?
        .exists([seq])?
        && tx.execute(
            "UPDATE assistant_pending SET run_seq=?1 WHERE singleton=1 AND run_seq IS NULL
            AND EXISTS(SELECT 1 FROM agent_sessions WHERE seq=?2 AND state_name='queued')",
            (run, seq),
        )? != 1
    {
        return Err(conflict("no unstarted panel turn"));
    }
    Ok(())
}

// The governor can refresh Queued, and the host can report Working on the bound run.
// Only submit and finish may cross a turn boundary.
pub(super) fn check_save(tx: &Transaction, r: &SessionRecord) -> Result<(), AgentsError> {
    if !is_panel(tx, &r.id)? {
        return Ok(());
    }
    let ok = match r.state {
        SessionState::Queued { .. } => tx
            .prepare_cached(
                "SELECT 1 FROM assistant_pending WHERE singleton=1 AND run_seq IS NULL",
            )?
            .exists([])?,
        SessionState::Working { doing: None } => tx
            .prepare_cached(
                "SELECT 1 FROM assistant_pending p
            JOIN agent_runs r ON r.seq=p.run_seq WHERE p.singleton=1 AND r.ended_at IS NULL",
            )?
            .exists([])?,
        _ => false,
    };
    if !ok {
        return Err(conflict("incompatible panel session write"));
    }
    Ok(())
}

fn save(tx: &Transaction, r: &SessionRecord, at: Timestamp) -> Result<Saved, AgentsError> {
    let mut saved = sessions::save_in(tx, r, at)?;
    saved.brief.fit();
    Ok(Saved {
        brief: saved.brief,
        asks: AskChanges {
            asked: Vec::new(),
            removed: saved.withdrawn,
        },
        pins: saved.pins,
    })
}

fn detail(tx: &Transaction, seq: i64, value: &AskDetail) -> Result<(), AgentsError> {
    tx.execute(
        "INSERT INTO assistant_details(session_seq,n,detail) VALUES(?1,?2,?3)",
        params![seq, u64_col(value.n(), "entry")?, encode(value)?],
    )?;
    Ok(())
}

const DETAIL: &str = "SELECT d.detail,e.at,e.entry FROM assistant_details d
    JOIN agent_entries e ON e.session_seq=d.session_seq AND e.n=d.n
    WHERE d.session_seq=?1 AND d.n=?2";

impl Store {
    /// No session is created by opening the panel.
    pub fn assistant(&self) -> Result<Assistant, StoreError> {
        Ok(Assistant {
            session: panel(&self.conn)?,
        })
    }

    /// Metadata for retained entries only. An answer can outlive its question on this page.
    pub fn ask_details(&self, request: &GetAskDetails) -> Result<AskDetails, AgentsError> {
        request
            .check()
            .map_err(|_| invalid("entries", "invalid entry numbers"))?;
        let tx = self.conn.unchecked_transaction()?;
        if !is_panel(&tx, &request.session)? {
            return Err(AgentsError::NotFound("assistant"));
        }
        let seq = super::known_session(&tx, &request.session)?;
        let mut details = Vec::new();
        let mut stmt = tx.prepare_cached(DETAIL)?;
        for &n in &request.entries {
            let Ok(key) = i64::try_from(n) else {
                continue;
            };
            let mut rows = stmt.query((seq, key))?;
            let Some(r) = rows.next()? else {
                continue;
            };
            let row: AskDetail =
                serde_json::from_str(&r.get::<_, String>(0)?).map_err(|_| corrupt())?;
            let what = serde_json::from_str(&r.get::<_, String>(2)?).map_err(|_| corrupt())?;
            if !row.matches_entry(&Entry {
                n,
                at: from_ns(r.get(1)?),
                what,
            }) {
                return Err(corrupt().into());
            }
            details.push(row);
        }
        drop(stmt);
        let page = AskDetails {
            session: request.session.clone(),
            details,
        };
        page.check_for(request).map_err(|_| corrupt())?;
        tx.commit()?;
        Ok(page)
    }

    /// Recover the actual run and partially published Words before interrupting other sessions.
    pub fn pending_assistant(&self) -> Result<Option<AssistantPending>, AgentsError> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(id) = panel(&tx)? else {
            return Ok(None);
        };
        let Some(turn) = active(&tx)? else {
            return Ok(None);
        };
        let session = sessions::read(&tx, &id)?.ok_or_else(corrupt)?;
        let unstarted = turn.run.is_none()
            && turn.words_n.is_none()
            && session.entries_n == turn.question_n
            && matches!(session.record.state, SessionState::Queued { .. });
        tx.commit()?;
        Ok(Some(AssistantPending {
            session,
            question_n: turn.question_n,
            request_digest: turn.digest,
            run: turn.run,
            words_n: turn.words_n,
            unstarted,
        }))
    }
}

struct Active {
    seq: i64,
    question_n: u64,
    digest: [u8; 32],
    run: Option<String>,
    bound: bool,
    words_n: Option<u64>,
}

const ACTIVE: &str = "SELECT s.session_seq,p.question_n,a.digest,p.run_seq,r.seq,r.run_id,p.words_n
    FROM assistant_pending p JOIN assistant_panel s ON s.singleton=p.singleton
    JOIN assistant_receipts a ON a.question_n=p.question_n
    LEFT JOIN agent_runs r ON r.session_seq=s.session_seq AND r.ended_at IS NULL
    WHERE p.singleton=1";

fn active(tx: &Transaction) -> Result<Option<Active>, StoreError> {
    let mut stmt = tx.prepare_cached(ACTIVE)?;
    let mut rows = stmt.query([])?;
    let Some(r) = rows.next()? else {
        return Ok(None);
    };
    let bound: Option<i64> = r.get(3)?;
    let open: Option<i64> = r.get(4)?;
    if bound.is_some() && bound != open {
        return Err(corrupt());
    }
    Ok(Some(Active {
        seq: r.get(0)?,
        question_n: from_col(r.get(1)?, "question")?,
        digest: r.get::<_, Vec<u8>>(2)?.try_into().map_err(|_| corrupt())?,
        run: r.get(5)?,
        bound: bound.is_some(),
        words_n: r
            .get::<_, Option<i64>>(6)?
            .map(|n| from_col(n, "words"))
            .transpose()?,
    }))
}

#[test]
fn assistant_lookups_are_indexed() {
    let store = crate::store::tests::blank();
    for sql in [DETAIL, ACTIVE, submit::RECEIPT] {
        let mut stmt = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let args = rusqlite::params_from_iter(vec![0; stmt.parameter_count()]);
        let plan = stmt
            .query_map(args, |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{plan}"
        );
    }
}
