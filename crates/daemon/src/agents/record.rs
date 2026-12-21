//! The host's session record in core's store: the fields core reads and checks as columns, and
//! the whole record as the `host` JSON, which core keeps and never reads.

use armageddon_agents::host::{SessionRecord, StoreError};
use armageddon_core::store::{SessionRecord as CoreRecord, StoredSession};
use armageddon_proto::local_api::agents::{SessionBrief, SessionState};
use armageddon_proto::local_api::ids::ModelName;
use armageddon_proto::local_api::proposals::AgentKind;

const _: () = assert!(
    armageddon_agents::host::store::MAX_HOST_BYTES == armageddon_core::store::MAX_HOST_BYTES
);

fn invalid(what: &str, why: impl std::fmt::Display) -> StoreError {
    StoreError::Failed(format!("{what}: {why}"))
}

/// The record as core keeps it.
pub fn to_core(r: &SessionRecord) -> Result<CoreRecord, StoreError> {
    let cwd = r
        .setup
        .cwd
        .to_str()
        .ok_or_else(|| invalid("cwd", "the session's folder isn't UTF-8"))?
        .to_owned();
    let model = ModelName::try_from(r.model.as_str()).map_err(|e| invalid("model", e))?;
    let host = serde_json::to_string(r).map_err(|e| invalid("host", e))?;
    let queued_turn = r
        .queued_turn
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| invalid("queued_turn", e))?;
    Ok(CoreRecord {
        id: r.id.clone(),
        kind: r.setup.kind,
        capability: r.setup.capability,
        workstream: r.setup.workstream.clone(),
        parent_session: r.setup.parent_session.clone(),
        playbook: r.setup.playbook_id.clone(),
        label: r.setup.label.clone(),
        cwd,
        claude_session_id: r.claude.as_str().to_owned(),
        model,
        state: r.state.clone(),
        started_at: r.started_at,
        ended_at: r.ended_at,
        ran_ms: r.ran_ms,
        running_since: r.running_since,
        cost_micros: r.cost_micros,
        queued_turn,
        given_through: r.given_through.unwrap_or(0),
        pressed_through: r.pressed_through.unwrap_or(0),
        host,
    })
}

/// The state as core's column holds it: fitted.
fn fitted(c: &CoreRecord, state: &SessionState) -> SessionState {
    let mut brief = SessionBrief {
        id: c.id.clone(),
        kind: c.kind,
        capability: (c.kind == AgentKind::Subagent).then_some(c.capability),
        parent_session: None,
        workstream_id: None,
        workstream: None,
        playbook: None,
        label: None,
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
    if r.id != c.id
        || r.setup.kind != c.kind
        || r.setup.capability != c.capability
        || r.setup.workstream != c.workstream
        || r.setup.parent_session != c.parent_session
        || r.setup.cwd.to_str() != Some(c.cwd.as_str())
        || r.claude.as_str() != c.claude_session_id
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
