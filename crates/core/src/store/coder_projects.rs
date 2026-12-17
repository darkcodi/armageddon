//! Explicit consent for local Coder fixes on one sender's project. Both
//! calls require Decide. Independent of review projects: neither reads nor
//! writes the other's rows. Only the daemon checks the bare repository,
//! before the write. A directory never appears in a diagnostic.

use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProblem, CoderProject, CoderProjectChange, CoderProjects,
    CoderRevision, GetCoderProjects, MAX_CODER_PROJECTS,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::{BridgeId, Hello, OpaqueId, Ref, StandardEventKind};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::proposals::{autonomy_revision, invalid_all, not_found};
use super::{CallError, Store, StoreError};

// V27 gave old registrations the empty blob. Use the exact stable alias
// assigned at V36. A new sender or registration gets a new link_source.
const SOURCE: &str = "SELECT b.enabled,b.removing,
 coalesce(nullif(b.link_source,x''),a.registration),h.hello
 FROM bridges b LEFT JOIN commitment_alias a ON a.bridge_id=b.bridge_id
 LEFT JOIN hellos h ON h.bridge_id=b.bridge_id WHERE b.bridge_id=?1";
const EPOCH: &str = "SELECT prefix,counter FROM coder_epoch WHERE singleton=1";
const LIST: &str = "SELECT id,project,account,directory,problem FROM coder_projects
 WHERE bridge_id=?1 ORDER BY project LIMIT ?2";
const WATCHED: &str = "SELECT 1 FROM scopes WHERE bridge_id=?1 AND scope=?2";
const COUNT: &str = "SELECT count(*) FROM coder_projects WHERE bridge_id=?1";
const ENABLE: &str = "INSERT INTO coder_projects
 (bridge_id,project,scope,id,selection,registration,account,directory,repository,enabled_at)
 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(bridge_id,project) DO NOTHING";
const DISABLE: &str = "DELETE FROM coder_projects WHERE bridge_id=?1 AND project=?2 AND id=?3";

fn corrupt() -> StoreError {
    StoreError::decode("coder projects", "invalid stored selection")
}

fn refused(code: ApiErrorCode, message: &str) -> CallError {
    CallError::Refused(ApiError::new(code, message))
}

fn conflict() -> CallError {
    refused(
        ApiErrorCode::Conflict,
        "Local fix settings changed. Read them again.",
    )
}

fn unavailable() -> CallError {
    refused(
        ApiErrorCode::Unavailable,
        "This bridge is not available for local fixes.",
    )
}

fn invalid(field: &str, message: &str) -> CallError {
    CallError::Refused(ApiError::invalid_params(Some(field.to_owned()), message))
}

struct Source {
    enabled: bool,
    removing: bool,
    registration: Option<[u8; 16]>,
    hello: Option<String>,
}

fn source(conn: &Connection, bridge: &BridgeId) -> Result<Source, CallError> {
    conn.prepare_cached(SOURCE)?
        .query_row([bridge.as_str()], |r| {
            Ok(Source {
                enabled: r.get(0)?,
                removing: r.get(1)?,
                registration: r.get(2)?,
                hello: r.get(3)?,
            })
        })
        .optional()?
        .ok_or_else(|| not_found("No such bridge."))
}

/// Settings → Autonomy's revision plus this table's own epoch. Both are
/// monotonic under a random prefix, so a reverted change never repeats one.
fn revision(conn: &Connection, bridge: &BridgeId) -> Result<CoderRevision, StoreError> {
    let (prefix, counter): (Vec<u8>, i64) = conn
        .prepare_cached(EPOCH)?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut digest = Sha256::new();
    digest.update(b"coder-projects-v1\0");
    digest.update(bridge.as_str());
    digest.update([0]);
    digest.update(autonomy_revision(conn)?.as_str());
    digest.update([0]);
    digest.update(&prefix);
    digest.update(counter.to_be_bytes());
    crate::token::base64url(&digest.finalize())
        .try_into()
        .map_err(|_| corrupt())
}

fn problem(name: &str) -> Result<CoderProblem, StoreError> {
    Ok(match name {
        "registration_changed" => CoderProblem::RegistrationChanged,
        "account_changed" => CoderProblem::AccountChanged,
        "missing_scope" => CoderProblem::MissingScope,
        "missing_declaration" => CoderProblem::MissingDeclaration,
        _ => return Err(corrupt()),
    })
}

