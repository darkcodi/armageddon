//! `git.push` proposals (SPEC §15.2): a reviewed local commit pushed from one of a workstream's
//! granted write folders under `--force-with-lease`. Completely decoupled from Coder and GitLab MR.
//!
//! Always requires `Ask` or `Never` autonomy (never `Auto`, never countdown).

use armageddon_proto::local_action::GitPush;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::ids::PlaybookId;
use armageddon_proto::local_api::proposals::{
    AgentKind, Author, Context, Packet, ProposalOrigin, PushDiff,
};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalId, ProposalState, SessionId, WorkstreamId,
};
use armageddon_proto::vocab::REMOTE_REF_AT;
use armageddon_proto::{ActionKind, BridgeId, LocalActionKind, PayloadHash, jcs};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value};

use super::autonomy::{level_of, never};
use super::workstreams;
use super::{CallError, Kind, Row, checked, invalid, invalid_all, not_found};
use crate::effects::Executed;
use crate::store::rules::{self, RuleHit};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The daemon's own precondition for a push that may no longer go.
pub(super) const LOCAL_FIX: &str = "the local fix";
/// The commit in the folder wasn't the one approved.
pub(super) const LOCAL_COMMIT: &str = "the local commit";
/// The folder was gone or ungranted when the Push was to start.
pub(super) const CHECKOUT: &str = "the checkout";

/// A reviewed commit in a granted workstream folder, ready to propose for `git.push`.
#[derive(Clone, Debug, PartialEq)]
pub struct PushDraft {
    pub bridge: BridgeId,
    pub workstream: WorkstreamId,
    pub session: Option<SessionId>,
    pub playbook: Option<PlaybookId>,
    pub origin: ProposalOrigin,
    pub payload: GitPush,
    pub push: PushDiff,
    pub packet: Packet,
}

/// Checks if any enabled `never` rule covers `change` (when present) or `branch`.
pub(super) fn never_rule(
    conn: &Connection,
    bridge: &BridgeId,
    change: Option<&str>,
    branch: &str,
) -> Result<Option<(RuleHit, &'static str)>, StoreError> {
    if let Some(ch) = change
        && let Some(rule) = rules::never_to(conn, bridge, ch)?
    {
        return Ok(Some((rule, "change")));
    }
    if let Some(rule) = rules::never_to(conn, bridge, branch)? {
        return Ok(Some((rule, "branch")));
    }
    Ok(None)
}

/// Verifies `folder` is currently granted in `workstream_folders` for `workstream`.
fn folder_granted(
    conn: &Connection,
    workstream: &WorkstreamId,
    folder: &str,
) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM workstream_folders WHERE workstream_id = ?1 AND path = ?2 LIMIT 1",
        )?
        .exists(params![workstream.as_str(), folder])?)
}

pub(super) fn cause(
    conn: &Connection,
    proposal: &ProposalId,
) -> Result<Option<&'static str>, StoreError> {
    Ok(cause_at(conn, proposal)?.map(|(why, _)| why))
}

