//! `git.push` proposals (SPEC §15.2): a reviewed Coder commit, added to its merge request's
//! source branch by the executor itself, under a lease at its parent. The proposal belongs to the coder project's bridge only for its scope,
//! workstream and autonomy; nothing of it is ever sent to that bridge.
//!
//! **Before its Push starts**, a push is stale for its first cause, kept in `pushes`:
//! - `pipeline`: another pipeline reported for its merge request;
//! - `head`: its merge request at a commit other than `base`, the commit's parent, through the
//!   review cards' own `proposal_heads` (`stale::head`), never recorded here;
//! - `closed`, `merged`: its merge request ended;
//! - `disabled`: its coder project disabled, or enabled again (a new id, a new selection);
//! - `problem`: a problem latched on its coder project;
//! - `checkout`: its Coder checkout removed ([`checkout_gone`]).
//!
//! Each needs evidence no older than the draft's. A pending card becomes stale; an approved push
//! not yet started is refused by [`Store::push_call_current`] and ends `not_sent`. A Push that
//! started keeps its outcome, and the checkout is never touched here.

use armageddon_proto::local_action::GitPush;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{Author, Context, Packet, PushDiff};
use armageddon_proto::local_api::{
    AgentRole, CoderMappingId, ProposalId, ProposalState, SessionId, WorkstreamId,
};
use armageddon_proto::vocab::REMOTE_REF_AT;
use armageddon_proto::{
    ActionKind, BridgeId, Event, FieldValue, LocalActionKind, PayloadHash, Ref, Timestamp, jcs,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value};

use super::autonomy::{level_of, never};
use super::{
    CallError, Kind, Row, checked, invalid, invalid_all, load, not_found, ns, workstreams,
};
use crate::effects::Executed;
use crate::store::rules::{self, RuleHit};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};

/// The daemon's own precondition for a push that may no longer go: its finding names the
/// stale cause. Never a bridge's.
pub(super) const LOCAL_FIX: &str = "the local fix";
/// The commit in the checkout wasn't the one approved.
pub(super) const LOCAL_COMMIT: &str = "the local commit";
/// The checkout was gone when the Push was to start.
pub(super) const CHECKOUT: &str = "the checkout";

/// A reviewed Coder commit to publish: what agents hand the store.
#[derive(Clone, Debug, PartialEq)]
pub struct PushDraft {
    pub bridge: BridgeId,
    /// The coder project the fix was made under.
    pub coder: CoderMappingId,
    /// The Coder session whose checkout holds the commit: at most one push pending each.
    pub session: SessionId,
    pub workstream: WorkstreamId,
    /// The remote URL and the identity are the payload's.
    pub payload: GitPush,
    pub push: PushDiff,
    pub packet: Packet,
    /// The failed pipeline the fix answers.
    pub pipeline: Ref,
    /// When the pipeline and merge request were read: older evidence never stales it.
    pub evidence_at: Timestamp,
}

/// A push not settled and still approvable, or possibly in flight, holds its session.
const PENDING: &str = "SELECT 1 FROM pushes s JOIN proposals p ON p.id=s.proposal_id
    WHERE s.session=?1 AND (p.state_name IN ('pending','sending','unknown','deferred')
      OR (p.state_name IN ('failed','expired') AND s.stale_at IS NULL
          AND NOT EXISTS(SELECT 1 FROM proposal_heads h
            WHERE h.proposal_id=p.id AND h.n=p.revision AND h.stale_at IS NOT NULL))) LIMIT 1";

const CODER: &str = "SELECT project,problem FROM coder_projects
    WHERE bridge_id=?1 AND id=?2";

/// The first enabled `never` rule covering a `git.push`'s `change` or `project`, with the
/// payload field it matched.
pub(super) fn never_rule(
    conn: &Connection,
    bridge: &BridgeId,
    change: &str,
    project: &str,
) -> Result<Option<(RuleHit, &'static str)>, StoreError> {
    if let Some(rule) = rules::never_to(conn, bridge, change)? {
        return Ok(Some((rule, "change")));
    }
    if project != change
        && let Some(rule) = rules::never_to(conn, bridge, project)?
    {
        return Ok(Some((rule, "project")));
    }
    Ok(None)
}

/// The project ref of a `git.push` proposal, if `id` is one.
pub(super) fn project_of(conn: &Connection, id: &ProposalId) -> Result<Option<String>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT project FROM pushes WHERE proposal_id=?1")?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?)
}

