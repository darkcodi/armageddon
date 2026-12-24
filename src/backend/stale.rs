//! Invalidate a draft on a provider observation, before routing or approval.
//! The first event is the write target, unless the draft names an item. Further
//! events are explicit references chosen from the Lead's own evidence, never
//! identifiers parsed from free text.
use super::*;

// A bridge repeats an event with whatever it reads along: reactions, reviewers, labels, the
// latest reply. Only another text, or another place, is an edit.
pub(super) fn edited(old: &Event, new: &Delivery) -> bool {
    let (a, b) = (&old.data.target, &new.target);
    let v1 = |key: &str| a["v1"][key] != b["v1"][key];
    // The object of a log line is only the query or lookup that found it last.
    old.source != Source::Splunk && a["object"] != b["object"]
        || a["deleted"] != b["deleted"]
        || a["v1"]["location"]["ref"] != b["v1"]["location"]["ref"]
        || v1("kind")
        || v1("text")
        // Sentry names an issue after its latest error.
        || old.source != Source::Sentry && v1("title")
}

// The merge request that a pipeline runs for, if there is one.
pub(super) fn merge_request(v1: &serde_json::Value) -> Option<&str> {
    let refs = v1["refs"].as_array()?;
    refs.iter()
        .filter_map(serde_json::Value::as_str)
        .find(|r| r.starts_with("gitlab:mr:"))
}
// The merge request or ticket of an event.
pub(super) fn item(d: &Delivery) -> Option<&str> {
    let object = d.target["object"].as_str()?;
    if object.starts_with("gitlab:pipeline:") {
        return merge_request(&d.target["v1"]);
    }
    Some(object)
}

// The merge request, ticket or thread that an event is about. A log line is only about itself,
// because its object is what found it.
pub(super) fn topic(e: &Event) -> (Id, String) {
    let item = item(&e.data).filter(|_| e.source != Source::Splunk);
    let item = item.map_or_else(|| format!("event {}", e.id), Into::into);
    (e.connection, item)
}
pub(super) fn is_about(e: &Event, (connection, of): &(Id, String)) -> bool {
    e.connection == *connection && e.source != Source::Splunk && item(&e.data) == Some(of)
}

// The details that a draft is written for, and that the service checks before it does anything.
pub(super) const BASIS: [&str; 2] = ["head_sha", "status"];
pub(super) const COMMIT: usize = 0;
pub(super) const STATUS: usize = 1;

// Whether an action is written to a merge request, for the commit that this has.
pub(super) fn for_commit(kind: &str) -> bool {
    kind.starts_with("change.") || kind == gitlab_bridge::actions::RESOLVE
}

pub(super) fn detail(data: &Delivery, field: usize) -> Option<&str> {
    let v1 = &data.target["v1"];
    // The status of a pipeline is its own, as for all of these. Only tickets have one that counts.
    let other = ["change.", "pipeline.", "deploy.", "query.", "message."];
    let kind = v1["kind"].as_str().unwrap_or_default();
    if field == STATUS && other.iter().any(|area| kind.starts_with(area)) {
        return None;
    }
    v1["fields"][BASIS[field]].as_str()
}
// Its place in the workspace sequence. What an import has brought was so long before any of it,
// however high its number is.
fn since(e: &Event) -> Id {
    if e.imported { 0 } else { e.id }
}
// What was known of it at `until`, and since when.
pub(super) fn known(e: &Event, field: usize, until: Id) -> Option<(Id, &str)> {
    let (since, value) = match &e.moved[field] {
        Some((at, before)) if *at > until => (since(e), Some(before.as_str())),
        Some((at, _)) => (*at, detail(&e.data, field)),
        None => (since(e), detail(&e.data, field)),
    };
    (e.id <= until)
        .then_some(since)
        .zip(value.filter(|v| !v.is_empty()))
}
// Which of two imported events tells more of how their item was when it was read. A push only
// tells the commit of its own time.
pub(super) fn rank(e: &Event) -> (bool, Time) {
    (push(e).is_none(), e.data.at)
}
// GitLab's number for a push, when this is the event of a commit itself.
pub(super) fn push(e: &Event) -> Option<u64> {
    let id = e.data.key.strip_prefix("gitlab:version:")?;
    id.rsplit_once(':')?.1.parse().ok()
}
// Whether an event is about the commit or status that it has. Any other brings along what was so
// when it was read, and is refreshed when that changes.
pub(super) fn is_news(e: &Event, field: usize) -> bool {
    let v1 = &e.data.target["v1"];
    let to = &v1["fields"]["to_status"];
    let resolved = detail(&e.data, field) == Some("resolved");
    e.moved[field].is_none()
        && !e.imported
        && match (field, v1["kind"].as_str()) {
            // GitLab has the same kind for a new description.
            (COMMIT, Some("change.updated")) => {
                push(e).is_some() || !item(&e.data).is_some_and(|i| i.starts_with("gitlab:"))
            }
            (STATUS, Some("ticket.transitioned")) => {
                to.is_null() || to.as_str() == detail(&e.data, field)
            }
            (STATUS, Some("alert.fired")) => !resolved,
            (STATUS, Some("alert.resolved")) => resolved,
            _ => false,
        }
}
// The last reading of a detail in the events of one item: since when, what it says, and an event
// that has it.
pub(super) fn newest<'a>(
    events: impl Iterator<Item = &'a Event> + Clone,
    field: usize,
) -> Option<(Id, &'a str, &'a Event)> {
    // A push tells the commit of its time, and an old one can arrive late. Everything else
    // tells the commit or status at the time of reading.
    let pushes = events.clone().filter_map(|e| Some((push(e)?, e)));
    let last = pushes.max_by_key(|(number, _)| *number).map(|(_, e)| e);
    let (since, value, event) = events
        .filter(|e| push(e).is_none())
        .chain(last)
        .filter_map(|e| known(e, field, Id::MAX).map(|(since, value)| (since, value, e)))
        .max_by_key(|(since, _, e)| (*since, rank(e)))?;
    let last = last.filter(|e| detail(&e.data, field) == Some(value));
    Some((since, value, last.unwrap_or(event)))
}
// The last time that it arrived or was edited. An import is no arrival.
pub(super) fn changed(e: &Event) -> Id {
    since(e).max(e.changed)
}

