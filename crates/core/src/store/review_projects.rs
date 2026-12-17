//! Explicit project connections for a single sender. Both calls require
//! Decide. Only the daemon checks the local repository, before the write.
//! A directory is never interpreted as a project ref or put in a diagnostic.

use armageddon_proto::local_api::agents::review::{
    ApplyReviewProject, GetReviewProjects, MAX_REVIEW_PROJECTS, ReviewProject, ReviewProjectChange,
    ReviewProjects, is_review_project,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::{BridgeId, Hello, Ref};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::proposals::{autonomy_revision, invalid_all, not_found};
use super::{CallError, Store, StoreError};

const SOURCE: &str = "SELECT enabled, removing, link_source FROM bridges WHERE bridge_id=?1";
const LIST: &str = "SELECT id,project,directory FROM review_projects
    WHERE bridge_id=?1 AND link_source=?2 ORDER BY project LIMIT ?3";
const HELLO: &str = "SELECT hello FROM hellos WHERE bridge_id=?1";
const CONNECT: &str = "INSERT INTO review_projects
    (bridge_id, project, link_source, id, directory, repository, connected_at)
    VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(bridge_id,project) DO NOTHING";
const COUNT: &str = "SELECT count(*) FROM review_projects WHERE bridge_id=?1";
const DISCONNECT: &str = "DELETE FROM review_projects
    WHERE bridge_id=?1 AND project=?2 AND link_source=?3 AND id=?4";

fn unavailable() -> CallError {
    CallError::Refused(ApiError::new(
        ApiErrorCode::Unavailable,
        "This bridge is not available for connecting review projects.",
    ))
}

fn conflict() -> CallError {
    CallError::Refused(ApiError::new(
        ApiErrorCode::Conflict,
        "Review project settings changed. Read them again.",
    ))
}

fn invalid(field: &str, message: &str) -> CallError {
    CallError::Refused(ApiError::invalid_params(Some(field.to_owned()), message))
}

// V27 uses an empty blob for an original registration. Even that value
// is an exact identity: every replacement and sender switch gets a new one.
fn source(conn: &Connection, bridge: &BridgeId, connecting: bool) -> Result<Vec<u8>, CallError> {
    let (enabled, removing, identity): (bool, bool, Vec<u8>) = conn
        .prepare_cached(SOURCE)?
        .query_row([bridge.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?
        .ok_or_else(|| not_found("No such bridge."))?;
    if removing || (connecting && !enabled) {
        return Err(unavailable());
    }
    Ok(identity)
}

fn require_support(conn: &Connection, bridge: &BridgeId, project: &Ref) -> Result<(), CallError> {
    // An endpoint or credential edit removes the current hello. The
    // retained identity in awaiting_hello cannot declare capabilities.
    let text: String = conn
        .prepare_cached(HELLO)?
        .query_row([bridge.as_str()], |r| r.get(0))
        .optional()?
        .ok_or_else(unavailable)?;
    let hello: Hello = serde_json::from_str(&text)
        .map_err(|_| StoreError::decode("review bridge", "invalid declaration"))?;
    if hello.system.as_str() != project.system() {
        return Err(invalid(
            "change.project",
            "Expected a project in the bridge's system.",
        ));
    }
    if !supports_reads(&hello) {
        return Err(unavailable());
    }
    Ok(())
}

pub(super) fn supports_reads(hello: &Hello) -> bool {
    let request = |kind: &str| hello.request_kinds.iter().any(|d| d.kind.as_str() == kind);
    let comment = hello.action_kinds.iter().any(|d| {
        d.kind.as_str() == "change.comment"
            && d.preconditions
                .iter()
                .any(|p| p.as_str() == "change_head_sha")
    });
    request("object") && request("change.diff") && comment
}

fn corrupt() -> StoreError {
    StoreError::decode("review projects", "invalid stored connection")
}

fn read(
    conn: &Connection,
    bridge: &BridgeId,
    identity: &[u8],
) -> Result<ReviewProjects, CallError> {
    let mut stmt = conn.prepare_cached(LIST)?;
    let limit = i64::try_from(MAX_REVIEW_PROJECTS + 1).map_err(|_| corrupt())?;
    let mut rows = stmt.query(params![bridge.as_str(), identity, limit])?;
    let mut projects = Vec::new();
    while let Some(row) = rows.next()? {
        let project: Ref = row.get::<_, String>(1)?.try_into().map_err(|_| corrupt())?;
        if projects.len() >= MAX_REVIEW_PROJECTS || !is_review_project(&project) {
            return Err(corrupt().into());
        }
        projects.push(ReviewProject {
            id: row.get::<_, String>(0)?.try_into().map_err(|_| corrupt())?,
            project,
            directory: row.get::<_, String>(2)?.try_into().map_err(|_| corrupt())?,
        });
    }
    Ok(ReviewProjects {
        bridge: bridge.clone(),
        revision: autonomy_revision(conn)?,
        projects,
    })
}

impl Store {
    /// Read the registration, connections and shared revision in one snapshot.
    pub fn review_projects(&self, params: &GetReviewProjects) -> Result<ReviewProjects, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let identity = source(&tx, &params.bridge, false)?;
        let result = read(&tx, &params.bridge, &identity)?;
        tx.commit()?;
        Ok(result)
    }

    /// Connect requires the opaque identity of the directory just checked
    /// by the daemon. Disconnect is exact and needs no filesystem access.
    pub fn apply_review_project(
        &mut self,
        params: &ApplyReviewProject,
        repository: Option<[u8; 32]>,
        now: jiff::Timestamp,
    ) -> Result<ReviewProjects, CallError> {
        params.check().map_err(invalid_all)?;
        let connecting = matches!(params.change, ReviewProjectChange::Connect { .. });
        if connecting != repository.is_some() {
            return Err(invalid(
                "change",
                "A repository check is required only for Connect.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if autonomy_revision(&tx)? != params.revision {
            return Err(conflict());
        }
        let bridge = &params.bridge;
        let identity = source(&tx, bridge, connecting)?;
        match &params.change {
            ReviewProjectChange::Connect { project, directory } => {
                require_support(&tx, bridge, project)?;
                let count: i64 = tx
                    .prepare_cached(COUNT)?
                    .query_row([bridge.as_str()], |r| r.get(0))?;
                if count >= i64::try_from(MAX_REVIEW_PROJECTS).map_err(|_| corrupt())? {
                    return Err(CallError::Refused(ApiError::new(
                        ApiErrorCode::Conflict,
                        "Disconnect a project before connecting another.",
                    )));
                }
                let id = crate::ids::review_mapping_id(now)?;
                let added = tx.prepare_cached(CONNECT)?.execute(params![
                    bridge.as_str(),
                    project.as_str(),
                    identity,
                    id.as_str(),
                    directory.as_str(),
                    repository,
                    super::now_ns(now)?
                ])?;
                if added != 1 {
                    return Err(conflict());
                }
            }
            ReviewProjectChange::Disconnect { project, id } => {
                let removed = tx.prepare_cached(DISCONNECT)?.execute(params![
                    bridge.as_str(),
                    project.as_str(),
                    identity,
                    id.as_str()
                ])?;
                if removed != 1 {
                    return Err(conflict());
                }
            }
        }
        let result = read(&tx, bridge, &identity)?;
        tx.commit()?;
        Ok(result)
    }
}

#[test]
fn review_projects_queries_search_by_bridge_or_exact_mapping() {
    let s = super::tests::blank();
    for sql in [SOURCE, HELLO, LIST, COUNT, DISCONNECT] {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let values = vec!["gitlab"; stmt.parameter_count()];
        let plan = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            plan.contains("SEARCH ") && !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
}