/// The first reason the push of `proposal` may no longer go, if any: a recorded stale cause,
/// its merge request's head moved, or its coder project no longer the one it was drafted
/// under, or latched.
pub(super) fn cause(
    conn: &Connection,
    proposal: &ProposalId,
) -> Result<Option<&'static str>, StoreError> {
    Ok(cause_at(conn, proposal)?.map(|(why, _)| why))
}

/// [`cause`], and when it was recorded: `None` for a consent found gone.
fn cause_at(
    conn: &Connection,
    proposal: &ProposalId,
) -> Result<Option<(&'static str, Option<i64>)>, StoreError> {
    type Found = (Option<String>, Option<i64>, Option<i64>);
    let found: Option<Found> = conn
        .prepare_cached(
            "SELECT s.stale_why,s.stale_at,h.stale_at FROM pushes s
             JOIN proposals p ON p.id=s.proposal_id
             LEFT JOIN proposal_heads h ON h.proposal_id=p.id AND h.n=p.revision
             WHERE s.proposal_id=?1",
        )?
        .query_row([proposal.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((why, at, head)) = found else {
        return Ok(None);
    };
    // The earlier of the two.
    match (why, at, head) {
        (Some(why), Some(at), head) if head.is_none_or(|head| at <= head) => {
            return Ok(Some((word(&why)?, Some(at))));
        }
        (_, _, Some(head)) => return Ok(Some(("head", Some(head)))),
        _ => {}
    }
    let coder: Option<Option<String>> = conn
        .prepare_cached(
            "SELECT c.problem FROM pushes s JOIN coder_projects c
               ON c.bridge_id=s.bridge_id AND c.id=s.coder_id
             WHERE s.proposal_id=?1",
        )?
        .query_row([proposal.as_str()], |r| r.get(0))
        .optional()?;
    Ok(match coder {
        None => Some(("disabled", None)),
        Some(Some(_)) => Some(("problem", None)),
        Some(None) => None,
    })
}

fn word(why: &str) -> Result<&'static str, StoreError> {
    Ok(match why {
        "pipeline" => "pipeline",
        "closed" => "closed",
        "merged" => "merged",
        "disabled" => "disabled",
        "problem" => "problem",
        "checkout" => "checkout",
        other => return Err(StoreError::decode("push stale cause", other)),
    })
}

/// The stale state of a `git.push` card, if it has a cause: since the cause was recorded, or
/// `now` for a consent found gone. It names the merge request for its causes, else the project.
pub(super) fn stale(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
) -> Result<Option<ProposalState>, StoreError> {
    if !matches!(&row.what, Kind::Action { kind, .. } if kind.local() == Some(LocalActionKind::GitPush))
    {
        return Ok(None);
    }
    let Some((why, at)) = cause_at(conn, &row.id)? else {
        return Ok(None);
    };
    let (change, project): (String, String) = conn
        .prepare_cached("SELECT change,project FROM pushes WHERE proposal_id=?1")?
        .query_row([row.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let changed = if matches!(why, "pipeline" | "head" | "closed" | "merged") {
        change
    } else {
        project
    };
    Ok(Some(ProposalState::Stale {
        since: at.map_or_else(|| now.into(), from_ns),
        changed: checked("stale push", changed)?,
    }))
}

/// Records `why` as the first cause of each push `sql` selects with `args`, then stales each
/// card still waiting for you.
fn mark_all(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    why: &str,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let ids = conn
        .prepare_cached(sql)?
        .query_map(args, |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        let id: ProposalId = checked("proposal id", id)?;
        if conn
            .prepare_cached(
                "UPDATE pushes SET stale_at=?2,stale_why=?3 WHERE proposal_id=?1 AND stale_at IS NULL",
            )?
            .execute(params![id.as_str(), ns(now.into())?, why])?
            == 0
        {
            continue;
        }
        mark_card(conn, &id, now, out)?;
    }
    Ok(())
}

fn mark_card(
    conn: &Connection,
    id: &ProposalId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let Some(row) = load(conn, id)? else {
        return Ok(());
    };
    // A deferred card is checked on its return; one approved, before its Push starts.
    if row.state == ProposalState::Pending
        && let Some(state) = stale(conn, &row, now)?
    {
        super::stale::mark(conn, &row, &state, now, out)?;
    }
    Ok(())
}

/// An event from `bridge` that ends the evidence a push was drafted on.
pub(super) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if event.deleted {
        return Ok(());
    }
    let kind = event.kind.as_str();
    let at = ns(event.occurred_at)?;
    // Only those not yet stale, through the partial index.
    let on = "SELECT proposal_id FROM pushes INDEXED BY pushes_by_change
        WHERE bridge_id=?1 AND change=?2 AND stale_at IS NULL AND evidence_at<=?3";
    if kind.starts_with("pipeline.") {
        for change in event.refs.iter() {
            mark_all(
                conn,
                &format!("{on} AND pipeline<>?4 ORDER BY proposal_id"),
                params![bridge.as_str(), change.as_str(), at, event.subject.as_str()],
                "pipeline",
                now,
                out,
            )?;
        }
        return Ok(());
    }
    if !kind.starts_with("change.") {
        return Ok(());
    }
    let subject = event.subject.as_str();
    let state = match event.fields.get("state") {
        Some(FieldValue::String(s)) => s.as_str(),
        _ => "",
    };
    let ended = match (kind, state) {
        ("change.merged", _) | (_, "merged") => Some("merged"),
        ("change.closed", _) | (_, "closed") => Some("closed"),
        _ => None,
    };
    if let Some(why) = ended {
        mark_all(
            conn,
            &format!("{on} ORDER BY proposal_id"),
            params![bridge.as_str(), subject, at],
            why,
            now,
            out,
        )?;
    }
    if matches!(event.fields.get("head_sha"), Some(FieldValue::String(_))) {
        // After `stale::head` observed it; its own time decides, as a review card's.
        let heads = conn
            .prepare_cached(
                "SELECT p.id,p.revision FROM pushes s INDEXED BY pushes_by_change
                 JOIN proposals p ON p.id=s.proposal_id
                 WHERE s.bridge_id=?1 AND s.change=?2 AND s.stale_at IS NULL
                 ORDER BY p.seq",
            )?
            .query_map(params![bridge.as_str(), subject], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, n) in heads {
            if super::stale::head::invalidate(conn, &id, n)? {
                mark_card(conn, &checked("proposal id", id)?, now, out)?;
            }
        }
    }
    Ok(())
}

/// The consent behind some pushes went (V45's triggers): record the cause and stale the cards.
pub(in crate::store) fn invalidated(
    conn: &Connection,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let due = conn
        .prepare_cached("SELECT proposal,why FROM push_invalidations ORDER BY proposal LIMIT 100")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, why) in due {
        mark_all(
            conn,
            "SELECT proposal_id FROM pushes WHERE proposal_id=?1",
            [id.as_str()],
            word(&why)?,
            now,
            out,
        )?;
        conn.prepare_cached("DELETE FROM push_invalidations WHERE proposal=?1")?
            .execute([id.as_str()])?;
    }
    Ok(())
}

/// Whether any card waits on [`invalidated`].
pub(in crate::store) fn invalidations(conn: &Connection) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM push_invalidations LIMIT 1")?
        .exists([])?)
}