// A lookup brings an event without the watched place that it was found in, and a log line without
// the search. Corrections and the rules for logs go by them, so what a scan has said stays.
pub(super) fn keep_place(old: &Delivery, new: &mut Delivery) {
    if new.target["requested"] != true || new.target["deleted"] == true || old.scope.is_empty() {
        return;
    }
    if new.scope.is_empty() {
        new.scope.clone_from(&old.scope);
    }
    let (was, is) = (&old.target, &mut new.target);
    if is["v1"]["kind"] == "query.result"
        && is["v1"]["subject_title"].is_null()
        && was["v1"]["subject_title"].is_string()
    {
        for key in ["subject", "subject_title", "title"] {
            is["v1"][key] = was["v1"][key].clone();
        }
        is["object"] = was["object"].clone();
        new.title.clone_from(&old.title);
    }
}

// Takes over what a bridge says about an event by now. True if that can outdate a draft: there
// is another commit, or somebody has edited an earlier comment.
pub(super) fn refresh(event: &mut Event, data: Delivery, next: &mut Id) -> bool {
    let old = std::mem::replace(&mut event.data, data.into());
    let moved = [COMMIT, STATUS].map(|field| {
        let before = detail(&old, field);
        let moved = before != detail(&event.data, field);
        if moved {
            *next += 1;
            event.moved[field] = Some((*next, before.unwrap_or_default().into()));
        }
        moved
    });
    let edited = reworded(&old, &event.data);
    let now = event.data.target["v1"]["context"].as_array();
    let there = |id: &str| now.into_iter().flatten().any(|row| row["id"] == id);
    event
        .reworded
        .retain(|(_, id)| there(id) && !edited.contains(id));
    *next += Id::from(!edited.is_empty());
    let news = moved[COMMIT] || !edited.is_empty();
    event
        .reworded
        .extend(edited.into_iter().map(|id| (*next, id)));
    news
}
// The earlier comments that say something else by now.
fn reworded(old: &Delivery, new: &Delivery) -> Vec<String> {
    let rows = |data: &Delivery| data.target["v1"]["context"].as_array().cloned();
    let old = rows(old).unwrap_or_default();
    let other = |row: &serde_json::Value| {
        let was = old.iter().find(|was| was["id"] == row["id"])?;
        (was["text"] != row["text"]).then(|| row["id"].as_str().map(Into::into))?
    };
    rows(new).iter().flatten().filter_map(other).collect()
}

// Whether the person has decided about this action, or their permission has.
pub(super) fn decided(p: &Proposal) -> bool {
    matches!(p.change, Change::Action(_))
        && !matches!(
            p.status,
            Status::Pending | Status::Countdown(_) | Status::Superseded | Status::Withdrawn
        )
}

