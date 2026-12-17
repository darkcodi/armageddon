//! All source text, including event bodies and notes, is literal text.
use super::*;
use armageddon_proto::{
    Actor,
    local_api::{events::FoundEvent, proposals::Author},
};

pub(super) fn literal(s: &str) -> Vec<markdown::Block> {
    markdown::plain(&visible(s))
}

pub(super) fn plain(s: &str, cx: &App) -> gpui::AnyElement {
    look::rich(&literal(s), 13., cx.theme().foreground, cx)
}
pub(super) fn name(a: &Actor) -> String {
    visible(a.display_name.as_deref().unwrap_or(&a.name))
}
pub(super) fn author(a: &Author) -> String {
    match a {
        Author::You => "You".into(),
        Author::Agent { role } => agent::role(*role).into(),
        Author::Playbook { name } => visible(name.as_str()),
        Author::Dev => "Dev".into(),
    }
}
pub(crate) fn state(head: &WorkstreamHead) -> &'static str {
    match head.state {
        WorkstreamState::Archived => "Archived",
        _ if head.needs_you > 0 => "Needs you",
        WorkstreamState::Doing => "Working",
        WorkstreamState::Done => "Done",
        WorkstreamState::Next => "Next",
        WorkstreamState::Waiting => "Waiting",
    }
}
pub(super) fn link(l: &Linked) -> String {
    let mut parts = vec![visible(&l.label)];
    if let Ok(t) = l.fields.ticket()
        && let Some(status) = t.status
    {
        parts.push(visible(status.as_str()));
    }
    if let Ok(c) = l.fields.change() {
        if let Some(status) = c.pipeline_status {
            parts.push(if status.as_str() == "success" {
                "passed".into()
            } else {
                visible(status.as_str())
            });
        }
        if let (Some(n), Some(total)) = (c.approvals, c.approvals_required) {
            parts.push(format!("{n} of {total} approvals"));
        }
    }
    parts.join(" · ")
}
pub(super) fn event(e: &FoundEvent) -> String {
    let ev = &e.event;
    let who = ev.actor.as_ref().map(name);
    let location = ev
        .location
        .as_ref()
        .map_or(ev.subject.as_str(), |l| l.label.as_str());
    let subject = ev.subject.key();
    let mut parts = vec![match (who.as_deref(), ev.kind.as_str()) {
        (Some(a), "message.mention" | "message.channel" | "message.reply") => {
            format!("{a} in {location}")
        }
        (Some(a), "change.approved") => {
            let mut text = format!("{a} approved {subject}");
            if let Ok(fields) = ev.fields.change()
                && let (Some(n), Some(total)) = (fields.approvals, fields.approvals_required)
            {
                text.push_str(&format!(", {n} of {total}"));
            }
            text
        }
        (Some(a), "change.opened") => format!("{a} opened {subject}"),
        (Some(a), "ticket.assigned") => format!("{a} assigned {subject}"),
        (Some(a), "ticket.commented" | "change.commented") => format!("{a} commented on {subject}"),
        _ => {
            let title = ev
                .title
                .clone()
                .unwrap_or_else(|| ev.kind.as_str().replace(['.', '_'], " "));
            let place = if ev.kind.as_str().starts_with("ticket.")
                || ev.kind.as_str().starts_with("change.")
            {
                subject
            } else {
                location
            };
            who.into_iter()
                .chain([title, place.to_owned()])
                .collect::<Vec<_>>()
                .join(" · ")
        }
    }];
    if ev.deleted {
        parts.push("Deleted".into());
    }
    if ev.truncated {
        parts.push("Partial".into());
    }
    visible(&parts.join(" · "))
}
pub(super) fn title(p: &ProposalBrief, cx: &App) -> String {
    let store = Store::global(cx);
    visible(&crate::inbox::list::row_title(
        p,
        store.as_ref().map_or(&[], |s| s.read(cx).bridges()),
    ))
}
pub(super) fn when(at: armageddon_proto::Timestamp, cx: &App) -> String {
    crate::clock::when(
        at.as_jiff(),
        Clock::current(cx),
        &jiff::tz::TimeZone::system(),
    )
}