fn read(conn: &Connection, bridge: &BridgeId) -> Result<CoderProjects, CallError> {
    let limit = i64::try_from(MAX_CODER_PROJECTS + 1).map_err(|_| corrupt())?;
    let mut stmt = conn.prepare_cached(LIST)?;
    let mut rows = stmt.query(params![bridge.as_str(), limit])?;
    let mut projects = Vec::new();
    while let Some(row) = rows.next()? {
        if projects.len() == MAX_CODER_PROJECTS {
            return Err(corrupt().into());
        }
        projects.push(CoderProject {
            id: row.get::<_, String>(0)?.try_into().map_err(|_| corrupt())?,
            project: row.get::<_, String>(1)?.try_into().map_err(|_| corrupt())?,
            account: row.get::<_, String>(2)?.try_into().map_err(|_| corrupt())?,
            directory: row.get::<_, String>(3)?.try_into().map_err(|_| corrupt())?,
            problem: row
                .get::<_, Option<String>>(4)?
                .map(|p| problem(&p))
                .transpose()?,
        });
    }
    let view = CoderProjects {
        bridge: bridge.clone(),
        revision: revision(conn, bridge)?,
        projects,
    };
    view.check().map_err(|_| corrupt())?;
    Ok(view)
}

/// The project's own declaration, account and watch on the live sender.
fn require_enable(
    conn: &Connection,
    bridge: &BridgeId,
    s: &Source,
    project: &Ref,
    account: &OpaqueId,
) -> Result<String, CallError> {
    if !s.enabled || s.removing || s.registration.is_none() {
        return Err(unavailable());
    }
    // An endpoint or credential edit removes the current hello. The
    // retained identity in awaiting_hello cannot declare capabilities.
    let text = s.hello.as_deref().ok_or_else(unavailable)?;
    let hello: Hello = serde_json::from_str(text)
        .map_err(|_| StoreError::decode("coder bridge", "invalid declaration"))?;
    if hello.system.as_str() != project.system() {
        return Err(invalid(
            "change.project",
            "Expected a project in the bridge's system.",
        ));
    }
    if hello.account.as_ref().map(|a| &a.id) != Some(account) {
        return Err(refused(
            ApiErrorCode::Conflict,
            "The bridge's account changed. Read the settings again.",
        ));
    }
    let failures = hello
        .event_kinds
        .iter()
        .any(|k| k.standard() == Some(StandardEventKind::PipelineFailed));
    let objects = hello
        .request_kinds
        .iter()
        .any(|d| d.kind.as_str() == "object");
    if !failures || !objects {
        return Err(unavailable());
    }
    let scope = format!("project:{}", project.key());
    if !conn
        .prepare_cached(WATCHED)?
        .exists(params![bridge.as_str(), scope])?
    {
        return Err(invalid(
            "change.project",
            "Choose a project this bridge watches.",
        ));
    }
    Ok(scope)
}

impl Store {
    /// The registration's selections and revision in one snapshot. Works
    /// while the bridge is disabled or being removed, so Disable can follow.
    pub fn coder_projects(&self, params: &GetCoderProjects) -> Result<CoderProjects, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        source(&tx, &params.bridge)?;
        let view = read(&tx, &params.bridge)?;
        tx.commit()?;
        Ok(view)
    }

    /// Enable needs the 32-byte identity of the bare repository the daemon
    /// just checked. Disable is exact by id and needs no filesystem access,
    /// account, declaration or enabled bridge.
    pub fn apply_coder_project(
        &mut self,
        params: &ApplyCoderProject,
        repository: Option<[u8; 32]>,
        now: jiff::Timestamp,
    ) -> Result<CoderProjects, CallError> {
        params.check().map_err(invalid_all)?;
        let enabling = matches!(params.change, CoderProjectChange::EnableLocalFixes { .. });
        if enabling != repository.is_some() {
            return Err(invalid(
                "change",
                "A repository check is required only to enable local fixes.",
            ));
        }
        let bridge = &params.bridge;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let s = source(&tx, bridge)?;
        if revision(&tx, bridge)? != params.revision {
            return Err(conflict());
        }
        match &params.change {
            CoderProjectChange::EnableLocalFixes {
                project,
                account,
                directory,
            } => {
                let scope = require_enable(&tx, bridge, &s, project, account)?;
                let count: i64 = tx
                    .prepare_cached(COUNT)?
                    .query_row([bridge.as_str()], |r| r.get(0))?;
                if count >= i64::try_from(MAX_CODER_PROJECTS).map_err(|_| corrupt())? {
                    return Err(refused(
                        ApiErrorCode::Conflict,
                        "Disable a project before enabling another.",
                    ));
                }
                let (id, selection) = crate::ids::coder_mapping_id(now)?;
                let added = tx.prepare_cached(ENABLE)?.execute(params![
                    bridge.as_str(),
                    project.as_str(),
                    scope,
                    id.as_str(),
                    selection,
                    s.registration,
                    account.as_str(),
                    directory.as_str(),
                    repository,
                    super::now_ns(now)?
                ])?;
                // A kept selection, even with a problem, needs Disable first.
                if added != 1 {
                    return Err(conflict());
                }
            }
            CoderProjectChange::DisableLocalFixes { project, id } => {
                let removed = tx.prepare_cached(DISABLE)?.execute(params![
                    bridge.as_str(),
                    project.as_str(),
                    id.as_str()
                ])?;
                if removed != 1 {
                    return Err(conflict());
                }
            }
        }
        let view = read(&tx, bridge)?;
        tx.commit()?;
        Ok(view)
    }
}
