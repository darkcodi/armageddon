//! Automatic reviews have one claim for the whole group. Validate every
//! finding against the committed reads before making any reservations.
use std::collections::HashSet;

use super::{
    CallError, PayloadCheck,
    agent::insert_card,
    propose::{go, make},
    workstreams,
};
use crate::{
    effects::Executed,
    store::{AgentsError, ReviewBatch, ReviewCard, ReviewJob, StoreError, agents::known_session},
};
use armageddon_proto::{
    Timestamp,
    local_api::{
        ProposalId,
        dev::{DevContext, DevPropose, Target},
        proposals::{AgentRole, Author, ContextDiff, ContextObject, Provenance, Source},
    },
    payloads::{Position, Side},
    requests::{ChangeDiffResult, ObjectResult},
    review_diff::Index,
};
use rusqlite::Connection;

fn invalid() -> AgentsError {
    AgentsError::Invalid {
        path: "review",
        message: "Invalid inline review finding".into(),
    }
}
fn failed(e: CallError) -> AgentsError {
    match e {
        CallError::Store(e) => e.into(),
        CallError::Random(e) => StoreError::Random(e).into(),
        CallError::Refused(_) => invalid(),
    }
}

// The driver's label ends in the decimal line number. Paths themselves
// can contain colons. Both sides are anchored to the original diff.
fn position(
    job: &ReviewJob,
    source: &Source,
    diff: &ChangeDiffResult,
    index: &Index,
) -> Option<Position> {
    let c = &job.claim;
    if source.bridge.as_ref() != Some(&c.key.bridge)
        || source.r#ref.as_ref() != Some(&c.key.change)
        || source.at != Some(job.evidence.diff.outcome.at)
        || source.url.is_some()
    {
        return None;
    }
    let (path, line) = source.label.rsplit_once(':')?;
    let note = source.note.as_deref()?;
    let side = if note == format!("Old side · {}", diff.base_sha.as_str()) {
        Side::Old
    } else if note == format!("New side · {}", diff.head_sha.as_str()) {
        Side::New
    } else {
        return None;
    };
    let pos = Position {
        path: path.try_into().ok()?,
        line: line.parse().ok()?,
        side,
    };
    (line == pos.line.to_string() && index.contains(&pos)).then_some(pos)
}

fn context(
    job: &ReviewJob,
    card: &ReviewCard,
    summary: &str,
    object: &ObjectResult,
    diff: &ChangeDiffResult,
    index: &Index,
) -> Result<DevContext, AgentsError> {
    let c = &job.claim;
    let packet = &card.packet;
    let [claim] = packet.checked.as_slice() else {
        return Err(invalid());
    };
    if card.comment.change != c.key.change
        || card.comment.in_reply_to.is_some()
        || card.comment.text.as_str().trim().is_empty()
        || card.comment.text.as_str().chars().count()
            > armageddon_proto::local_api::proposals::MAX_PACKET_TEXT_CHARS
        || card
            .comment
            .text
            .as_str()
            .chars()
            .any(armageddon_proto::text::is_escaped)
        || packet.provenance
            != (Provenance::Agent {
                role: AgentRole::Reviewer,
                session: c.session.clone(),
            })
        || packet.why_now != "A review was requested"
        || packet.summary.as_deref() != Some(summary)
        || claim.verified
        || claim.text.trim().is_empty()
        || claim.text.chars().any(armageddon_proto::text::is_escaped)
        || packet.risk.is_some()
    {
        return Err(invalid());
    }
    let primary = position(
        job,
        packet.sources.first().ok_or_else(invalid)?,
        diff,
        index,
    )
    .ok_or_else(invalid)?;
    if card.comment.position.as_ref() != Some(&primary) {
        return Err(invalid());
    }
    let support = packet
        .sources
        .get(1)
        .map(|s| position(job, s, diff, index).ok_or_else(invalid))
        .transpose()?;
    if support.as_ref() == Some(&primary) {
        return Err(invalid());
    }
    let files = diff
        .files
        .iter()
        .filter(|file| {
            file.path == primary.path || support.as_ref().is_some_and(|p| file.path == p.path)
        })
        .cloned()
        .collect();
    Ok(DevContext {
        events: vec![c.trigger.clone()],
        objects: vec![ContextObject {
            bridge: c.key.bridge.clone(),
            fetched_at: job.evidence.object.outcome.at,
            object: object.clone(),
        }],
        diff: Some(Box::new(ContextDiff {
            bridge: c.key.bridge.clone(),
            fetched_at: job.evidence.diff.outcome.at,
            diff: ChangeDiffResult {
                base_sha: diff.base_sha.clone(),
                head_sha: diff.head_sha.clone(),
                files,
            },
        })),
        charts: vec![],
    })
}

