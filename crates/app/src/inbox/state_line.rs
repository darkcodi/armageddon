//! Where a card is, in place of its buttons (frame `sheet-card-states`): one line says what
//! happened, one button does the next thing. Amber only where you are needed (I6).

use std::rc::Rc;

use armageddon_proto::local_api::proposals::{Defer, MAX_PROPOSAL_RECHECKS, ProposalState, What};
use armageddon_proto::local_api::wire::BridgeChange;
use gpui::{
    AnyElement, App, ElementId, FontWeight, Hsla, InteractiveElement as _, InteractiveText,
    IntoElement, ParentElement as _, PathBuilder, Pixels, Point, SharedString, Styled as _,
    StyledText, TextRun, Window, canvas, div, point, px,
};
use gpui_component::{ActiveTheme as _, h_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::assets::SANS;
use crate::identity;
use crate::inbox::preview::{self, Facts};
use crate::inbox::title::first_name;
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, glyph_box, icon};

/// A state's colour, by what it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Failed,
    Degraded,
    Subtle,
    Working,
    /// Amber: you are needed.
    NeedsYou,
}

/// What stands before the words.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    /// The countdown's ring: how much of its window has gone.
    Ring {
        gone: f32,
    },
    Spinner,
    Icon(&'static str, Tone),
    Dot(Tone),
}

/// One state's line.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub mark: Mark,
    /// At full contrast: "Sends in 0:24".
    pub bold: String,
    /// Quieter: " unless you cancel".
    pub rest: String,
    /// Words at its end: "Check in Slack". A link when [`Line::opens_link`] says where to,
    /// else as quiet as the rest: then they are an instruction.
    pub link: Option<String>,
    /// The web page the words at its end open: what the action targets (the thread, ticket or
    /// MR), as its bridge gave it. Never a URL an agent wrote.
    pub opens_link: Option<String>,
    /// Its buttons, left to right.
    pub buttons: Vec<(String, ButtonKind)>,
    /// "View in Slack": a button that opens the sent message.
    pub opens: bool,
}

impl Line {
    fn new(mark: Mark, bold: impl Into<String>, rest: impl Into<String>) -> Self {
        Self {
            mark,
            bold: bold.into(),
            rest: rest.into(),
            link: None,
            opens_link: None,
            buttons: Vec::new(),
            opens: false,
        }
    }

    fn button(mut self, label: impl Into<String>) -> Self {
        self.buttons.push((label.into(), ButtonKind::Secondary));
        self
    }
}

/// The line for the proposal's state; `None` while it waits for you, when the buttons show.
pub fn line(f: &Facts) -> Option<Line> {
    line_named(f, None)
}

