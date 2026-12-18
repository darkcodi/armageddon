//! The ids the daemon makes (SPEC §6.3 and the local API's): a prefix and a ULID. `req_` for a
//! request, `act_` for an action's idempotency key, `prop_`, `ws_` and `actv_` for a proposal, a
//! workstream and an item of Activity, `note_`, `watch_` and `cmt_` for a workstream's note,
//! watch and commitment, `ses_` for an agent's session, `ask_` for what an agent asks of you.

use std::fmt::Display;

use armageddon_proto::local_api::ids::{AskId, DeferralId, SessionId};
use armageddon_proto::local_api::{
    ActivityId, CommitmentId, NoteId, ProposalId, ReviewMappingId, WatchId, WorkstreamId,
};
use armageddon_proto::{IdempotencyKey, RequestId};
use jiff::Timestamp;

use crate::token::RandomError;

/// Crockford's base32, as ULIDs spell it.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new request id at `now`: `req_`, then 48 bits of milliseconds since 1970 and 80 random
/// bits, in 26 characters. Ids made later sort after earlier ones, to the millisecond.
pub fn request_id(now: Timestamp) -> Result<RequestId, RandomError> {
    prefixed("req_", now)
}

/// A new idempotency key at `now`: `act_` and a ULID. Each approval has its own (I2).
pub fn idempotency_key(now: Timestamp) -> Result<IdempotencyKey, RandomError> {
    prefixed("act_", now)
}

pub fn proposal_id(now: Timestamp) -> Result<ProposalId, RandomError> {
    prefixed("prop_", now)
}

pub fn workstream_id(now: Timestamp) -> Result<WorkstreamId, RandomError> {
    prefixed("ws_", now)
}

pub fn activity_id(now: Timestamp) -> Result<ActivityId, RandomError> {
    prefixed("actv_", now)
}

pub fn note_id(now: Timestamp) -> Result<NoteId, RandomError> {
    prefixed("note_", now)
}

pub fn watch_id(now: Timestamp) -> Result<WatchId, RandomError> {
    prefixed("watch_", now)
}

pub fn commitment_id(now: Timestamp) -> Result<CommitmentId, RandomError> {
    prefixed("cmt_", now)
}

pub fn session_id(now: Timestamp) -> Result<SessionId, RandomError> {
    prefixed("ses_", now)
}

pub(crate) fn review_mapping_id(now: Timestamp) -> Result<ReviewMappingId, RandomError> {
    prefixed("repo_", now)
}

pub(crate) fn incident_mapping_id(
    now: Timestamp,
) -> Result<armageddon_proto::local_api::IncidentMappingId, RandomError> {
    prefixed("inc_", now)
}

pub fn deferral_id(now: Timestamp) -> Result<DeferralId, RandomError> {
    prefixed("def_", now)
}

pub fn ask_id(now: Timestamp) -> Result<AskId, RandomError> {
    prefixed("ask_", now)
}

pub(crate) fn pin_id(now: Timestamp) -> Result<armageddon_proto::local_api::PinId, RandomError> {
    prefixed("pin_", now)
}

pub(crate) fn rule_id(now: Timestamp) -> Result<armageddon_proto::local_api::RuleId, RandomError> {
    prefixed("rule_", now)
}

pub(crate) fn memory_id(
    now: Timestamp,
) -> Result<armageddon_proto::local_api::MemoryId, RandomError> {
    prefixed("mem_", now)
}

fn prefixed<T>(prefix: &str, now: Timestamp) -> Result<T, RandomError>
where
    T: for<'a> TryFrom<&'a str>,
    for<'a> <T as TryFrom<&'a str>>::Error: Display,
{
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|e| RandomError(e.to_string()))?;
    let text = format!("{prefix}{}", ulid(now, random));
    T::try_from(text.as_str()).map_err(|e| RandomError(e.to_string()))
}

/// V31 kept only the millisecond in the locally generated mapping id.
/// Reject the ambiguous millisecond itself for these legacy grants.
pub(crate) fn after_mapping(at: Timestamp, id: &ReviewMappingId) -> bool {
    format!("repo_{}", ulid(at, [0; 10])).as_str() > id.as_str()
}

