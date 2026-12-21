//! Reconstruct what this particular approval covered. Never run an Activity
//! proposal through Card::new: in the Inbox a saved draft takes precedence.
use super::*;
use crate::{
    agents::words::visible,
    clock::Clock,
    identity::source_display_name,
    inbox::{look, markdown, preview, title::first_name},
    theme::States,
    ui::{self, text},
};
use armageddon_proto::{
    Actor,
    events::Event,
    local_api::{
        activity::Answered,
        proposals::{Author, ConfirmedBy, Proposal, ProposalState as State, What},
    },
};
use gpui::{AnyElement, SharedString, div};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

pub(super) struct History {
    pub proposal: Proposal,
    pub destination: Option<String>,
    pub author: Option<String>,
    pub posted_by: Option<Actor>,
    pub answer: Option<Event>,
    pub broadcast: bool,
}

impl History {
    pub(super) fn title(&self, fallback: String) -> String {
        if self.broadcast {
            return "Reply in thread and channel".into();
        }
        if fallback == "Reply posted"
            && let Some(place) = &self.destination
            && place.starts_with('#')
        {
            return format!("Reply posted in {place}");
        }
        fallback
    }
}

fn unique<T>(mut it: impl Iterator<Item = T>) -> Option<T> {
    let one = it.next()?;
    it.next().is_none().then_some(one)
}

pub(super) fn history(row: &ActivityItem, p: Proposal) -> Option<History> {
    let Happened::Action {
        proposal: brief,
        answered,
    } = &row.item
    else {
        return None;
    };
    reconstruct(brief, answered.as_ref(), p)
}

fn reconstruct(
    brief: &armageddon_proto::local_api::proposals::ProposalBrief,
    answered: Option<&Answered>,
    mut p: Proposal,
) -> Option<History> {
    let approval = words::approval(&brief.state)?;
    let (What::Action(a), What::Action(b)) = (&brief.what, &mut p.brief.what) else {
        return None;
    };
    if p.brief.id != brief.id
        || a.bridge != b.bridge
        || a.kind != b.kind
        || approval.revision == 0
        || approval.revision > a.revision
        || approval.revision > b.revision
    {
        return None;
    }
    let d = p.action.as_mut()?;
    let mut matches = d
        .revisions
        .iter()
        .filter(|r| r.revision == approval.revision);
    let revision = matches.next();
    if matches.next().is_some() {
        return None;
    }
    if let Some(r) = revision {
        if b.revision == approval.revision
            && (r.payload != d.payload
                || r.preconditions != d.preconditions
                || r.payload_hash != d.payload_hash)
        {
            return None;
        }
        d.payload = r.payload.clone();
        d.preconditions = r.preconditions.clone();
        d.payload_hash = r.payload_hash;
    } else if b.revision != approval.revision {
        return None;
    }
    if armageddon_proto::PayloadHash::of(a.kind.as_str(), &d.payload, d.preconditions.as_map())
        .ok()?
        != d.payload_hash
    {
        return None;
    }
    armageddon_proto::local_api::proposals::check_preview_fields(&a.kind, &d.payload).ok()?;
    let author = revision.map(|r| match &r.by {
        Author::You => "Written by you".into(),
        Author::Lead { .. } => "Drafted by Lead".into(),
        Author::Subagent { label, .. } => format!("Drafted by {}", visible(label)),
        Author::Categorizer => "Sorted by Categorizer".into(),
        Author::Dev => "Developer proposal".into(),
    });
    // A push's diff is read from the commit its current revision names: it is the approved
    // commit's only when that revision is the one approved.
    if b.revision != approval.revision {
        d.context.push = None;
    }
    b.revision = approval.revision;
    b.gist = serde_json::Value::Null;
    p.brief.state = brief.state.clone();
    p.brief.cause = None;
    p.brief.why_now = None;
    p.brief.about = None;
    p.brief.place = None;
    d.draft = None;
    // Packet context can predate a retarget. Keep only an exact original
    // message. Never splice another revision's charts or diff into history.
    let reply = a.kind.as_str() == "message.reply";
    let broadcast = reply && d.payload["broadcast"] == true;
    let target = match a.kind.as_str() {
        "message.reply" => d.payload["in"].as_str(),
        "message.send" => d.payload["to"].as_str(),
        "message.react" => d.payload["on"].as_str(),
        "ticket.comment" | "ticket.transition" | "ticket.assign" => d.payload["ticket"].as_str(),
        "change.comment" | "change.approve" => d.payload["change"].as_str(),
        "change.open" => d.payload["project"].as_str(),
        _ => None,
    };
    let events = || {
        d.context
            .events
            .iter()
            .filter(|e| e.bridge == a.bridge && !e.event.deleted)
            .filter(|e| {
                // The packet may now hold a later edit of the target.
                Some(e.event.id.as_str()) != target || e.revised_at <= approval.at
            })
            .map(|e| &e.event)
            .filter(|e| e.kind.as_str().starts_with("message."))
    };
    let original =
        unique(events().filter(|e| Some(e.id.as_str()) == target && e.occurred_at <= approval.at));
    let destination = original
        .and_then(|e| e.location.as_ref())
        .filter(|_| reply)
        .map(|l| visible(&l.label))
        .or_else(|| target.map(visible));
    let mut posted_by = None;
    let mut answer = None;
    if reply
        && let Some(original) = original
        && let State::Sent {
            receipt: Some(receipt),
            confirmed: ConfirmedBy::Bridge,
            at,
            ..
        } = &brief.state
        && let Some(reference) = &receipt.r#ref
        && let Some(own) = unique(events().filter(|e| e.id.as_str() == reference.as_str()))
        && own.id != original.id
        && own.subject == original.subject
        && own.actor.as_ref().is_some_and(|by| by.is_me)
        && own
            .text
            .as_ref()
            .is_some_and(|s| d.payload["text"] == s.as_str())
    {
        posted_by = own.actor.clone();
        if let Some(Answered { by, at: when }) = answered
            && when >= at
            && !by.is_me
        {
            answer = unique(events().filter(|e| {
                e.subject == own.subject
                    && e.occurred_at == *when
                    && e.actor
                        .as_ref()
                        .is_some_and(|who| !who.is_me && who.id == by.id)
                    && e.id != own.id
                    && e.id != original.id
            }))
            .cloned();
        }
    }
    let keep = original.map(|e| e.id.clone());
    d.context.events.retain(|e| {
        e.bridge == a.bridge
            && !e.event.deleted
            && e.revised_at <= approval.at
            && Some(&e.event.id) == keep.as_ref()
    });
    d.context.objects.clear();
    d.context.charts.clear();
    d.context.diff = None;
    Some(History {
        proposal: p,
        author,
        destination,
        posted_by,
        answer,
        broadcast,
    })
}

