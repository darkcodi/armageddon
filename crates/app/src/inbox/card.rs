//! A proposal as the Inbox shows it (DESIGN §Layout, Card; §Behaviour): its title, one line
//! naming the source, the place and whom it acts as, the exact preview, then ⋯, Edit and Approve
//! (or the line saying where it is), and Details.

use std::rc::Rc;

use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::bridges::HelloFacts;
use armageddon_proto::local_api::proposals::{Proposal, ProposalState, Suggestion, What};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use jiff::tz::TimeZone;
use serde_json::Value;

use crate::clock::Clock;
use crate::identity;
use crate::inbox::details;
use crate::inbox::look::preview_box;
use crate::inbox::preview::{self, Facts, Hooks, View};
use crate::inbox::state_line;
use crate::inbox::title::title;
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, IconSize, StyledExt as _, icon, text,
};

/// The card's size: in the Inbox's content, or small, as the states sheet draws each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Full,
    Compact,
}

pub struct Card {
    proposal: Proposal,
    hello: Option<HelloFacts>,
    /// The bridge's name, for "Slack" and "View in Slack".
    source: String,
    size: Size,
    view: View,
    details: bool,
    risk: bool,
    menu: bool,
    /// Your text as a field, while you edit it.
    edit: Option<Entity<TextareaState>>,
    details_focus: FocusHandle,
    risk_focus: FocusHandle,
    more_focus: FocusHandle,
    /// The card's own: Enter on its row gives it the keys.
    focus: FocusHandle,
}

impl Card {
    pub fn new(proposal: Proposal, bridges: &[Bridge], size: Size, cx: &mut Context<Self>) -> Self {
        let bridge = match &proposal.brief.what {
            What::Action(a) => bridges.iter().find(|b| b.id == a.bridge),
            What::Suggestion(_) => None,
        };
        let source = match &proposal.brief.what {
            What::Action(a) => a.bridge.as_str().to_owned(),
            What::Suggestion(_) => String::new(),
        };
        Self {
            hello: bridge.and_then(|b| b.hello.clone()),
            source,
            proposal,
            size,
            view: View {
                compact: size == Size::Compact,
                ..View::default()
            },
            details: false,
            risk: false,
            menu: false,
            edit: None,
            details_focus: cx.focus_handle(),
            risk_focus: cx.focus_handle(),
            more_focus: cx.focus_handle(),
            focus: cx.focus_handle(),
        }
    }

    pub fn proposal(&self) -> &Proposal {
        &self.proposal
    }

    pub fn details_open(&self) -> bool {
        self.details
    }

    pub fn show_details(&mut self, open: bool, cx: &mut Context<Self>) {
        self.details = open;
        cx.notify();
    }

    /// Shows the raw text (⋯ › Show raw), the long message whole, or the sheet's diff excerpt.
    pub fn set_view(&mut self, raw: bool, unfolded: bool, excerpt: bool, cx: &mut Context<Self>) {
        self.view = View {
            raw,
            unfolded,
            excerpt,
            ..self.view
        };
        cx.notify();
    }

    fn facts<'a>(&'a self, tz: &'a TimeZone, cx: &App) -> Facts<'a> {
        Facts {
            proposal: &self.proposal,
            hello: self.hello.as_ref(),
            now: Clock::current(cx),
            tz,
        }
    }

    /// Whether Edit is offered: the payload has a text of yours, and it waits for you.
    pub fn editable(&self) -> bool {
        let tz = TimeZone::UTC;
        let f = Facts {
            proposal: &self.proposal,
            hello: self.hello.as_ref(),
            now: jiff::Timestamp::UNIX_EPOCH,
            tz: &tz,
        };
        matches!(self.proposal.brief.state, ProposalState::Pending)
            && f.payload().as_ref().and_then(preview::text_field).is_some()
            && preview::raw_text(&f).is_some()
    }

