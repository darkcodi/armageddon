//! Convert between the private review worker and the transactional store.
//! No path, model output, or storage diagnostic crosses the public API here.

use std::sync::Arc;

use armageddon_agents::{
    git::review::{Binding, Mapping},
    host::{HostSessionId, SessionRecord, StoreError, TurnKind, review::*},
    mcp::RunRef,
    playbook::review::{InlineCard, Review},
    triage::TriageEvent,
};
use armageddon_core::store::{self, AgentsError, Mode, Store};
use armageddon_proto::BridgeId;
use armageddon_proto::local_api::{
    NoticeKind, StateName,
    agents::{Failure, SessionState},
    proposals::GetProposal,
};
use tokio::sync::watch;

use crate::{
    agents::record::{from_core, to_core},
    changes::{Changes, Queued},
    executor::{Executor, facts_match},
    payload::Payloads,
    registry::Registry,
    store::StoreHandle,
};

pub(in crate::agents) struct Writer {
    pub store: StoreHandle,
    pub config: ReviewConfig,
    pub registry: Arc<Registry>,
    pub executor: Arc<Executor>,
}

fn inconsistent() -> AgentsError {
    AgentsError::Conflict("Inconsistent review record.".into())
}

fn key(k: &ReviewKey) -> store::ReviewKey {
    store::ReviewKey {
        bridge: k.bridge.clone(),
        change: k.change.clone(),
        sequence: k.sequence,
    }
}

// Converting the two redundant identities into a single store identity
// must not silently repair a mismatched incoming claim.
fn flatten(c: &ReviewClaim) -> Result<store::ReviewClaim, AgentsError> {
    let b = &c.binding;
    if b.bridge != c.key.bridge || b.change != c.key.change {
        return Err(inconsistent());
    }
    Ok(store::ReviewClaim {
        key: key(&c.key),
        registered_at: b.registered_at,
        project: b.project.clone(),
        mapping: b.mapping.clone(),
        repository: b.repository,
        head: b.head.clone(),
        session: b.session.clone(),
        claude: c.claude.as_str().to_owned(),
        source: c.source.clone(),
        trigger: c.trigger.clone(),
        workstream: c.workstream.clone(),
        object_read: c.object_read.clone(),
        diff_read: c.diff_read.clone(),
    })
}

fn expand(c: store::ReviewClaim, record: &SessionRecord) -> Result<ReviewClaim, AgentsError> {
    if c.claude != record.claude.as_str()
        || c.session != record.id
        || c.workstream != record.setup.workstream
        || c.workstream.is_none()
        || record.setup.first.kind != TurnKind::Review
    {
        return Err(inconsistent());
    }
    Ok(ReviewClaim {
        binding: Binding {
            bridge: c.key.bridge.clone(),
            change: c.key.change.clone(),
            registered_at: c.registered_at,
            project: c.project,
            mapping: c.mapping,
            repository: c.repository,
            head: c.head,
            session: c.session,
        },
        key: ReviewKey {
            bridge: c.key.bridge,
            change: c.key.change,
            sequence: c.key.sequence,
        },
        claude: record.claude.clone(),
        source: c.source,
        trigger: c.trigger,
        workstream: c.workstream,
        object_read: c.object_read,
        diff_read: c.diff_read,
    })
}

fn read(r: store::ReviewRead) -> ReviewRead {
    ReviewRead {
        bridge: r.bridge,
        call: r.call,
        outcome: r.outcome,
    }
}

fn job(j: store::ReviewJob) -> Result<ReviewJob, AgentsError> {
    let record = from_core(j.record).map_err(|_| inconsistent())?;
    let claim = expand(j.claim, &record)?;
    let e = j.evidence;
    if e.id.sequence() != claim.key.sequence
        || e.source != claim.source
        || e.mapping != claim.binding.mapping
        || e.head != claim.binding.head
        || e.bridge != claim.key.bridge
        || e.change != claim.key.change
    {
        return Err(inconsistent());
    }
    Ok(ReviewJob {
        mapping: Mapping {
            bridge: e.bridge,
            registered_at: claim.binding.registered_at,
            project: j.project,
            repository: claim.binding.repository,
        },
        claim,
        record,
        trigger: TriageEvent {
            bridge: Some(e.trigger.event.bridge),
            event: e.trigger.event.event,
            workstream: e.trigger.workstream.map(|w| w.title),
            answered: e.trigger.answered,
            history: e.trigger.history,
        },
        object: read(e.object),
        diff: read(e.diff),
    })
}

