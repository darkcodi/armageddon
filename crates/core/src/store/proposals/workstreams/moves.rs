//! `workstreams.move`: a Board card dragged between Next, Doing and Waiting.

use armageddon_proto::local_api::workstreams::{MoveWorkstream, WorkstreamHead};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use rusqlite::{TransactionBehavior, params};

use super::super::{CallError, invalid_all, not_found, now_ns};
use super::{read, state_str};
use crate::store::{Store, StoreError};

fn conflict(message: String) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

impl Store {
    /// `workstreams.move`: `conflict`, with nothing written, unless the workstream is still
    /// as the person saw it: in `from`, at `updated_at` to the nanosecond, and needing
    /// nothing of them. `not_found` for an unknown id.
    pub fn move_workstream(
        &mut self,
        params: &MoveWorkstream,
        now: jiff::Timestamp,
    ) -> Result<WorkstreamHead, CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seen = read::head(&tx, &params.id)?
            .ok_or_else(|| not_found(format!("no workstream {}", params.id)))?;
        if seen.state != params.from || seen.updated_at != params.updated_at {
            let since = params.updated_at;
            return Err(conflict(format!("the workstream changed since {since}")));
        }
        if seen.needs_you > 0 {
            return Err(conflict("the workstream is waiting on you".into()));
        }
        tx.prepare_cached(
            "UPDATE workstreams SET state = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
        )?
        .execute(params![
            params.id.as_str(),
            state_str(params.to),
            now_ns(now)?
        ])?;
        let mut head =
            read::head(&tx, &params.id)?.ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        tx.commit()?;
        Ok(head)
    }
}
