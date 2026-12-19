//! One scan of one scope over one window (SPEC §11).
//!
//! Every event of an MR bumps its `updated_at`, so the MRs updated at or after the window's
//! start hold every MR event in the window. A pipeline that finishes does not, so the
//! pipelines of the person's own MRs are read apart.

use std::collections::HashSet;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Window};

use crate::bridge::{MINE, PROJECT_PREFIX, REVIEWS, Session};
use crate::client::{self, MR_PIPELINES, MrFilter};
use crate::events::{self, Found, MrView, Origin};
use crate::model::MergeRequest;

const MAX_MESSAGE: usize = 200;

/// What a scan found, what it could not read, and the error that stopped it, if one did.
#[derive(Debug)]
pub struct ScanResult {
    pub found: Found,
    pub missed: Vec<String>,
    pub stopped: Option<client::Error>,
}

impl ScanResult {
    /// The truth about the window (SPEC §11.2).
    pub fn into_scanned(self) -> Scanned {
        let ScanResult {
            found,
            mut missed,
            stopped,
        } = self;
        missed.extend(found.problems);
        let events = found.events;
        if let Some(error) = stopped {
            let code = match error {
                client::Error::Unauthorized => ErrorCode::Unauthorized,
                client::Error::RateLimited { .. } => ErrorCode::RateLimited,
                _ => ErrorCode::UpstreamError,
            };
            let message = short(error.to_string());
            return if events.is_empty() {
                Scanned::failed(code, message)
            } else {
                Scanned::partial(events, code, message)
            };
        }
        match missed.as_slice() {
            [] => Scanned::complete(events),
            [only] => Scanned::partial(events, ErrorCode::UpstreamError, short(only.clone())),
            [first, rest @ ..] => Scanned::partial(
                events,
                ErrorCode::UpstreamError,
                short(format!("{first} (and {} more)", rest.len())),
            ),
        }
    }
}

pub async fn scan(session: &Session, scope: &str, window: Window) -> ScanResult {
    let me = session.me.id;
    let filter = match scope {
        MINE => MrFilter::Author(me),
        REVIEWS => MrFilter::Reviewer(me),
        other => match other.strip_prefix(PROJECT_PREFIX) {
            Some(project) => MrFilter::Project(project),
            None => {
                return ScanResult {
                    found: Found::default(),
                    missed: vec![format!("{other} is not a scope of this bridge")],
                    stopped: None,
                };
            }
        },
    };
    let mut run = Run {
        session,
        scope,
        window,
        found: Found::default(),
        missed: Vec::new(),
    };
    let stopped = run.merge_requests(filter).await.err();
    ScanResult {
        found: run.found,
        missed: run.missed,
        stopped,
    }
}

struct Run<'a> {
    session: &'a Session,
    scope: &'a str,
    window: Window,
    found: Found,
    missed: Vec<String>,
}

