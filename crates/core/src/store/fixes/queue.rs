//! Reserve the two object reads in order. A reservation can only be issued
//! by the writer job which committed it.
use crate::store::{NewRequest,Store,StoreError};
use armageddon_proto::{RequestId, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixId(i64);

#[derive(Debug, PartialEq, Eq)]
pub enum FixStep {
    Dispatch(NewRequest),
    Waiting { request:RequestId, deadline: Timestamp },
    Busy,
    Ready,
    Stale,
    Failed,
    Expired,
}

impl Store {
    pub fn fix_work(&self, _after: Option<FixId>, _limit:u32)->Result<Vec<FixId>,StoreError> {
        Ok(Vec::new())
    }
    pub fn advance_fix(&mut self,_id:FixId,_now:jiff::Timestamp,_deadline:jiff::Timestamp,_max_open:u32)->Result<FixStep,StoreError> {
        Ok(FixStep::Stale)
    }
    pub fn fix_request_current(&self,_id:FixId,_request:&RequestId,_now:jiff::Timestamp)->Result<bool,StoreError>{
        Ok(false)
    }
}
