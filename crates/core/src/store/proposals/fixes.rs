//! One reviewable action from a verified linked fix.
use super::{CallError, PayloadCheck};
use crate::{
    effects::Executed,
    store::{FixId, Store},
};
use armageddon_proto::local_api::ProposalId;

impl Store {
    pub fn publish_fix(
        &mut self,
        _id: FixId,
        _check: &dyn PayloadCheck,
        _now: jiff::Timestamp,
    ) -> Result<(Option<ProposalId>, Executed), CallError> {
        Ok((None, Executed::default()))
    }
}
