//! The ids the daemon makes (SPEC §6.3): `req_` and a ULID for a request.

use armageddon_proto::RequestId;
use jiff::Timestamp;

use crate::token::RandomError;

/// Crockford's base32, as ULIDs spell it.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new request id at `now`: `req_`, then 48 bits of milliseconds since 1970 and 80 random
/// bits, in 26 characters. Ids made later sort after earlier ones, to the millisecond.
pub fn request_id(now: Timestamp) -> Result<RequestId, RandomError> {
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|e| RandomError(e.to_string()))?;
    let text = format!("req_{}", ulid(now, random));
    RequestId::try_from(text.as_str()).map_err(|e| RandomError(e.to_string()))
}

fn ulid(now: Timestamp, random: [u8; 10]) -> String {
    let millis = u128::try_from(now.as_millisecond()).unwrap_or(0) & ((1 << 48) - 1);
    let bits = (millis << 80)
        | random
            .iter()
            .fold(0u128, |acc, b| (acc << 8) | u128::from(*b));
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