/// The Coder checkout of `session` is removed: its push waiting for you, or approved and not
/// yet started, is withdrawn as stale (`checkout`). A Push that started keeps its outcome.
/// The CoderStore's retire reaches it through [`Store::push_checkout_gone`].
pub(in crate::store) fn checkout_gone(
    conn: &Connection,
    session: &SessionId,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    mark_all(
        conn,
        "SELECT proposal_id FROM pushes INDEXED BY pushes_by_session
         WHERE session=?1 AND stale_at IS NULL ORDER BY proposal_id",
        [session.as_str()],
        "checkout",
        now,
        out,
    )
}

fn conflict_message(message: &str) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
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
    /// [`checkout_gone`] in a transaction of its own: for the CoderStore's retire of a checkout.
    pub fn push_checkout_gone(
        &mut self,
        session: &SessionId,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        checkout_gone(&tx, session, now, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// Proposes publishing a reviewed Coder commit (`git.push`), at *Ask*. Refused unless the
    /// payload and its whole-commit context are valid (`invalid_params`), the coder project is
    /// the one named, for the payload's project, with no problem, the session is a Coder's
    /// whose fix finished unverified, and it has no other push pending (`conflict`). *Never* refuses it, as for any kind.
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
                // Every `Refused` in `propose_push_in` precedes any proposal/push write;
                // commit so a `never` rule's `applied` count persists.
                tx.commit()?;
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        tx.commit()?;
        Ok((id, out))
    }
}