/// Like [`line`], preferring `source_override` (e.g. a card's resolved bridge display name,
/// preserved even after the bridge is removed).
pub fn line_named(f: &Facts, source_override: Option<&str>) -> Option<Line> {
    let brief = &f.proposal.brief;
    let source = source_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            f.hello
                .and_then(|h| h.display_name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            identity::source_display_name(match &brief.what {
                What::Action(a) => a.bridge.as_str(),
                What::Suggestion(_) => "",
            })
        });
    let at = |t: &armageddon_proto::Timestamp| hm(t.as_jiff(), f.tz);
    let message = matches!(&brief.what, What::Action(a) if a.kind.as_str().starts_with("message."));
    let push = crate::inbox::push::is_push(f.proposal);
    let detached = f
        .proposal
        .action
        .as_ref()
        .and_then(|d| d.bridge_change.as_ref());
    let mut line = match &brief.state {
        ProposalState::Pending if detached.is_some() => {
            Line::new(Mark::Icon("circle-slash", Tone::Subtle), "Unavailable", "")
        }
        ProposalState::Pending => return None,
        ProposalState::CountingDown { approval, sends_at } => {
            let (left, gone) = countdown(approval.at.as_jiff(), sends_at.as_jiff(), f.now);
            Line::new(
                Mark::Ring { gone },
                format!("Sends in {}:{:02}", left / 60, left % 60),
                " unless you cancel",
            )
            .button("Cancel")
        }
        ProposalState::Sending { .. } if push => Line::new(Mark::Spinner, "", "Pushing…"),
        ProposalState::Sending { .. } => {
            Line::new(Mark::Spinner, "", format!("Sending to {source}…"))
        }
        ProposalState::Sent {
            at: when, receipt, ..
        } => {
            let mut line = Line::new(
                Mark::Icon("circle-check", Tone::Good),
                if push { "Pushed" } else { "Sent" },
                format!(" at {}", at(when)),
            );
            if receipt.as_ref().is_some_and(|r| r.url.is_some()) {
                line.buttons
                    .push((format!("View in {source}"), ButtonKind::PlainForeground));
                line.opens = true;
            }
            line
        }
        ProposalState::Failed { error, .. } => {
            let bold = if message {
                "Not posted:"
            } else if push {
                "Not pushed:"
            } else {
                "Not done:"
            };
            let why = match error {
                Some(e) => format!(" {}", e.message),
                None => " you said it didn't go through".to_owned(),
            };
            // Try again waits for a method that serves it (a new approval, with a new key).
            Line::new(Mark::Icon("circle-x", Tone::Failed), bold, why)
        }
        ProposalState::NotSent {
            precondition,
            found,
            changed_at,
            ..
        } => {
            let reason = not_sent_reason(
                f.proposal.action.as_ref(),
                precondition.as_str(),
                found.as_deref(),
                changed_at.as_ref(),
                f.tz,
            );
            Line::new(
                Mark::Icon("circle-slash", Tone::Subtle),
                "Not sent:",
                reason,
            )
            .button("Dismiss")
        }
        ProposalState::Unknown { reason, .. } if push => {
            let rest = match reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(crate::agents::words::visible)
            {
                Some(why) => format!(" {why} · "),
                None => " The branch couldn't be read back · ".to_owned(),
            };
            let mut line = Line::new(Mark::Dot(Tone::NeedsYou), "Did it push?", rest);
            line.link = Some(format!("Check in {source}"));
            line.opens_link = target_url(f);
            line.button("No").button("Yes")
        }
        ProposalState::Unknown { .. } => {
            let mut line = Line::new(
                Mark::Dot(Tone::NeedsYou),
                "Did it post?",
                format!(" {source} didn't confirm · "),
            );
            line.link = Some(format!("Check in {source}"));
            line.opens_link = target_url(f);
            line.button("No").button("Yes")
        }
        ProposalState::Stale { changed, .. } => {
            let recheck_count = brief
                .recheck_count
                .max(f.proposal.action.as_ref().map_or(0, |d| d.recheck_count));
            if recheck_count >= MAX_PROPOSAL_RECHECKS {
                let mut line = Line::new(
                    Mark::Icon("circle-dashed", Tone::Degraded),
                    "Needs your review",
                    format!(" — changed {MAX_PROPOSAL_RECHECKS} times"),
                );
                let can_edit = !push
                    && f.payload().as_ref().and_then(preview::text_field).is_some()
                    && preview::raw_text(f).is_some();
                if can_edit {
                    line = line.button("Edit");
                }
                line.button("Dismiss")
            } else {
                let what = crate::agents::words::visible(changed.key());
                let recheck_label = if recheck_count > 0 {
                    format!("Re-check ({recheck_count}/{MAX_PROPOSAL_RECHECKS})")
                } else {
                    "Re-check".to_owned()
                };
                Line::new(
                    Mark::Icon("circle-dashed", Tone::Degraded),
                    "Needs re-check",
                    format!(" · {what} changed since this was prepared"),
                )
                .button(recheck_label)
            }
        }
        ProposalState::Expired { .. } => Line::new(
            Mark::Icon("timer-off", Tone::Subtle),
            "Expired",
            " before it could be sent",
        ),
        ProposalState::Deferred { until } => {
            let rest = match until {
                Defer::Time { at: t } => {
                    format!(" until {}", day_and_time(t.as_jiff(), f.now, f.tz))
                }
                Defer::Event(watch) => match &watch.by {
                    Some(by) => format!(" until {} answers", first_name(by)),
                    None => format!(" until {} changes", watch.subject.key()),
                },
            };
            Line::new(Mark::Icon("clock", Tone::Subtle), "Deferred", rest).button("Restore")
        }
        ProposalState::Hidden { rule } => {
            let mut line = Line::new(
                Mark::Icon("eye-off", Tone::Subtle),
                "Hidden",
                format!(" by your rule “{}” · ", rule.name),
            );
            line.link = Some("Edit rule".to_owned());
            line.button("Show anyway")
        }
        ProposalState::Rejected { at: when, reason } => {
            let why = reason
                .as_ref()
                .map(|r| format!(" · {r}"))
                .unwrap_or_default();
            Line::new(
                Mark::Icon("circle-slash", Tone::Subtle),
                "Rejected",
                format!(" at {}{why}", at(when)),
            )
            .button("Restore")
        }
        ProposalState::Dismissed { at: when } => Line::new(
            Mark::Icon("circle-slash", Tone::Subtle),
            "Dismissed",
            format!(" at {}", at(when)),
        )
        .button("Restore"),
        ProposalState::Accepted { at: when, .. } => Line::new(
            Mark::Icon("circle-check", Tone::Good),
            "Accepted",
            format!(" at {}", at(when)),
        ),
        // Its row has left the Inbox; a card open on it says so, and offers nothing to do.
        ProposalState::Withdrawn {
            at: when,
            bridge_change,
        } => match withdrawn_because(&brief.what, &source, bridge_change.as_ref()) {
            Some(why) => Line::new(
                Mark::Icon("circle-slash", Tone::Subtle),
                "Withdrawn",
                format!(" at {} · {why}", at(when)),
            ),
            None => Line::new(
                Mark::Icon("circle-slash", Tone::Subtle),
                "No longer needed",
                format!(" at {}", at(when)),
            ),
        },
    };
    if let Some(reason) = detached
        && matches!(
            brief.state,
            ProposalState::Pending
                | ProposalState::Dismissed { .. }
                | ProposalState::Rejected { .. }
                | ProposalState::Hidden { .. }
                | ProposalState::Deferred { .. }
        )
        && let Some(why) = withdrawn_because(&brief.what, &source, Some(reason))
    {
        line.buttons.clear();
        line.link = None;
        line.opens_link = None;
        line.rest = format!("{} · {why}", line.rest.trim_end_matches(" · "));
    }
    Some(line)
}

