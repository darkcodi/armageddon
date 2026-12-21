use super::*;
use gpui_component::input::{Input, Textarea};

fn field(label: &'static str, child: impl IntoElement, cx: &App) -> gpui::Div {
    v_flex()
        .flex_none()
        .gap(px(6.))
        .child(text(13., 500, cx.theme().foreground, label))
        .child(child)
}

fn identity(bridge: &BridgeId, name: &armageddon_proto::Ref) -> String {
    let mut label = format!("{bridge} · ");
    for c in name.as_str().chars() {
        if armageddon_proto::text::is_escaped(c) || c == '\\' {
            label.extend(c.escape_unicode());
        } else {
            label.push(c);
        }
    }
    label
}

impl Create {
    fn links(&self, w: &Window, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let epoch = self.picker.epoch;
        let look = ui::FieldLook {
            focused: self.query.focus_handle(cx).is_focused(w),
            disabled: self.locked(),
            ..Default::default()
        };
        let mut chips = ui::field_box(look, cx)
            .h_auto()
            .min_h(px(36.))
            .py(px(5.))
            .px(px(6.))
            .flex_wrap()
            .gap(px(6.));
        for (ix, selected) in self.links.iter().enumerate() {
            let label = identity(&selected.link.bridge, &selected.link.r#ref);
            let chip = h_flex()
                .gap(px(4.))
                .rounded(px(6.))
                .bg(t.secondary)
                .h(px(24.))
                .pl(px(8.))
                .min_w_0()
                .max_w_full()
                .child(ui::source_badge(selected.link.bridge.as_str(), 18., cx))
                .child(
                    text(12., 500, t.foreground, label.clone())
                        .truncate()
                        .min_w_0(),
                )
                .id(("selected-ref", ix))
                .tooltip(ui::whole_text_tip(format!("ref-tip-{ix}"), label))
                .child(
                    div()
                        .debug_selector(move || format!("new-remove-{ix}"))
                        .child(
                            button(
                                ("remove-ref", ix),
                                "×",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                if self.locked() {
                                    ButtonState::Disabled
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(
                                move |v, e: &gpui::ClickEvent, w, cx| {
                                    if e.click_count() <= 1
                                        && !v.locked()
                                        && epoch == v.picker.epoch
                                        && ix < v.links.len()
                                    {
                                        v.links.remove(ix);
                                        v.error = None;
                                        v.query.focus_handle(cx).focus(w, cx);
                                        v.find(None, cx);
                                    }
                                },
                            )),
                        ),
                );
            chips = chips.child(chip);
        }
        chips = chips.child(
            div()
                .debug_selector(|| "new-query".into())
                .flex_1()
                .min_w(px(215.))
                .typed()
                .child(
                    Input::new(&self.query)
                        .appearance(false)
                        .disabled(look.disabled)
                        .h(px(24.))
                        .px_0()
                        .py_0()
                        .text_size(px(13.)),
                ),
        );
        let mut body = v_flex().gap(px(6.)).child(chips);
        if let Some(msg) = self.picker.hint {
            body = body.child(text(12., 400, t.muted_foreground, msg));
        }
        if let Some((_, page)) = &self.picker.page {
            for (ix, hit) in page.refs.iter().enumerate() {
                let label = identity(&hit.bridge, &hit.r#ref);
                let can = self.available(hit);
                let action = if hit.link_revision.is_none() {
                    "Unavailable"
                } else if self.links.iter().any(|l| l.link.r#ref == hit.r#ref) {
                    "Added"
                } else if !can {
                    "Limit reached"
                } else {
                    "Attach"
                };
                body = body.child(
                    h_flex()
                        .gap(px(10.))
                        .py(px(7.))
                        .child(ui::source_badge(hit.bridge.as_str(), 22., cx))
                        .child(
                            text(13., 400, t.foreground, label.clone())
                                .truncate()
                                .flex_1()
                                .min_w_0()
                                .id(("hit-label", ix))
                                .tooltip(ui::whole_text_tip(format!("hit-tip-{ix}"), label)),
                        )
                        .child(
                            div().debug_selector(move || format!("new-hit-{ix}")).child(
                                button(
                                    ("add-ref", ix),
                                    action,
                                    ButtonKind::Secondary,
                                    ButtonHeight::Small,
                                    if can {
                                        ButtonState::Ready
                                    } else {
                                        ButtonState::Disabled
                                    },
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |v, e: &gpui::ClickEvent, w, cx| {
                                        if e.click_count() <= 1 {
                                            v.choose(epoch, ix, w, cx);
                                        }
                                    },
                                )),
                            ),
                        ),
                );
            }
            if let Some(next) = page.next.clone() {
                body = body.child(
                    h_flex().justify_end().child(
                        div().debug_selector(|| "new-more".into()).child(
                            button(
                                "next-refs",
                                "More",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |v, e: &gpui::ClickEvent, _, cx| {
                                    if e.click_count() <= 1 && v.current(epoch, cx) {
                                        v.find(Some(next.clone()), cx);
                                    }
                                },
                            )),
                        ),
                    ),
                );
            }
        }
        body
    }
}

impl Render for Create {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let look = ui::FieldLook {
            disabled: self.locked(),
            ..Default::default()
        };
        let title = ui::text_field(&self.title, false, look, None, None, w, cx)
            .h(px(36.))
            .debug_selector(|| "new-title".into());
        let goal = ui::field_box(
            ui::FieldLook {
                focused: self.goal.focus_handle(cx).is_focused(w),
                ..look
            },
            cx,
        )
        .debug_selector(|| "new-goal".into())
        .h(px(72.))
        .items_start()
        .child(
            div().typed().min_w_0().flex_1().child(
                Textarea::new(&self.goal)
                    .appearance(false)
                    .disabled(look.disabled)
                    .px_0()
                    .py_0()
                    .text_size(px(13.))
                    .line_height(px(20.)),
            ),
        );
        let folders = ui::field_box(
            ui::FieldLook {
                focused: self.folders.focus_handle(cx).is_focused(w),
                ..look
            },
            cx,
        )
        .debug_selector(|| "new-folders".into())
        .h(px(60.))
        .items_start()
        .child(
            div().typed().min_w_0().flex_1().child(
                Textarea::new(&self.folders)
                    .appearance(false)
                    .disabled(look.disabled)
                    .px_0()
                    .py_0()
                    .text_size(px(13.))
                    .line_height(px(20.)),
            ),
        );
        let choices = [
            Priority::Urgent,
            Priority::High,
            Priority::Normal,
            Priority::Low,
        ];
        let this = cx.weak_entity();
        let priority = ui::segmented(
            "new-priority",
            &["Urgent", "High", "Normal", "Low"],
            choices
                .iter()
                .position(|p| *p == self.priority)
                .unwrap_or(2),
            &self.segment,
            move |i, _, cx| {
                this.update(cx, |v, cx| {
                    if !v.locked() {
                        v.priority = choices[i];
                        cx.notify();
                    }
                })
                .ok();
            },
            w,
            cx,
        );
        let fields = v_flex()
            .gap(px(16.))
            .px(px(24.))
            .py(px(6.))
            .flex_none()
            .child(field("Title", title, cx))
            .child(field("Goal", goal, cx))
            .child(field("Priority", h_flex().child(priority), cx))
            .child(field("Links (optional)", self.links(w, cx), cx))
            .child(field("Write folders (optional)", folders, cx));
        let disabled = !can_create(cx);
        let epoch = self.picker.epoch;
        let cancel = button(
            "new-cancel",
            "Cancel",
            ButtonKind::Secondary,
            ButtonHeight::Regular,
            if self.phase == Phase::Sending {
                ButtonState::Disabled
            } else {
                ButtonState::Ready
            },
            cx,
        )
        .track_focus(&self.cancel)
        .on_click(cx.listener(|v, _, w, cx| v.close(w, cx)));
        let create = button(
            "new-apply",
            if self.retry.is_some() {
                "Retry"
            } else {
                "Create"
            },
            ButtonKind::Primary,
            ButtonHeight::Regular,
            if self.phase != Phase::Idle {
                ButtonState::Busy
            } else if disabled {
                ButtonState::Disabled
            } else {
                ButtonState::Ready
            },
            cx,
        )
        .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
            if e.click_count() <= 1 && v.current(epoch, cx) {
                v.submit(w, cx);
            }
        }));
        let issue = if disabled {
            Some("Reconnect with permission to create workstreams.")
        } else {
            self.error
        };
        crate::keys::tab_order(v_flex().window_text(cx).w_full().py(px(24.)).gap(px(16.)))
            .debug_selector(|| "new-workstream".into())
            .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                let k = &e.keystroke;
                let submit = k.key == "enter" && k.modifiers == gpui::Modifiers::secondary_key(cx);
                let cancel = k.key == "escape" && k.modifiers == gpui::Modifiers::none();
                if submit || cancel || e.is_held && matches!(k.key.as_str(), "enter" | "space") {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !e.is_held && !e.prefer_character_input {
                        if cancel {
                            v.close(w, cx);
                        } else if v.retry.is_none() {
                            v.submit(w, cx);
                        }
                    }
                }
            }))
            .child(text(22., 600, t.foreground, "New workstream").px(px(24.)))
            .child(
                div()
                    .id("create-fields")
                    .max_h(w.viewport_size().height - px(240.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(fields),
            )
            .children(issue.map(|m| {
                ui::field_problem(m, cx)
                    .px(px(24.))
                    .debug_selector(|| "new-error".into())
            }))
            .child(
                h_flex()
                    .px(px(24.))
                    .gap(px(8.))
                    .child(div().debug_selector(|| "new-submit".into()).child(create))
                    .child(cancel),
            )
    }
}
