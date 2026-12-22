//! Invalidate a draft on a provider observation, before routing or approval.
//! The first event is the write target. Further events are explicit references
//! chosen from the Lead's own evidence, never identifiers parsed from free text.
use super::*;

fn version(d: &Delivery) -> i64 {
    // Notes can carry an MR/issue snapshot newer than the note itself.
    d.target["state"]["updated"]
        .as_str()
        .and_then(|s| {
            chrono::DateTime::parse_from_rfc3339(s)
                .or_else(|_| chrono::DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z"))
                .ok()
        })
        .map_or_else(|| d.at.saturating_mul(1_000_000), |t| t.timestamp_micros())
}

// Some providers repeat an immutable delivery key with fresh mutable
// metadata (MR head, issue assignment, Slack's latest reply). Exact replays
// must remain inert, and an older backfill must never roll the state back.
pub(super) fn replacement(old: &Event, new: &Delivery) -> bool {
    let a = &old.data.target;
    let b = &new.target;
    if !a["object"].is_string()
        || a["object"] != b["object"]
        || b["state"].is_null()
        || a["state"] == b["state"]
    {
        return false;
    }
    match old.source {
        Source::Slack => providers::slack_changed(&old.data, new, true).is_some(),
        Source::GitLab | Source::Jira | Source::Sentry => version(new) >= version(&old.data),
        _ => false,
    }
}

fn conflict(
    base: &Event,
    incoming: &Event,
    thread: bool,
    dependency: bool,
) -> Option<&'static str> {
    let a = &base.data;
    let b = &incoming.data;
    if base.id == incoming.id
        || base.connection != incoming.connection
        || !a.target["object"].is_string()
        || a.target["object"] != b.target["object"]
    {
        return None;
    }
    if base.source == Source::Slack && !a.target["v1"].is_object() {
        return providers::slack_changed(a, b, thread || dependency);
    }
    let before = &a.target["state"];
    let after = &b.target["state"];
    if version(b) < version(a) {
        return None;
    }
    if base.source == Source::GitLab
        && before["sha"].is_string()
        && after["sha"].is_string()
        && before["sha"] != after["sha"]
    {
        return Some("The merge request head changed");
    }
    if (before != after && !after.is_null()) || (b.at > a.at && (dependency || before.is_null())) {
        return Some("New activity changed the evidence");
    }
    None
}

impl State {
    // At intake inspect only the arriving rows. At draft time, restart and
    // dispatch also check evidence already present, including arrivals during
    // a model turn. Source time orders observations, not scan or routing time.
    pub(super) fn outdated(
        &self,
        p: &Proposal,
        observed: Id,
        arrivals: Option<&[usize]>,
    ) -> Option<(Id, String)> {
        let Change::Action(kind) = &p.change else {
            return None;
        };
        if let Some(id) = self.moved(p, observed) {
            return Some((id, "The merge request has a new commit.".into()));
        }
        // A named item has no event of its own. Then all of them are evidence.
        for (i, &id) in (usize::from(p.item.is_some())..).zip(&p.events) {
            let Some(base) = crate::splunk::event(&self.events, id) else {
                return Some((id, format!("Evidence event #{id} is unavailable.")));
            };
            // MCP exposes message content without edit timestamps. An edit
            // replaces the same delivery and invalidates every related draft.
            if base.changed > observed
                && (i > 0
                    || kind == "message.reply"
                    || base.source != Source::Slack
                    || base.data.target["v1"].is_object()
                    || base.data.target["state"]["content"].is_string())
            {
                return Some((id, format!("{} updated event #{id}.", base.source.name())));
            }
            let check = |other: &Event| {
                let why = conflict(base, other, kind == "message.reply", i > 0)?;
                Some((
                    other.id,
                    format!(
                        "{why} · {} event #{} supersedes evidence #{}.",
                        other.source.name(),
                        other.id,
                        id
                    ),
                ))
            };
            let reason = match arrivals {
                Some(indices) => indices
                    .iter()
                    .rev()
                    .find_map(|&idx| check(&self.events[idx])),
                None => self.events.iter().rev().find_map(check),
            };
            if reason.is_some() {
                return reason;
            }
        }
        None
    }

    pub(super) fn review_changes(&mut self, arrivals: Option<&[usize]>) {
        let changes: Vec<_> = self
            .proposals
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(p.status, Status::Pending | Status::Countdown(_)))
            .filter_map(|(idx, p)| self.outdated(p, p.id, arrivals).map(|why| (idx, why)))
            .collect();
        for (idx, (event, why)) in changes {
            self.proposals[idx].changed_by = Some(event);
            workspace::stale(&mut self.proposals[idx], &why);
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
