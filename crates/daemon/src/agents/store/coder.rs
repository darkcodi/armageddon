//! The Coder host's writer over core's store: each [`CoderStore`] method is one core
//! transaction. The claim's binding is kept as the JSON written here and compared whole,
//! and every record read back is checked against the claim it names. No path, model output
//! or storage diagnostic crosses this API.

use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::{
    Role, SessionId as Native,
    git::coder::{Owner, Receipt, Source},
    governor::{Reservation, RunId},
    host::{HostSessionId, StoreError, coder::*},
    playbook::coder::{
        plan::{Binding, Setup},
        result::{Assessment, Review},
    },
};
use armageddon_core::store::{self, AgentsError, Store};
use armageddon_proto::local_api::agents::review::ReviewDirectory;
use serde_json::json;

use crate::{agents::record::to_core, changes::Changes, executor::Executor, store::StoreHandle};

pub(in crate::agents) struct Writer {
    pub store: StoreHandle,
    pub changes: Arc<Changes>,
    pub executor: Arc<Executor>,
}

fn inconsistent() -> AgentsError {
    AgentsError::Conflict("Inconsistent coder record.".into())
}

fn now() -> jiff::Timestamp {
    jiff::Timestamp::now()
}

fn key(k: &Key) -> store::CoderKey {
    store::CoderKey {
        bridge: k.bridge.clone(),
        registration: k.registration,
        pipeline: k.pipeline.clone(),
        change: k.change.clone(),
        generation: k.generation,
    }
}

fn unkey(k: store::CoderKey) -> Key {
    Key {
        bridge: k.bridge,
        registration: k.registration,
        pipeline: k.pipeline,
        change: k.change,
        generation: k.generation,
    }
}

/// The binding names this key's failure. Never repair a mismatched claim.
fn names(key: &Key, b: &Binding) -> bool {
    let c = &b.candidate;
    c.bridge == key.bridge
        && c.registration == key.registration
        && c.pipeline == key.pipeline
        && c.change == key.change
        && b.setup.bridge == key.bridge
}

fn flatten(c: &Claim) -> Result<store::CoderClaim, AgentsError> {
    if !names(&c.key, &c.binding) {
        return Err(inconsistent());
    }
    Ok(store::CoderClaim {
        key: key(&c.key),
        session: c.session().clone(),
        claude: c.native.as_str().to_owned(),
        binding: serde_json::to_string(&c.binding).map_err(|_| inconsistent())?,
    })
}

/// A stored claim, checked: its binding reads back to the same bytes and names its key and
/// its session. Ok(None) when it no longer reads back as written, as after an upgrade that
/// changed its shape. One that reads back but names another key or session is inconsistent.
fn expand(c: store::CoderClaim) -> Result<Option<Claim>, AgentsError> {
    let (Ok(binding), Ok(native)) = (
        serde_json::from_str::<Binding>(&c.binding),
        Native::parse(&c.claude),
    ) else {
        return Ok(None);
    };
    let claim = Claim {
        key: unkey(c.key),
        native,
        binding,
    };
    if claim.session() != &c.session || !names(&claim.key, &claim.binding) {
        return Err(inconsistent());
    }
    if claim.native.as_str() != c.claude
        || serde_json::to_string(&claim.binding).ok().as_deref() != Some(c.binding.as_str())
    {
        return Ok(None);
    }
    Ok(Some(claim))
}

/// A claim for the one key asked: one that doesn't read back fails only that key's call.
fn expand_one(c: store::CoderClaim) -> Result<Claim, AgentsError> {
    expand(c)?.ok_or_else(inconsistent)
}

fn read(r: store::CoderRead, registration: [u8; 16]) -> Read {
    Read {
        bridge: r.bridge,
        registration,
        submitted_at: r.submitted_at,
        received_at: r.received_at,
        call: r.call,
        outcome: r.outcome,
    }
}

fn evidence(f: &store::CoderFacts, key: &Key) -> Result<Evidence, AgentsError> {
    let c = &f.consent;
    Ok(Evidence {
        enabled: c.enabled,
        system: c.system.clone(),
        project: c.project.clone(),
        scope: c.scope.clone(),
        account: c.hello_account.clone(),
        watched_since: c.watched_since,
        registration: c.registration,
        trigger_registration: f
            .trigger_registration
            .as_slice()
            .try_into()
            .map_err(|_| inconsistent())?,
        trigger: f.trigger.clone(),
        change: read(f.change.clone(), key.registration),
        pipeline: read(f.pipeline.clone(), key.registration),
    })
}