fn belongs(s: &ReviewSnapshot, c: &ReviewClaim) -> bool {
    match s {
        ReviewSnapshot::Creating(o) => o.session() == &c.binding.session,
        ReviewSnapshot::Prepared(r) => r.binding == c.binding,
    }
}

fn encode(s: ReviewSnapshot, c: &ReviewClaim) -> Result<store::ReviewSnapshot, AgentsError> {
    if !belongs(&s, c) {
        return Err(inconsistent());
    }
    let bytes = serde_json::to_vec(&s).map_err(|_| inconsistent())?;
    Ok(match s {
        ReviewSnapshot::Creating(_) => store::ReviewSnapshot::Creating(bytes),
        ReviewSnapshot::Prepared(_) => store::ReviewSnapshot::Prepared(bytes),
    })
}

fn decode(s: store::ReviewSnapshot, c: &ReviewClaim) -> Result<ReviewSnapshot, AgentsError> {
    let (bytes, owner) = match s {
        store::ReviewSnapshot::Creating(v) => (v, true),
        store::ReviewSnapshot::Prepared(v) => (v, false),
    };
    let snapshot = serde_json::from_slice(&bytes).map_err(|_| inconsistent())?;
    if matches!(snapshot, ReviewSnapshot::Creating(_)) != owner || !belongs(&snapshot, c) {
        return Err(inconsistent());
    }
    Ok(snapshot)
}

fn pending(p: store::ReviewPending) -> Result<ReviewPending, AgentsError> {
    use store::{ReviewPhase as Phase, ReviewSnapshot as Snapshot};
    let record = from_core(p.record).map_err(|_| inconsistent())?;
    let claim = expand(p.claim, &record)?;
    let phase = match p.phase {
        Phase::Preparing(None) => ReviewPhase::Preparing(None),
        Phase::Preparing(Some(b)) => {
            let ReviewSnapshot::Creating(o) = decode(Snapshot::Creating(b), &claim)? else {
                return Err(inconsistent());
            };
            ReviewPhase::Preparing(Some(o))
        }
        Phase::Queued(b) => {
            let ReviewSnapshot::Prepared(r) = decode(Snapshot::Prepared(b), &claim)? else {
                return Err(inconsistent());
            };
            ReviewPhase::Queued(r)
        }
        Phase::Started(run) => ReviewPhase::Started(RunRef(run)),
        Phase::Cleanup(s) => ReviewPhase::Cleanup(decode(s, &claim)?),
    };
    Ok(ReviewPending {
        claim,
        record,
        phase,
    })
}

enum Publication {
    Waiting,
    Current,
    Revoked,
}

// The database owns the mapping and evidence. Only the live registry can
// confirm the registration is still published for this daemon instance.
fn publication(s: &Store, registry: &Registry, id: &BridgeId) -> Result<Publication, AgentsError> {
    let Some(bridge) = registry.get(id) else {
        return Ok(Publication::Revoked);
    };
    let reg = &bridge.registration;
    if !reg.enabled || reg.removing || !s.bridges()?.contains(reg) {
        return Ok(Publication::Revoked);
    }
    if bridge.error.is_some() {
        return Ok(Publication::Waiting);
    }
    let Some(row) = s.hellos()?.into_iter().find(|r| &r.bridge == id) else {
        return Ok(Publication::Revoked);
    };
    let Some(known) = registry.links().review_hello(reg) else {
        return Ok(Publication::Waiting);
    };
    if facts_match(&known, &row)
        && known.base_url == row.hello.base_url
        && !matches!(&reg.mode, Mode::Url(url) if url.endpoint("") != known.base_url.endpoint(""))
    {
        Ok(Publication::Current)
    } else {
        Ok(Publication::Revoked)
    }
}

fn published(s: &Store, registry: &Registry, id: &BridgeId) -> Result<bool, AgentsError> {
    Ok(matches!(
        publication(s, registry, id)?,
        Publication::Current
    ))
}

