//! Private review after a Coder exits. The driver owns the checkout until it
//! confirms exit, even if the host drops its end. A report is always a claim.
//! Only the parked files determine whether any changes were observed.

use std::path::Path;

use armageddon_proto::text::is_escaped;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::plan::{Binding, Change, Prepared, Report};
use crate::{
    git::coder::{
        self, Lease, Parked, Receipt, Source,
        changes::Changes,
        commit::{Commit, Identity, Preview},
    },
    governor::RunId,
    prompt::Built,
};
use std::borrow::Cow;

/// Fresh writer facts for the reserved Coder run. The host owns admission,
/// settlement and the final transaction checking these facts again.
#[derive(Clone, Copy)]
pub struct Current<'a> {
    pub root: &'a Path,
    pub git: &'a Path,
    pub source: &'a Source,
    pub binding: &'a Binding,
    pub receipt: &'a Receipt,
    pub run: &'a RunId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The Coder run or its approved checkout has changed.")]
    Authority,
    #[error("The editor's exit has not been confirmed.")]
    Unconfirmed,
    #[error("The local changes could not be checked again.")]
    Unavailable,
    #[error("The local changes differ from the reviewed changes.")]
    Changed,
    #[error("Only reported and observed edits can be committed.")]
    NoEdits,
    #[error("This fix changes a file Git LFS keeps, which can't be pushed from here.")]
    Lfs,
}

impl Current<'_> {
    // The receipt includes the private generation, original seal, directory
    // identities and lock token. Keep only a digest beyond the checkout.
    fn authority(self) -> Result<[u8; 32], Error> {
        let run = self.run.as_str();
        if !self.git.is_absolute()
            || run.is_empty()
            || run.len() > 128
            || !run
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Authority);
        }
        let binding = self
            .source
            .identity(self.binding)
            .map_err(|_| Error::Authority)?;
        let receipt = serde_json::to_vec(self.receipt).map_err(|_| Error::Authority)?;
        let mut hash = Sha256::new();
        hash.update(b"armageddon/coder/authority/v1\0");
        hash.update(binding);
        hash.update((run.len() as u64).to_be_bytes());
        hash.update(run.as_bytes());
        hash.update((receipt.len() as u64).to_be_bytes());
        hash.update(receipt);
        Ok(hash.finalize().into())
    }

    async fn capture(self, parked: &Parked) -> Result<Changes, coder::Error> {
        self.receipt
            .changes(self.root, self.git, self.source, self.binding, parked)
            .await
    }
}

/// Owned by the driver, never by a caller waiting for the result. Keep
/// this with the child guard through Stop, cancellation and process reap.
/// An uncertain exit requires the writer to retain the outstanding receipt.
pub struct Editor {
    authority: [u8; 32],
    prepared: Prepared,
    lease: Lease,
    end: oneshot::Sender<Exited>,
}

/// The host's one-use receiver. Dropping this cannot release the editor.
pub struct Run {
    authority: [u8; 32],
    end: oneshot::Receiver<Exited>,
}

/// On a blocking worker before launch. No lease can be paired with a
/// different prompt binding, run or generation.
pub fn bind(
    prepared: Prepared,
    lease: Lease,
    current: Current<'_>,
) -> Result<(Run, Editor), Error> {
    let authority = current.authority()?;
    if prepared.binding() != current.binding
        || lease.run().0 != format!("{}/{}", current.binding.setup.session, current.run.as_str())
    {
        return Err(Error::Authority);
    }
    current
        .receipt
        .recheck(current.root, current.source, current.binding, &lease)
        .map_err(|_| Error::Authority)?;
    let (send, end) = oneshot::channel();
    Ok((
        Run { authority, end },
        Editor {
            authority,
            prepared,
            lease,
            end: send,
        },
    ))
}