    #[cfg(test)]
    fn editor_state(&self) -> Option<Entity<TextareaState>> {
        self.edit.clone()
    }

    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    /// Your text becomes a field in place, holding it as it is.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() || self.edit.is_some() {
            return;
        }
        let tz = TimeZone::UTC;
        let text = preview::raw_text(&self.facts(&tz, cx)).unwrap_or_default();
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 20)
                .default_value(text)
        });
        window.focus(&gpui::Focusable::focus_handle(state.read(cx), cx), cx);
        self.edit = Some(state);
        self.menu = false;
        cx.notify();
    }

    /// Cancel: the text as it was, the buttons back.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        cx.notify();
    }

    /// What approving now would approve: the payload with your text as the field holds it, and
    /// nothing else changed (I1).
    pub fn edited_payload(&self, cx: &App) -> Option<Value> {
        let detail = self.proposal.action.as_ref()?;
        let What::Action(brief) = &self.proposal.brief.what else {
            return None;
        };
        match &self.edit {
            None => Some(detail.payload.clone()),
            Some(edit) => preview::edited(&brief.kind, &detail.payload, &edit.read(cx).value()),
        }
    }

    /// The edit field (`.edit-field`): at the text's size and place, the ring around it.
    fn editor(&self, state: &Entity<TextareaState>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let size = if self.size == Size::Compact { 13. } else { 15. };
        v_flex()
            .mt(px(2.))
            .mx(px(-10.))
            // `.edit-field`'s 8/10 padding, less the border's 1 px, the textarea's 4 across and
            // the pixel it keeps above and below its lines.
            .px(px(5.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(states.input_background.0)
            .border_1()
            .border_color(theme.ring)
            .shadow(vec![gpui::BoxShadow {
                color: theme.selection,
                offset: gpui::point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(3.),
                inset: false,
            }])
            .typed()
            .text_size(px(size))
            .line_height(px(ui::line_height(size)))
            .child(
                // Its text wraps 10 px short of its right edge (gpui-base's RIGHT_MARGIN), so
                // it reaches that far past the field's padding to wrap where the text did.
                div().mr(px(-10.)).child(
                    Textarea::new(state)
                        .appearance(false)
                        .xsmall()
                        .text_size(px(size))
                        .line_height(px(ui::line_height(size))),
                ),
            )
            .into_any_element()
    }

    fn meta(&self, f: &Facts, cx: &App) -> Vec<String> {
        match &self.proposal.brief.what {
            What::Suggestion(_) => {
                vec!["Suggestion".to_owned(), "stays on this machine".to_owned()]
            }
            What::Action(_) => {
                let _ = cx;
                let mut parts = vec![identity::source_display_name(&self.source)];
                if let Some(place) = &self.proposal.brief.place {
                    parts.push(place.label.clone());
                }
                if let Some(handle) = f.handle() {
                    parts.push(format!("as @{handle}"));
                }
                parts
            }
        }
    }

    fn acts(&self, cx: &mut Context<Self>, window: &Window) -> AnyElement {
        let main = ButtonHeight::Main;
        let id = self.proposal.brief.id.as_str().to_owned();
        let row = h_flex()
            .w_full()
            .justify_end()
            .gap(px(8.))
            .mt(px(if self.size == Size::Compact { 12. } else { 16. }));
        if self.edit.is_some() {
            return row
                .child(
                    ui::button(
                        SharedString::from(format!("{id}-cancel")),
                        "Cancel",
                        ButtonKind::Secondary,
                        main,
                        ButtonState::Ready,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                )
                .child(ui::button(
                    SharedString::from(format!("{id}-approve")),
                    "Approve",
                    ButtonKind::Primary,
                    main,
                    ButtonState::Ready,
                    cx,
                ))
                .into_any_element();
        }
        if let What::Suggestion(s) = &self.proposal.brief.what {
            let accept = match s {
                Suggestion::WorkstreamStart { .. } => "Start workstream",
                Suggestion::RuleAdd { .. } => "Add rule",
                Suggestion::BridgeSetup { .. } => "Open settings",
            };
            return row
                .child(ui::button(
                    SharedString::from(format!("{id}-not-now")),
                    "Not now",
                    ButtonKind::Secondary,
                    main,
                    ButtonState::Ready,
                    cx,
                ))
                .child(ui::button(
                    SharedString::from(format!("{id}-accept")),
                    accept,
                    ButtonKind::Primary,
                    main,
                    ButtonState::Ready,
                    cx,
                ))
                .into_any_element();
        }
        let surface = cx.theme().background;
        let more = ui::icon_button_sized(
            SharedString::from(format!("{id}-more")),
            "ellipsis",
            IconSize::Large,
            &self.more_focus,
            surface,
            window,
            cx,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.menu = !this.menu;
            cx.notify();
        }));
        let menu = self.menu.then(|| self.more_menu(cx));
        row.child(div().relative().child(more).children(menu))
            .when(self.editable(), |s| {
                s.child(
                    ui::button(
                        SharedString::from(format!("{id}-edit")),
                        "Edit",
                        ButtonKind::Secondary,
                        main,
                        ButtonState::Ready,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.edit(window, cx))),
                )
            })
            .child(ui::button(
                SharedString::from(format!("{id}-approve")),
                "Approve",
                ButtonKind::Primary,
                main,
                ButtonState::Ready,
                cx,
            ))
            .into_any_element()
    }

    /// ⋯'s menu: the raw text, or the preview again.
    fn more_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let words = if self.view.raw {
            "Show preview"
        } else {
            "Show raw"
        };
        v_flex()
            .absolute()
            .top(px(36.))
            .left_0()
            .min_w(px(220.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(theme.popover)
            .shadow_lg()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .id("show-raw")
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .hover(|s| s.bg(theme.accent))
                    .child(text(13., 400, theme.popover_foreground, words))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = false;
                        cx.notify();
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view.raw = !this.view.raw;
                        this.menu = false;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn details(&self, f: &Facts, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let packet = &self.proposal.action.as_ref()?.packet;
        let theme = cx.theme();
        let states = States::current(cx);
        let (muted, fg, subtle) = (
            theme.muted_foreground,
            theme.foreground,
            states.foreground_subtle.0,
        );
        let hint = if self.details {
            None
        } else {
            details::hint(packet)
        };
        let toggle = cx.listener(|this, _, _, cx| {
            this.details = !this.details;
            cx.notify();
        });
        let row = ui::disclosure_hinted(
            "details",
            "Details",
            hint,
            self.details,
            &self.details_focus,
            window,
            cx,
        )
        .on_click(toggle);
        let mut column = v_flex().w_full().mt(px(32.)).child(div().child(row));
        #[cfg(test)]
        {
            column = column.debug_selector(|| "details".to_owned());
        }
        if !self.details {
            return Some(column.into_any_element());
        }
        let section = |head: &str, body: AnyElement| {
            v_flex()
                .w_full()
                .child(text(12., 500, muted, head.to_owned()).mb(px(8.)))
                .child(body)
        };
        let para = |s: &str| text(13., 400, fg, s.to_owned()).into_any_element();
        let mut det = v_flex().w_full().mt(px(16.)).gap(px(24.));
        det = det.child(section("Why now", para(&packet.why_now)));
        let sent = preview::raw_text(f);
        if let Some(summary) = details::summary(packet, sent.as_deref()) {
            det = det.child(section("Summary", para(summary)));
        }
        if !packet.sources.is_empty() {
            let rows = packet.sources.iter().enumerate().map(|(i, s)| {
                let end = s.note.clone().or_else(|| {
                    s.at.as_ref().map(|t| {
                        t.as_jiff()
                            .to_zoned_datetime(f.tz.clone())
                            .strftime("%H:%M")
                            .to_string()
                    })
                });
                let sha_like = end
                    .as_deref()
                    .is_some_and(|e| e.len() >= 7 && e.chars().all(|c| c.is_ascii_hexdigit()));
                h_flex()
                    .id(SharedString::from(format!("source-{i}")))
                    .w_full()
                    .min_h(px(36.))
                    .px(px(12.))
                    .py(px(8.))
                    .gap(px(12.))
                    .rounded(px(8.))
                    .hover(|st| st.bg(theme.list_hover))
                    .children(s.bridge.as_ref().map(|b| ui::monogram(b.as_str(), 20., cx)))
                    .child(div().flex_1().min_w_0().child(crate::inbox::look::cut(
                        13.,
                        400,
                        fg,
                        s.label.clone(),
                    )))
                    .children(end.map(|e| {
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(muted)
                            .tabular()
                            .when(sha_like, |d| d.mono())
                            .child(e)
                    }))
                    .when(s.url.is_some(), |r| {
                        r.child(icon("arrow-up-right", 14, subtle))
                    })
            });
            det = det.child(section(
                "Sources",
                v_flex().mx(px(-12.)).children(rows).into_any_element(),
            ));
        }
        if !packet.checked.is_empty() {
            let claims = packet.checked.iter().enumerate().map(|(i, c)| {
                let (glyph, color, tip) = if c.verified {
                    ("check", states.good.foreground.0, "Checked")
                } else {
                    ("circle-dashed", states.degraded.foreground.0, "Not checked")
                };
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .when(i > 0, |s| s.mt(px(8.)))
                    .child(
                        div()
                            .id(SharedString::from(format!("claim-{i}")))
                            .mt(px(2.))
                            .child(icon(glyph, 16, color))
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                            }),
                    )
                    .child(text(13., 400, fg, c.text.clone()).flex_1().min_w_0())
            });
            det = det.child(section(
                "Checked",
                v_flex().w_full().children(claims).into_any_element(),
            ));
        }
        if packet.risk.is_some() || !packet.alternatives.is_empty() {
            let mut risk = v_flex().w_full().child(
                ui::disclosure_hinted(
                    "risk",
                    "Risk and alternatives",
                    None,
                    self.risk,
                    &self.risk_focus,
                    window,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.risk = !this.risk;
                    cx.notify();
                })),
            );
            if self.risk {
                if let Some(r) = &packet.risk {
                    risk = risk.child(div().mt(px(8.)).child(para(r)));
                }
                for alt in &packet.alternatives {
                    risk = risk.child(div().mt(px(8.)).child(para(alt)));
                }
            }
            det = det.child(risk);
        }
        let (who, session) = details::origin(packet, f.now, f.tz);
        det = det.child(
            h_flex()
                .gap(px(6.))
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(muted)
                .child(who)
                .when(session, |s| {
                    s.child("·")
                        .child(div().text_color(theme.link).child("View session"))
                }),
        );
        column = column.child(det);
        Some(column.into_any_element())
    }
}