fn cause_at(
    conn: &Connection,
    proposal: &ProposalId,
) -> Result<Option<(&'static str, Option<i64>)>, StoreError> {
    type PushCauseRow = (Option<String>, Option<i64>, Option<String>, String);
    let found: Option<PushCauseRow> = conn
        .prepare_cached(
            "SELECT stale_why, stale_at, workstream_id, folder FROM pushes WHERE proposal_id = ?1",
        )?
        .query_row([proposal.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((why, at, ws_id, folder)) = found else {
        return Ok(None);
    };
    if let (Some(why), Some(at)) = (why, at) {
        return Ok(Some((word(&why), Some(at))));
    }
    if let Some(ws_raw) = ws_id {
        let ws: WorkstreamId = checked("workstream id", ws_raw)?;
        if !folder_granted(conn, &ws, &folder)? {
            return Ok(Some(("folder_ungranted", None)));
        }
    }
    Ok(None)
}

fn word(why: &str) -> &'static str {
    match why {
        "checkout" => "checkout",
        "folder_ungranted" => "folder_ungranted",
        "closed" => "closed",
        "merged" => "merged",
        "pipeline" => "pipeline",
        _ => "stale",
    }
}

pub(super) fn stale(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
) -> Result<Option<ProposalState>, StoreError> {
    if !matches!(&row.what, Kind::Action { kind, .. } if kind.local() == Some(LocalActionKind::GitPush))
    {
        return Ok(None);
    }
    let Some((_why, at)) = cause_at(conn, &row.id)? else {
        return Ok(None);
    };
    let branch: String = conn
        .prepare_cached("SELECT branch FROM pushes WHERE proposal_id = ?1")?
        .query_row([row.id.as_str()], |r| r.get(0))?;
    Ok(Some(ProposalState::Stale {
        since: at.map_or_else(|| now.into(), from_ns),
        changed: checked("stale push", branch)?,
    }))
}

fn refused(problems: Vec<armageddon_proto::error::Problem>, prefix: &str) -> CallError {
    invalid_all(
        problems
            .into_iter()
            .map(|mut p| {
                p.path = format!("{prefix}.{}", p.path);
                p
            })
            .collect(),
    )
}

impl Store {
    /// Proposes publishing a local commit (`git.push`) from a granted workstream write folder.
    /// Autonomy is strictly forced to `Ask`/`Never` (never `Auto`).
    pub fn propose_push(
        &mut self,
        draft: &PushDraft,
        now: jiff::Timestamp,
    ) -> Result<(ProposalId, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let id = match propose_push_in(&tx, draft, now, &mut out) {
            Ok(id) => id,
            Err(e @ CallError::Refused(_)) => {
                tx.commit()?;
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        tx.commit()?;
        Ok((id, out))
    }
}

pub(in crate::store) fn propose_push_in(
    tx: &Connection,
    draft: &PushDraft,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<ProposalId, CallError> {
    draft.payload.check().map_err(|p| refused(p, "payload"))?;
    draft.push.check().map_err(|p| refused(p, "push"))?;
    draft.packet.check().map_err(invalid_all)?;

    let bridge = &draft.bridge;
    if !tx
        .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
        .exists([draft.workstream.as_str()])?
    {
        return Err(not_found(format!("no workstream {}", draft.workstream)));
    }
    if !folder_granted(tx, &draft.workstream, &draft.payload.folder)? {
        return Err(CallError::Refused(ApiError::new(
            ApiErrorCode::Forbidden,
            format!(
                "folder '{}' is not granted to workstream {}",
                draft.payload.folder, draft.workstream
            ),
        )));
    }

    let kind = ActionKind::from(LocalActionKind::GitPush);
    let payload =
        serde_json::to_value(&draft.payload).map_err(|e| StoreError::decode("git.push", e))?;
    let decided = level_of(tx, bridge, &kind, &payload)?;
    if decided.level == Level::Never {
        return Err(never(tx, bridge, &decided));
    }
    // `git.push` never runs Auto or Countdown (always Ask/Never).
    let change_str = draft.payload.change.as_ref().map(|r| r.as_str());
    if let Some((rule, field)) = never_rule(tx, bridge, change_str, draft.payload.branch.as_str())?
    {
        rules::applied(tx, &rule)?;
        return Err(invalid(
            &format!("payload.{field}"),
            format!("The person's rule \"{}\" stops this", rule.title.name),
        ));
    }

    let mut pre = Map::new();
    pre.insert(
        REMOTE_REF_AT.to_owned(),
        draft
            .payload
            .base
            .as_ref()
            .map(|sha| Value::String(sha.as_str().to_owned()))
            .unwrap_or(Value::Null),
    );
    let hash = PayloadHash::of(kind.as_str(), &payload, &pre)
        .map_err(|e| invalid("payload", e.to_string()))?;
    let context = Context {
        events: Vec::new(),
        objects: Vec::new(),
        diff: None,
        charts: Vec::new(),
        push: Some(draft.push.clone()),
        cut: false,
    };
    context.check().map_err(invalid_all)?;
    let target = draft
        .payload
        .change
        .as_ref()
        .map(|c| c.as_str().to_owned())
        .unwrap_or_else(|| draft.payload.branch.as_str().to_owned());
    let made = super::propose::Made::local(
        jcs::to_string(&payload).map_err(|e| invalid("payload", e.to_string()))?,
        jcs::to_string(&Value::Object(pre)).map_err(|e| invalid("payload", e.to_string()))?,
        hash,
        context,
        target,
    );
    let params = armageddon_proto::local_api::dev::DevPropose {
        key: "git.push"
            .try_into()
            .map_err(|_| StoreError::decode("git.push", "key"))?,
        workstream: armageddon_proto::local_api::dev::Target::None,
        bridge: bridge.clone(),
        kind,
        payload,
        packet: Box::new(draft.packet.clone()),
        context: Default::default(),
        cause: None,
    };
    let (session_seq, author) = match &draft.session {
        Some(sid) => {
            type PushSessionRow = (i64, String, Option<String>, Option<i64>);
            let found: Option<PushSessionRow> = tx
                .prepare_cached(
                    "SELECT seq, kind, label, ended_at FROM agent_sessions WHERE id = ?1",
                )?
                .query_row([sid.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()?;
            let Some((seq, kind, label, ended_at)) = found else {
                return Err(not_found(format!("no session {sid}")));
            };
            if ended_at.is_some() {
                return Err(CallError::Refused(ApiError::new(
                    ApiErrorCode::Conflict,
                    format!("{sid} has ended: it is resumed before it proposes"),
                )));
            }
            let author = match crate::store::agents::kind_of(&kind)? {
                AgentKind::Lead => Author::Lead {
                    session: sid.clone(),
                },
                AgentKind::Subagent => Author::Subagent {
                    session: sid.clone(),
                    label: label.unwrap_or_else(|| "git.push".to_owned()),
                },
                AgentKind::Categorizer => Author::Categorizer,
            };
            (Some(seq), author)
        }
        None => (None, Author::You),
    };
    let id = super::agent::insert_card(
        tx,
        session_seq,
        Some(&draft.workstream),
        draft.playbook.as_ref(),
        draft.origin,
        &params,
        &draft.packet,
        &made,
        &author,
        None,
        now,
    )?;

    let p = &draft.payload;
    tx.prepare_cached(
        "INSERT INTO pushes (proposal_id, workstream_id, folder, remote, branch, base, new)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        id.as_str(),
        draft.workstream.as_str(),
        p.folder.as_str(),
        p.remote.as_str(),
        p.branch.as_str(),
        p.base.as_ref().map(|b| b.as_str()),
        p.new.as_str(),
    ])?;

    workstreams::touch(tx, &draft.workstream, now)?;
    out.touched(&draft.workstream);
    Ok(id)
}