pub(super) fn link(row: &ActivityItem) -> Option<&str> {
    match &row.item {
        Happened::Action { proposal, .. } => match &proposal.state {
            State::Sent {
                receipt: Some(r),
                confirmed: ConfirmedBy::Bridge,
                ..
            } => r.url.as_ref()?.web(),
            _ => None,
        },
        Happened::Event { event } => event.event.url.as_ref()?.web(),
        _ => None,
    }
}

fn body(history: &History, now: jiff::Timestamp, cx: &App) -> AnyElement {
    let f = preview::Facts {
        proposal: &history.proposal,
        hello: None,
        now,
        tz: &TimeZone::system(),
    };
    let view = preview::View {
        unfolded: true,
        historical: true,
        ..Default::default()
    };
    if let State::Sent { at, .. } = &history.proposal.brief.state
        && let Some(armageddon_proto::payloads::StandardPayload::MessageReply(payload)) =
            f.payload()
    {
        let original = preview::thread_events(&f, &payload.r#in);
        let blocks = preview::your_blocks(
            payload.text.as_str(),
            matches!(
                payload.text_format,
                Some(armageddon_proto::payloads::TextFormat::Markdown)
            ),
            None,
        );
        let who = history.posted_by.as_ref();
        let name = who.map_or_else(
            || "You".into(),
            |a| visible(a.display_name.as_ref().unwrap_or(&a.name)),
        );
        let avatar = ui::message_avatar(who.map_or("You", |a| &a.name), &name, cx);
        let mine = look::message(
            avatar.into_any_element(),
            name,
            Some(look::message_time(at.as_jiff(), now, f.tz)),
            look::rich(&blocks, 15., cx.theme().foreground, cx),
            cx,
        );
        return look::preview_box(false, cx)
            .child(
                v_flex()
                    .gap(px(16.))
                    .w_full()
                    .children(
                        original
                            .into_iter()
                            .map(|e| preview::context_message(&f, e, cx)),
                    )
                    .child(mine)
                    .children(
                        history
                            .answer
                            .as_ref()
                            .map(|e| preview::context_message(&f, e, cx)),
                    ),
            )
            .into_any_element();
    }
    preview::preview(&f, view, preview::Hooks::default(), cx)
}

impl Activity {
    pub(super) fn detail(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(row) = self.current() else {
            return div().flex_1().into_any_element();
        };
        let now = Clock::current(cx);
        let when = |at| crate::clock::when(at, now, &TimeZone::system());
        let t = cx.theme();
        let muted = t.muted_foreground;
        let line = words::line(row, now);
        let mut heading = line.title;
        let mut meta = line.meta;
        let mut state = line.state;
        let mut origin = String::new();
        let mut glyph = "info";
        let mut color = muted;
        let mut source = String::new();
        let mut content = None;
        let mut event_context: Option<AnyElement> = None;
        match &row.item {
            Happened::Action { proposal, answered } => {
                if let What::Action(a) = &proposal.what {
                    source = source_display_name(a.bridge.as_str());
                    meta = source.clone();
                }
                if let Some(approval) = words::approval(&proposal.state) {
                    origin = words::approved(approval.by).to_owned();
                }
                if let Some(words) =
                    words::settled(&proposal.what, &proposal.state, |t| when(t.as_jiff()))
                {
                    state = words;
                }
                match &proposal.state {
                    State::Sent { at, .. } => {
                        glyph = "circle-check";
                        color = States::current(cx).good.foreground.0;
                        if let Some(answer) = answered
                            && !answer.by.is_me
                            && answer.at >= *at
                        {
                            state.push_str(&format!(
                                " · answered by {} at {}",
                                visible(&first_name(&answer.by)),
                                when(answer.at.as_jiff())
                            ));
                        }
                    }
                    State::Failed { .. } => {
                        glyph = "circle-x";
                        color = States::current(cx).failed.foreground.0;
                    }
                    _ => {}
                }
                content = Some(match &self.detail {
                    Some(Ok(h)) => {
                        heading = h.title(heading);
                        if let Some(destination) = &h.destination {
                            meta.push_str(&format!(" · {destination}"));
                        }
                        if let Some(by) = &h.posted_by {
                            meta.push_str(&format!(" · as @{}", visible(&by.name)));
                        }
                        if let Some(author) = &h.author {
                            origin = format!("{author} · {}", origin.to_lowercase());
                        }
                        body(h, now, cx)
                    }
                    Some(Err(reason)) => text(13., 400, muted, *reason).into_any_element(),
                    None => text(
                        13.,
                        400,
                        muted,
                        if self.online {
                            "Loading…"
                        } else {
                            "The approved version isn’t available offline"
                        },
                    )
                    .into_any_element(),
                });
            }
            Happened::Event { event } => {
                source = source_display_name(event.bridge.as_str());
                let display = crate::events::display::EventDisplay::from_found(event);
                let detail_key = format!("activity-{}", row.id.as_str());
                if let Some(ctx) = &display.context {
                    meta = source.clone();
                    event_context = Some(crate::events::display::render_context_line(
                        ctx,
                        &detail_key,
                        cx,
                    ));
                }
                let commits_el = (!display.commits.is_empty()).then(|| {
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .children(crate::events::display::render_commit_chips(
                            &display.commits,
                            &detail_key,
                            cx,
                        ))
                        .into_any_element()
                });
                if let Some(s) = &event.event.text {
                    if event.event.title.is_none() {
                        heading = event
                            .event
                            .subject_title
                            .as_deref()
                            .map(visible)
                            .unwrap_or_else(|| visible(event.event.kind.as_str()));
                    }
                    let text_box = look::preview_box(false, cx)
                        .child(look::rich(
                            &markdown::plain(&visible(s.as_str())),
                            15.,
                            t.foreground,
                            cx,
                        ))
                        .into_any_element();
                    content = Some(match commits_el {
                        Some(chips) => v_flex()
                            .w_full()
                            .gap(px(10.))
                            .child(chips)
                            .child(text_box)
                            .into_any_element(),
                        None => text_box,
                    });
                } else if let Some(chips) = commits_el {
                    content = Some(chips);
                }
                state = format!("Received at {}", when(event.received_at.as_jiff()));
            }
            Happened::Subagent { .. }
            | Happened::WorkstreamChange { .. }
            | Happened::Disposition { .. }
            | Happened::Rule { .. } => {}
        }
        let id = row.id.clone();
        let revision = self.serial;
        #[cfg(test)]
        let result = state.clone();
        let outcome = text(13., 400, t.foreground, state).min_w_0().flex_1();
        #[cfg(test)]
        let outcome = outcome.debug_selector(move || format!("activity-result-{result}"));
        let mut status = h_flex()
            .w_full()
            .gap(px(8.))
            .mt(px(16.))
            .child(ui::icon(glyph, 16, color))
            .child(outcome);
        if let Some(url) = link(row).map(str::to_owned) {
            status = status.child(
                ui::button(
                    "activity-link",
                    format!("View in {source}"),
                    ui::ButtonKind::Secondary,
                    ui::ButtonHeight::Regular,
                    ui::ButtonState::Ready,
                    cx,
                )
                .debug_selector(|| "activity-link".into())
                .child(ui::icon("arrow-up-right", 14, t.foreground))
                .on_click(cx.listener(move |a, _, _, cx| {
                    if a.serial == revision
                        && a.current()
                            .is_some_and(|r| r.id == id && link(r) == Some(url.as_str()))
                    {
                        cx.open_url(&url);
                    }
                })),
            );
        }
        let article = v_flex()
            .w_full()
            .max_w(px(680.))
            .flex_none()
            .child(
                text(
                    if self.embedded { 16. } else { 22. },
                    600,
                    t.foreground,
                    heading,
                )
                .debug_selector(|| "activity-title".into()),
            )
            .child(match event_context {
                Some(ctx) => h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .mt(px(4.))
                    .mb(px(14.))
                    .child(text(13., 400, muted, meta).flex_none())
                    .child(text(13., 400, States::current(cx).foreground_subtle.0, "·").flex_none())
                    .child(div().flex_1().min_w_0().child(ctx))
                    .into_any_element(),
                None => text(13., 400, muted, meta)
                    .mt(px(4.))
                    .mb(px(14.))
                    .into_any_element(),
            })
            .children(content)
            .child(status)
            .when(!origin.is_empty(), |v| {
                v.child(text(12., 400, muted, origin).mt(px(32.)))
            });
        div()
            .flex_1()
            .min_w_0()
            .when(self.embedded, |v| {
                v.w_full()
                    .min_h_0()
                    .max_h(gpui::relative(0.4))
                    .border_t_1()
                    .border_color(t.border)
            })
            .when(!self.embedded, |v| {
                v.h_full().pt(px(crate::shell::BAR_HEIGHT))
            })
            .child(
                h_flex()
                    .id(SharedString::from(format!("history-{}", row.id.as_str())))
                    .track_focus(&self.detail_focus)
                    .debug_selector(|| "activity-detail".into())
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_key_down(cx.listener(|a, key: &gpui::KeyDownEvent, w, cx| {
                        if !a.detail_focus.is_focused(w)
                            || key.keystroke.modifiers != Default::default()
                        {
                            return;
                        }
                        let scroll = &a.scroll;
                        let y = scroll.offset().y;
                        let page = scroll.bounds().size.height - px(40.);
                        let next = match key.keystroke.key.as_str() {
                            "up" => y + px(40.),
                            "down" => y - px(40.),
                            "pageup" => y + page,
                            "pagedown" => y - page,
                            "home" => px(0.),
                            "end" => -scroll.max_offset().y,
                            _ => return,
                        };
                        scroll.set_offset(gpui::point(
                            px(0.),
                            next.clamp(-scroll.max_offset().y, px(0.)),
                        ));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .items_start()
                    .justify_center()
                    .px(px(32.))
                    .pt(px(28.))
                    .pb(px(48.))
                    .when(ui::ring_shown(&self.detail_focus, w), |v| {
                        v.border_2().border_color(t.ring)
                    })
                    .child(article),
            )
            .into_any_element()
    }
}
