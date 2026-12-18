//! Offline selection for one failed GitLab pipeline and the person's open MR.
//! The writer supplies a confirmed GitLab watch and the original checked reads.
//! Agreement at an observed head cannot establish that this is the latest
//! pipeline, authorize a run or establish authority over a repository.

pub mod draft;
pub mod driver;
pub mod gate;
pub mod plan;
pub mod result;

use armageddon_proto::{
    BranchName, BridgeId, CommitSha, EventId, FieldString, FieldValue, Fields, OpaqueId, Ref,
    RequestCall, RequestId, RequestOutcome, ScopeId, StandardEventKind, StandardRequestKind,
    System, Timestamp,
    events::ChangeState,
    hello::Account,
    local_api::{agents::review::contains_merge_request, events::FoundEvent},
    requests::{ObjectResult, RequestStatus},
    text::is_escaped,
};

const MAX_READ: usize = 64 * 1024;
const MAX_JOBS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The failed pipeline and merge request do not match this watch.")]
    Evidence,
    #[error("The checked objects are incomplete or out of date.")]
    Read,
    #[error("The pipeline evidence exceeds its limit.")]
    Limit,
}

/// The current registration and exact project selected by the caller.
/// The GitLab system name may be bridge-specific (SPEC §6.1).
#[derive(Clone, Copy)]
pub struct Watch<'a> {
    pub bridge: &'a BridgeId,
    pub registration: &'a [u8; 16],
    pub enabled: bool,
    pub system: &'a System,
    pub account: Option<&'a Account>,
    pub project: &'a Ref,
    pub scope: &'a ScopeId,
    pub watched_since: Timestamp,
}

pub struct Trigger<'a> {
    pub registration: &'a [u8],
    pub row: &'a FoundEvent,
}

/// A single stored object request and its first accepted receipt. The
/// transport deadline applies to receipt, even if selection runs later.
pub struct Read<'a> {
    pub bridge: &'a BridgeId,
    pub registration: &'a [u8],
    pub submitted_at: Timestamp,
    pub received_at: Timestamp,
    pub call: &'a RequestCall,
    pub outcome: &'a RequestOutcome,
}

/// Only observed identities and matching facts. No narrative or launch inputs.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Candidate {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub project: Ref,
    pub scope: ScopeId,
    pub account: OpaqueId,
    pub author: String,
    pub event: EventId,
    pub revision: u32,
    pub revised_at: Timestamp,
    pub pipeline: Ref,
    pub change: Ref,
    pub pipeline_read: RequestId,
    pub change_read: RequestId,
    pub head: CommitSha,
    pub source: BranchName,
    pub target: BranchName,
    pub failed_jobs: Vec<String>,
}

impl Read<'_> {
    fn checked(
        &self,
        watch: Watch<'_>,
        subject: &Ref,
        since: Timestamp,
        now: Timestamp,
    ) -> Result<Fields, Error> {
        let call = self.call;
        let receipt = self.outcome;
        if self.bridge != watch.bridge
            || self.registration != watch.registration
            || call.kind.standard() != Some(StandardRequestKind::Object)
            || call.params.len() != 1
            || call.params.get("ref").and_then(|r| r.as_str()) != Some(subject.as_str())
            || call.request_id != receipt.request_id
            || receipt.status != RequestStatus::Completed
            || receipt.error.is_some()
            || receipt.events != 0
            || self.submitted_at < since
            || receipt.at < self.submitted_at
            || receipt.at > self.received_at
            || self.received_at > now
            || self.received_at >= call.deadline
        {
            return Err(Error::Read);
        }
        let value = receipt.result.as_ref().ok_or(Error::Read)?;
        if !value.is_object() {
            return Err(Error::Read);
        }
        let mut buf = vec![0; MAX_READ];
        let mut room = buf.as_mut_slice();
        serde_json::to_writer(&mut room, value).map_err(|_| Error::Limit)?;
        let used = MAX_READ - room.len();
        let object: ObjectResult = serde_json::from_slice(&buf[..used]).map_err(|_| Error::Read)?;
        if &object.r#ref != subject {
            return Err(Error::Read);
        }
        Ok(object.fields)
    }
}

fn clean(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.chars().any(is_escaped)
}

fn agrees(fields: &Fields, key: &str, expected: &str) -> bool {
    fields
        .get(key)
        .is_none_or(|v| matches!(v, FieldValue::String(s) if s.as_str() == expected))
}

// Only simple short branch names, never qualified refs, revisions or options.
fn branch(s: &str) -> Result<BranchName, Error> {
    if !s
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c))
        || s.starts_with(['-', '/'])
        || s.starts_with("refs/")
        || matches!(
            s,
            "HEAD" | "AUTO_MERGE" | "MERGE_AUTOSTASH" | "BISECT_EXPECTED_REV"
        )
        || s.ends_with("_HEAD")
        || s.contains("..")
        || s.split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with('.') || p.ends_with(".lock"))
        || (matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(Error::Evidence);
    }
    s.try_into().map_err(|_| Error::Evidence)
}

fn jobs(fields: &Fields) -> Result<Vec<&str>, Error> {
    let Some(FieldValue::List(list)) = fields.get("failed_jobs") else {
        return Err(Error::Evidence);
    };
    if list.len() > MAX_JOBS {
        return Err(Error::Limit);
    }
    let mut names: Vec<_> = list.iter().map(|s| s.as_str()).collect();
    names.sort_unstable();
    if names.is_empty() || names.iter().any(|s| !clean(s)) || names.windows(2).any(|p| p[0] == p[1])
    {
        return Err(Error::Evidence);
    }
    Ok(names)
}

