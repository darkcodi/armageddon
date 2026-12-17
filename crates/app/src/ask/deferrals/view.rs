use super::*;
use crate::inbox::{look::rich, markdown};

fn deadline(until: Timestamp) -> String {
    let instant = until.as_jiff();
    if instant.subsec_nanosecond() != 0 || instant.as_second() % 60 != 0 {
        return instant.to_string();
    }
    instant
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%a %-d %b %Y, %H:%M UTC%:z")
        .to_string()
}

fn label(item: &SuggestionItem) -> String {
    match &item.suggestion {
        Suggestion::WorkstreamStart { title, .. } => format!("Start workstream {}", visible(title)),
        Suggestion::BridgeSetup { bridge } => format!("Set up {}", visible(bridge.as_str())),
        Suggestion::RuleAdd { name, .. } => format!("Add rule {}", visible(name)),
    }
}

fn button(
    id: &'static str,
    title: impl Into<SharedString>,
    primary: bool,
    cx: &Context<Shell>,
    press: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) -> AnyElement {
    let t = cx.theme();
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .h(px(30.))
        .px(px(10.))
        .rounded(px(8.))
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .focus_ring(cx)
        .when(primary, |b| {
            b.bg(t.primary).hover(|b| b.bg(t.primary_hover))
        })
        .when(!primary, |b| b.hover(|b| b.bg(t.secondary_hover)))
        .child(text(
            13.,
            500,
            if primary {
                t.primary_foreground
            } else {
                t.primary
            },
            title,
        ))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|s, _, w, _| {
                w.prevent_default();
                if let Some(p) = &mut s.ask {
                    p.held = false;
                }
            }),
        )
        .on_click(cx.listener(move |s, e: &gpui::ClickEvent, w, cx| {
            if e.click_count() <= 1 {
                press(s, w, cx)
            }
        }))
        .into_any_element()
}

impl Panel {
    pub(in crate::shell::ask) fn review_panel(&self, cx: &Context<Shell>) -> Option<AnyElement> {
        let review = self.local.review.as_ref()?;
        let generation = self.local.generation;
        let t = cx.theme();
        let scroll = review.scroll.clone();
        let mut panel = v_flex()
            .id("defer-review")
            .debug_selector(|| "defer-review".into())
            .w_full()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .track_focus(&review.focus)
            .tab_stop(false)
            .on_key_down(move |e, w, cx| {
                let page = scroll.bounds().size.height - px(28.);
                let mut at = scroll.offset();
                match e.keystroke.key.as_str() {
                    "down" => at.y -= px(32.),
                    "up" => at.y += px(32.),
                    "pagedown" => at.y -= page,
                    "pageup" => at.y += page,
                    "home" => at.y = px(0.),
                    "end" => at.y = -scroll.max_offset().y,
                    _ => return,
                }
                scroll.set_offset(at);
                w.refresh();
                cx.stop_propagation();
            })
            .child(text(15., 500, t.foreground, COMMAND).flex_none());
        let mut actions = h_flex().flex_none().justify_end().gap(px(8.)).child(button(
            "defer-cancel",
            "Cancel",
            false,
            cx,
            move |s, w, cx| {
                if s.ask
                    .as_ref()
                    .is_some_and(|p| p.local.generation == generation)
                {
                    s.cancel_deferral(w, cx);
                }
            },
        ));
        let result = match &review.result {
            _ if Some(review.version) != self.version(cx) => Err(CHANGED),
            Some(Ok(v)) if v.until.as_jiff() <= Clock::current(cx) => Err(CHANGED),
            Some(Ok(v)) => Ok(v),
            Some(Err(msg)) => Err(*msg),
            None => Err("Loading suggestions…"),
        };
        match result {
            Err(msg) => {
                panel = panel.child(
                    text(13., 400, t.muted_foreground, msg)
                        .when(review.result.is_some(), |v| {
                            v.debug_selector(|| "defer-info".into())
                        })
                        .flex_1(),
                )
            }
            Ok(v) => {
                let mut list = v_flex()
                    .id("defer-items")
                    .overflow_y_scroll()
                    .track_scroll(&review.scroll)
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .gap(px(8.));
                for (i, item) in v.items.iter().enumerate() {
                    list = list.child(
                        v_flex()
                            .debug_selector(move || format!("defer-item-{i}"))
                            .w_full()
                            .flex_none()
                            .rounded(px(10.))
                            .bg(t.background)
                            .p(px(12.))
                            .gap(px(4.))
                            .child(rich(&markdown::plain(&label(item)), 13., t.foreground, cx))
                            .child(text(
                                12.,
                                400,
                                t.muted_foreground,
                                item.id.as_str().to_owned(),
                            ))
                            .when(item.held, |b| {
                                b.child(
                                    text(12., 500, t.muted_foreground, "Held by Focus")
                                        .debug_selector(move || format!("defer-held-{i}")),
                                )
                            }),
                    );
                }
                panel = panel
                    .child(
                        text(
                            13.,
                            400,
                            t.muted_foreground,
                            format!("Until {}", deadline(v.until)),
                        )
                        .flex_none()
                        .debug_selector(|| "defer-until".into()),
                    )
                    .child(list);
                if self.can_preview(cx) {
                    actions = actions.child(button(
                        "defer-confirm",
                        if v.items.len() == 1 {
                            "Defer 1 suggestion".to_owned()
                        } else {
                            format!("Defer all {}", v.items.len())
                        },
                        true,
                        cx,
                        move |s, w, cx| s.confirm_deferral(generation, w, cx),
                    ));
                }
            }
        }
        Some(panel.child(actions).into_any_element())
    }

