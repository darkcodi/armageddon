use super::*;
use crate::schedule::{LIMIT, Pending, deadline};

pub(super) fn text(input: &str, max: usize) -> Result<String, String> {
    if input.trim().is_empty() || input.len() > max || input.contains('\0') {
        return Err(format!("Enter text between 1 and {max} bytes."));
    }
    Ok(input.to_owned())
}
pub(super) fn current(valid: bool) -> Result<(), String> {
    valid
        .then_some(())
        .ok_or_else(|| "This item has changed. Review its latest version.".into())
}
impl State {
    pub(super) fn id(&mut self) -> Id {
        self.next += 1;
        self.next
    }
    pub(super) fn active(&self, id: Id) -> bool {
        id == 0 || self.stream(id).is_some_and(|s| !s.archived)
    }
    pub(super) fn message(
        &mut self,
        stream: Id,
        author: &str,
        body: String,
        events: Vec<Id>,
        proposal: Option<Id>,
    ) {
        let id = self.id();
        self.messages.push(Message {
            id,
            stream,
            at: now(),
            author: author.into(),
            text: body,
            events,
            proposal,
        })
    }
    pub(super) fn queue(
        &mut self,
        stream: Id,
        role: &str,
        prompt: String,
        events: Vec<Id>,
    ) -> &mut Task {
        let id = self.id();
        self.tasks.push_mut(Task {
            id,
            parent: None,
            log_wake: false,
            recheck: vec![],
            stream,
            role: role.into(),
            label: String::new(),
            capability: SubagentCapability::ReadOnly,
            prompt,
            events,
            at: now(),
            status: "Queued".into(),
            result: String::new(),
        })
    }
    pub(super) fn propose(&mut self, mut p: Proposal) -> Id {
        let id = self.id();
        p.id = id;
        p.at = now();
        p.revision = 1;
        self.message(
            p.stream,
            "Proposal",
            String::new(),
            p.events.clone(),
            Some(id),
        );
        self.proposals.push(p);
        id
    }
    fn create(&mut self, name: &str) -> Result<Id, String> {
        let name = text(name.trim(), 200)?;
        let id = self.id();
        self.streams.push(Workspace {
            id,
            name,
            ..Default::default()
        });
        Ok(id)
    }
    pub(super) fn wake(&mut self, stream: Id, events: Vec<Id>) {
        if events.is_empty() {
            return;
        }
        if self
            .log_wakes
            .iter()
            .any(|w| w.id == stream && w.due.is_some())
            || events.iter().any(|&id| {
                crate::splunk::event(&self.events, id).is_some_and(|e| e.source == Source::Splunk)
            })
        {
            self.log_wake(stream, events, now());
            return;
        }
        // A suggestion may span many batches. Keep all evidence in the UI
        // but bound the single Lead turn to the usual batch size.
        let mut prompt =
            "Review the new linked activity and report anything that needs attention.".to_owned();
        if events.len() > LIMIT {
            prompt.push_str(&format!(
                " You have the last {LIMIT} of {} linked events.",
                events.len()
            ));
        }
        let recent = events[events.len().saturating_sub(LIMIT)..].to_vec();
        self.message(stream, "Wake", String::new(), events, None);
        // The changing event can reach the workstream after the immediate
        // review ran. Give its normal wake the outdated draft as context.
        let recheck = self
            .proposals
            .iter()
            .rev()
            .filter(|p| {
                p.stream == stream
                    && p.status == Status::Superseded
                    && p.changed_by.is_some_and(|id| recent.contains(&id))
            })
            .take(16)
            .map(|p| p.id)
            .collect();
        self.queue(stream, "Lead", prompt, recent).recheck = recheck;
    }
    fn send(&mut self, stream: Id, body: String, events: Vec<Id>) -> Result<(), String> {
        current(
            self.active(stream)
                && events.len() <= 25
                && events.iter().all(|id| {
                    self.event(*id)
                        .is_some_and(|e| stream == 0 || e.links.contains(&stream))
                }),
        )?;
        let body = text(&body, 32_768)?;
        self.message(stream, "You", body.clone(), events.clone(), None);
        self.queue(
            stream,
            if stream == 0 { "Hat" } else { "Lead" },
            body,
            events,
        );
        self.drafts.remove(&stream);
        self.draft_events.remove(&stream);
        Ok(())
    }
    fn archive(&mut self, id: Id) -> Result<(), String> {
        let s = self
            .streams
            .iter_mut()
            .find(|s| s.id == id && !s.archived)
            .ok_or("No active workstream")?;
        s.archived = true;
        self.archive_log_rules(id);
        if self.log_wakes.iter().any(|w| w.id == id) {
            self.log_wakes.retain(|w| w.id != id);
        }
        for t in &mut self.tasks {
            if t.stream == id && !terminal(&t.status) {
                t.status = "Stopped".into();
            }
        }
        for p in &mut self.proposals {
            if p.stream == id {
                stale(p, "Workstream archived")
            }
        }
        Ok(())
    }
    fn guideline(&mut self, id: Id, revision: u64, value: Option<String>) -> Result<(), String> {
        if let Some(v) = &value {
            text(v, 16_384)?;
        }
        if id == 0 {
            let id = self.id();
            self.guidelines.push(Guideline {
                id,
                revision: 1,
                text: value.ok_or("Missing guideline")?,
            });
        } else {
            let g = self
                .guidelines
                .iter_mut()
                .find(|g| g.id == id && g.revision == revision)
                .ok_or("The guideline has changed")?;
            if let Some(v) = value {
                g.text = v;
                g.revision += 1;
            } else {
                self.guidelines.retain(|g| g.id != id);
            }
            for p in &mut self.proposals {
                if matches!(p.change,Change::Guideline(i) if i==id) {
                    stale(p, "Guideline changed")
                }
            }
        }
        Ok(())
    }
    fn relink(
        &mut self,
        event: Id,
        revision: u64,
        remove: Option<Id>,
        add: Option<Id>,
    ) -> Result<(), String> {
        current(remove != add && add.is_none_or(|id| id != 0 && self.active(id)))?;
        let e = self
            .events
            .iter_mut()
            .find(|e| e.id == event && e.revision == revision)
            .ok_or("Event changed. Review the current links.")?;
        if let Some(old) = remove {
            current(e.links.contains(&old))?;
            e.links.retain(|id| *id != old);
            if !e.removed_links.contains(&old) {
                e.removed_links.push(old);
            }
        }
        if let Some(new) = add {
            current(!e.links.contains(&new))?;
            e.removed_links.retain(|id| *id != new);
            e.links.push(new);
        }
        e.pending = false;
        e.revision += 1;
        self.correct_log(event);
        self.detach_from_suggestion(event);
        for p in &mut self.proposals {
            if p.events.contains(&event)
                && (matches!(p.change, Change::Route(_)) || Some(p.stream) == remove)
            {
                stale(p, "Event reassigned")
            }
        }
        if let Some(new) = add {
            self.wake(new, vec![event]);
        }
        Ok(())
    }
    pub(super) fn workspace(&mut self, c: Command) -> Result<(), String> {
        use Command::*;
        let check_grants = matches!(&c, Folder(..) | Files(..) | Configure(..) | Stop(_));
        match c {
            Create { name, first } => {
                let id = self.create(&name)?;
                if !first.trim().is_empty() {
                    self.send(id, first, vec![])?;
                }
            }
            Archive(id) => self.archive(id)?,
            Folder(id, path) => {
                if !path.is_empty()
                    && (!std::path::Path::new(&path).is_absolute()
                        || (!self.demo && !std::path::Path::new(&path).is_dir()))
                {
                    return Err("Select an absolute path to a local repository".into());
                }
                let w = self
                    .streams
                    .iter_mut()
                    .find(|s| s.id == id)
                    .ok_or("Workstream missing")?;
                if w.folder != path {
                    w.folder = path;
                    w.files.clear();
                }
            }
            Files(id, files) => {
                if files.len() > 32 || files.iter().any(|p| !super::code::valid_path(p)) {
                    return Err("Choose up to 32 relative source file paths without traversal or hidden files".into());
                }
                self.streams
                    .iter_mut()
                    .find(|s| s.id == id)
                    .ok_or("Workstream missing")?
                    .files = files;
            }
            Draft(id, body, events) => {
                current(self.active(id) && body.len() <= 65_536 && events.len() <= 25)?;
                self.drafts.insert(id, body);
                self.draft_events.insert(id, events);
            }
            Send {
                stream,
                text,
                events,
            } => self.send(stream, text, events)?,
            Link {
                event,
                revision,
                remove,
                add,
            } => self.relink(event, revision, remove, add)?,
            Merge {
                id,
                revision,
                stream,
            } => self.merge(id, revision, stream)?,
            Resort { event, revision } => self.resort(event, revision)?,
            Guideline { id, revision, text } => self.guideline(id, revision, text)?,
            Edit { id, revision, body } => {
                let p = self
                    .proposals
                    .iter_mut()
                    .find(|p| p.id == id && p.revision == revision)
                    .ok_or("The proposal has changed")?;
                current(
                    matches!(p.status, Status::Pending | Status::Countdown(_))
                        && !matches!(
                            p.change,
                            Change::Push
                                | Change::Read(_)
                                | Change::Archive
                                | Change::Route(_)
                                | Change::Tool(_)
                        ),
                )?;
                let revised = text(&body, 16_384)?;
                if p.payload["binding"].is_object() {
                    let mut draft = p.clone();
                    draft.body = revised.clone();
                    let binding = self.bridge_binding(&draft)?;
                    let updated = self
                        .proposals
                        .iter_mut()
                        .find(|p| p.id == id)
                        .ok_or("Missing proposal")?;
                    updated.payload["binding"] = binding;
                    updated.body = revised;
                    updated.revision += 1;
                    updated.status = Status::Pending;
                    return Ok(());
                }
                p.body = revised;
                p.revision += 1;
                p.status = Status::Pending;
            }
            Decide {
                id,
                revision,
                approve,
            } => self.decide(id, revision, approve)?,
            Stop(id) | Retry(id) => {
                let stop = matches!(c, Stop(_));
                let t = self
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == id)
                    .ok_or("Task missing")?;
                if stop {
                    current(!terminal(&t.status))?;
                    t.status = "Stopped".into();
                } else {
                    current(
                        matches!(t.status.as_str(), "Failed" | "Interrupted" | "Stopped")
                            && t.role != "Sort",
                    )?;
                    let (stream, role, prompt, events, parent) = (
                        t.stream,
                        t.role.clone(),
                        t.prompt.clone(),
                        t.events.clone(),
                        t.parent,
                    );
                    let log_wake = t.log_wake;
                    let label = t.label.clone();
                    let capability = t.capability;
                    let recheck = t.recheck.clone();
                    current(self.active(stream))?;
                    let retry = self.queue(stream, &role, prompt, events);
                    retry.parent = parent;
                    retry.label = label;
                    retry.capability = capability;
                    retry.log_wake = log_wake;
                    retry.recheck = recheck;
                }
            }
            Configure(settings) => {
                current((0.01..=50.).contains(&settings.budget_usd))?;
                if settings.tools != self.settings.tools {
                    for t in &mut self.tasks {
                        if !terminal(&t.status)
                            && t.status != "Queued"
                            && t.status != "Awaiting approval"
                        {
                            t.status = "Stopped".into();
                        }
                    }
                }
                self.settings = settings;
            }
            Discover => {
                let servers = if self.demo {
                    vec!["notion".to_owned()]
                } else {
                    crate::runtime::discover()?
                };
                for server in servers {
                    self.settings
                        .tools
                        .entry(format!("mcp:{server}"))
                        .or_insert(crate::domain::Policy::Never);
                }
                self.notice = "MCP discovery complete".into();
            }
            ClearNotice => self.notice.clear(),
            Sort => self.begin_sort()?,
            _ => return Err("Unsupported workspace command".into()),
        }
        if !check_grants {
            return Ok(());
        }
        for p in &mut self.proposals {
            if let Change::Tool(key) = &p.change
                && p.status == Status::Pending
            {
                let allowed = self.settings.tools.get(key) == Some(&crate::domain::Policy::Ask);
                if matches!(key.as_str(), "Read" | "Edit") {
                    let valid = self.streams.iter().any(|w| {
                        w.id == p.stream && p.payload == serde_json::json!([w.folder, w.files])
                    });
                    let task = self
                        .tasks
                        .iter_mut()
                        .find(|t| t.id == p.base && t.status == "Awaiting approval");
                    if !valid || !allowed || task.is_none() {
                        if let Some(t) = task {
                            t.status = "Stopped".into();
                        }
                        stale(p, "File access changed or task stopped");
                    }
                } else if !allowed {
                    stale(p, "Tool permission changed")
                }
            }
        }
        Ok(())
    }

    pub(super) fn decide(&mut self, id: Id, revision: u64, approve: bool) -> Result<(), String> {
        let i = self
            .proposals
            .iter()
            .position(|p| p.id == id && p.revision == revision)
            .ok_or("This proposal changed. Check the updated version.")?;
        let p = self.proposals[i].clone();
        let row = &mut self.proposals[i];
        row.revision += 1;
        if p.status == Status::Unknown {
            row.status = if approve {
                Status::Sent
            } else {
                Status::Failed
            };
            row.note = "Outcome verified manually".into();
            return Ok(());
        }
        current(matches!(p.status, Status::Pending | Status::Countdown(_)))?;
        if let Change::Tool(key) = &p.change
            && matches!(key.as_str(), "Read" | "Edit")
        {
            let w = self
                .streams
                .iter()
                .find(|w| w.id == p.stream && !w.archived)
                .ok_or("Workstream archived")?;
            current(
                !approve
                    || (p.payload == serde_json::json!([w.folder, w.files])
                        && self.settings.tools.get(key) == Some(&Policy::Ask)),
            )?;
            let task = self
                .tasks
                .iter_mut()
                .find(|t| t.id == p.base && t.status == "Awaiting approval")
                .ok_or("Task is no longer waiting")?;
            current(
                task.stream == p.stream
                    && crate::runtime::file_grant(&task.role, task.capability)
                        == Some(key.as_str()),
            )?;
            task.status = if approve { "Queued" } else { "Stopped" }.into();
            row.status = if approve {
                Status::Approved
            } else {
                Status::Rejected
            };
            return Ok(());
        }
        if !approve {
            row.status = Status::Rejected;
            if p.change == Change::Create {
                self.resolve_log_rules(id, None);
            }
            return Ok(());
        }
        row.status = Status::Approved;
        current(self.active(p.stream))?;
        match p.change {
            Change::Create => {
                let new = self.create(&p.body)?;
                self.resolve_stream(i, new)?;
            }
            Change::Archive => self.archive(p.stream)?,
            Change::Guideline(g) => self.guideline(g, p.base, Some(p.body))?,
            Change::Route(links) => {
                let &event = p.events.first().ok_or("Missing routing event")?;
                current(self.event(event).is_some_and(|e| e.revision == p.base))?;
                for add in links {
                    let e = self.event(event).ok_or("Missing routing event")?;
                    if !e.links.contains(&add) {
                        self.relink(event, e.revision, None, Some(add))?;
                    }
                }
            }
            Change::Action(_) | Change::Read(_) | Change::Push | Change::Tool(_) => {
                self.check_dispatch(&p)?;
                self.proposals[i].status = Status::Sending;
            }
        }
        Ok(())
    }
    pub(super) fn refresh_deadline(&mut self) {
        self.sorting = self
            .tasks
            .iter()
            .any(|t| t.role == "Sort" && !terminal(&t.status));
        let plan = crate::splunk::plan(self.events.iter().filter(|e| e.pending), true);
        let q: Vec<_> = plan
            .selected
            .iter()
            .map(|e| Pending {
                arrived: e.received as f64,
                fast_lane: e.data.urgent,
            })
            .collect();
        let last = self
            .batches
            .iter()
            .rev()
            .find(|b| !b.cached)
            .map(|b| b.at as f64);
        self.sort_at = deadline(&q, last).map(|t| t as Time);
        if plan.capped
            && let Some(first) = q.first()
        {
            let cooldown = if q.iter().any(|p| p.fast_lane) {
                30.
            } else {
                300.
            };
            self.sort_at = Some(last.map_or(first.arrived, |t| t + cooldown) as Time);
        }
    }
    pub(super) fn begin_sort(&mut self) -> Result<(), String> {
        self.refresh_deadline();
        current(!self.sorting && self.sort_at.is_some())?;
        if self.cached_logs(now())? {
            self.refresh_deadline();
            if self.sort_at.is_none() {
                return Ok(());
            }
        }
        let ids = crate::splunk::plan(self.events.iter().filter(|e| e.pending), true).ids();
        self.queue(0, "Sort", "Route the pending deliveries.".into(), ids);
        self.sorting = true;
        Ok(())
    }
}
pub(super) fn stale(p: &mut Proposal, reason: &str) {
    if matches!(p.status, Status::Pending | Status::Countdown(_)) {
        p.status = Status::Superseded;
        p.revision += 1;
        p.note = reason.into();
    }
}
pub(super) fn terminal(status: &str) -> bool {
    matches!(status, "Completed" | "Failed" | "Stopped" | "Interrupted")
}