/// [`Store::propose_push`] inside the caller's transaction. A refusal comes before any write.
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
        .prepare_cached("SELECT 1 FROM bridges WHERE bridge_id=?1 AND removing=0")?
        .exists([bridge.as_str()])?
    {
        return Err(not_found(format!("no bridge {bridge}")));
    }
    let coder: Option<(String, Option<String>)> = tx
        .prepare_cached(CODER)?
        .query_row(params![bridge.as_str(), draft.coder.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((project, problem)) = coder else {
        return Err(conflict_message("Local fixes are no longer enabled here."));
    };
    if problem.is_some() {
        return Err(conflict_message("Local fixes here need attention first."));
    }
    if draft.payload.project.as_str() != project {
        return Err(invalid(
            "payload.project",
            "Expected the coder project's own project.",
        ));
    }
    if tx
        .prepare_cached(PENDING)?
        .exists([draft.session.as_str()])?
    {
        return Err(conflict_message("This fix already has a push waiting."));
    }
    if !tx
        .prepare_cached("SELECT 1 FROM workstreams WHERE id=?1")?
        .exists([draft.workstream.as_str()])?
    {
        return Err(not_found(format!("no workstream {}", draft.workstream)));
    }
    let kind = ActionKind::from(LocalActionKind::GitPush);
    let payload =
        serde_json::to_value(&draft.payload).map_err(|e| StoreError::decode("git.push", e))?;
    let decided = level_of(tx, bridge, &kind, &payload)?;
    if decided.level == Level::Never {
        return Err(never(tx, bridge, &decided));
    }
    if let Some((rule, field)) = never_rule(
        tx,
        bridge,
        draft.payload.change.as_str(),
        draft.payload.project.as_str(),
    )? {
        rules::applied(tx, &rule)?;
        return Err(invalid(
            &format!("payload.{field}"),
            format!("The person's rule \"{}\" stops this", rule.title.name),
        ));
    }
    let mut pre = Map::new();
    pre.insert(
        REMOTE_REF_AT.to_owned(),
        Value::String(draft.payload.base.as_str().to_owned()),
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
    // Last before any write: V47's pushes_of_coder would abort the insert, and this gives
    // the person words first. Every other refusal keeps its precedence.
    if !tx
        .prepare_cached("SELECT 1 FROM coder_jobs WHERE session_id=?1 AND outcome='unverified'")?
        .exists([draft.session.as_str()])?
    {
        return Err(conflict_message("Only a finished local fix can be pushed."));
    }
    let made = super::propose::Made::local(
        jcs::to_string(&payload).map_err(|e| invalid("payload", e.to_string()))?,
        jcs::to_string(&Value::Object(pre)).map_err(|e| invalid("payload", e.to_string()))?,
        hash,
        context,
        draft.payload.change.as_str().to_owned(),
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
    let author = Author::Agent {
        role: AgentRole::Coder,
    };
    let id = super::agent::insert_card(
        tx,
        None,
        Some(&draft.workstream),
        &params,
        &draft.packet,
        &made,
        &author,
        None,
        now,
    )?;
    let p = &draft.payload;
    tx.prepare_cached(
        "INSERT INTO pushes(proposal_id,bridge_id,coder_id,session,project,change,
           pipeline,base,new,branch,remote,evidence_at,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
    )?
    .execute(params![
        id.as_str(),
        bridge.as_str(),
        draft.coder.as_str(),
        draft.session.as_str(),
        p.project.as_str(),
        p.change.as_str(),
        draft.pipeline.as_str(),
        p.base.as_str(),
        p.new.as_str(),
        p.branch.as_str(),
        p.remote.as_str(),
        ns(draft.evidence_at)?,
        ns(now.into())?
    ])?;
    // A head reported after its evidence was read, before it was drafted, stales it now.
    super::stale::head::bind_at(tx, &id, 1, p.base.as_str(), draft.evidence_at)?;
    mark_card(tx, &id, now, out)?;
    workstreams::touch(tx, &draft.workstream, now)?;
    out.touched(&draft.workstream);
    Ok(id)
}