/// Today's approved setup for this failure's session.
fn setup(f: &store::CoderFacts, key: &Key, session: &HostSessionId) -> Setup {
    let c = &f.consent;
    Setup {
        opted_in: c.enabled,
        bridge: key.bridge.clone(),
        registration: c.registration,
        account: c.account.clone(),
        project: c.project.clone(),
        selection: c.selection,
        repository: c.repository,
        verified_head: f.head.clone(),
        workstream: f.workstream.clone(),
        session: session.clone(),
        settings_revision: f.settings.0,
        role: f.settings.1.clone(),
    }
}

fn job(claim: Claim, f: &store::CoderFacts) -> Result<Job, AgentsError> {
    let current = setup(f, &claim.key, claim.session());
    Ok(Job {
        source: Source {
            directory: ReviewDirectory::try_from(f.consent.directory.clone())
                .map_err(|_| inconsistent())?,
            current,
        },
        evidence: evidence(f, &claim.key)?,
        claim,
    })
}

fn outcome(o: &Outcome) -> store::CoderOutcome {
    match o {
        Outcome::Unverified(_) => store::CoderOutcome::Unverified,
        Outcome::Failed => store::CoderOutcome::Failed,
        Outcome::Unavailable => store::CoderOutcome::SandboxUnavailable,
        Outcome::Stale => store::CoderOutcome::Stale,
        Outcome::Stopped => store::CoderOutcome::Stopped,
        Outcome::Unsettled => store::CoderOutcome::Unsettled,
        Outcome::UncertainExit => store::CoderOutcome::UncertainExit,
    }
}

fn assessment(a: Assessment) -> serde_json::Value {
    match a {
        Assessment::Edits => json!({"assessment": "edits"}),
        Assessment::NoEdits => json!({"assessment": "no_edits"}),
        Assessment::ClaimedEditsOnly => json!({"assessment": "claimed_edits_only"}),
        Assessment::EditsDespiteUnchanged => json!({"assessment": "edits_despite_unchanged"}),
        Assessment::Blocked { edits } => json!({"assessment": "blocked", "edits": edits}),
        Assessment::NoReport { edits } => json!({"assessment": "no_report", "edits": edits}),
        Assessment::Unavailable => json!({"assessment": "unavailable"}),
    }
}

/// What a fix's unverified review is kept as: the assessment, the editor's report as its
/// own claims, the files as observed, never as the editor described them, and the fix the
/// worker made of them, as agents shaped it (opaque here: its shape is agents').
fn result(r: &Review, fix: Option<&Fix>) -> Result<String, AgentsError> {
    let mut v = assessment(r.assessment());
    if let Ok(report) = r.claim() {
        v["report"] = json!({
            "change": report.reported_change,
            "summary": report.summary,
            "checks": report.reported_checks,
        });
    }
    if let Ok(changes) = r.observed() {
        v["files"] = json!(changes.files());
    }
    if let Some(fix) = fix {
        v["fix"] = serde_json::to_value(fix).map_err(|_| inconsistent())?;
    }
    Ok(v.to_string())
}

/// The fix a result keeps, if any. One that doesn't read back is an inconsistent record.
fn fix_of(result: &str) -> Result<Option<Fix>, AgentsError> {
    let v: serde_json::Value = serde_json::from_str(result).map_err(|_| inconsistent())?;
    v.get("fix")
        .map(|f| serde_json::from_value(f.clone()).map_err(|_| inconsistent()))
        .transpose()
}

/// The snapshot as stored. Ok(None) when its bytes no longer read back, as after an upgrade
/// that changed its shape. One that reads back for another session is inconsistent.
fn snapshot(s: store::CoderSnapshot, c: &Claim) -> Result<Option<Snapshot>, AgentsError> {
    let snapshot = match s {
        store::CoderSnapshot::Creating(b) => {
            let Ok(o) = serde_json::from_slice::<Owner>(&b) else {
                return Ok(None);
            };
            if o.session() != c.session() {
                return Err(inconsistent());
            }
            Snapshot::Creating(o)
        }
        store::CoderSnapshot::Prepared(b) => {
            let Ok(r) = serde_json::from_slice::<Receipt>(&b) else {
                return Ok(None);
            };
            if r.session() != c.session() {
                return Err(inconsistent());
            }
            Snapshot::Prepared(r)
        }
    };
    Ok(Some(snapshot))
}

/// Whether `p` is exactly the push of the recorded fix `r`.
fn is_push_of(r: &Ready, p: &armageddon_proto::local_action::GitPush) -> bool {
    r.commit.sha == p.new
        && r.commit.base == p.base
        && r.remote == p.remote
        && r.branch == p.branch
        && r.author == p.author
        && r.committer == p.committer
        && r.commit.message() == p.message
}

