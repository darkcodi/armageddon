//! The host's session record in core's store: the fields core reads and checks as columns, and
//! the whole record as the `host` JSON, which core keeps and never reads.
//!
//! Read back, the columns are the truth for what core may write itself (its times and its
//! state), and the JSON for the rest. The state column is fitted as a brief fits it (a long
//! text cut): the JSON's state stands while it fits to the column, and the column's when core
//! moved the session itself.

use armageddon_agents::host::{SessionRecord, StoreError, ThreadKey, agent_role};
use armageddon_agents::mcp::Proposes;
use armageddon_core::store::{MayPropose, SessionRecord as CoreRecord, StoredSession};
use armageddon_proto::local_api::agents::{SessionBrief, SessionState};
use armageddon_proto::local_api::ids::ModelName;

const _: () = assert!(
    armageddon_agents::host::store::MAX_HOST_BYTES == armageddon_core::store::MAX_HOST_BYTES
);

fn invalid(what: &str, why: impl std::fmt::Display) -> StoreError {
    StoreError::Invalid(format!("{what}: {why}"))
}

/// A thread's key in core: its bridge, a newline, its subject. A bridge id has no newline.
pub fn thread_key(t: &ThreadKey) -> String {
    format!("{}\n{}", t.bridge, t.subject)
}

fn proposes(value: &Proposes) -> MayPropose {
    match value {
        Proposes::Any => MayPropose::Any,
        Proposes::Reply { bridge, r#in } => MayPropose::Reply {
            bridge: bridge.clone(),
            r#in: r#in.clone(),
        },
    }
}

/// The record as core keeps it. Refused before any write: a folder that isn't UTF-8, a model
/// that isn't a model's name, a JSON past what core keeps (core checks the bound itself).
pub fn to_core(r: &SessionRecord) -> Result<CoreRecord, StoreError> {
    let cwd = r
        .setup
        .cwd
        .to_str()
        .ok_or_else(|| invalid("cwd", "the session's folder isn't UTF-8"))?
        .to_owned();
    let model = ModelName::try_from(r.model.as_str()).map_err(|e| invalid("model", e))?;
    let host = serde_json::to_string(r).map_err(|e| invalid("host", e))?;
    Ok(CoreRecord {
        id: r.id.clone(),
        role: agent_role(r.setup.role),
        workstream: r.setup.workstream.clone(),
        thread: r.setup.thread.as_ref().map(thread_key),
        proposes: proposes(&r.setup.proposes),
        cwd,
        claude: r.claude.as_str().to_owned(),
        model,
        state: r.state.clone(),
        started_at: r.started_at,
        ended_at: r.ended_at,
        ran_ms: r.ran_ms,
        running_since: r.running_since,
        cost_micros: r.cost_micros,
        host,
    })
}

/// The state as core's column holds it: fitted.
fn fitted(c: &CoreRecord, state: &SessionState) -> SessionState {
    let mut brief = SessionBrief {
        id: c.id.clone(),
        role: c.role,
        automatic_review: false,
        automatic_incident: false,
        workstream: None,
        model: c.model.clone(),
        state: state.clone(),
        started_at: c.started_at,
        ended_at: c.ended_at,
        ran_ms: c.ran_ms,
        running_since: c.running_since,
        cost_micros: c.cost_micros,
    };
    brief.fit();
    brief.state
}

/// The host's record from what core holds.
pub fn from_core(s: StoredSession) -> Result<SessionRecord, StoreError> {
    let c = s.record;
    let mut r: SessionRecord = serde_json::from_str(&c.host)
        .map_err(|_| StoreError::Failed("the session's host record could not be decoded".into()))?;
    // A stale or inconsistent copy must never launch a different session or widen its
    // authority. Keep both the JSON and the column values out of diagnostics.
    if r.id != c.id
        || agent_role(r.setup.role) != c.role
        || r.setup.workstream != c.workstream
        || r.setup.thread.as_ref().map(thread_key) != c.thread
        || proposes(&r.setup.proposes) != c.proposes
        || r.setup.cwd.to_str() != Some(c.cwd.as_str())
        || r.claude.as_str() != c.claude
    {
        return Err(StoreError::Failed(
            "the session's host record disagrees with its identity or permissions".into(),
        ));
    }
    if fitted(&c, &r.state) != c.state {
        r.state = c.state.clone();
    }
    r.started_at = c.started_at;
    r.ended_at = c.ended_at;
    r.ran_ms = c.ran_ms;
    r.running_since = c.running_since;
    r.cost_micros = c.cost_micros;
    Ok(r)
}