// Subscribe before the first job. A publication or revocation racing the
// reply requires a new check, even when the earlier job reported success.
async fn wait_for_publication<'a>(
    mut changes: watch::Receiver<()>,
    probe: impl Fn() -> Write<'a, Publication>,
) -> Result<bool, StoreError> {
    loop {
        match probe().await? {
            Publication::Revoked => return Ok(false),
            Publication::Current if matches!(changes.has_changed(), Ok(false)) => return Ok(true),
            _ => {}
        }
        if changes.changed().await.is_err() {
            return Ok(false);
        }
    }
}

impl Writer {
    fn write<T, F>(&self, job: F) -> Write<'_, T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, &Registry, &Executor, &Changes) -> Result<T, AgentsError>
            + Send
            + 'static,
    {
        let registry = self.registry.clone();
        let executor = self.executor.clone();
        Box::pin(async move {
            self.store
                .call(move |s| Ok(job(s, &registry, &executor, registry.links().changes())))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(|| StoreError::Failed("Review unavailable.".into()))
        })
    }
}

impl ReviewStore for Writer {
    fn config(&self) -> ReviewConfig {
        self.config.clone()
    }

    fn claim_review(
        &self,
        requested: ReviewKey,
        candidate: ReviewCandidate,
    ) -> Write<'_, ReviewClaimed> {
        self.write(move |s, registry, executor, changes| {
            if !published(s, registry, &requested.bridge)? {
                return Err(inconsistent());
            }
            let claim = s.claim_review(&key(&requested), &candidate.settings, |ws| {
                to_core(&candidate.record(ws)).map_err(|_| inconsistent())
            })?;
            Ok(match claim {
                store::ReviewClaimed::Existing(id) => ReviewClaimed::Existing(id),
                store::ReviewClaimed::New(j, saved, effects) => {
                    changes.session(&saved.asks);
                    changes.pins(saved.pins);
                    executor.carry(effects);
                    match s.link_triage_run(&j.claim.key.bridge, &j.claim.trigger, &j.claim.session)
                    {
                        Ok(true) => changes.proposals(),
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(error = %e, "could not link review session to triage");
                        }
                    }
                    ReviewClaimed::New(Box::new(job(*j)?))
                }
            })
        })
    }

    fn prepare_review(&self, claim: ReviewClaim, snapshot: ReviewSnapshot) -> Write<'_, bool> {
        self.write(move |s, registry, _, _| {
            if !published(s, registry, &claim.key.bridge)? {
                return Ok(false);
            }
            s.prepare_review(&flatten(&claim)?, &encode(snapshot, &claim)?)
        })
    }

    fn await_review_publication(&self, claim: ReviewClaim) -> Write<'_, bool> {
        Box::pin(wait_for_publication(
            self.registry.links().review_publication(),
            move || {
                let claim = claim.clone();
                self.write(move |s, registry, _, _| {
                    // Drop evidence here. Admission still requires a new read
                    // after capacity and a guarded begin on the writer.
                    if s.fresh_review(&flatten(&claim)?)?.is_none() {
                        return Ok(Publication::Revoked);
                    }
                    publication(s, registry, &claim.key.bridge)
                })
            },
        ))
    }

    fn fresh_review(&self, claim: ReviewClaim) -> Write<'_, Option<ReviewJob>> {
        self.write(move |s, registry, _, _| {
            if !published(s, registry, &claim.key.bridge)? {
                return Ok(None);
            }
            s.fresh_review(&flatten(&claim)?)?.map(job).transpose()
        })
    }

    fn begin_review(&self, b: ReviewBegin) -> Write<'_, bool> {
        self.write(move |s, registry, _, changes| {
            if !published(s, registry, &b.claim.key.bridge)? {
                return Ok(false);
            }
            let record = record_for(&b.claim, &b.record)?;
            let saved = s.begin_review(&flatten(&b.claim)?, &b.run.0, &record, &b.settings)?;
            if let Some(saved) = saved {
                changes.session(&saved.asks);
                changes.pins(saved.pins);
                return Ok(true);
            }
            Ok(false)
        })
    }

    fn finish_review(&self, mut finish: ReviewFinish) -> Write<'_, bool> {
        self.write(move |s, registry, executor, changes| {
            let claim = flatten(&finish.claim)?;
            let run = finish.run.as_ref().map(|r| r.0.as_str());
            let end = match finish.outcome {
                ReviewOutcome::Failed => store::ReviewEnd::Failed,
                ReviewOutcome::Interrupted => store::ReviewEnd::Interrupted,
                ReviewOutcome::Stopped => store::ReviewEnd::Stopped,
                ReviewOutcome::Uncertain => store::ReviewEnd::Uncertain,
                ReviewOutcome::Complete(cards) if published(s, registry, &claim.key.bridge)? => {
                    let record = record_for(&finish.claim, &finish.record)?;
                    let at = record.ended_at.ok_or_else(inconsistent)?;
                    let check = Payloads::new(registry.links().clone());
                    let result = s.finish_review(
                        &claim,
                        run.ok_or_else(inconsistent)?,
                        &record,
                        &batch(cards),
                        check.as_ref(),
                    )?;
                    // The whole set is already committed. Publish in this writer
                    // job even if the host stopped waiting for the receipt.
                    if let Some(saved) = result.saved {
                        changes.session(&saved.asks);
                        changes.pins(saved.pins);
                    }
                    if result.result == store::ReviewResult::Published {
                        for entry in result.entries {
                            changes.entry(&claim.session, entry);
                        }
                        executor.carry(result.executed);
                        if !result.proposals.is_empty() {
                            changes.proposals();
                        }
                        for id in result.proposals {
                            // A new countdown arms a wake, without a state
                            // transition from an existing public proposal.
                            if s.proposal(&GetProposal { id: id.clone() })
                                .is_ok_and(|p| p.brief.state.name() == StateName::CountingDown)
                            {
                                changes.notice(Queued {
                                    at,
                                    what: NoticeKind::CountdownStarted,
                                    proposal: id,
                                });
                            }
                        }
                    }
                    return Ok(result.cleanup);
                }
                ReviewOutcome::Complete(_) => {
                    finish.record.state = SessionState::Failed {
                        why: Failure::Error {
                            text: "Could not complete this review.".into(),
                        },
                        retry: false,
                    };
                    store::ReviewEnd::Failed
                }
            };
            let record = record_for(&finish.claim, &finish.record)?;
            let result = s.close_review(&claim, run, &record, end)?;
            if let Some(saved) = result.saved {
                changes.session(&saved.asks);
                changes.pins(saved.pins);
            }
            Ok(result.cleanup)
        })
    }

    fn pending_reviews(
        &self,
        after: Option<HostSessionId>,
        limit: usize,
    ) -> Write<'_, Vec<ReviewPending>> {
        self.write(move |s, _, _, _| {
            s.pending_reviews(after.as_ref(), limit)?
                .into_iter()
                .map(pending)
                .collect()
        })
    }

    fn review_cleaned(&self, claim: ReviewClaim) -> Write<'_, ()> {
        self.write(move |s, _, _, _| s.review_cleaned(&flatten(&claim)?))
    }
}

