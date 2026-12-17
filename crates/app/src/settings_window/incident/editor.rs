use super::*;
use gpui_component::ActiveTheme as _;

pub(super) const PAGE: usize = 6;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Add,
    Edit,
    Remove,
    Reload,
    Cancel,
    Review,
    Confirm,
    Back,
    Pick(Pick),
    Page(usize),
    Select(usize),
}

impl Fields {
    fn new(saved: Option<&IncidentMapping>, w: &mut Window, cx: &mut App) -> Self {
        let config = saved.map(|m| &m.config);
        let input = |value: &str, placeholder: &'static str, w: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                let mut field = InputState::new(w, cx).placeholder(placeholder);
                field.set_value(value, w, cx);
                field
            })
        };
        Self {
            scope: config.map(|c| c.scope.clone()),
            subject: input(
                config.map_or("", |c| c.subject.as_str()),
                "splunk:search:app/name",
                w,
                cx,
            ),
            query: cx.new(|cx| {
                // A multiline paste must fail validation intact, never be flattened.
                let mut field = TextareaState::new(w, cx).auto_grow(2, 3);
                field.set_value(config.map_or("", |c| c.query.as_str()), w, cx);
                field
            }),
            metric: input(
                config.map_or("", |c| c.metric.as_str()),
                "Metric label",
                w,
                cx,
            ),
            unit: config.map(|c| c.unit),
            channel: config.and_then(|c| c.channel.clone()),
        }
    }

    pub(super) fn change(
        &self,
        page: &IncidentSettings,
        cx: &App,
    ) -> Result<ApplyIncidentSettings, &'static str> {
        let subject = self.subject.read(cx).value();
        let query = self.query.read(cx).value();
        let metric = self.metric.read(cx).value();
        let config = IncidentConfig {
            scope: self.scope.clone().ok_or("Choose a watched scope.")?,
            subject: Ref::try_from(subject.to_string())
                .map_err(|_| "Enter the complete splunk:search:app/name ref.")?,
            query: IncidentQuery::try_from(query.to_string())
                .map_err(|_| "Enter one visible line of search text, up to 4,096 bytes, without credentials.")?,
            metric: IncidentMetric::try_from(metric.to_string())
                .map_err(|_| "Start the metric with a letter. Use up to 48 English letters, digits, spaces, - or _.")?,
            unit: self.unit.ok_or("Choose a unit.")?,
            channel: self.channel.clone(),
        };
        let call = ApplyIncidentSettings {
            bridge: page.bridge.clone(),
            revision: page.revision.clone(),
            change: IncidentChange::Set {
                config,
                replace: page.saved.as_ref().map(|m| m.id.clone()),
            },
        };
        if let Err(problems) = page.check_change(&call) {
            return Err(match problems.first().map(|p| p.path.as_str()) {
                Some("change.config.query") => {
                    "Shorten the query so it fits in the permission request."
                }
                Some("change.config.scope") => "Choose a current watched scope.",
                Some("change.config.channel") => {
                    "Choose a current Slack channel and sender, or no draft."
                }
                _ => "Enter the complete splunk:search:app/name ref.",
            });
        }
        Ok(call)
    }

    fn select(&mut self, pick: Pick, i: usize, page: &IncidentSettings) {
        match pick {
            Pick::Scope => self.scope = page.scopes.get(i).cloned(),
            Pick::Channel => {
                self.channel = i.checked_sub(1).and_then(|i| page.channels.get(i)).cloned()
            }
            Pick::Unit => {
                self.unit = [IncidentUnit::Milliseconds, IncidentUnit::Percent]
                    .get(i)
                    .copied()
            }
        }
    }
}

impl Pick {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Scope => "incident-scope",
            Self::Channel => "incident-channel",
            Self::Unit => "incident-unit",
        }
    }
    pub(super) fn count(self, page: &IncidentSettings) -> usize {
        match self {
            Self::Scope => page.scopes.len(),
            Self::Unit => 2,
            Self::Channel => page.channels.len() + 1,
        }
    }
}

