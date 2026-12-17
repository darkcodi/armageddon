//! Split and identify just the eligible rows, before generating any randomness.

use armageddon_proto::{Actor, BridgeId, EventId};
use jiff::tz::TimeZone;
use sha2::{Digest, Sha256};

use super::{
    Candidate, Error, Evidence, MAX_BYTES, MAX_KINDS, MAX_MESSAGES, MAX_SCOPES, Mask, Prepared,
    Selection, Source, build, candidate,
};
use crate::prompt::data_json;

/// Private writer identity. Members are in the order used for the call.
/// Neither handles nor prompt bytes are needed for a claim.
#[derive(Clone, PartialEq, Eq)]
pub struct Batch {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub members: Vec<(EventId, u32)>,
    pub digest: [u8; 32],
}

/// Reconcile a late receipt offline. Check the same sent row, permissions,
/// active match and reply proof as preparation. The writer must still match
/// this row to the original commitment before attaching the recipient.
pub fn checked_recipient(
    source: &Source<'_>,
    row: &Evidence<'_>,
    zone: &TimeZone,
    mask: Mask,
) -> Option<Actor> {
    check(source, std::slice::from_ref(row)).ok()?;
    candidate(source, row, zone, mask)?.to
}

/// Recompute one exact ordered selection, without handles or a model call.
/// Missing or now-ineligible rows invalidate the whole selection.
pub fn batch_identity(
    source: &Source<'_>,
    rows: &[Evidence<'_>],
    zone: &TimeZone,
    mask: Mask,
) -> Result<Batch, Error> {
    let mut parts = partition(source, rows, zone, mask)?;
    if parts.len() > 1 {
        return Err(Error::Limit);
    }
    let (batch, _) = parts.pop().ok_or(Error::Empty)?;
    if batch.members.len() != rows.len() {
        return Err(Error::Source);
    }
    Ok(batch)
}

/// One bounded source page. Empty pages and pages with no eligible messages
/// need no call. An individual overlong message is skipped whole.
pub fn prepare_batches(
    source: &Source<'_>,
    rows: &[Evidence<'_>],
    zone: &TimeZone,
    mask: Mask,
) -> Result<Vec<Prepared>, Error> {
    partition(source, rows, zone, mask)?
        .into_iter()
        .map(|(batch, items)| build(batch, items, mask))
        .collect()
}

fn check(source: &Source<'_>, rows: &[Evidence<'_>]) -> Result<[u8; 16], Error> {
    if rows.len() > MAX_MESSAGES
        || source.watched.len() > MAX_SCOPES
        || source.kinds.len() > MAX_KINDS
    {
        return Err(Error::Limit);
    }
    for (i, row) in rows.iter().enumerate() {
        if row.registration != source.registration
            || &row.message.bridge != source.bridge
            || rows[..i]
                .iter()
                .any(|r| r.message.event.id == row.message.event.id)
        {
            return Err(Error::Source);
        }
    }
    source.registration.try_into().map_err(|_| Error::Source)
}

type Part = (Batch, Vec<Candidate>);

fn partition(
    source: &Source<'_>,
    rows: &[Evidence<'_>],
    zone: &TimeZone,
    mask: Mask,
) -> Result<Vec<Part>, Error> {
    let registration = check(source, rows)?;
    let mut parts = Vec::new();
    let mut items = Vec::new();
    let mut bytes = 2; // array brackets
    let mut digest = Sha256::new();
    for row in rows {
        let Some(c) = candidate(source, row, zone, mask) else {
            continue;
        };
        // The fixed-size placeholder encodes to exactly as many bytes as
        // every fresh hexadecimal handle. Measure escaped JSON, not scalars.
        let size = data_json(&Selection {
            handle: "0".repeat(32),
            quote: c.quote.clone(),
            date: c.date.clone(),
        })
        .map_err(|_| Error::Prompt)?
        .len();
        if size + 2 > MAX_BYTES {
            return Err(Error::Limit);
        }
        if bytes + usize::from(!items.is_empty()) + size > MAX_BYTES {
            parts.push(finish(source, registration, items, digest));
            items = Vec::new();
            digest = Sha256::new();
            bytes = 2;
        }
        bytes += usize::from(!items.is_empty()) + size;
        if items.is_empty() {
            digest.update(b"armageddon/commitments/v1\0");
        }
        // Each tuple is a fixed-order typed projection. No raw records,
        // extension fields, unordered maps or model-generated strings.
        let e = &row.message.event;
        let proof = row.reply.as_ref().map(|r| {
            let target = &r.target.event;
            (
                r.key,
                r.outcome.at,
                &target.id,
                r.target.revision,
                &target.kind,
                &target.scope,
                target.occurred_at,
            )
        });
        let at = e.occurred_at.as_jiff();
        let basis = serde_json::to_vec(&(
            &c,
            &e.subject,
            &e.kind,
            &e.scope,
            e.occurred_at,
            e.edited_at,
            e.text_format,
            row.watched_since,
            zone.iana_name(),
            zone.to_offset(at).to_string(),
            proof,
        ))
        .map_err(|_| Error::Source)?;
        digest.update((basis.len() as u64).to_be_bytes());
        digest.update(basis);
        items.push(c);
    }
    if !items.is_empty() {
        parts.push(finish(source, registration, items, digest));
    }
    Ok(parts)
}

fn finish(
    source: &Source<'_>,
    registration: [u8; 16],
    items: Vec<Candidate>,
    digest: Sha256,
) -> Part {
    let members = items
        .iter()
        .map(|c| (c.event.clone(), c.revision))
        .collect();
    (
        Batch {
            bridge: source.bridge.clone(),
            registration,
            members,
            digest: digest.finalize().into(),
        },
        items,
    )
}
