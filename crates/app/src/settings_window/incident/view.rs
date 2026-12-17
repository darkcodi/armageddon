use super::super::bridge_pages::{group, group_label_at, group_row};
use super::{
    editor::{Action, PAGE},
    *,
};
use crate::ui::{
    self, ButtonHeight, ButtonKind as Kind, ButtonState, FieldLook, StyledExt as _, text,
};
use gpui::{AnyElement, Div, SharedString, div, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

fn policy(ask: bool) -> &'static str {
    if ask {
        "Investigator asks before searching. Every Slack draft needs approval."
    } else {
        "Investigator searches without asking. Every Slack draft needs approval."
    }
}

fn issue(page: &IncidentSettings) -> Option<&'static str> {
    match page.source {
        IncidentSourceState::Disabled => Some("This bridge is disabled."),
        IncidentSourceState::Unavailable => Some("The source is unavailable."),
        IncidentSourceState::Unsupported => Some("The bridge doesn’t support alert searches."),
        IncidentSourceState::TooManyDestinations => {
            Some("Too many Slack destinations to list. Saving is unavailable.")
        }
        IncidentSourceState::Ready if page.scopes.is_empty() => {
            Some("No watched search scopes are available.")
        }
        _ => page.saved.as_ref()?.problem.map(|problem| match problem {
            IncidentProblem::MissingScope => "The saved scope is no longer watched.",
            IncidentProblem::RegistrationChanged => {
                "A bridge was replaced. Review the connection again."
            }
            IncidentProblem::DestinationUnavailable => "The saved Slack connection is unavailable.",
            IncidentProblem::MissingChannel => "The saved Slack channel is no longer watched.",
            IncidentProblem::SenderChanged => "The Slack sender changed. Check the destination.",
            IncidentProblem::SourceUnavailable => "The source is unavailable.",
        }),
    }
}

// Labels are optional. Never let line breaks or direction controls obscure
// the exact identifiers alongside them.
fn plain_label(label: &str) -> bool {
    !label.trim().is_empty() && !label.chars().any(armageddon_proto::text::is_escaped)
}

fn scope_label(b: &Bridge, id: &ScopeId) -> String {
    b.hello
        .as_ref()
        .and_then(|h| h.scopes.iter().find(|s| &s.id == id))
        .filter(|s| plain_label(&s.label))
        .map_or_else(|| id.to_string(), |s| format!("{} · {id}", s.label))
}

fn sender(b: Option<&Bridge>, c: &IncidentChannel) -> String {
    b.and_then(|b| b.hello.as_ref())
        .and_then(|h| h.account.as_ref())
        .and_then(|a| a.name.as_deref())
        .filter(|s| plain_label(s))
        .map_or_else(|| c.account.to_string(), |s| format!("{s} ({})", c.account))
}

fn channel_label(owner: &Owner, c: &IncidentChannel) -> String {
    let Some(b) = owner.destination(c) else {
        return format!("{} · {} · sender {}", c.bridge, c.to, c.account);
    };
    let sender = sender(Some(b), c);
    format!(
        "{} · {} · sender {sender}",
        scope_label(b, &c.scope),
        c.bridge
    )
}