impl SettingsWindow {
    pub(super) fn incident_action(
        &mut self,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = &mut self.incident;
        if p.pending == Pending::Writing {
            return;
        }
        if matches!(action, Action::Cancel) {
            self.close_incident(w, cx);
            return;
        }
        let epoch = p.epoch;
        if p.pending != Pending::Idle || !self.incident_current(epoch, cx) {
            return;
        }
        let p = &mut self.incident;
        if matches!(action, Action::Reload) && !p.editor.as_ref().is_some_and(|e| e.replaced) {
            self.read_incident(Read::Load, w, cx);
            return;
        }
        if !p.ready() {
            return;
        }
        let Some(page) = p.page.as_ref() else { return };
        if p.editor.is_none() {
            if w.has_active_dialog(cx) {
                return;
            }
            let can_set = page.source == IncidentSourceState::Ready && !page.scopes.is_empty();
            match action {
                Action::Add if can_set && page.saved.is_none() => self.open_incident(false, w, cx),
                Action::Edit if can_set && page.saved.is_some() => self.open_incident(false, w, cx),
                Action::Remove if page.saved.is_some() => self.open_incident(true, w, cx),
                _ => {}
            }
            return;
        }
        let Some(e) = &mut p.editor else { return };
        if e.replaced || !w.has_active_dialog(cx) {
            return;
        }
        if let Some(call) = &e.reviewed {
            match action {
                Action::Back if e.fields.is_some() => {
                    e.reviewed = None;
                    p.epoch += 1;
                    p.focus(Pick::Scope.id(), cx).focus(w, cx);
                }
                Action::Confirm => {
                    let call = call.clone();
                    self.read_incident(Read::Save(call), w, cx);
                }
                _ => return,
            }
        } else if let Some(fields) = &mut e.fields {
            if let Some((pick, start)) = e.pick {
                match action {
                    Action::Page(next) if next < pick.count(page) => {
                        e.pick = Some((pick, next));
                        p.epoch += 1;
                        p.focus(&format!("incident-choice-{next}"), cx).focus(w, cx);
                        cx.notify();
                        return;
                    }
                    Action::Select(i)
                        if (start..start + PAGE).contains(&i) && i < pick.count(page) =>
                    {
                        fields.select(pick, i, page)
                    }
                    Action::Back => {}
                    _ => return,
                }
                e.pick = None;
                e.error = None;
                p.epoch += 1;
                p.focus(pick.id(), cx).focus(w, cx);
            } else {
                match action {
                    Action::Pick(pick) => {
                        e.pick = Some((pick, 0));
                        p.epoch += 1;
                        p.focus("incident-choice-0", cx).focus(w, cx);
                    }
                    Action::Review => match fields.change(page, cx) {
                        Ok(call) => {
                            e.error = None;
                            self.read_incident(Read::Review(call), w, cx);
                        }
                        Err(error) => e.error = Some(error),
                    },
                    _ => return,
                }
            }
        }
        cx.notify();
    }

    fn open_incident(&mut self, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.incident;
        let Some(page) = &p.page else { return };
        let removal = if remove {
            let Some(mapping) = &page.saved else { return };
            Some(ApplyIncidentSettings {
                bridge: page.bridge.clone(),
                revision: page.revision.clone(),
                change: IncidentChange::Remove {
                    id: mapping.id.clone(),
                },
            })
        } else {
            None
        };
        let fields = (!remove).then(|| Fields::new(page.saved.as_ref(), w, cx));
        let view = cx.weak_entity();
        let dialog = w.open_dialog(cx, move |dialog, w, cx| {
            let body = view
                .update(cx, |v, cx| v.incident_dialog(w, cx))
                .unwrap_or_else(|_| gpui::div());
            let t = cx.theme();
            dialog
                .keyboard(false)
                .centered()
                .w(gpui::px(520.))
                .p_0()
                .border_0()
                .rounded(gpui::px(14.))
                .bg(t.popover)
                .shadow(crate::dialogs::shadow(t.mode.is_dark()))
                .overlay_closable(false)
                .close_button(false)
                .child(body)
        });
        p.epoch += 1;
        p.editor = Some(Editor {
            dialog,
            fields,
            pick: None,
            reviewed: None,
            error: None,
            scroll: ScrollHandle::new(),
            replaced: false,
        });
        if let Some(call) = removal {
            self.read_incident(Read::Review(call), w, cx);
        } else {
            p.focus(Pick::Scope.id(), cx).focus(w, cx);
        }
        cx.notify();
    }

    pub(super) fn close_incident(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.incident;
        if let Some(e) = p.editor.take() {
            p.epoch += 1;
            p.pending = Pending::Idle;
            w.close_dialog_by_id(e.dialog, cx);
            if p.note.is_some() {
                p.page = None;
            }
            cx.notify();
        }
    }
}