    pub(in crate::shell::ask) fn receipt_panel(&self, cx: &Context<Shell>) -> Option<AnyElement> {
        let t = cx.theme();
        let l = &self.local;
        let generation = l.generation;
        if !l.writing
            && let Some(write) = &l.pending
        {
            let msg = match write {
                Write::Apply(..) => "Couldn’t confirm the deferral.",
                Write::Undo(..) => "Couldn’t confirm Undo.",
            };
            let mut actions = h_flex().justify_end().gap(px(4.)).child(button(
                "defer-leave",
                "Dismiss",
                false,
                cx,
                move |s, w, cx| s.recover_deferral(generation, true, w, cx),
            ));
            if l.lookup.is_some() {
                actions =
                    actions.child(text(13., 400, t.muted_foreground, "Checking…").px(px(10.)));
            } else if self.receipt_version(cx).is_some() {
                actions = actions.child(button(
                    "defer-check",
                    "Check",
                    false,
                    cx,
                    move |s, w, cx| s.recover_deferral(generation, false, w, cx),
                ));
            }
            return Some(
                v_flex()
                    .flex_none()
                    .gap(px(4.))
                    .my(px(8.))
                    .p(px(10.))
                    .rounded(px(10.))
                    .bg(t.background)
                    .child(
                        text(13., 500, t.foreground, msg).debug_selector(|| "defer-notice".into()),
                    )
                    .child(text(
                        12.,
                        400,
                        t.muted_foreground,
                        "Dismiss stops checking this change.",
                    ))
                    .child(actions)
                    .into_any_element(),
            );
        }
        let mut row = h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .my(px(8.))
            .p(px(10.))
            .rounded(px(10.))
            .bg(t.background);
        let mut action = None;
        let (selector, words) = if l.writing {
            (
                "defer-busy",
                if matches!(l.pending, Some(Write::Undo(_))) {
                    "Undoing…"
                } else {
                    "Deferring…"
                }
                .to_owned(),
            )
        } else if let Some(msg) = l.notice {
            if l.lookup.is_none() && self.version(cx).is_some() {
                let check = l.receipt.is_some();
                action = Some(button(
                    "defer-check",
                    if check { "Check" } else { "Dismiss" },
                    false,
                    cx,
                    move |s, w, cx| {
                        let Some(p) = s.ask.as_mut().filter(|p| {
                            p.open && p.local.generation == generation && !p.local.writing
                        }) else {
                            return;
                        };
                        p.input.focus_handle(cx).focus(w, cx);
                        if check {
                            p.local.verified = None;
                            s.sync_deferral(cx);
                        } else {
                            p.local.notice = None;
                        }
                        cx.notify();
                    },
                ));
            }
            ("defer-notice", msg.to_owned())
        } else {
            let r = l.receipt.as_ref()?;
            if let Some(r) = self.undoable(cx) {
                let verified = l.verified;
                let id = r.id.clone();
                action = Some(button("defer-undo", "Undo", false, cx, move |s, w, cx| {
                    s.undo_deferral(&id, generation, verified, w, cx)
                }));
            }
            match r.status {
                DeferralStatus::Undone => ("defer-undone", "Deferral undone.".into()),
                DeferralStatus::Changed => (
                    "defer-changed",
                    "Suggestions changed. Undo is unavailable.".into(),
                ),
                DeferralStatus::Expired => ("defer-expired", "This deferral has ended.".into()),
                DeferralStatus::Active if r.until.as_jiff() <= Clock::current(cx) => {
                    ("defer-expired", "This deferral has ended.".into())
                }
                DeferralStatus::Active => {
                    row = row.child(icon("check", 14, States::current(cx).good.foreground.0));
                    let count = r.items.len();
                    (
                        "defer-receipt",
                        format!(
                            "Deferred {count} suggestion{} until {}",
                            if count == 1 { "" } else { "s" },
                            deadline(r.until)
                        ),
                    )
                }
            }
        };
        Some(
            row.child(
                text(13., 400, t.foreground, words)
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || selector.into()),
            )
            .children(action)
            .into_any_element(),
        )
    }
}