// Preserve the reader's own evidence identities. Core must compare
// them with the claim and the original receipts at commit.
fn batch(review: Review<InlineCard>) -> store::ReviewBatch {
    store::ReviewBatch {
        bridge: review.bridge,
        request: review.request,
        object_read: review.object_read,
        diff_read: review.diff_read,
        change: review.change,
        head: review.head,
        findings: review
            .findings
            .into_iter()
            .map(|c| store::ReviewCard {
                comment: c.comment,
                packet: c.packet,
            })
            .collect(),
        held: review.held,
    }
}

fn record_for(
    claim: &ReviewClaim,
    record: &SessionRecord,
) -> Result<store::SessionRecord, AgentsError> {
    if record.id != claim.binding.session
        || record.claude != claim.claude
        || record.setup.workstream != claim.workstream
        || record.setup.first.kind != TurnKind::Review
    {
        return Err(inconsistent());
    }
    to_core(record).map_err(|_| inconsistent())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn a_waiting_review_only_rechecks_on_a_wake_and_never_accepts_a_racing_revocation() {
        for revoke in [false, true] {
            let (tx, rx) = watch::channel(());
            let checks = Cell::new(0);
            let mut wait = std::pin::pin!(wait_for_publication(rx, || {
                let n = checks.get();
                checks.set(n + 1);
                let result = match n {
                    0 => Publication::Waiting,
                    1 => {
                        // A hello arrives while the writer returns Waiting.
                        tx.send_replace(());
                        Publication::Waiting
                    }
                    2 => {
                        if revoke {
                            tx.send_replace(());
                        }
                        Publication::Current
                    }
                    _ => Publication::Revoked,
                };
                Box::pin(async move { Ok(result) })
            }));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(wait.as_mut().poll(&mut cx).is_pending());
            assert!(wait.as_mut().poll(&mut cx).is_pending());
            assert_eq!(checks.get(), 1);
            tx.send_replace(());
            assert!(
                matches!(wait.as_mut().poll(&mut cx), Poll::Ready(Ok(current)) if current != revoke)
            );
            assert_eq!(checks.get(), if revoke { 4 } else { 3 });
        }
    }

    fn claim() -> ReviewClaim {
        let key = ReviewKey {
            bridge: "gitlab".try_into().unwrap(),
            change: "gitlab:mr:pay/api!118".try_into().unwrap(),
            sequence: 93,
        };
        let binding = Binding {
            bridge: key.bridge.clone(),
            change: key.change.clone(),
            registered_at: "2026-12-17T10:00:00Z".parse().unwrap(),
            mapping: "repo_01JFP000000000000000000001".try_into().unwrap(),
            session: "ses_01JFN000000000000REVIEWER1".try_into().unwrap(),
            repository: [3; 32],
            head: "a".repeat(40).try_into().unwrap(),
            project: "gitlab:project:pay/api".try_into().unwrap(),
        };
        ReviewClaim {
            key,
            binding,
            claude: armageddon_agents::SessionId::random(),
            source: vec![2; 16],
            trigger: "gitlab:note:pay/api!118:41".try_into().unwrap(),
            workstream: Some("ws_01JFW0000000000000000PAY42".try_into().unwrap()),
            object_read: "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q".try_into().unwrap(),
            diff_read: "req_01JFAX7Z9Y8X7W6V5U4T3S2R1R".try_into().unwrap(),
        }
    }

    #[test]
    fn a_mismatched_review_key_cannot_be_normalized_away() {
        let mut c = claim();
        let flat = flatten(&c).unwrap();
        assert_eq!(flat.source, c.source);
        assert_eq!(flat.object_read, c.object_read);
        assert_eq!(flat.diff_read, c.diff_read);
        c.key.change = "gitlab:mr:pay/api!119".try_into().unwrap();
        assert!(flatten(&c).is_err());
        c.binding.change = c.key.change.clone();
        c.key.bridge = "second".try_into().unwrap();
        assert!(flatten(&c).is_err());
    }

    #[test]
    fn checkout_ownership_is_bound_at_both_write_and_recovery() {
        let c = claim();
        let creating = ReviewSnapshot::Creating(
            serde_json::from_value(json!({
                "session":c.binding.session, "owner":[23,54],"generation":vec![9u8;32]
            }))
            .unwrap(),
        );
        let prepared = ReviewSnapshot::Prepared(
            serde_json::from_value(json!({
                "binding":c.binding,"owner":[23,54],"seal":vec![8u8;32]
            }))
            .unwrap(),
        );
        let mut other = c.clone();
        other.binding.session = "ses_01JFN000000000000REVIEWER2".try_into().unwrap();
        for st in [creating, prepared.clone()] {
            assert!(encode(st.clone(), &other).is_err());
            let stored = encode(st, &c).unwrap();
            assert!(decode(stored.clone(), &c).is_ok());
            assert!(decode(stored.clone(), &other).is_err());
            let wrong_phase = match stored {
                store::ReviewSnapshot::Creating(b) => store::ReviewSnapshot::Prepared(b),
                store::ReviewSnapshot::Prepared(b) => store::ReviewSnapshot::Creating(b),
            };
            assert!(decode(wrong_phase, &c).is_err());
        }
        let mut remapped = c.clone();
        remapped.binding.repository = [42; 32];
        assert!(encode(prepared.clone(), &remapped).is_err());
        assert!(decode(encode(prepared, &c).unwrap(), &remapped).is_err());
    }
}