/// A fresh `fix_` selection id and the 16 bytes its ULID spells, which the
/// Coder's private setup carries as the selection's identity.
pub(crate) fn coder_mapping_id(
    now: Timestamp,
) -> Result<(armageddon_proto::local_api::CoderMappingId, [u8; 16]), RandomError> {
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|e| RandomError(e.to_string()))?;
    let text = format!("fix_{}", ulid(now, random));
    let id = armageddon_proto::local_api::CoderMappingId::try_from(text.as_str())
        .map_err(|e| RandomError(e.to_string()))?;
    Ok((id, bits(now, random).to_be_bytes()))
}

fn bits(now: Timestamp, random: [u8; 10]) -> u128 {
    let millis = u128::try_from(now.as_millisecond()).unwrap_or(0) & ((1 << 48) - 1);
    (millis << 80)
        | random
            .iter()
            .fold(0u128, |acc, b| (acc << 8) | u128::from(*b))
}

fn ulid(now: Timestamp, random: [u8; 10]) -> String {
    let bits = bits(now, random);
    (0..26)
        .rev()
        .map(|i| {
            let index = usize::try_from((bits >> (i * 5)) & 31).unwrap_or(0);
            char::from(ALPHABET.get(index).copied().unwrap_or(b'0'))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_id_is_a_ulid_that_proto_accepts() {
        let now: Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
        let id = request_id(now).unwrap();
        assert_eq!(id.as_str().len(), 30);
        assert!(id.as_str().starts_with("req_"));
        assert_ne!(request_id(now).unwrap(), id);
    }

    /// Each id the local API checks accepts the one made for it.
    #[test]
    fn the_local_apis_ids_are_ulids_that_proto_accepts() {
        let now: Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
        assert!(idempotency_key(now).unwrap().as_str().starts_with("act_"));
        assert!(proposal_id(now).unwrap().as_str().starts_with("prop_"));
        assert!(workstream_id(now).unwrap().as_str().starts_with("ws_"));
        assert!(activity_id(now).unwrap().as_str().starts_with("actv_"));
        assert!(note_id(now).unwrap().as_str().starts_with("note_"));
        assert!(watch_id(now).unwrap().as_str().starts_with("watch_"));
        assert!(commitment_id(now).unwrap().as_str().starts_with("cmt_"));
        assert!(session_id(now).unwrap().as_str().starts_with("ses_"));
        assert!(ask_id(now).unwrap().as_str().starts_with("ask_"));
        assert_ne!(idempotency_key(now).unwrap(), idempotency_key(now).unwrap());
    }

    #[test]
    fn a_coder_selection_is_the_16_bytes_its_id_spells() {
        let now: Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
        let (id, bytes) = coder_mapping_id(now).unwrap();
        let text = id.as_str().strip_prefix("fix_").unwrap();
        let value = text.bytes().fold(0u128, |acc, b| {
            let digit = ALPHABET.iter().position(|a| *a == b).unwrap();
            (acc << 5) | u128::try_from(digit).unwrap()
        });
        assert_eq!(value.to_be_bytes(), bytes);
        assert_ne!(coder_mapping_id(now).unwrap().1, bytes);
    }

    #[test]
    fn the_time_comes_first_so_ids_sort_by_time() {
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        // The ULID spec's example time: 1469918176385 ms is 01ARYZ6S41.
        let text = ulid(at("2016-07-30T22:36:16.385Z"), [0; 10]);
        assert_eq!(text, "01ARYZ6S410000000000000000");
        assert_eq!(
            ulid(at("2016-07-30T22:36:16.385Z"), [0xff; 10]),
            "01ARYZ6S41ZZZZZZZZZZZZZZZZ"
        );
        let ids: Vec<String> = [
            "2026-12-15T10:00:00Z",
            "2026-12-15T10:00:00.001Z",
            "2030-01-01T00:00:00Z",
        ]
        .iter()
        .map(|t| ulid(at(t), [0xff; 10]))
        .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }
}
