//! The Inbox's reviewed workstream is stricter than an explicit list of
//! approvals. Nothing outside the writer transaction can authorize it.

use std::collections::BTreeSet;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::proposals::{ApproveWorkstream, GroupApproved};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, ProposalState};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::super::{
    Approved, CallError, IN_INBOX, Kind, Row, autonomy, checked, conflict, invalid_all, load,
    propose, stale,
};
use super::{Refusal, approvable, approve_rows};
use crate::store::{Store, StoreError, agents::asks};

const PARTICIPANT: &str = "SELECT bridge_id FROM proposals
    WHERE id=?1 AND workstream_id=?2 AND bridge_id IS NOT NULL";
const AVAILABLE: &str = "SELECT 1 FROM bridges WHERE bridge_id=?1 AND enabled=1 AND removing=0";
const DRAFT: &str = "SELECT 1 FROM drafts WHERE proposal_id=?1";

fn extra_member() -> String {
    format!(
        "SELECT 1 FROM proposals INDEXED BY proposals_by_workstream
             WHERE workstream_id=?1 AND state_name IN {IN_INBOX} LIMIT 1 OFFSET ?2"
    )
}

fn changed(message: &str) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

fn authority(conn: &Connection, group: &ApproveWorkstream) -> Result<(), CallError> {
    if autonomy::revision(conn)? != group.revision {
        return Err(changed(
            "Bridge or autonomy settings changed. Review the group again.",
        ));
    }
    Ok(())
}

impl Store {
    /// Distinct bridge ids in lock order for daemon preflight. This only
    /// identifies participants. The writer checks the whole review again.
    pub fn approval_bridges(&self, group: &ApproveWorkstream) -> Result<Vec<BridgeId>, CallError> {
        group.check().map_err(invalid_all)?;
        let tx = self.conn.unchecked_transaction()?;
        authority(&tx, group)?;
        let mut bridges = BTreeSet::new();
        let mut participant = tx.prepare_cached(PARTICIPANT)?;
        for item in &group.items {
            let bridge: String = participant
                .query_row(params![item.id.as_str(), group.workstream.as_str()], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or_else(|| changed("The workstream changed. Review the group again."))?;
            bridges.insert(checked::<BridgeId>("bridge id", bridge)?);
        }
        drop(participant);
        tx.commit()?;
        Ok(bridges.into_iter().collect())
    }

    /// Approve the complete set of pending actions reviewed in this
    /// workstream. Even a row beyond the Inbox's display limits counts.
    pub fn approve_workstream(
        &mut self,
        group: &ApproveWorkstream,
        now: jiff::Timestamp,
    ) -> Result<Approved<GroupApproved>, CallError> {
        group.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        authority(&tx, group)?;
        let mut rows = Vec::with_capacity(group.items.len());
        let mut conflicts = Vec::new();
        let mut problems = Vec::new();
        for (i, item) in group.items.iter().enumerate() {
            let row = load(&tx, &item.id)?
                .ok_or_else(|| changed("A proposal is missing. Review the group again."))?;
            match member(&tx, group, &row, item)? {
                Ok(()) => rows.push(row),
                Err(Refusal::Conflict | Refusal::Suggestion) => conflicts.push(row.conflict()),
                Err(Refusal::Preview(mut problem)) => {
                    problem.path = format!("items[{i}].{}", problem.path);
                    problems.push(problem);
                }
            }
        }
        if !conflicts.is_empty() {
            return Err(conflict(conflicts));
        }
        if !problems.is_empty() {
            return Err(invalid_all(problems));
        }
        // Every requested id is distinct and in this workstream's Inbox.
        // Finding even one more row proves the reviewed set incomplete.
        let n = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        if tx
            .prepare_cached(&extra_member())?
            .exists(params![group.workstream.as_str(), n])?
        {
            return Err(changed(
                "The workstream has another Inbox item. Review the group again.",
            ));
        }
        if asks::waiting_in(&tx, &group.workstream)? != 0 {
            return Err(changed(
                "An agent is waiting for an answer in this workstream.",
            ));
        }
        approve_rows(tx, &rows, now)
    }
}

fn member(
    conn: &Connection,
    group: &ApproveWorkstream,
    row: &Row,
    item: &armageddon_proto::local_api::proposals::Approve,
) -> Result<Result<(), Refusal>, StoreError> {
    let Kind::Action { bridge, kind, .. } = &row.what else {
        return Ok(Err(Refusal::Suggestion));
    };
    if super::local(row) {
        return Ok(Err(Refusal::Preview(super::alone("id"))));
    }
    if row.workstream.as_ref() != Some(&group.workstream)
        || row.state != ProposalState::Pending
        || conn.prepare_cached(DRAFT)?.exists([item.id.as_str()])?
        || stale::changed(conn, row)?.is_some()
        || !conn.prepare_cached(AVAILABLE)?.exists([bridge.as_str()])?
    {
        return Ok(Err(Refusal::Conflict));
    }
    let frozen = match approvable(conn, row, item.revision, &item.payload_hash)? {
        Ok(frozen) => frozen,
        Err(e) => return Ok(Err(e)),
    };
    let Some(supported) = propose::declared(conn, bridge, kind)? else {
        return Ok(Err(Refusal::Conflict));
    };
    if frozen.unsupported(&supported).next().is_some() {
        return Ok(Err(Refusal::Conflict));
    }
    Ok(Ok(()))
}

#[test]
fn workstream_group_uses_indexed_lookups_even_for_omitted_rows() {
    let store = crate::store::tests::blank();
    let extra = extra_member();
    for (sql, args) in [
        (autonomy::REVISION, vec![]),
        (PARTICIPANT, vec!["proposal", "workstream"]),
        (AVAILABLE, vec!["bridge"]),
        (DRAFT, vec!["proposal"]),
        (extra.as_str(), vec!["workstream", "2"]),
    ] {
        let plan: Vec<String> = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(rusqlite::params_from_iter(args), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(plan.iter().any(|s| s.contains("SEARCH")), "{sql} {plan:?}");
        assert!(
            !plan
                .iter()
                .any(|s| s.contains("SCAN") || s.contains("TEMP B-TREE")),
            "{sql} {plan:?}"
        );
    }
}