/// Only a single complete result from a successful exit can supply a report.
pub enum Exit<'a> {
    Completed(&'a [u8]),
    Missing,
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoReport {
    Missing,
    Invalid,
    Stopped,
    Failed,
}

struct Exited {
    parked: Parked,
    claim: Result<Report, NoReport>,
}

impl Editor {
    pub(super) fn recheck(&self, current: Current<'_>) -> Result<(), Error> {
        if current.authority()? != self.authority {
            return Err(Error::Authority);
        }
        current
            .receipt
            .recheck(current.root, current.source, current.binding, &self.lease)
            .map_err(|_| Error::Authority)
    }

    pub fn prompt(&self) -> &Built {
        self.prepared.prompt()
    }
    pub fn cwd(&self) -> &Path {
        self.lease.cwd()
    }

    /// Call only after the complete editor group has exited. Transfer the
    /// same lock directly, without a window for a new editor to acquire it.
    pub fn exited(self, exit: Exit<'_>) {
        let claim = match exit {
            Exit::Completed(bytes) => self.prepared.finish(bytes).map_err(|_| NoReport::Invalid),
            Exit::Missing => Err(NoReport::Missing),
            Exit::Failed => Err(NoReport::Failed),
            Exit::Stopped => Err(NoReport::Stopped),
        };
        let _ = self.end.send(Exited {
            parked: self.lease.park(),
            claim,
        });
    }
}

/// A match only concerns whether local edits exist. No outcome verifies a
/// fix, a reported check or a remote pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assessment {
    Edits,
    NoEdits,
    ClaimedEditsOnly,
    EditsDespiteUnchanged,
    Blocked { edits: bool },
    NoReport { edits: bool },
    Unavailable,
}

pub struct Review {
    claim: Result<Report, NoReport>,
    observed: Result<(Changes, Proof), coder::Error>,
}

impl Review {
    /// A review with no report and nothing observed, for tests of what holds a review.
    #[cfg(any(test, feature = "fake"))]
    pub fn empty() -> Self {
        Self {
            claim: Err(NoReport::Missing),
            observed: Err(coder::Error::Directory),
        }
    }

    /// Coverage is always NoChecksReported or PartialUnverified. Never
    /// parse the summary to infer changes, check results or authority.
    pub fn claim(&self) -> Result<&Report, NoReport> {
        self.claim.as_ref().map_err(|e| *e)
    }
    pub fn observed(&self) -> Result<&Changes, coder::Error> {
        self.observed
            .as_ref()
            .map(|(changes, _)| changes)
            .map_err(|e| *e)
    }
    pub fn proof(&self) -> Option<&Proof> {
        self.observed.as_ref().ok().map(|(_, proof)| proof)
    }
    pub fn assessment(&self) -> Assessment {
        let Ok(changes) = self.observed() else {
            return Assessment::Unavailable;
        };
        let edits = !changes.files().is_empty();
        match (self.claim().map(|r| r.reported_change), edits) {
            (Ok(Change::Changed), true) => Assessment::Edits,
            (Ok(Change::Changed), false) => Assessment::ClaimedEditsOnly,
            (Ok(Change::Unchanged), true) => Assessment::EditsDespiteUnchanged,
            (Ok(Change::Unchanged), false) => Assessment::NoEdits,
            (Ok(Change::Blocked), _) => Assessment::Blocked { edits },
            (Err(_), _) => Assessment::NoReport { edits },
        }
    }
}

impl Run {
    /// After the driver has returned. Never wait for a missing callback.
    /// The bounded capture worker holds the same lock even if cancelled.
    pub async fn finish(mut self, current: Current<'_>) -> Result<Review, Error> {
        let exit = self.end.try_recv().map_err(|_| Error::Unconfirmed)?;
        if current.authority()? != self.authority {
            return Err(Error::Authority);
        }
        let observed = match current.capture(&exit.parked).await {
            Ok(changes) => {
                let proof = Proof::new(self.authority, &changes);
                Ok((changes, proof))
            }
            Err(coder::Error::Binding) => return Err(Error::Authority),
            Err(error) => Err(error),
        };
        Ok(Review {
            claim: exit.claim,
            observed,
        })
    }
}