/// The web page of what the action targets: the place the daemon derived from the target's own
/// bridge (its event's location, else its object's link), never the payload or packet an agent
/// wrote. Only an absolute `http` or `https` URL (SPEC §19).
fn target_url(f: &Facts) -> Option<String> {
    let url = f.proposal.brief.place.as_ref()?.url.as_ref()?;
    url.web().map(str::to_owned)
}

/// Pre-upgrade withdrawals of actions always meant removal. Never guess a
/// sender from the current bridge, which could be a different registration.
fn withdrawn_because(what: &What, source: &str, reason: Option<&BridgeChange>) -> Option<String> {
    let What::Action(a) = what else { return None };
    let name = if source.is_empty() {
        identity::source_display_name(a.bridge.as_str())
    } else {
        source.to_owned()
    };
    Some(match reason {
        None | Some(BridgeChange::Removed) => format!("{name} was removed"),
        Some(BridgeChange::SenderChanged) => "The sending account changed".into(),
        Some(BridgeChange::UpgradeReview) => {
            "The previous sending account couldn’t be verified".into()
        }
        Some(BridgeChange::Removing) => "The bridge is being removed".into(),
        Some(BridgeChange::Other(_)) => "This action is no longer available".into(),
    })
}

fn format_found_value(raw: &str) -> String {
    let cleaned = crate::agents::words::visible(raw.trim());
    if cleaned.len() == 40 && cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        crate::inbox::push::short(&cleaned)
    } else {
        cleaned
    }
}

fn humanize_precondition_name(name: &str) -> String {
    let tail = name.split_once('.').map_or(name, |(_, rest)| rest);
    tail.replace(['_', '.'], " ")
}

/// Generic wording for a `NotSent` precondition failure: prefers `PreconditionDisplay::about`
/// when present on the action detail, otherwise formats the precondition name cleanly with `found`
/// or `changed_at`.
fn not_sent_reason(
    detail: Option<&armageddon_proto::local_api::proposals::ActionDetail>,
    precondition: &str,
    found: Option<&str>,
    changed_at: Option<&armageddon_proto::Timestamp>,
    tz: &TimeZone,
) -> String {
    let found = found
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(format_found_value);
    if let Some(about) = detail
        .and_then(|d| {
            d.precondition_displays
                .iter()
                .find(|p| p.name.as_str() == precondition)
        })
        .map(|p| crate::agents::words::visible(p.about.trim()))
        .map(|s| s.trim_end_matches('.').to_owned())
        .filter(|s| !s.is_empty())
    {
        return match (found, changed_at) {
            (Some(val), _) => format!(" {about} ({val})"),
            (None, Some(t)) => format!(" {about} at {}", hm(t.as_jiff(), tz)),
            (None, None) => format!(" {about}"),
        };
    }
    let label = humanize_precondition_name(precondition);
    match (found, changed_at) {
        (Some(val), _) => format!(" {label} ({val})"),
        (None, Some(t)) => format!(" {label} at {}", hm(t.as_jiff(), tz)),
        (None, None) => format!(" {label} failed"),
    }
}

fn hm(t: Timestamp, tz: &TimeZone) -> String {
    t.to_zoned_datetime(tz.clone())
        .strftime("%H:%M")
        .to_string()
}