impl SettingsWindow {
    // Every pointer and keyboard callback belongs to one presentation of the dialog.
    fn incident_control(
        &mut self,
        id: &str,
        action: Action,
        label: String,
        kind: Option<Kind>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &mut self.incident;
        let epoch = p.epoch;
        let focus = p.focus(id, cx);
        let view = cx.weak_entity();
        let act = move |w: &mut Window, cx: &mut App| {
            view.update(cx, |v, cx| {
                if v.incident.epoch == epoch {
                    v.incident_action(action, w, cx)
                }
            })
            .ok();
        };
        let key = act.clone();
        let selector = id.to_owned();
        let control = div()
            .flex_none()
            .debug_selector(move || selector)
            .capture_key_down(move |e, w, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !e.is_held && e.keystroke.modifiers == gpui::Modifiers::default() {
                        key(w, cx);
                    }
                }
            });
        let name = SharedString::from(format!("{id}-{epoch}"));
        let disabled = p.pending == Pending::Writing;
        let click = move |e: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
            if e.click_count() <= 1 {
                act(w, cx)
            }
        };
        if let Some(kind) = kind {
            let small = matches!(action, Action::Add | Action::Edit | Action::Remove);
            control
                .child(
                    ui::button(
                        name,
                        label,
                        kind,
                        if small {
                            ButtonHeight::Small
                        } else {
                            ButtonHeight::Regular
                        },
                        if disabled {
                            ButtonState::Disabled
                        } else {
                            ButtonState::Ready
                        },
                        cx,
                    )
                    .track_focus(&focus)
                    .on_click(click),
                )
                .into_any_element()
        } else {
            let t = cx.theme();
            let row = if matches!(action, Action::Select(_)) {
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .hover(|s| s.bg(t.accent))
                    .child(text(13., 400, t.foreground, label).truncate())
            } else {
                ui::select_box(
                    (!label.is_empty()).then(|| label.into()),
                    "Choose",
                    FieldLook::default(),
                    cx,
                )
            };
            let ring = t.ring;
            control
                .child(
                    row.id(name)
                        .track_focus(&focus)
                        .cursor_pointer()
                        .focus(move |s| s.border_1().border_color(ring))
                        .on_click(click),
                )
                .into_any_element()
        }
    }
    fn incident_button(
        &mut self,
        id: &str,
        action: Action,
        label: &str,
        kind: Kind,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.incident_control(id, action, label.to_owned(), Some(kind), cx)
    }

    pub(in crate::settings_window) fn incident_part(
        &mut self,
        b: &Bridge,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = &self.incident;
        let page = p.page.as_ref();
        let saved = page.and_then(|s| s.saved.as_ref());
        if !source(b)
            && saved.is_none()
            && !(b.hello.is_none()
                && p.owner.is_some()
                && matches!(p.note, Some(READ_FAILED | UNKNOWN | CHANGED)))
        {
            return None;
        }
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let ready = p.ready();
        let can_set = ready
            && page.is_some_and(|s| s.source == IncidentSourceState::Ready && !s.scopes.is_empty());
        let can_reload = !p.editing()
            && p.owner.is_some()
            && p.note.is_some()
            && p.note != Some(UNSUPPORTED)
            && p.pending == Pending::Idle;
        let note = if p.owner.is_none() {
            Some("Connect with Decide permission to manage investigations.")
        } else if p.pending != Pending::Idle {
            Some("Checking alert investigations…")
        } else {
            p.note.or_else(|| page.and_then(issue))
        };
        // At the minimum window width put the controls below the summary
        // instead of squeezing the sender, search ref and metric.
        let mut summary = v_flex()
            .min_w(px(310.))
            .flex_1()
            .debug_selector(|| "incident-summary".into());
        if let Some(saved) = saved {
            let config = &saved.config;
            summary = summary
                .child(
                    text(13., 500, fg, config.subject.to_string())
                        .mono()
                        .truncate(),
                )
                .child(
                    text(
                        12.,
                        400,
                        muted,
                        format!(
                            "{} · {} ({})",
                            config.scope,
                            config.metric.as_str(),
                            config.unit.as_str()
                        ),
                    )
                    .truncate(),
                );
            if let Some(c) = &config.channel {
                summary = summary.child(
                    text(
                        12.,
                        400,
                        muted,
                        format!("{} · {} · sender {}", c.bridge, c.to, c.account),
                    )
                    .truncate(),
                );
            }
        } else if can_set {
            summary = summary.child(
                text(
                    13.,
                    400,
                    fg,
                    "Run a saved search when a watched alert fires.",
                )
                .whitespace_normal(),
            );
        }
        if let Some(note) = note {
            summary = summary.child(text(13., 400, muted, note).whitespace_normal());
        }
        let mut row = group_row(true, cx).flex_wrap().justify_end().child(summary);
        if can_reload {
            row = row.child(self.incident_button(
                "incident-reload",
                Action::Reload,
                "Reload",
                Kind::Secondary,
                cx,
            ));
        } else if saved.is_some() && ready {
            let mut actions = h_flex().gap(px(12.)).flex_none();
            if can_set {
                actions = actions.child(self.incident_button(
                    "incident-edit",
                    Action::Edit,
                    "Edit…",
                    Kind::Secondary,
                    cx,
                ));
            }
            row = row.child(actions.child(self.incident_button(
                "incident-remove",
                Action::Remove,
                "Remove…",
                Kind::PlainDanger,
                cx,
            )));
        } else if can_set {
            row = row.child(self.incident_button(
                "incident-add",
                Action::Add,
                "Set up…",
                Kind::Secondary,
                cx,
            ));
        }
        Some(
            v_flex()
                .debug_selector(|| "incident-section".into())
                .child(group_label_at("Alert investigations", 40.))
                .child(group(cx).child(row)),
        )
    }

    fn incident_form(&mut self, w: &Window, cx: &mut Context<Self>) -> Div {
        let p = &self.incident;
        let Some(fields) = p.editor.as_ref().and_then(|e| e.fields.as_ref()) else {
            return div();
        };
        let fg = cx.theme().foreground;
        let scope = fields
            .scope
            .as_ref()
            .map_or_else(String::new, |s| s.to_string());
        let unit = fields.unit.map_or("", IncidentUnit::as_str).to_owned();
        let channel = fields.channel.as_ref().map_or_else(
            || "No Slack draft".to_owned(),
            |c| {
                p.owner
                    .as_ref()
                    .map_or_else(|| c.to.to_string(), |o| channel_label(o, c))
            },
        );
        let look = FieldLook {
            disabled: p.pending != Pending::Idle,
            ..Default::default()
        };
        let subject = ui::text_field(&fields.subject, true, look, None, None, w, cx)
            .debug_selector(|| "incident-subject".into());
        let query = super::super::form_view::area_field(&fields.query, look, w, cx);
        let metric = ui::text_field(&fields.metric, false, look, None, None, w, cx)
            .debug_selector(|| "incident-metric".into());
        let mut choice = |pick: Pick, label| {
            self.incident_control(pick.id(), Action::Pick(pick), label, None, cx)
        };
        let label = |s: &'static str| text(13., 500, fg, s);
        v_flex()
            .gap(px(6.))
            .child(label("Watched scope"))
            .child(choice(Pick::Scope, scope))
            .child(label("Alert ref"))
            .child(subject)
            .child(label("Search query"))
            .child(
                div()
                    .debug_selector(|| "incident-query".into())
                    .child(query),
            )
            .child(
                h_flex()
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(6.))
                            .child(label("Metric"))
                            .child(metric),
                    )
                    .child(
                        v_flex()
                            .w(px(110.))
                            .gap(px(6.))
                            .child(label("Unit"))
                            .child(choice(Pick::Unit, unit)),
                    ),
            )
            .child(label("Slack draft"))
            .child(choice(Pick::Channel, channel))
    }

    fn incident_picker(&mut self, pick: Pick, start: usize, cx: &mut Context<Self>) -> Div {
        let (Some(owner), Some(page)) = (&self.incident.owner, &self.incident.page) else {
            return div();
        };
        let count = pick.count(page);
        let labels: Vec<_> = (start..count.min(start + PAGE))
            .map(|i| match pick {
                Pick::Scope => scope_label(&owner.bridge, &page.scopes[i]),
                Pick::Unit => if i == 0 {
                    "Milliseconds (ms)"
                } else {
                    "Percent (%)"
                }
                .to_owned(),
                Pick::Channel if i == 0 => "No Slack draft".to_owned(),
                Pick::Channel => channel_label(owner, &page.channels[i - 1]),
            })
            .collect();
        let mut list = v_flex().gap(px(4.));
        for (offset, label) in labels.into_iter().enumerate() {
            let i = start + offset;
            list = list.child(self.incident_control(
                &format!("incident-choice-{i}"),
                Action::Select(i),
                label,
                None,
                cx,
            ));
        }
        if count > PAGE {
            let mut nav = h_flex().gap(px(10.)).child(
                text(
                    12.,
                    400,
                    cx.theme().muted_foreground,
                    format!("{}–{} of {count}", start + 1, count.min(start + PAGE)),
                )
                .flex_1(),
            );
            if start >= PAGE {
                nav = nav.child(self.incident_button(
                    "incident-prev",
                    Action::Page(start - PAGE),
                    "Previous",
                    Kind::Secondary,
                    cx,
                ));
            }
            if start + PAGE < count {
                nav = nav.child(self.incident_button(
                    "incident-next",
                    Action::Page(start + PAGE),
                    "Next",
                    Kind::Secondary,
                    cx,
                ));
            }
            list = list.child(nav);
        }
        list
    }

    pub(super) fn incident_dialog(&mut self, w: &Window, cx: &mut Context<Self>) -> Div {
        let p = &self.incident;
        let (Some(e), Some(page)) = (&p.editor, &p.page) else {
            return div();
        };
        let t = cx.theme();
        let (fg, muted) = (t.foreground, t.muted_foreground);
        let remove = e.fields.is_none();
        let pick = e.pick;
        let reviewing = e.reviewed.is_some();
        let ask = p.note.is_none().then_some(page.ask);
        let scroll = e.scroll.clone();
        let title = match pick {
            Some((Pick::Channel, _)) => "Choose a Slack destination",
            Some((Pick::Scope, _)) => "Choose a watched scope",
            Some((Pick::Unit, _)) => "Choose a unit",
            None if remove => "Remove alert investigation?",
            None if reviewing => "Review alert investigation",
            None => "Alert investigation",
        };
        let mut body = v_flex()
            .p(px(22.))
            .gap(px(10.))
            .capture_key_down(cx.listener(move |v, event: &gpui::KeyDownEvent, w, cx| {
                let key = event.keystroke.key.as_str();
                if key == "escape" {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !event.is_held {
                        v.incident_action(
                            if pick.is_some() {
                                Action::Back
                            } else {
                                Action::Cancel
                            },
                            w,
                            cx,
                        );
                    }
                } else if reviewing {
                    let mut at = scroll.offset();
                    match key {
                        "pageup" => at.y += px(200.),
                        "pagedown" => at.y -= px(200.),
                        "home" => at.y = px(0.),
                        "end" => at.y = -scroll.max_offset().y,
                        _ => return,
                    }
                    scroll.set_offset(at);
                    w.refresh();
                    cx.stop_propagation();
                }
            }))
            .child(text(15., 600, fg, title))
            .child(text(13., 400, muted, format!("Bridge · {}", page.bridge)));
        let note = if e.replaced {
            Some("The saved settings changed. Cancel and reopen to see the current choices.")
        } else if p.pending == Pending::Writing {
            Some("Saving…")
        } else if p.pending == Pending::Reading {
            Some("Checking alert investigations…")
        } else if p.owner.is_none() && p.note != Some(UNKNOWN) {
            Some("Reconnect with Decide permission to continue.")
        } else {
            p.note.or(e.error)
        };
        let ready = p.ready();
        let can_reload = !remove
            && !e.replaced
            && p.owner.is_some()
            && p.pending == Pending::Idle
            && p.note.is_some()
            && p.note != Some(UNSUPPORTED);
        if let Some((pick, start)) = pick {
            body = body.child(self.incident_picker(pick, start, cx));
        } else {
            if let Some(call) = &e.reviewed {
                let config = match &call.change {
                    IncidentChange::Set { config, .. } => Some(config),
                    IncidentChange::Remove { .. } => page.saved.as_ref().map(|m| &m.config),
                };
                if let Some(c) = config {
                    let label = |s| text(12., 500, muted, s);
                    let value = |s: String| text(13., 400, fg, s).mono().whitespace_normal();
                    let mut facts = v_flex()
                        .gap(px(4.))
                        .min_w_0()
                        .child(label("Watched scope"))
                        .child(value(c.scope.to_string()))
                        .child(label("Alert ref"))
                        .child(value(c.subject.to_string()))
                        .child(label("Search query"))
                        .child(
                            value(format!("“{}”", c.query.as_str()))
                                .debug_selector(|| "incident-whole-query".into()),
                        )
                        .child(label("Metric"))
                        .child(value(format!(
                            "{} ({})",
                            c.metric.as_str(),
                            c.unit.as_str()
                        )));
                    if let Some(ch) = &c.channel {
                        let destination = p.owner.as_ref().and_then(|o| o.destination(ch));
                        let name = destination
                            .map(|b| scope_label(b, &ch.scope))
                            .unwrap_or_else(|| ch.scope.to_string());
                        facts = facts
                            .child(label("Slack draft"))
                            .child(value(format!("{} · {name}", ch.bridge)))
                            .child(value(ch.to.to_string()))
                            .child(value(format!("Sender · {}", sender(destination, ch))));
                    } else {
                        facts = facts.child(text(13., 400, fg, "No Slack draft"));
                    }
                    body = body.child(
                        div()
                            .id("incident-facts")
                            .max_h(px(310.))
                            .track_scroll(&e.scroll)
                            .overflow_y_scroll()
                            .child(facts),
                    );
                }
            } else if !remove {
                body = body.child(self.incident_form(w, cx));
            }
            if remove {
                body = body.child(
                    text(
                        13.,
                        400,
                        muted,
                        "Future alerts won’t run this saved search.",
                    )
                    .whitespace_normal(),
                );
            } else {
                body = body
                    .child(
                        text(
                            12.,
                            400,
                            muted,
                            "Up to 30 minutes of observed data · 60-second samples · 50 results",
                        )
                        .whitespace_normal(),
                    )
                    .children(ask.map(|ask| {
                        text(13., 400, muted, policy(ask))
                            .whitespace_normal()
                            .debug_selector(|| "incident-policy".into())
                    }));
            }
        }
        if let Some(note) = note {
            body = body.child(
                text(13., 400, fg, note)
                    .whitespace_normal()
                    .debug_selector(|| "incident-note".into()),
            );
        }
        let mut footer = h_flex().justify_end().gap(px(8.)).mt(px(6.));
        if pick.is_some() || reviewing && !remove {
            footer = footer.child(self.incident_button(
                "incident-back",
                Action::Back,
                if reviewing { "Edit" } else { "Back" },
                Kind::Plain,
                cx,
            ));
        }
        footer = footer.child(self.incident_button(
            "incident-cancel",
            Action::Cancel,
            "Cancel",
            Kind::Secondary,
            cx,
        ));
        if can_reload {
            footer = footer.child(self.incident_button(
                "incident-reload",
                Action::Reload,
                "Reload",
                Kind::Secondary,
                cx,
            ));
        } else if ready && pick.is_none() {
            if reviewing {
                footer = footer.child(self.incident_button(
                    "incident-confirm",
                    Action::Confirm,
                    if remove { "Remove" } else { "Save" },
                    if remove { Kind::Danger } else { Kind::Primary },
                    cx,
                ));
            } else if !remove {
                footer = footer.child(self.incident_button(
                    "incident-review",
                    Action::Review,
                    "Review",
                    Kind::Primary,
                    cx,
                ));
            }
        }
        body.child(footer)
    }
}
