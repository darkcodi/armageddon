//! A cursor names a hit, never a count of earlier rows. An anchor that disappeared,
//! moved tiers or stopped matching is stale. Changing the page size is fine.

use armageddon_proto::local_api::bounds::{MAX_PAGE_BYTES, json_len};
use armageddon_proto::local_api::search::{SearchHits, SearchQuery as Query, Section};
use armageddon_proto::local_api::{ApiError, Cursor};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::store::{CallError, StoreError};

pub(super) struct Page<'q> {
    before: Option<&'q Cursor>,
    scope: Sha256,
    limit: usize,
    keys: Vec<Cursor>,
    pub more: bool,
}

impl<'q> Page<'q> {
    pub fn new(query: &'q Query) -> Result<Self, StoreError> {
        let scope = serde_json::to_vec(&(
            query.section,
            &query.text,
            &query.bridge,
            query.from,
            query.to,
        ))
        .map_err(|e| StoreError::decode("search filters", e))?;
        Ok(Self {
            before: query.before.as_ref(),
            scope: Sha256::new().chain_update(scope),
            limit: query.limit() as usize,
            keys: Vec::new(),
            more: false,
        })
    }

    /// Called only for matches in their final order. Stop reading at the first
    /// extra match. The query limit also bounds the number of anchors.
    pub fn take(&mut self, key: impl Serialize) -> Result<bool, StoreError> {
        if self.keys.len() == self.limit {
            self.more = true;
            return Ok(false);
        }
        let key = serde_json::to_vec(&key).map_err(|e| StoreError::decode("search key", e))?;
        let digest = self.scope.clone().chain_update(key).finalize();
        let cursor = Cursor::try_from(crate::token::base64url(&digest))
            .map_err(|e| StoreError::decode("search cursor", e))?;
        if let Some(before) = self.before {
            if before == &cursor {
                self.before = None;
            }
            return Ok(false);
        }
        self.keys.push(cursor);
        Ok(true)
    }

    pub fn finish(
        self,
        hits: &mut SearchHits,
        section: Section,
        palette: bool,
    ) -> Result<(), CallError> {
        if self.before.is_some() {
            return Err(CallError::Refused(ApiError::invalid_params(
                Some("before".to_owned()),
                "not a current hit of this search",
            )));
        }
        if self.more {
            hits.more.push(section);
        }
        if palette {
            return Ok(());
        }

        // Every digest has the same JSON length. Reserve one if a count or
        // byte cut is needed, then substitute the actual last retained key.
        if self.more || json_len(hits) > MAX_PAGE_BYTES {
            hits.next = self.keys.last().cloned();
        }
        hits.fit(Some(section));
        if hits.more.is_empty() {
            hits.next = None;
        } else {
            let n = match section {
                Section::Workstreams => hits.workstreams.len(),
                Section::Decisions => hits.decisions.len(),
                Section::People => hits.people.len(),
                Section::Events => hits.events.len(),
                Section::Refs => hits.refs.len(),
            };
            let last = n
                .checked_sub(1)
                .and_then(|i| self.keys.get(i))
                .ok_or_else(|| StoreError::decode("search hit", "larger than a page"))?;
            hits.next = Some(last.clone());
        }
        Ok(())
    }
}