fn encode(s: &Snapshot, c: &Claim) -> Result<store::CoderSnapshot, AgentsError> {
    Ok(match s {
        Snapshot::Creating(o) if o.session() == c.session() => {
            store::CoderSnapshot::Creating(serde_json::to_vec(o).map_err(|_| inconsistent())?)
        }
        Snapshot::Prepared(r) if r.session() == c.session() => {
            store::CoderSnapshot::Prepared(serde_json::to_vec(r).map_err(|_| inconsistent())?)
        }
        _ => return Err(inconsistent()),
    })
}

/// One job's record. A claim, snapshot or checkout directory that no longer reads back leaves
/// the job out, and a fix that no longer reads back reads as none, each with a warning, so a
/// record an upgrade reshaped never stalls every other job. A record that reads back but names
/// another key or session is inconsistent: the store can't be trusted, and the sweep stops.
///
/// A job left out is never cleaned: its checkout stays on disk, and an editor it left running is
/// never reconciled. The warning is its only trace.
fn kept(k: store::CoderKept) -> Result<Option<Kept>, AgentsError> {
    let session = k.claim.session.clone();
    let Some(claim) = expand(k.claim)? else {
        tracing::warn!(%session, "a Coder job's claim doesn't read back: left out");
        return Ok(None);
    };
    let snapshot = match k.snapshot.map(|s| snapshot(s, &claim)).transpose()? {
        Some(None) => {
            tracing::warn!(
                session = %claim.session(),
                "a Coder job's snapshot doesn't read back: left out"
            );
            return Ok(None);
        }
        s => s.flatten(),
    };
    let fix = k
        .result
        .as_deref()
        .map(fix_of)
        .transpose()
        .unwrap_or_else(|_| {
            tracing::warn!(
                session = %claim.session(),
                "a Coder job's fix doesn't read back: read as none"
            );
            None
        });
    let source = match k.directory.map(ReviewDirectory::try_from).transpose() {
        Ok(directory) => directory.map(|directory| Source {
            directory,
            current: claim.binding.setup.clone(),
        }),
        Err(_) => {
            tracing::warn!(
                session = %claim.session(),
                "a Coder job's checkout directory doesn't read back: left out"
            );
            return Ok(None);
        }
    };
    Ok(Some(Kept {
        snapshot,
        phase: match k.phase {
            store::CoderPhase::Open { started } => Phase::Open { started },
            store::CoderPhase::Finished { uncertain } => Phase::Finished { uncertain },
            store::CoderPhase::Cleanup => Phase::Cleanup,
        },
        commit: k.commit,
        fix: fix.flatten().map(Box::new),
        drafted: k.drafted,
        source,
        run: k.run.map(RunId::kept),
        editor: k.editor.map(|e| Editor {
            boot: e.boot,
            pid: e.pid,
            started: e.started,
        }),
        claim,
    }))
}

/// The open failures after generation `after` with no Coder job yet, oldest first, as the
/// host's keys: what the offer loop offers. None while the Coder may not run.
pub(crate) fn unoffered(s: &Store, after: u64, n: usize) -> Result<Vec<Key>, AgentsError> {
    Ok(s.coder_unoffered(after, n)?
        .into_iter()
        .map(unkey)
        .collect())
}

/// What an approved push of a Coder job's fix, or a read of its branch, runs with.
pub(crate) struct PushJob {
    /// The checkout's receipt. None when the job never prepared one, its checkout was cleaned,
    /// or it doesn't read back as this job's: the push can't run.
    pub receipt: Option<Receipt>,
    /// The connected mirror and its setup as the job's record keeps them. None while its coder
    /// project isn't enabled.
    pub source: Option<Source>,
}

/// The job of `session`, as its push and its read need it. Ok(None): no such job, or its
/// record doesn't read back.
pub(crate) fn push_job(
    s: &Store,
    session: &armageddon_proto::local_api::ids::SessionId,
) -> Result<Option<PushJob>, AgentsError> {
    let Some(job) = s.coder_push_job(session)? else {
        return Ok(None);
    };
    // Reshaped by an upgrade or naming another job: either way the push can't run.
    let Ok(Some(claim)) = expand(job.claim) else {
        tracing::warn!(%session, "a pushed Coder job's claim doesn't read back");
        return Ok(None);
    };
    let receipt = match job.receipt {
        Some(b) if !job.cleaned => match serde_json::from_slice::<Receipt>(&b) {
            Ok(r) if r.session() == claim.session() => Some(r),
            _ => {
                tracing::warn!(%session, "a pushed Coder job's receipt doesn't read back");
                None
            }
        },
        _ => None,
    };
    let source = job
        .directory
        .and_then(|d| ReviewDirectory::try_from(d).ok())
        .map(|directory| Source {
            directory,
            current: claim.binding.setup.clone(),
        });
    Ok(Some(PushJob { receipt, source }))
}