impl gpui::Focusable for Card {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Card {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tz = TimeZone::system();
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let subtle = states.foreground_subtle.0;
        let compact = self.size == Size::Compact;
        let card_title = title(&self.proposal, self.hello.as_ref());
        let hooks = Hooks {
            editor: self.edit.as_ref().map(|e| self.editor(e, cx)),
            unfold: Some(Rc::new({
                let card = cx.entity().downgrade();
                move |_: &mut Window, cx: &mut App| {
                    card.update(cx, |this, cx| {
                        this.view.unfolded = true;
                        cx.notify();
                    })
                    .ok();
                }
            })),
        };
        let f = self.facts(&tz, cx);
        let meta = self.meta(&f, cx);
        let shown = if let What::Suggestion(s) = &self.proposal.brief.what {
            suggestion(&self.proposal, s, compact, f.now, &tz, cx)
        } else {
            let evidence = if compact {
                Vec::new()
            } else {
                preview::evidence(&f, cx)
            };
            v_flex()
                .w_full()
                .child(preview::preview(&f, self.view, hooks, cx))
                .children(evidence)
                .into_any_element()
        };
        let line = state_line::line(&f);
        let id = self.proposal.brief.id.as_str().to_owned();
        let transient = matches!(
            self.proposal.brief.state,
            ProposalState::CountingDown { .. } | ProposalState::Sending { .. }
        );
        // Editing replaces the card's acts, Details with them (`inbox-edit`).
        let details = if compact || transient || self.edit.is_some() {
            None
        } else {
            self.details(&f, window, cx)
        };
        // The small card's meta is one line of text (`.mini-m`); the full card's, a row of its
        // parts 6 apart with quieter dots between.
        let mini_meta = meta.join(" · ");
        let meta_line =
            h_flex()
                .gap(px(6.))
                .flex_wrap()
                .children(meta.into_iter().enumerate().flat_map(|(i, m)| {
                    let sep =
                        (i > 0).then(|| div().text_color(subtle).child("·").into_any_element());
                    sep.into_iter()
                        .chain(std::iter::once(div().child(m).into_any_element()))
                }));
        let acts = match &line {
            Some(l) => state_line::draw(l, &id, compact, cx),
            None => self.acts(cx, window),
        };
        let column = if compact {
            v_flex()
                .w_full()
                .child(text(15., 600, theme.foreground, card_title))
                .child(text(12., 400, theme.muted_foreground, mini_meta).mb(px(12.)))
                .child(shown)
                .child(acts)
        } else {
            v_flex()
                .w_full()
                .max_w(px(680.))
                .child(text(22., 600, theme.foreground, card_title).mb(px(4.)))
                .child(
                    meta_line
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(theme.muted_foreground),
                )
                .child(div().mt(px(24.)).w_full().child(shown))
                .child(acts)
                .children(details)
        };
        if compact {
            column.track_focus(&self.focus).into_any_element()
        } else {
            h_flex()
                .track_focus(&self.focus)
                .w_full()
                .justify_center()
                .px(px(40.))
                .pt(px(28.))
                .pb(px(48.))
                .child(column)
                .into_any_element()
        }
    }
}