// Why a draft can't go out any more.
pub(super) struct Outdated {
    // The arrival that did it, if there is one.
    pub event: Option<Id>,
    pub why: String,
    // What the next draft has to be for.
    pub told: Option<Told>,
}

impl State {
    // Drafts of earlier versions don't say what they are written for. Their events still do,
    // because any change has outdated them until now.
    pub(super) fn date_drafts(&mut self) {
        for i in 0..self.proposals.len() {
            let p = &self.proposals[i];
            if p.item.is_none() && p.reply.is_none() && p.payload["aim"].is_array() {
                // An earlier build saved it without them. It would go to its first event.
                let aim = serde_json::from_value(p.payload["aim"].clone()).unwrap_or_default();
                let p = &mut self.proposals[i];
                (p.item, p.reply) = aim;
            }
            let p = &self.proposals[i];
            let binding = &p.payload["binding"];
            if p.status == Status::Pending
                && binding["hash"].is_string()
                && !binding["basis"].is_object()
            {
                let mut basis = serde_json::json!({"quiet_thread":true});
                for e in p.events.iter().filter_map(|id| self.event(*id)) {
                    let known = |field| Some(detail(&e.data, field)?.into());
                    basis[e.id.to_string()] = told::state(known);
                }
                self.proposals[i].payload["binding"]["basis"] = basis;
            }
        }
    }

    // What a draft answers or cites, if it isn't as it was at `observed`.
    fn unsupported(&self, p: &Proposal, observed: Id) -> Option<Outdated> {
        if !matches!(p.change, Change::Action(_)) {
            return None;
        }
        // A comment can be known only from the thread of a newer one.
        let answered = |e: &Event| {
            let later = |(at, id): &(Id, String)| {
                *at > observed && p.reply.as_ref().is_some_and(|r| r.id == *id)
            };
            e.reworded.iter().any(later)
        };
        p.events.iter().find_map(|&id| {
            let why = match crate::splunk::event(&self.events, id) {
                None => format!("Evidence event #{id} is unavailable."),
                Some(e) if e.changed > observed => {
                    format!("{} updated event #{id}.", e.source.name())
                }
                Some(e) if answered(e) => "The comment it answers was edited.".into(),
                Some(_) => return None,
            };
            Some(Outdated {
                event: Some(id),
                why,
                told: None,
            })
        })
    }

    // Everything that can stop a draft that was made at `observed`.
    pub(super) fn outdated(&self, p: &Proposal, observed: Id) -> Option<Outdated> {
        self.new_commit(p).or_else(|| self.unsupported(p, observed))
    }

    // Ends the waiting drafts that what arrived has changed. None looks through everything.
    pub(super) fn review_changes(&mut self, arrivals: Option<&[usize]>) {
        let heads = arrivals.map(|rows| {
            let rows = rows.iter().map(|&idx| &self.events[idx]);
            let heads = rows.filter_map(|e| Some((topic(e), detail(&e.data, COMMIT)?.into())));
            heads.collect()
        });
        self.review(heads);
    }
    // The same for what a lookup or a refusal says.
    pub(super) fn learned(&mut self, told: &[Told]) {
        let heads = told.iter().filter(|t| t.field == COMMIT);
        let heads = heads.map(|t| (t.about.clone(), t.value.clone()));
        self.review(Some(heads.collect()));
    }
    fn review(&mut self, heads: Option<Vec<((Id, String), String)>>) {
        // A merge request is only searched for its newest commit if another one has turned up,
        // and once for all of its drafts.
        let mut newest = HashMap::new();
        let mut changes = vec![];
        for (idx, p) in self.proposals.iter().enumerate() {
            if !matches!(p.status, Status::Pending | Status::Countdown(_)) {
                continue;
            }
            let new = self.commit(p).and_then(|(about, drafted)| {
                let other = |(of, head): &((Id, String), String)| *of == about && head != drafted;
                if !heads.as_ref().is_none_or(|heads| heads.iter().any(other)) {
                    return None;
                }
                let new = newest
                    .entry(about)
                    .or_insert_with_key(|about| self.current(about, COMMIT));
                let new = new.filter(|(_, value, _)| *value != drafted)?;
                Some(told::newer(self.writes_to(p)?, COMMIT, new, false))
            });
            let why = new.or_else(|| self.unsupported(p, p.id));
            changes.extend(why.map(|why| (idx, why)));
        }
        for (idx, why) in changes {
            let p = &mut self.proposals[idx];
            p.changed_by = why.event;
            p.told.extend(why.told);
            workspace::stale(p, &why.why);
            self.reconsider(idx);
        }
    }