impl Writer {
    fn write<T, F>(&self, job: F) -> Write<'_, T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, &Executor, &Changes) -> Result<T, AgentsError> + Send + 'static,
    {
        let changes = self.changes.clone();
        let executor = self.executor.clone();
        Box::pin(async move {
            self.store
                .call(move |s| Ok(job(s, &executor, &changes)))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(|| StoreError::Failed("Coder unavailable.".into()))
        })
    }
}

impl CoderStore for Writer {
    fn existing(&self, k: Key) -> Write<'_, Option<Claim>> {
        self.write(move |s, _, _| s.coder_existing(&key(&k))?.map(expand_one).transpose())
    }

    fn claim(&self, k: Key, native: Native) -> Write<'_, Claimed> {
        self.write(move |s, _, changes| {
            let at = now();
            let session = armageddon_core::ids::session_id(at).map_err(store::StoreError::from)?;
            let claimed = s.claim_coder(&key(&k), &session, native.as_str(), at.into(), |f| {
                let current = setup(f, &k, &session);
                let Some(binding) = evidence(f, &k)?.bind(&k, current, at.into()) else {
                    return Ok(None);
                };
                let claim = Claim {
                    key: k.clone(),
                    native: native.clone(),
                    binding,
                };
                Ok(Some(store::CoderMade {
                    binding: serde_json::to_string(&claim.binding).map_err(|_| inconsistent())?,
                    record: to_core(&claim.record(at.into())).map_err(|_| inconsistent())?,
                }))
            })?;
            Ok(match claimed {
                store::CoderClaimed::Refused => Claimed::Refused,
                store::CoderClaimed::Existing(c) => Claimed::Existing(Box::new(expand_one(c)?)),
                store::CoderClaimed::New {
                    claim,
                    facts,
                    saved,
                } => {
                    changes.session(&saved.asks);
                    changes.pins(saved.pins);
                    Claimed::New(Box::new(job(expand_one(claim)?, &facts)?))
                }
            })
        })
    }

    fn checkpoint(&self, c: Claim, s: Snapshot) -> Write<'_, bool> {
        self.write(move |st, _, _| {
            st.coder_checkpoint(&flatten(&c)?, encode(&s, &c)?, now().into())
        })
    }

    fn fresh(&self, c: Claim) -> Write<'_, Option<Job>> {
        self.write(move |s, _, _| {
            let Some(f) = s.coder_fresh(&flatten(&c)?, now().into())? else {
                return Ok(None);
            };
            job(c, &f).map(Some)
        })
    }

    fn begin(&self, c: Claim, run: RunId) -> Write<'_, Option<Reservation>> {
        self.write(move |s, _, changes| {
            let most = c.binding.setup.role.per_run_micros;
            let Some((r, saved)) =
                s.begin_coder(&flatten(&c)?, run.as_str(), most, now().into())?
            else {
                return Ok(None);
            };
            changes.session(&saved.asks);
            changes.pins(saved.pins);
            Ok(Some(Reservation {
                id: RunId::kept(r.run),
                role: Role::Coder,
                most: r.most,
                at: r.at.into(),
                session: r.session,
            }))
        })
    }

    fn cancel(&self, c: Claim) -> Write<'_, ()> {
        self.write(move |s, _, _| s.cancel_coder(&flatten(&c)?))
    }

    fn finish(&self, f: Finish) -> Write<'_, ()> {
        self.write(move |s, _, changes| {
            let claim = flatten(&f.claim)?;
            let run = f.run.as_ref().map(|r| r.as_str().to_owned());
            let ended = s.finish_coder(
                &claim,
                run.as_deref(),
                now().into(),
                |current, cancelled| {
                    let (o, fix) = f.decided(current, cancelled);
                    let kept = match &o {
                        Outcome::Unverified(review) => Some(result(review, fix.as_ref())),
                        _ => None,
                    };
                    match kept.transpose() {
                        // Why no push will come of it, for the Coder's note: core writes it with
                        // an Unverified end only.
                        Ok(kept) => (outcome(&o), kept, unproposed(&o, fix.as_ref())),
                        // A result that can't be written is no proof: the fix ends failed.
                        Err(_) => (store::CoderOutcome::Failed, None, None),
                    }
                },
            )?;
            if let Some((_, saved)) = ended {
                // A session write marks the workstreams too, the Coder's note on them included.
                changes.session(&saved.asks);
                changes.pins(saved.pins);
            }
            Ok(())
        })
    }

    fn kept(&self, after: Option<HostSessionId>, limit: usize) -> Write<'_, Vec<Kept>> {
        self.write(move |s, _, _| {
            // Rows left out don't count: read on until the page is full or core runs out, so
            // a page of unreadable rows never ends the sweep early.
            let (mut page, mut after) = (Vec::new(), after);
            if limit == 0 {
                return Ok(page);
            }
            loop {
                let rows = s.coder_kept(after.as_ref(), limit)?;
                let more = rows.len() == limit;
                for k in rows {
                    after = Some(k.claim.session.clone());
                    page.extend(kept(k)?);
                    if page.len() == limit {
                        return Ok(page);
                    }
                }
                if !more {
                    return Ok(page);
                }
            }
        })
    }

    fn interrupt(&self, c: Claim) -> Write<'_, bool> {
        self.write(move |s, _, changes| {
            let saved = s.interrupt_coder(&flatten(&c)?, now().into())?;
            if let Some(saved) = &saved {
                changes.session(&saved.asks);
                changes.pins(saved.pins.iter().cloned());
            }
            Ok(saved.is_some())
        })
    }

    fn retire(&self, c: Claim, at: jiff::Timestamp, retain: Duration) -> Write<'_, bool> {
        self.write(move |s, executor, _| {
            let (retired, executed) = s.retire_coder(&flatten(&c)?, at, retain)?;
            executor.carry(executed);
            Ok(retired)
        })
    }

    fn cleaned(&self, c: Claim) -> Write<'_, ()> {
        self.write(move |s, _, _| s.coder_cleaned(&flatten(&c)?))
    }

    fn spawned(&self, c: Claim, run: RunId, e: Editor) -> Write<'_, bool> {
        self.write(move |s, _, _| {
            s.coder_spawned(
                &flatten(&c)?,
                run.as_str(),
                store::CoderEditor {
                    boot: e.boot,
                    pid: e.pid,
                    started: e.started,
                },
            )
        })
    }

    fn settle(&self, c: Claim, run: Option<RunId>) -> Write<'_, bool> {
        self.write(move |s, _, changes| {
            let settled =
                s.settle_coder(&flatten(&c)?, run.as_ref().map(RunId::as_str), now().into())?;
            if let Some(Some(saved)) = &settled {
                changes.session(&saved.asks);
                changes.pins(saved.pins.iter().cloned());
            }
            Ok(settled.is_some())
        })
    }

    fn propose_push(&self, c: Claim, d: Draft) -> Write<'_, Proposed> {
        self.write(move |s, executor, changes| {
            let draft = store::CoderDraft {
                payload: d.payload,
                push: d.push,
                packet: d.packet,
                pipeline: d.pipeline,
                evidence_at: d.evidence_at,
            };
            let check = |result: &str| match fix_of(result) {
                Ok(Some(Fix::Ready(r))) if is_push_of(&r, &draft.payload) => store::CoderFix::Ready,
                Ok(Some(Fix::Ready(_))) => store::CoderFix::Differs,
                _ => store::CoderFix::Unready,
            };
            let (proposed, executed) = s.propose_coder_push(&flatten(&c)?, &draft, check, now())?;
            if matches!(proposed, store::CoderProposed::Card(_)) {
                changes.proposals();
            }
            // A card, or a refusal's note by the Coder, is on the workstream.
            if !matches!(proposed, store::CoderProposed::Gone) {
                changes.workstreams();
            }
            executor.carry(executed);
            Ok(match proposed {
                store::CoderProposed::Card(id) => Proposed::Card(id),
                store::CoderProposed::Refused(words) => Proposed::Refused(words),
                store::CoderProposed::Gone => Proposed::Gone,
            })
        })
    }

    fn refuse_draft(&self, c: Claim, why: String) -> Write<'_, Proposed> {
        self.write(move |s, _, changes| {
            let refused = s.refuse_coder_draft(&flatten(&c)?, &why, now())?;
            if matches!(refused, store::CoderProposed::Refused(_)) {
                changes.workstreams();
            }
            Ok(match refused {
                store::CoderProposed::Card(id) => Proposed::Card(id),
                store::CoderProposed::Refused(words) => Proposed::Refused(words),
                store::CoderProposed::Gone => Proposed::Gone,
            })
        })
    }
}

#[cfg(test)]
mod tests;