fn pipeline_in(project: &Ref, pipeline: &Ref) -> bool {
    pipeline.system() == project.system()
        && pipeline.ref_type() == "pipeline"
        && pipeline.key().split_once('#').is_some_and(|(name, id)| {
            name == project.key()
                && !id.is_empty()
                && !id.starts_with('0')
                && id.bytes().all(|c| c.is_ascii_digit())
        })
}

impl Trigger<'_> {
    fn change(&self, watch: Watch<'_>, now: Timestamp) -> Result<&Ref, Error> {
        let row = self.row;
        let event = &row.event;
        let [change] = &event.refs[..] else {
            return Err(Error::Evidence);
        };
        if !watch.enabled
            || self.registration != watch.registration
            || &row.bridge != watch.bridge
            || watch.system.as_str() != watch.project.system()
            || watch.scope.as_str().strip_prefix("project:") != Some(watch.project.key())
            || event.scope.as_ref() != Some(watch.scope)
            || event
                .location
                .as_ref()
                .and_then(|l| l.r#ref.as_ref())
                .is_some_and(|r| r != watch.project)
            || row.revision == 0
            || row.received_at > row.revised_at
            || row.revised_at > now
            || row.observed_at > now
            || event.occurred_at < watch.watched_since
            || event.occurred_at > row.observed_at
            || event.observed_at.is_some_and(|t| t != row.observed_at)
            || event
                .edited_at
                .is_some_and(|t| t < event.occurred_at || t > row.revised_at)
            || event.deleted
            || event.truncated
            || event.request_id.is_some()
            || event.kind.standard() != Some(StandardEventKind::PipelineFailed)
            || event.id.system() != watch.system.as_str()
            || (event.id.ref_type() == "pipeline" && event.id != event.subject)
            || !pipeline_in(watch.project, &event.subject)
            || !contains_merge_request(watch.project, change)
        {
            return Err(Error::Evidence);
        }
        Ok(change)
    }
}

pub fn select(
    watch: Watch<'_>,
    trigger: Trigger<'_>,
    change: Read<'_>,
    pipeline: Read<'_>,
    as_of: Timestamp,
) -> Result<Candidate, Error> {
    let mr = trigger.change(watch, as_of)?;
    let row = trigger.row;
    let event = &row.event;
    let account = watch.account.ok_or(Error::Evidence)?;
    let author = account
        .name
        .as_deref()
        .filter(|s| clean(s) && !s.contains(char::is_whitespace))
        .ok_or(Error::Evidence)?;
    if change.call.request_id == pipeline.call.request_id {
        return Err(Error::Read);
    }
    // A repeated observation can advance without changing the revision.
    let since = row.revised_at.max(row.observed_at);
    let object = change.checked(watch, mr, since, as_of)?;
    let build = pipeline.checked(watch, &event.subject, since, as_of)?;
    let names = jobs(&event.fields)?;
    if jobs(&object)? != names || jobs(&build)? != names {
        return Err(Error::Evidence);
    }
    let fields = object.change().map_err(|_| Error::Evidence)?;
    let failed = build.pipeline().map_err(|_| Error::Evidence)?;
    let seen = event.fields.pipeline().map_err(|_| Error::Evidence)?;
    let head = fields.head_sha.as_ref().ok_or(Error::Evidence)?.as_str();
    let source = fields
        .source_branch
        .as_ref()
        .ok_or(Error::Evidence)?
        .as_str();
    let target = fields
        .target_branch
        .as_ref()
        .ok_or(Error::Evidence)?
        .as_str();
    if fields.state != Some(ChangeState::Opened)
        || fields.author.as_ref().map(FieldString::as_str) != Some(author)
        || !agrees(&object, "author_id", account.id.as_str())
        || fields.pipeline_status.as_ref().map(FieldString::as_str) != Some("failed")
        || failed.status.as_ref().map(FieldString::as_str) != Some("failed")
        || seen.status.as_ref().map(FieldString::as_str) != Some("failed")
        || !matches!(head.len(), 40 | 64)
        || head.bytes().all(|c| c == b'0')
        || head.bytes().any(|c| c.is_ascii_uppercase())
        || failed.sha.as_ref().map(FieldString::as_str) != Some(head)
        || failed.r#ref.as_ref().map(FieldString::as_str) != Some(source)
        || source == target
    {
        return Err(Error::Evidence);
    }
    for (key, expected) in [
        ("sha", head),
        ("ref", source),
        ("head_sha", head),
        ("source_branch", source),
        ("target_branch", target),
        ("author", author),
        ("author_id", account.id.as_str()),
        ("pipeline_status", "failed"),
    ] {
        if !agrees(&event.fields, key, expected) {
            return Err(Error::Evidence);
        }
    }
    Ok(Candidate {
        bridge: watch.bridge.clone(),
        registration: *watch.registration,
        project: watch.project.clone(),
        scope: watch.scope.clone(),
        account: account.id.clone(),
        author: author.to_owned(),
        event: event.id.clone(),
        revision: row.revision,
        revised_at: row.revised_at,
        pipeline: event.subject.clone(),
        change: mr.clone(),
        pipeline_read: pipeline.call.request_id.clone(),
        change_read: change.call.request_id.clone(),
        head: head.try_into().map_err(|_| Error::Evidence)?,
        source: branch(source)?,
        target: branch(target)?,
        failed_jobs: names.into_iter().map(str::to_owned).collect(),
    })
}