    pub(super) fn reconsider(&mut self, idx: usize) {
        let p = &self.proposals[idx];
        let (stream, id) = (p.stream, p.id);
        let events: Vec<_> = p.events.iter().copied().chain(p.changed_by).collect();
        if stream == 0 || !self.active(stream) {
            return;
        }
        // One queued review per workstream for a burst. Only linked evidence
        // passes the existing input filter. Never auto-approve replacements.
        const REVIEW: &str = "Review the outdated proposals against current linked evidence. Explain what changed. Propose a replacement only if still needed and supported. If evidence is missing, wait for new activity.";
        let task = if let Some(index) = self.tasks.iter().position(|t| {
            t.stream == stream
                && t.role == "Lead"
                && !t.recheck.is_empty()
                && t.prompt == REVIEW
                && t.status == "Queued"
                && t.recheck.len() < 16
        }) {
            &mut self.tasks[index]
        } else {
            self.queue(stream, "Lead", REVIEW.into(), vec![])
        };
        task.recheck.push(id);
        for event in events {
            if task.events.len() < 25 && !task.events.contains(&event) {
                task.events.push(event);
            }
        }
    }

    // What an action is written to.
    pub(super) fn writes_to(&self, p: &Proposal) -> Option<(Id, String)> {
        if let Some(item) = &p.item {
            return Some((item.connection, item.id.clone()));
        }
        crate::splunk::event(&self.events, p.target_event()?).map(topic)
    }
    // Whether two actions have the same topic. A message to a channel can be proposed from any of
    // its threads, or by the channel's name.
    pub(super) fn same_topic(&self, a: &Proposal, b: &Proposal) -> bool {
        self.writes_to(a) == self.writes_to(b) || a.change == b.change && self.same_target(a, b)
    }

    // Whether the person still has to see what follows an outdated or withdrawn draft. That ends
    // once they have decided about an action that was proposed in view of it, to the same topic
    // if `own`.
    fn unsettled(&self, p: &Proposal, own: bool) -> bool {
        let ended = match p.status {
            Status::Withdrawn => true,
            // The person's own changes also outdate drafts, but ask for no review.
            Status::Superseded => self.tasks.iter().any(|t| t.recheck.contains(&p.id)),
            _ => false,
        };
        let settled = |q: &Proposal| {
            q.recheck.contains(&p.id) && decided(q) && (!own || self.same_topic(q, p))
        };
        // In earlier versions any activity outdated a draft. Those don't count.
        ended
            && matches!(p.change, Change::Action(_))
            && p.payload["binding"]["basis"].is_object()
            && !self.proposals.iter().any(settled)
    }

    // The drafts that a new action takes the place of.
    pub(super) fn replaced(&self, draft: &Proposal) -> Vec<Id> {
        if !matches!(draft.change, Change::Action(_)) {
            return vec![];
        }
        let old = self.proposals.iter().filter(|p| {
            p.stream == draft.stream && self.same_topic(p, draft) && self.unsettled(p, true)
        });
        old.map(|p| p.id).collect()
    }

    // The outdated drafts that a turn for these events reviews. What changed can reach the
    // workstream after the immediate review ran, or after the service refused the draft for it.
    pub(super) fn to_review(&self, stream: Id, events: &[Id]) -> Vec<Id> {
        let topics = |ids: &[Id]| -> Vec<_> {
            let event = |&id: &Id| crate::splunk::event(&self.events, id);
            ids.iter().filter_map(event).map(topic).collect()
        };
        let new = topics(events);
        let rows = self.proposals.iter().rev().filter(|p| {
            p.stream == stream
                && p.status == Status::Superseded
                && (p.changed_by.is_some_and(|id| events.contains(&id))
                    || topics(&p.events)
                        .into_iter()
                        .chain(self.writes_to(p))
                        .any(|t| new.contains(&t))
                        && self.unsettled(p, false))
        });
        rows.take(16).map(|p| p.id).collect()
    }

    pub(super) fn withdraw(&mut self, stream: Id, request: Withdrawal) -> Result<(), String> {
        let p = self
            .proposals
            .iter_mut()
            .find(|p| p.id == request.id && p.revision == request.revision && p.lead_draft(stream))
            .ok_or(
                "The proposal is no longer available for withdrawal. Review its latest version.",
            )?;
        p.note = format!(
            "Withdrawn by Lead · {}",
            workspace::text(&request.reason, 1024)?
        );
        p.status = Status::Withdrawn;
        p.revision += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