impl Run<'_> {
    async fn merge_requests(&mut self, filter: MrFilter<'_>) -> Result<(), client::Error> {
        let gitlab = &self.session.gitlab;
        let changed = gitlab
            .merge_requests(filter, Some(self.window.from()), false)
            .await?;
        if !changed.complete {
            self.missed.push(format!(
                "more than {} merge requests changed in the window",
                changed.items.len()
            ));
        }
        for mr in &changed.items {
            self.merge_request(mr).await?;
        }
        if self.scope == MINE {
            self.pipelines(&changed.items).await?;
        }
        Ok(())
    }

    async fn merge_request(&mut self, mr: &MergeRequest) -> Result<(), client::Error> {
        let gitlab = &self.session.gitlab;
        let Some(view) = MrView::new(mr, &self.session.me, Origin::Scope(self.scope)) else {
            self.missed
                .push(format!("MR {} has no project path", mr.web_url));
            return Ok(());
        };
        events::mr_events(&view, self.window, &mut self.found);
        let what = format!("{}!{}", view.path, mr.iid);
        match gitlab.discussions(mr.project_id, mr.iid).await {
            Ok(discussions) => {
                if !discussions.complete {
                    self.missed
                        .push(format!("{what} has too many threads to read"));
                }
                events::discussion_events(&view, &discussions.items, self.window, &mut self.found);
            }
            Err(e) => self.soft(e, &what)?,
        }
        match gitlab.versions(mr.project_id, mr.iid).await {
            Ok(versions) if versions.complete => {
                events::version_events(&view, &versions.items, self.window, &mut self.found);
            }
            Ok(_) => self
                .missed
                .push(format!("{what} has too many pushes to read")),
            Err(e) => self.soft(e, &what)?,
        }
        Ok(())
    }

    /// The pipelines that finished in the window, of the person's open MRs and of their MRs
    /// that changed in it.
    async fn pipelines(&mut self, changed: &[MergeRequest]) -> Result<(), client::Error> {
        let gitlab = &self.session.gitlab;
        let open = gitlab
            .merge_requests(MrFilter::Author(self.session.me.id), None, true)
            .await?;
        if !open.complete {
            self.missed.push(format!(
                "more than {} open merge requests",
                open.items.len()
            ));
        }
        let mut seen = HashSet::new();
        for mr in open.items.iter().chain(changed) {
            if seen.insert((mr.project_id, mr.iid)) {
                self.mr_pipelines(mr).await?;
            }
        }
        Ok(())
    }

    async fn mr_pipelines(&mut self, mr: &MergeRequest) -> Result<(), client::Error> {
        let gitlab = &self.session.gitlab;
        let Some(view) = MrView::new(mr, &self.session.me, Origin::Scope(self.scope)) else {
            return Ok(());
        };
        let what = format!("{}!{}", view.path, mr.iid);
        let pipelines = match gitlab.mr_pipelines(mr.project_id, mr.iid).await {
            Ok(pipelines) => pipelines,
            Err(e) => return self.soft(e, &what),
        };
        let from = self.window.from();
        let recent: Vec<_> = pipelines
            .iter()
            .filter(|p| events::time(&p.updated_at).is_some_and(|t| t >= from))
            .collect();
        if pipelines.len() >= MR_PIPELINES && recent.len() == pipelines.len() {
            self.missed
                .push(format!("{what} has too many new pipelines"));
        }
        for summary in recent {
            if !matches!(summary.status.as_str(), "failed" | "success") {
                continue;
            }
            let pipeline = match gitlab.pipeline(mr.project_id.into(), summary.id).await {
                Ok(pipeline) => pipeline,
                Err(e) => {
                    self.soft(e, &what)?;
                    continue;
                }
            };
            let Some(finished) = pipeline.finished_at.as_deref().and_then(events::time) else {
                continue;
            };
            if !self.window.contains(finished) {
                continue;
            }
            let mut jobs = Vec::new();
            if pipeline.status == "failed" {
                match gitlab.failed_jobs(mr.project_id.into(), pipeline.id).await {
                    Ok(failed) => {
                        if !failed.complete {
                            self.missed
                                .push(format!("pipeline {} has too many failed jobs", pipeline.id));
                        }
                        jobs = failed.items.into_iter().map(|j| j.name).collect();
                        jobs.sort();
                        jobs.dedup();
                    }
                    Err(e) => {
                        self.soft(e, &what)?;
                        continue;
                    }
                }
            }
            events::pipeline_event(&view, &pipeline, &jobs, finished, &mut self.found);
        }
        Ok(())
    }

    /// An error on one MR leaves the rest of the scan to do. One that every call would get
    /// stops it.
    fn soft(&mut self, error: client::Error, what: &str) -> Result<(), client::Error> {
        match error {
            client::Error::Status { .. } | client::Error::Decode { .. } => {
                self.missed.push(format!("{what}: {error}"));
                Ok(())
            }
            other => Err(other),
        }
    }
}

fn short(text: String) -> String {
    if text.chars().count() <= MAX_MESSAGE {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}