/// A suggestion: what accepting it starts, on this machine.
fn suggestion(
    proposal: &Proposal,
    s: &Suggestion,
    compact: bool,
    now: jiff::Timestamp,
    tz: &TimeZone,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let muted = theme.muted_foreground;
    let kv = |k: &str, v: AnyElement| {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(24.))
            .child(
                text(13., 400, muted, k.to_owned())
                    .w(px(crate::inbox::look::width_of("Goal", 13., cx)
                        .max(crate::inbox::look::width_of("Links", 13., cx))
                        .max(crate::inbox::look::width_of("State", 13., cx))
                        .ceil()))
                    .flex_none(),
            )
            .child(div().flex_1().min_w_0().child(v))
    };
    let body = match s {
        Suggestion::WorkstreamStart {
            title: name,
            goal,
            links,
            state,
        } => {
            let cause = match &proposal.brief.cause {
                Some(armageddon_proto::local_api::proposals::Cause::Assigned { by, at }) => {
                    Some(format!(
                        "· assigned to you by {} {}",
                        crate::inbox::title::first_name(by),
                        crate::inbox::look::ago(at.as_jiff(), now, tz)
                    ))
                }
                _ => None,
            };
            use crate::model::WorkstreamState as Glyph;
            use armageddon_proto::local_api::workstreams::WorkstreamState as Proto;
            let (glyph, state_words) = match state {
                Proto::Next => (Glyph::Next, "Next"),
                Proto::Doing => (Glyph::Working, "Doing"),
                Proto::Waiting => (Glyph::Waiting, "Waiting"),
                Proto::Done => (Glyph::Done, "Done"),
                Proto::Archived => (Glyph::Done, "Archived"),
            };
            v_flex()
                .w_full()
                .child(
                    h_flex()
                        .gap(px(8.))
                        .mb(px(16.))
                        .child(ui::state_glyph(glyph, cx))
                        .child(text(15., 500, theme.foreground, name.clone())),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .children(goal.as_ref().map(|g| {
                            kv(
                                "Goal",
                                text(13., 400, theme.foreground, g.clone()).into_any_element(),
                            )
                        }))
                        .children(links.first().map(|l| {
                            kv(
                                "Links",
                                h_flex()
                                    .gap(px(8.))
                                    .child(ui::monogram(l.system(), 16., cx))
                                    .child(text(13., 400, theme.foreground, l.key().to_owned()))
                                    .children(
                                        cause
                                            .clone()
                                            .map(|c| text(13., 400, states.foreground_subtle.0, c)),
                                    )
                                    .into_any_element(),
                            )
                        }))
                        .child(kv(
                            "State",
                            text(13., 400, theme.foreground, state_words).into_any_element(),
                        )),
                )
                .into_any_element()
        }
        Suggestion::RuleAdd {
            name, dismissed, ..
        } => v_flex()
            .w_full()
            .gap(px(8.))
            .child(kv(
                "Rule",
                text(13., 400, theme.foreground, name.clone()).into_any_element(),
            ))
            .child(kv(
                "Dismissed",
                text(13., 400, theme.foreground, dismissed.to_string()).into_any_element(),
            ))
            .into_any_element(),
        Suggestion::BridgeSetup { bridge } => text(
            13.,
            400,
            theme.foreground,
            format!(
                "{} needs its settings",
                identity::source_display_name(bridge.as_str())
            ),
        )
        .into_any_element(),
    };
    preview_box(compact, cx).child(body).into_any_element()
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;

    use gpui::{TestAppContext, VisualTestContext, point};

    use crate::inbox::flow::{self, probe};
    use gpui_component::Root;

    use super::*;

    /// The Nth proposal of `cards.json` as the Inbox's card, in a window, at the fixture's now.
    fn opened(cx: &mut TestAppContext, n: usize) -> (Entity<Card>, &mut VisualTestContext) {
        opened_with(cx, n, |_| {})
    }

    /// The same, the proposal changed as JSON first.
    pub(in crate::inbox) fn opened_with(
        cx: &mut TestAppContext,
        n: usize,
        change: impl FnOnce(&mut Value),
    ) -> (Entity<Card>, &mut VisualTestContext) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("cards.json")).unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(Clock::Fixed(fixture.now));
        });
        let mut v = serde_json::to_value(&fixture.api.proposals[n]).unwrap();
        change(&mut v);
        let proposal: Proposal = serde_json::from_value(v).unwrap();
        let bridges = fixture.api.bridges.clone();
        let mut card = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let c = cx.new(|cx| Card::new(proposal, &bridges, Size::Full, cx));
            card = Some(c.clone());
            Root::new(c, window, cx)
        });
        cx.run_until_parked();
        (card.unwrap(), cx)
    }

    #[gpui::test]
    fn details_open_shut_and_say_what_wasnt_checked(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        card.read_with(cx, |card, _| {
            assert!(!card.details_open());
            let packet = &card.proposal().action.as_ref().unwrap().packet;
            assert_eq!(
                details::hint(packet).as_deref(),
                Some("1 claim not checked")
            );
        });
    }

    #[gpui::test]
    fn approving_while_editing_approves_the_text_alone(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        let before = card
            .read_with(cx, |card, cx| card.edited_payload(cx))
            .unwrap();
        card.update_in(cx, |card, window, cx| card.edit(window, cx));
        assert!(card.read_with(cx, |card, _| card.editing()));
        let field = card.read_with(cx, |card, _| card.editor_state()).unwrap();
        field.update_in(cx, |field, window, cx| {
            field.set_value("Merged by Wednesday.", window, cx)
        });
        let after = card
            .read_with(cx, |card, cx| card.edited_payload(cx))
            .unwrap();
        let mut want = before.clone();
        want["text"] = Value::String("Merged by Wednesday.".into());
        assert_eq!(after, want);
        // Cancel: what it approves is as prepared again.
        card.update(cx, |card, cx| card.cancel(cx));
        assert_eq!(
            card.read_with(cx, |card, cx| card.edited_payload(cx))
                .unwrap(),
            before
        );
    }

    #[gpui::test]
    fn an_mr_approval_has_no_edit(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 8);
        card.update_in(cx, |card, window, cx| card.edit(window, cx));
        assert!(card.read_with(cx, |card, _| !card.editable() && !card.editing()));
    }

    /// Draws the window again, and gives what its text drew.
    fn redrawn(cx: &mut VisualTestContext) -> Vec<probe::Drawn> {
        probe::take();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        probe::take()
    }

    /// A word wider than the line breaks inside itself, within the preview: every character
    /// you approve is drawn (I1), in your text, in the thread's messages and in Show raw.
    #[gpui::test]
    fn a_word_wider_than_the_line_stays_inside_the_preview(cx: &mut TestAppContext) {
        let word = format!(
            "https://grafana.acme.dev/d/5xx?var-host={}",
            "x".repeat(260)
        );
        assert_eq!(word.len(), 300);
        let text = format!("Yes, the 5xx by host are here: {word} and the fix is in pay/api!123.");
        let (card, cx) = opened_with(cx, 0, |v| {
            v["action"]["payload"]["text"] = Value::String(text.clone());
            v["action"]["context"]["events"][0]["event"]["text"] =
                Value::String(format!("See {word}"));
        });
        let drawn = redrawn(cx);
        let preview = cx.debug_bounds("preview").expect("a preview");
        assert!(preview.size.width < px(700.), "{preview:?}");
        let yours = drawn.iter().find(|d| d.text.starts_with("Yes,")).unwrap();
        assert_eq!(yours.text, text.replace(' ', ""), "every character drawn");
        assert!(yours.rows >= 4, "{yours:?}");
        let theirs = drawn.iter().find(|d| d.text.starts_with("See")).unwrap();
        assert_eq!(theirs.text, format!("See{word}"));
        for d in &drawn {
            assert!(d.right <= preview.right(), "{d:?} past {preview:?}");
            assert!(
                d.bounds.right() <= preview.right(),
                "{d:?} past {preview:?}"
            );
        }
        card.update(cx, |card, cx| card.set_view(true, false, false, cx));
        redrawn(cx);
        let preview = cx.debug_bounds("preview").expect("a preview");
        let raw = cx.debug_bounds("raw").expect("the raw text");
        assert!(raw.right() <= preview.right(), "{raw:?} past {preview:?}");
        assert!(raw.size.height >= px(80.), "wrapped: {raw:?}");
    }

    /// A long message folds at the lines it draws at the card's width, and says how many.
    #[gpui::test]
    fn a_message_folds_at_the_lines_it_draws(cx: &mut TestAppContext) {
        // One paragraph of 511 characters: no line break, many lines drawn.
        let para = format!("{}x", "word ".repeat(102));
        assert_eq!(para.len(), 511);
        let (card, cx) = opened_with(cx, 10, |v| {
            v["action"]["payload"]["text"] = Value::String(para.clone());
        });
        let drawn = redrawn(cx);
        let yours = drawn.iter().find(|d| d.text.starts_with("word")).unwrap();
        assert!(yours.rows > flow::FOLD_LINES, "{yours:?}");
        assert_eq!(yours.link, Some(flow::fold_words(yours.rows)));
        // Show all: the whole message, no fold.
        let at = point(yours.bounds.left() + px(8.), yours.bounds.bottom() - px(8.));
        cx.simulate_click(at, gpui::Modifiers::none());
        assert!(card.read_with(cx, |card, _| card.view.unfolded));
        let drawn = redrawn(cx);
        let whole = drawn.iter().find(|d| d.text.starts_with("word")).unwrap();
        assert_eq!((whole.link.as_deref(), whole.rows), (None, yours.rows));
    }

    #[gpui::test]
    fn three_lines_that_wrap_fold_at_what_they_draw(cx: &mut TestAppContext) {
        let line = "word ".repeat(60);
        let three = [line.trim_end(); 3].join("\n");
        let (_, cx) = opened_with(cx, 10, |v| {
            v["action"]["payload"]["text"] = Value::String(three);
        });
        let drawn = redrawn(cx);
        let yours = drawn.iter().find(|d| d.text.starts_with("word")).unwrap();
        assert!(yours.rows > flow::FOLD_LINES, "{yours:?}");
        assert_eq!(yours.link, Some(flow::fold_words(yours.rows)));
    }

    #[gpui::test]
    fn a_short_message_doesnt_fold(cx: &mut TestAppContext) {
        let (_, cx) = opened_with(cx, 10, |v| {
            v["action"]["payload"]["text"] = Value::String("Short.\nTwo.\nThree.".into());
        });
        let drawn = redrawn(cx);
        let yours = drawn.iter().find(|d| d.text.starts_with("Short")).unwrap();
        assert_eq!((yours.rows, yours.link.as_deref()), (3, None));
    }

    /// Editing replaces the card's acts, Details with them (`inbox-edit`); Cancel brings it back.
    #[gpui::test]
    fn details_go_while_editing(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        redrawn(cx);
        assert!(cx.debug_bounds("details").is_some());
        card.update_in(cx, |card, window, cx| card.edit(window, cx));
        redrawn(cx);
        assert!(cx.debug_bounds("details").is_none());
        card.update(cx, |card, cx| card.cancel(cx));
        redrawn(cx);
        assert!(cx.debug_bounds("details").is_some());
    }

    /// ⋯ › Show raw on a card with no text shows its payload.
    #[gpui::test]
    fn show_raw_on_an_approval_shows_its_payload(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 8);
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_none());
        card.update(cx, |card, cx| card.set_view(true, false, false, cx));
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_some());
    }
}