/// "15:00" today, "tomorrow 9:00", else "17 Dec, 9:00".
fn day_and_time(t: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let at = t.to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let time = at.strftime("%-H:%M").to_string();
    if at.date() == today {
        time
    } else if today.tomorrow().ok() == Some(at.date()) {
        format!("tomorrow {time}")
    } else {
        format!("{}, {time}", at.strftime("%-d %b"))
    }
}

pub fn tone(tone: Tone, cx: &App) -> Hsla {
    let states = States::current(cx);
    match tone {
        Tone::Good => states.good.foreground.0,
        Tone::Failed => states.failed.foreground.0,
        Tone::Degraded => states.degraded.foreground.0,
        Tone::Subtle => states.foreground_subtle.0,
        Tone::Working => states.working.solid.0,
        Tone::NeedsYou => states.needs_you.solid.0,
    }
}

/// What a state line's button does, given the button's id.
pub type OnButton = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// What a state line's buttons do: called with the button's label. `ready` is false while
/// nothing can act (offline): the buttons are drawn disabled.
pub struct Buttons {
    pub ready: bool,
    pub on: OnButton,
}

/// The line, drawn: its mark, its words, `more` (the card's ⋯) and its buttons. `id` keys its
/// buttons; with no `act`, they do nothing (the sheet's).
pub fn draw(
    line: &Line,
    id: &str,
    compact: bool,
    more: Option<AnyElement>,
    act: Option<Buttons>,
    cx: &App,
) -> AnyElement {
    let ready = act.as_ref().is_none_or(|a| a.ready);
    let on = act.map(|a| a.on);
    let theme = cx.theme();
    let states = States::current(cx);
    let mark: AnyElement = match line.mark {
        Mark::Ring { gone } => ring(gone, states.working.solid.0, states.border_strong.0),
        Mark::Spinner => glyph_box()
            .child(ui::spinner(
                SharedString::from(format!("{id}-spin")),
                states.working.solid.0,
            ))
            .into_any_element(),
        Mark::Icon(name, t) => icon(name, 16, tone(t, cx)).into_any_element(),
        Mark::Dot(t) => glyph_box().child(ui::dot(tone(t, cx))).into_any_element(),
    };
    let mut words = String::new();
    let mut runs = Vec::new();
    let mut add = |s: &str, weight: FontWeight, color: Hsla| {
        if s.is_empty() {
            return;
        }
        words.push_str(s);
        let mut font = gpui::font(SANS);
        font.weight = weight;
        font.fallbacks = Some(crate::assets::fallbacks());
        runs.push(TextRun {
            len: s.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    };
    add(&line.bold, FontWeight::MEDIUM, theme.foreground);
    add(&line.rest, FontWeight::NORMAL, theme.muted_foreground);
    let link_at = line.bold.len() + line.rest.len();
    let link_color = match line.opens_link {
        Some(_) => theme.link,
        None => theme.muted_foreground,
    };
    if let Some(link) = &line.link {
        add(link, FontWeight::NORMAL, link_color);
    }
    let link = line.link.as_ref().map(|l| link_at..link_at + l.len());
    let styled = StyledText::new(SharedString::from(words)).with_runs(runs);
    #[cfg(test)]
    if let Some(range) = &link {
        tests::drew_link(id, styled.layout().clone(), range.clone(), link_color);
    }
    let words: AnyElement = match (link, line.opens_link.clone()) {
        (Some(range), Some(url)) => {
            InteractiveText::new(ElementId::Name(format!("{id}-link").into()), styled)
                .on_click(vec![range], move |_, _, cx| cx.open_url(&url))
                .into_any_element()
        }
        _ => styled.into_any_element(),
    };
    let buttons = line.buttons.iter().enumerate().map(|(i, (label, kind))| {
        let state = if ready {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let selector = format!("{id}-act-{i}");
        let b = ui::button(
            SharedString::from(selector.clone()),
            label.clone(),
            *kind,
            ButtonHeight::Main,
            state,
            cx,
        )
        .debug_selector(move || selector);
        let b = match (&on, ready) {
            (Some(on), true) => {
                let (on, label) = (on.clone(), label.clone());
                b.on_click(move |_, window, cx| on(&label, window, cx))
            }
            _ => b,
        };
        if line.opens && *kind == ButtonKind::PlainForeground {
            b.child(icon("arrow-up-right", 14, theme.foreground))
                .into_any_element()
        } else {
            b.into_any_element()
        }
    });
    h_flex()
        .w_full()
        .mt(px(if compact { 12. } else { 16. }))
        .min_h(px(32.))
        .gap(px(10.))
        .child(mark)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .line_height(px(20.))
                .child(words),
        )
        .children(more)
        .children(buttons)
        .into_any_element()
}

/// A countdown from `start` to `end`, at `now`: the seconds left, and how much of it has gone.
pub fn countdown(start: jiff::Timestamp, end: jiff::Timestamp, now: jiff::Timestamp) -> (i64, f32) {
    let (start, end) = (start.as_second(), end.as_second());
    let left = (end - now.as_second()).max(0);
    let gone = if end > start {
        ((now.as_second() - start) as f32 / (end - start) as f32).clamp(0., 1.)
    } else {
        1.
    };
    (left, gone)
}

/// The countdown's ring, 16 across: what has gone in the working colour from the top, clockwise,
/// the rest in the strong border's.
pub fn ring(gone: f32, done: Hsla, rest: Hsla) -> AnyElement {
    div()
        .size(px(16.))
        .flex_none()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let c = bounds.center();
                    arc(window, c, 7., 0., 1., rest);
                    if gone > 0. {
                        arc(window, c, 7., 0., gone, done);
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// A 2 px arc of radius `r` from `from` to `to`, as fractions of a turn from the top.
fn arc(window: &mut Window, c: Point<Pixels>, r: f32, from: f32, to: f32, color: Hsla) {
    let at = |turn: f32| {
        let a = (turn * 360. - 90.).to_radians();
        point(c.x + px(r * a.cos()), c.y + px(r * a.sin()))
    };
    let mut path = PathBuilder::stroke(px(2.));
    path.move_to(at(from));
    // Two halves at most, so no arc is ambiguous.
    let mid = (from + to) / 2.;
    for (a, b) in [(from, mid), (mid, to)] {
        path.arc_to(point(px(r), px(r)), px(0.), (b - a) > 0.5, true, at(b));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use armageddon_proto::local_api::proposals::Proposal;

    use super::*;

    fn states() -> Vec<Proposal> {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/app/card-states.json"
        ))
        .unwrap();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        serde_json::from_value(file["proposals"].clone()).unwrap()
    }

    fn lines() -> Vec<(String, Option<Line>, bool)> {
        let now: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
        states()
            .iter()
            .map(|p| {
                let f = Facts {
                    proposal: p,
                    hello: None,
                    now,
                    tz: &TimeZone::UTC,
                };
                let name = serde_json::to_value(&p.brief.state).unwrap()["state"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                (name, line(&f), p.brief.needs_you)
            })
            .collect()
    }

    #[test]
    fn amber_is_only_where_you_are_needed() {
        let lines = lines();
        assert!(lines.len() >= 13, "every state: {}", lines.len());
        for (state, line, needs_you) in &lines {
            let amber = matches!(
                line.as_ref().map(|l| l.mark),
                Some(Mark::Dot(Tone::NeedsYou) | Mark::Icon(_, Tone::NeedsYou))
            );
            assert!(
                !amber || *needs_you,
                "{state} draws amber but doesn't need you"
            );
            assert_eq!(
                amber,
                state == "unknown",
                "amber exactly on the Unknown dot: {state}"
            );
        }
    }

    #[test]
    fn not_sent_uses_precondition_display_about_and_found() {
        let mut card = states()
            .into_iter()
            .find(|p| matches!(p.brief.state, ProposalState::NotSent { .. }))
            .unwrap();
        let now: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();

        // Generic fallback when no PreconditionDisplay matches: humanized name + found / failed.
        for (precondition, found, changed_at, want) in [
            (
                "custom_guard",
                Some("Never post in #random".to_owned()),
                None,
                " custom guard (Never post in #random)",
            ),
            (
                "bridge.head_sha",
                Some("9f3b2d1c0e8a7f6b5c4d3e2f1a0b9c8d7e6f5a43".to_owned()),
                None,
                " head sha (9f3b2d1)",
            ),
            (
                "custom_guard",
                None,
                Some("2026-12-15T10:04:00Z".parse().unwrap()),
                " custom guard at 10:04",
            ),
            ("custom_guard", None, None, " custom guard failed"),
        ] {
            if let ProposalState::NotSent {
                precondition: p,
                found: f,
                changed_at: c,
                ..
            } = &mut card.brief.state
            {
                *p = precondition.try_into().unwrap();
                *f = found;
                *c = changed_at;
            }
            let f = Facts {
                proposal: &card,
                hello: None,
                now,
                tz: &TimeZone::UTC,
            };
            let line = line(&f).unwrap();
            assert_eq!(
                (line.bold.as_str(), line.rest.as_str()),
                ("Not sent:", want)
            );
        }

        // When PreconditionDisplay matches `precondition`, prefer its `about` + `found`.
        card.action.as_mut().unwrap().precondition_displays.push(
            serde_json::from_value(serde_json::json!({
                "bridge": "tracker",
                "name": "issue_status",
                "about": "Issue is still In Progress.",
                "value": "In Progress"
            }))
            .unwrap(),
        );
        if let ProposalState::NotSent {
            precondition: p,
            found: f,
            changed_at: c,
            ..
        } = &mut card.brief.state
        {
            *p = "issue_status".try_into().unwrap();
            *f = Some("Done".to_owned());
            *c = None;
        }
        let l = line(&Facts {
            proposal: &card,
            hello: None,
            now,
            tz: &TimeZone::UTC,
        })
        .unwrap();
        assert_eq!(
            (l.bold.as_str(), l.rest.as_str()),
            ("Not sent:", " Issue is still In Progress (Done)")
        );
    }

    #[test]
    fn stale_recheck_counts_and_max_recheck_review() {
        let now: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
        let base = states()
            .into_iter()
            .find(|p| matches!(p.brief.state, ProposalState::Stale { .. }))
            .unwrap();
        for (count, want_bold, want_rest, want_buttons) in [
            (
                0,
                "Needs re-check",
                " · pay/api!118 changed since this was prepared",
                vec!["Re-check"],
            ),
            (
                1,
                "Needs re-check",
                " · pay/api!118 changed since this was prepared",
                vec!["Re-check (1/3)"],
            ),
            (
                2,
                "Needs re-check",
                " · pay/api!118 changed since this was prepared",
                vec!["Re-check (2/3)"],
            ),
            (
                MAX_PROPOSAL_RECHECKS,
                "Needs your review",
                " — changed 3 times",
                vec!["Edit", "Dismiss"],
            ),
        ] {
            let mut card = base.clone();
            card.brief.recheck_count = count;
            if let Some(d) = card.action.as_mut() {
                d.recheck_count = count;
            }
            let l = line(&Facts {
                proposal: &card,
                hello: None,
                now,
                tz: &TimeZone::UTC,
            })
            .unwrap();
            assert_eq!(l.mark, Mark::Icon("circle-dashed", Tone::Degraded));
            assert_eq!(l.bold, want_bold);
            assert_eq!(l.rest, want_rest);
            let buttons: Vec<&str> = l.buttons.iter().map(|(b, _)| b.as_str()).collect();
            assert_eq!(buttons, want_buttons, "count={count}");
        }
    }

    #[test]
    fn each_state_says_what_happened() {
        let words: Vec<(String, String)> = lines()
            .into_iter()
            .filter_map(|(state, line, _)| {
                line.map(|l| {
                    (
                        state,
                        format!("{}{}{}", l.bold, l.rest, l.link.unwrap_or_default()),
                    )
                })
            })
            .collect();
        let want = [
            ("counting_down", "Sends in 0:24 unless you cancel"),
            ("sending", "Sending to Slack…"),
            ("sent", "Sent at 11:24"),
            ("failed", "Not posted: the thread was archived"),
            ("not_sent", "Not sent: not replied since at 10:04"),
            (
                "unknown",
                "Did it post? Slack didn't confirm · Check in Slack",
            ),
            ("expired", "Expired before it could be sent"),
            ("deferred", "Deferred until tomorrow 9:00"),
            ("rejected", "Rejected at 11:24"),
            ("dismissed", "Dismissed at 11:24"),
            (
                "stale",
                "Needs re-check · pay/api!118 changed since this was prepared",
            ),
            (
                "hidden",
                "Hidden by your rule “Naming-only review findings” · Edit rule",
            ),
        ];
        for (state, text) in want {
            assert!(
                words.iter().any(|(s, w)| s == state && w == text),
                "{state}: {words:?}"
            );
        }
    }
    /// A withdrawn card says what happened, and offers nothing: an action names the bridge
    /// removed as the card names its source; a suggestion was no longer needed.
    #[test]
    fn a_sender_change_keeps_receipts_and_manual_outcomes_but_never_restore() {
        let mut seen = 0;
        for mut p in states() {
            p.action.as_mut().unwrap().bridge_change = Some(BridgeChange::SenderChanged);
            let line = line(&Facts {
                proposal: &p,
                hello: None,
                now: "2026-12-15T11:24:00Z".parse().unwrap(),
                tz: &TimeZone::UTC,
            })
            .unwrap();
            match p.brief.state {
                ProposalState::Sent { .. } => assert!(line.opens && !line.buttons.is_empty()),
                ProposalState::Unknown { .. } => {
                    assert_eq!(
                        line.buttons
                            .iter()
                            .map(|b| b.0.as_str())
                            .collect::<Vec<_>>(),
                        ["No", "Yes"]
                    );
                }
                ProposalState::Deferred { .. }
                | ProposalState::Rejected { .. }
                | ProposalState::Dismissed { .. }
                | ProposalState::Hidden { .. } => {
                    assert!(line.buttons.is_empty() && line.link.is_none());
                    assert!(line.rest.contains("sending account changed"));
                }
                _ => continue,
            }
            seen += 1;
        }
        assert_eq!(seen, 6);
    }

    #[test]
    fn a_withdrawn_card_says_why_and_offers_nothing() {
        let now: Timestamp = "2026-12-15T23:30:00Z".parse().unwrap();
        let withdrawn = |mut p: Proposal, why: Option<&str>| {
            let mut state = serde_json::json!({"state":"withdrawn","at":"2026-12-15T23:28:00Z"});
            if let Some(why) = why {
                state["bridge_change"] = serde_json::json!(why);
            }
            p.brief.state = serde_json::from_value(state).unwrap();
            let f = Facts {
                proposal: &p,
                hello: None,
                now,
                tz: &TimeZone::UTC,
            };
            let l = line(&f).unwrap();
            assert!(
                l.buttons.is_empty() && !l.opens && l.link.is_none(),
                "{l:?}"
            );
            assert_eq!(l.mark, Mark::Icon("circle-slash", Tone::Subtle));
            format!("{}{}", l.bold, l.rest)
        };
        let mut action = states()[0].clone();
        let What::Action(a) = &mut action.brief.what else {
            panic!("an action first");
        };
        a.bridge = serde_json::from_value(serde_json::json!("gitlab")).unwrap();
        assert_eq!(
            withdrawn(action.clone(), Some("sender_changed")),
            "Withdrawn at 23:28 · The sending account changed"
        );
        assert_eq!(
            withdrawn(action.clone(), Some("upgrade_review")),
            "Withdrawn at 23:28 · The previous sending account couldn’t be verified"
        );
        assert_eq!(
            withdrawn(action.clone(), Some("new_reason")),
            "Withdrawn at 23:28 · This action is no longer available"
        );
        assert_eq!(
            withdrawn(action, None),
            "Withdrawn at 23:28 · Gitlab was removed"
        );
        let file: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../fixtures/app/cards.json"
            ))
            .unwrap(),
        )
        .unwrap();
        let suggestion: Proposal = serde_json::from_value(file["proposals"][11].clone()).unwrap();
        assert!(matches!(suggestion.brief.what, What::Suggestion(_)));
        assert_eq!(withdrawn(suggestion, None), "No longer needed at 23:28");
    }

    /// Each line's buttons, all of them pressable: none waits for a method the local API
    /// hasn't (Try again, Prepare again, Re-check).
    #[test]
    fn each_button_has_something_to_do() {
        let buttons: Vec<(String, Vec<String>)> = lines()
            .into_iter()
            .filter_map(|(state, line, _)| {
                line.map(|l| (state, l.buttons.into_iter().map(|(b, _)| b).collect()))
            })
            .collect();
        let want: [(&str, &[&str]); 12] = [
            ("counting_down", &["Cancel"]),
            ("sending", &[]),
            ("sent", &["View in Slack"]),
            ("failed", &[]),
            ("not_sent", &["Dismiss"]),
            ("unknown", &["No", "Yes"]),
            ("expired", &[]),
            ("deferred", &["Restore"]),
            ("rejected", &["Restore"]),
            ("dismissed", &["Restore"]),
            ("stale", &["Re-check"]),
            ("hidden", &["Show anyway"]),
        ];
        for (state, labels) in want {
            assert!(
                buttons.iter().any(|(s, b)| s == state && b == labels),
                "{state}: {buttons:?}"
            );
        }
    }

    thread_local! {
        /// Each card's link words as last drawn: its text's layout, their range and colour.
        static LINKS: std::cell::RefCell<std::collections::HashMap<String, Drawn>> =
            Default::default();
    }
    type Drawn = (gpui::TextLayout, std::ops::Range<usize>, Hsla);

    pub(super) fn drew_link(
        id: &str,
        layout: gpui::TextLayout,
        range: std::ops::Range<usize>,
        color: Hsla,
    ) {
        LINKS.with(|l| l.borrow_mut().insert(id.to_owned(), (layout, range, color)));
    }

    /// The link words' colour on card `id`, as last drawn.
    fn link_color(id: &str) -> Option<Hsla> {
        LINKS.with(|l| l.borrow().get(id).map(|d| d.2))
    }

    /// The middle of the link words' first letter on card `id`, as last drawn.
    pub(crate) fn link_point(id: &str) -> Option<Point<Pixels>> {
        LINKS.with(|l| {
            let l = l.borrow();
            let (layout, range, _) = l.get(id)?;
            let at = layout.position_for_index(range.start)?;
            Some(point(at.x + px(3.), at.y + layout.line_height() / 2.))
        })
    }

    fn unknown_line(p: &Proposal) -> Line {
        line(&Facts {
            proposal: p,
            hello: None,
            now: "2026-12-15T11:24:00Z".parse().unwrap(),
            tz: &TimeZone::UTC,
        })
        .unwrap()
    }

    fn with_place_url(mut p: Proposal, url: Option<&str>) -> Proposal {
        let place = p.brief.place.as_mut().unwrap();
        place.url = url.map(|u| serde_json::from_value(serde_json::json!(u)).unwrap());
        p
    }

    /// "Check in Slack" opens the target's page as its bridge gave it, and only a web page.
    #[test]
    fn check_in_opens_only_the_targets_web_page() {
        let unknown = states().remove(6);
        assert!(matches!(unknown.brief.state, ProposalState::Unknown { .. }));
        let l = unknown_line(&unknown);
        assert_eq!(l.link.as_deref(), Some("Check in Slack"));
        assert_eq!(
            l.opens_link.as_deref(),
            Some("https://acme.slack.com/archives/C0123")
        );
        for odd in [
            None,
            Some("slack://channel?id=C0123"),
            Some("file:///etc/passwd"),
        ] {
            let l = unknown_line(&with_place_url(unknown.clone(), odd));
            assert_eq!(l.link.as_deref(), Some("Check in Slack"), "{odd:?}");
            assert_eq!(l.opens_link, None, "{odd:?}");
        }
        let mut no_place = unknown.clone();
        no_place.brief.place = None;
        assert_eq!(unknown_line(&no_place).opens_link, None);
        // A push asks the same, of its MR.
        let mut push = crate::inbox::push::tests::pushes().remove(0);
        push.brief.state = unknown.brief.state.clone();
        let l = unknown_line(&push);
        assert_eq!(l.link.as_deref(), Some("Check in Gitlab"));
        assert_eq!(
            l.opens_link.as_deref(),
            Some("https://gitlab.acme.dev/pay/api/-/merge_requests/120")
        );
        // A non-push Unknown ignores any reason and keeps its bridge-specific wording.
        let mut with_reason = unknown.clone();
        if let ProposalState::Unknown { reason, .. } = &mut with_reason.brief.state {
            *reason = Some("Permission denied (publickey)".into());
        }
        let l = unknown_line(&with_reason);
        assert_eq!(l.bold, "Did it post?");
        assert_eq!(l.rest, " Slack didn't confirm · ");
        assert_eq!(l.link.as_deref(), Some("Check in Slack"));
        // Nothing else opens a page from the line's words.
        for (state, l, _) in lines() {
            if state != "unknown" {
                assert_eq!(l.and_then(|l| l.opens_link), None, "{state}");
            }
        }
    }

    /// Clicking the words opens exactly the target's page; without one they are quiet, and a
    /// click there opens nothing.
    #[gpui::test]
    fn clicking_check_in_opens_the_target(cx: &mut gpui::TestAppContext) {
        let p = states().remove(6);
        let id = p.brief.id.as_str().to_owned();
        let (_, cx) = crate::inbox::push::tests::opened(cx, p);
        let at = link_point(&id).unwrap();
        let link = cx.update(|_, cx| cx.theme().link);
        assert_eq!(link_color(&id), Some(link));
        assert_eq!(cx.opened_url(), None);
        cx.simulate_click(at, gpui::Modifiers::none());
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://acme.slack.com/archives/C0123")
        );
    }

    #[gpui::test]
    fn check_in_without_a_page_is_quiet_and_opens_nothing(cx: &mut gpui::TestAppContext) {
        let p = with_place_url(states().remove(6), None);
        let id = p.brief.id.as_str().to_owned();
        let (_, cx) = crate::inbox::push::tests::opened(cx, p);
        let at = link_point(&id).unwrap();
        let muted = cx.update(|_, cx| cx.theme().muted_foreground);
        assert_eq!(link_color(&id), Some(muted));
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(cx.opened_url(), None);
    }
}