pub(in crate::store) fn publish(
    tx: &Connection,
    job: &ReviewJob,
    batch: &ReviewBatch,
    summary: &str,
    at: Timestamp,
    check: &dyn PayloadCheck,
) -> Result<Option<(Vec<ProposalId>, Executed)>, AgentsError> {
    let c = &job.claim;
    let ws = c.workstream.as_ref().ok_or_else(invalid)?;
    let seq = known_session(tx, &c.session)?;
    let object = job
        .evidence
        .object
        .outcome
        .result_as::<ObjectResult>()
        .and_then(Result::ok)
        .ok_or_else(invalid)?;
    let diff = job
        .evidence
        .diff
        .outcome
        .result_as::<ChangeDiffResult>()
        .and_then(Result::ok)
        .ok_or_else(invalid)?;
    let index = Index::new(&diff.files).map_err(|_| invalid())?;
    let mut positions = HashSet::new();
    let mut ready = Vec::new();
    for (i, card) in batch.findings.iter().enumerate() {
        if !positions.insert(card.comment.position.as_ref().ok_or_else(invalid)?)
            || batch
                .findings
                .first()
                .is_some_and(|first| card.packet.prepared_at != first.packet.prepared_at)
        {
            return Err(invalid());
        }
        let params = DevPropose {
            key: format!("review-{}-{i}", c.key.sequence)
                .try_into()
                .map_err(|_| invalid())?,
            bridge: c.key.bridge.clone(),
            kind: "change.comment".try_into().map_err(|_| invalid())?,
            payload: serde_json::to_value(&card.comment).map_err(|_| invalid())?,
            workstream: Target::None,
            packet: Box::new(card.packet.clone()),
            cause: None,
            context: context(job, card, summary, &object, &diff, &index)?,
        };
        params.check().map_err(|_| invalid())?;
        let made = match make(tx, &params, check) {
            Ok(m) => m,
            Err(CallError::Refused(_)) => return Ok(None),
            Err(e) => return Err(failed(e)),
        };
        let [event] = made.context.events.as_slice() else {
            return Err(invalid());
        };
        if event.bridge != c.key.bridge
            || event.event.id != c.trigger
            || event.revision != job.evidence.trigger.event.revision
            || made.target.as_deref() != Some(c.key.change.as_str())
            || serde_json::from_str::<serde_json::Value>(&made.preconditions)
                .map_err(|_| invalid())?["change_head_sha"]
                != c.head.as_str()
        {
            return Ok(None);
        }
        ready.push((params, made));
    }
    let now = at.as_jiff();
    let mut ids = Vec::new();
    let mut out = Executed::default();
    let author = Author::Agent {
        role: AgentRole::Reviewer,
    };
    for (params, made) in &ready {
        ids.push(
            insert_card(
                tx,
                Some(seq),
                Some(ws),
                params,
                &params.packet,
                made,
                &author,
                None,
                now,
            )
            .map_err(failed)?,
        );
    }
    if !ids.is_empty() {
        workstreams::touch(tx, ws, now)?;
        out.touched(ws);
    }
    for (id, (_, made)) in ids.iter().zip(&ready) {
        go(tx, id, made, now, &mut out).map_err(failed)?;
    }
    Ok(Some((ids, out)))
}