/// Private writer receipt for comparing observations only. It carries no
/// file selection, prompt, report, permission or authority to publish.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    authority: [u8; 32],
    observation: [u8; 32],
}

impl Proof {
    fn new(authority: [u8; 32], changes: &Changes) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"armageddon/coder/observation/v1\0");
        hash.update(authority);
        hash.update(changes.identity());
        Self {
            authority,
            observation: hash.finalize().into(),
        }
    }

    /// Under the same exclusive parked lease the writer will keep through
    /// its own fresh authority checks. This never selects even one file.
    pub async fn recheck(&self, current: Current<'_>, parked: &Parked) -> Result<(), Error> {
        if current.authority()? != self.authority {
            return Err(Error::Authority);
        }
        let changes = current.capture(parked).await.map_err(|e| match e {
            coder::Error::Binding => Error::Authority,
            _ => Error::Unavailable,
        })?;
        if Self::new(self.authority, &changes).observation != self.observation {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

/// The commit message: a subject from trusted facts only, then the failed
/// jobs, the Coder's own words labelled as its report, and its checks
/// marked as not verified. The summary was already checked against `mask`.
pub fn message(report: &Report, mask: fn(&str) -> Cow<'_, str>) -> String {
    let candidate = &report.binding.candidate;
    let change = candidate
        .change
        .as_str()
        .rsplit_once('!')
        .map(|(_, iid)| iid)
        .filter(|iid| !iid.is_empty() && iid.len() <= 12 && iid.bytes().all(|b| b.is_ascii_digit()))
        .map_or_else(|| "the merge request".to_owned(), |iid| format!("!{iid}"));
    let mut text = format!("Fix the failed pipeline for {change}\n\n");
    let jobs = candidate
        .failed_jobs
        .iter()
        .map(|job| mask(job))
        .filter(|job| !job.is_empty() && job.chars().count() <= 64 && !job.chars().any(is_escaped))
        .take(8)
        .collect::<Vec<_>>();
    if !jobs.is_empty() {
        text.push_str(&format!("Failed jobs: {}\n", jobs.join(", ")));
    }
    text.push_str(&format!("Coder's report: {}\n", report.summary));
    let checks = report
        .reported_checks
        .iter()
        .filter_map(|c| {
            let kind = serde_json::to_value(c.kind).ok()?;
            let outcome = serde_json::to_value(c.outcome).ok()?;
            Some(format!("{} {}", kind.as_str()?, outcome.as_str()?))
        })
        .collect::<Vec<_>>();
    if checks.is_empty() {
        text.push_str("No checks reported.\n");
    } else {
        text.push_str(&format!(
            "Checks reported, not verified: {}.\n",
            checks.join(", ")
        ));
    }
    text
}

impl Review {
    /// Only Assessment::Edits. Under the same parked lease, commit exactly
    /// the reviewed files: the observation must be unchanged before and
    /// after. None when only ignored additions remain. Never a permission
    /// to push or open anything.
    pub async fn commit(
        &self,
        current: Current<'_>,
        parked: &Parked,
        identity: &Identity,
        at: i64,
        mask: fn(&str) -> Cow<'_, str>,
    ) -> Result<Option<(Commit, Preview)>, Error> {
        if self.assessment() != Assessment::Edits {
            return Err(Error::NoEdits);
        }
        let (Ok(report), Some(proof), Ok(changes)) = (self.claim(), self.proof(), self.observed())
        else {
            return Err(Error::NoEdits);
        };
        if current.authority()? != proof.authority || &report.binding != current.binding {
            return Err(Error::Authority);
        }
        current
            .receipt
            .commit(
                current.root,
                current.git,
                current.source,
                current.binding,
                parked,
                changes.identity(),
                identity,
                at,
                &message(report, mask),
            )
            .await
            .map_err(|e| match e {
                coder::Error::Binding => Error::Authority,
                coder::Error::Changed => Error::Changed,
                coder::Error::Lfs => Error::Lfs,
                _ => Error::Unavailable,
            })
    }
}
